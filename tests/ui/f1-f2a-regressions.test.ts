// F2a + F1 第二轮定向收口 App.svelte 端到端回归测试：
// 覆盖 P1-01（SHA-1/SHA-256 同名异提交防劫持 + 不检出路径）、P1-03（上游配置失败部分写入收口）、
// P1-04（跨仓跟踪默认值清理）、P1-05（Promise 屏障防迟到提交关闭新仓对话框）、
// P2-04（Unborn 仓已有远端分支创建跟踪分支）、P2-05（畸形 OID 拦截）与 P2-06（重试成功精准清错）。

import { afterEach, describe, expect, it } from 'vitest';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type AppBootstrapResponse,
  type CommandError,
  type IpcTransportAdapter,
  type LayoutSnapshot,
  type NativeWindowBridge,
  type RepoSnapshot,
  type WindowKind,
} from '$lib/ipc';
import type {
  BookmarkStoreSnapshot,
  BranchCreateRequest,
  BranchOperationResponse,
  BranchRenameRequest,
  RefTreeSnapshot,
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
  flushMicrotasks,
  flushSync,
  makeSnapshot,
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

function makeOid(seed: number, len: 40 | 64 = 40): string {
  return seed.toString(16).padStart(len, '0');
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

function makeMockBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-test',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-ui-f1-f2a-reg-app-data',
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

function makeEmptyBookmarks(): BookmarkStoreSnapshot {
  return {
    schemaVersion: 1,
    folders: [],
    bookmarks: [],
    recents: [],
  };
}

/** 处理通用非仓库写 IPC，减少重复样板 */
function tryHandleCommonIpc<T>(
  command: string,
  args?: Record<string, unknown>,
): { handled: true; value: T } | { handled: false } {
  if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
    return { handled: true, value: asIpcResult<T>(makeMockBootstrap()) };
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
    return { handled: true, value: asIpcResult<T>(layout) };
  }
  if (command === IPC_COMMANDS.LAYOUT_SAVE) {
    return { handled: true, value: asIpcResult<T>(undefined) };
  }
  if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
    return { handled: true, value: asIpcResult<T>(makeEmptyBookmarks()) };
  }
  if (command === IPC_COMMANDS.ACTION_DISPATCH) {
    const actionId = readArgString(args, 'actionId') ?? '';
    if (actionId === 'ai.secret.status') {
      return {
        handled: true,
        value: asIpcResult<T>({
          configured: false,
          confirmedConfigVersion: 0,
          activeConfigVersion: null,
          hasBoundEndpoint: false,
          boundEndpointFingerprint: null,
          endpointBindingRequired: false,
        }),
      };
    }
    return { handled: true, value: asIpcResult<T>(null) };
  }
  return { handled: false };
}

/** 通过生产 Toolbar 打开或切换指定仓库（自动越过 80ms 防双触发窗口） */
async function openRepoThroughToolbar(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  root: TestElementNode,
  repoPath: string,
): Promise<void> {
  await sleepMs(95);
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
  await sleepMs(95);
  host.dispatchEvent(pathForm!, 'submit');
  await flushAsyncTicks(16);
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

describe('F2a + F1 第二轮定向收口 App.svelte 端到端回归', () => {
  it('P1-01：存在与 40 位 SHA-1 / 64 位 SHA-256 HEAD OID 同名的本地分支时，F2a 仍提交原始 OID 而非 refs/heads/<oid>（并覆盖不检出建分支）', async () => {
    const sha1HeadOid = '00000000000000000000000000000000000007ea';
    const sha1ShadowBranchOid = '00000000000000000000000000000000000007e9';
    const sha256HeadOid = makeOid(0x256a, 64);
    const sha256ShadowBranchOid = makeOid(0x2569, 64);

    const createRequests: BranchCreateRequest[] = [];
    const repos = new Map<
      string,
      { snap: RepoSnapshot; refs: RefTreeSnapshot }
    >();

    for (const cfg of [
      {
        repoId: 'repo-p1-01-sha1',
        headOid: sha1HeadOid,
        shadowOid: sha1ShadowBranchOid,
      },
      {
        repoId: 'repo-p1-01-sha256',
        headOid: sha256HeadOid,
        shadowOid: sha256ShadowBranchOid,
      },
    ]) {
      repos.set(`/tmp/${cfg.repoId}`, {
        snap: makeSnapshot({
          repoId: cfg.repoId,
          worktreePath: `/tmp/${cfg.repoId}`,
          gitDirPath: `/tmp/${cfg.repoId}/.git`,
          stateVersion: 2,
          indexVersion: 1,
          headKind: 'Detached',
          headBranch: null,
          headOid: cfg.headOid,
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
        }),
        refs: {
          repoId: cfg.repoId,
          stateVersion: 2,
          headRef: null,
          headOid: cfg.headOid,
          dirty: false,
          lastFetchTimestampMs: null,
          localBranches: [
            {
              fullName: `refs/heads/${cfg.headOid}`,
              shortName: cfg.headOid,
              kind: 'LocalBranch',
              targetOid: cfg.shadowOid,
              isHead: false,
              upstreamFullName: null,
              aheadBehind: null,
              remoteName: null,
            },
          ],
          remoteBranches: [],
          tags: [],
        },
      });
    }

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        const common = tryHandleCommonIpc<T>(command, args);
        if (common.handled) return common.value;

        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const entry = repos.get(req.path)!;
          const resp: WindowFocusResponse = {
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: entry.snap.repoId,
            canonicalWorktreePath: entry.snap.worktreePath,
            canonicalGitDirPath: entry.snap.gitDirPath,
            snapshot: structuredClone(entry.snap),
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = readRequestArg<{ repoId: string }>(args);
          const entry = [...repos.values()].find((r) => r.snap.repoId === req.repoId)!;
          return asIpcResult<T>(structuredClone(entry.refs));
        }
        if (command === IPC_COMMANDS.REPO_BRANCH_CREATE) {
          const req = readRequestArg<BranchCreateRequest>(args);
          createRequests.push(req);
          const entry = [...repos.values()].find((r) => r.snap.repoId === req.repoId)!;
          const nextVer = entry.snap.stateVersion + 1;
          entry.snap = {
            ...structuredClone(entry.snap),
            stateVersion: nextVer,
            headKind: req.checkoutAfterCreate ? 'Normal' : 'Detached',
            headBranch: req.checkoutAfterCreate ? req.name : null,
          };
          entry.refs = {
            ...structuredClone(entry.refs),
            stateVersion: nextVer,
            headRef: req.checkoutAfterCreate ? `refs/heads/${req.name}` : null,
            localBranches: [
              ...entry.refs.localBranches,
              {
                fullName: `refs/heads/${req.name}`,
                shortName: req.name,
                kind: 'LocalBranch',
                targetOid: entry.snap.headOid!,
                isHead: req.checkoutAfterCreate,
                upstreamFullName: null,
                aheadBehind: null,
                remoteName: null,
              },
            ],
          };
          return asIpcResult<T>({
            operationId: req.operationId,
            snapshot: structuredClone(entry.snap),
            refs: structuredClone(entry.refs),
          } satisfies BranchOperationResponse);
        }
        throw new Error(`Unhandled IPC in P1-01 test: ${command}`);
      },
    };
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

      // 1) SHA-1 40 位同名本地分支场景（检出）
      await openRepoThroughToolbar(host, root, '/tmp/repo-p1-01-sha1');
      host.dispatchEvent(host.findByTestId(root, 'status-banner-create-branch')!, 'click');
      await flushAsyncTicks(8);
      expect(
        host.findByTestId(root, 'new-branch-start-point-custom-input')!.value,
      ).toBe(sha1HeadOid);
      const nameInput1 = host.findByTestId(root, 'new-branch-name-input')!;
      nameInput1.value = 'feat/keep-sha1';
      host.dispatchEvent(nameInput1, 'input');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(12);

      expect(createRequests[0]?.startPoint).toBe(sha1HeadOid);
      expect(createRequests[0]?.checkoutAfterCreate).toBe(true);

      // 2) SHA-256 64 位同名本地分支场景（同时覆盖取消勾选 checkoutAfterCreate 不检出路径）
      await openRepoThroughToolbar(host, root, '/tmp/repo-p1-01-sha256');
      host.dispatchEvent(host.findByTestId(root, 'status-banner-create-branch')!, 'click');
      await flushAsyncTicks(8);
      expect(
        host.findByTestId(root, 'new-branch-start-point-custom-input')!.value,
      ).toBe(sha256HeadOid);
      const nameInput2 = host.findByTestId(root, 'new-branch-name-input')!;
      nameInput2.value = 'feat/keep-sha256-stay';
      host.dispatchEvent(nameInput2, 'input');
      const checkoutBox = host.findByTestId(root, 'new-branch-checkout-checkbox')!;
      checkoutBox.checked = false;
      host.dispatchEvent(checkoutBox, 'change');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(12);

      expect(createRequests[1]?.startPoint).toBe(sha256HeadOid);
      expect(createRequests[1]?.checkoutAfterCreate).toBe(false);
      // 不检出建分支后仍保留 Detached HEAD 横幅
      expect(repoStore.snapshot?.headKind).toBe('Detached');
      expect(host.findByTestId(root, 'status-banner-detached')).not.toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('P1-04：A 仓打开远端跟踪弹窗后切至 B 仓，B 仓打开普通 New Branch 无跟踪状态或默认值泄漏且可提交', async () => {
    const oidA = makeOid(4101);
    const oidB = makeOid(4201);
    const createRequests: BranchCreateRequest[] = [];

    const repoA = {
      snap: makeSnapshot({
        repoId: 'repo-p1-04-a',
        worktreePath: '/tmp/repo-p1-04-a',
        gitDirPath: '/tmp/repo-p1-04-a/.git',
        stateVersion: 3,
        headKind: 'Normal',
        headBranch: 'main',
        headOid: oidA,
      }),
      refs: {
        repoId: 'repo-p1-04-a',
        stateVersion: 3,
        headRef: 'refs/heads/main',
        headOid: oidA,
        dirty: false,
        lastFetchTimestampMs: null,
        localBranches: [
          {
            fullName: 'refs/heads/main',
            shortName: 'main',
            kind: 'LocalBranch' as const,
            targetOid: oidA,
            isHead: true,
            upstreamFullName: null,
            aheadBehind: null,
            remoteName: null,
          },
        ],
        remoteBranches: [
          {
            fullName: 'refs/remotes/origin/feature/login',
            shortName: 'origin/feature/login',
            kind: 'RemoteBranch' as const,
            targetOid: makeOid(4102),
            isHead: false,
            upstreamFullName: null,
            aheadBehind: null,
            remoteName: 'origin',
          },
        ],
        tags: [],
      } satisfies RefTreeSnapshot,
    };

    const repoB = {
      snap: makeSnapshot({
        repoId: 'repo-p1-04-b',
        worktreePath: '/tmp/repo-p1-04-b',
        gitDirPath: '/tmp/repo-p1-04-b/.git',
        stateVersion: 2,
        headKind: 'Normal',
        headBranch: 'develop',
        headOid: oidB,
      }),
      refs: {
        repoId: 'repo-p1-04-b',
        stateVersion: 2,
        headRef: 'refs/heads/develop',
        headOid: oidB,
        dirty: false,
        lastFetchTimestampMs: null,
        localBranches: [
          {
            fullName: 'refs/heads/develop',
            shortName: 'develop',
            kind: 'LocalBranch' as const,
            targetOid: oidB,
            isHead: true,
            upstreamFullName: null,
            aheadBehind: null,
            remoteName: null,
          },
        ],
        remoteBranches: [],
        tags: [],
      } satisfies RefTreeSnapshot,
    };

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        const common = tryHandleCommonIpc<T>(command, args);
        if (common.handled) return common.value;
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const target = req.path === '/tmp/repo-p1-04-a' ? repoA : repoB;
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: target.snap.repoId,
            canonicalWorktreePath: target.snap.worktreePath,
            canonicalGitDirPath: target.snap.gitDirPath,
            snapshot: structuredClone(target.snap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = readRequestArg<{ repoId: string }>(args);
          const target = req.repoId === repoA.snap.repoId ? repoA : repoB;
          return asIpcResult<T>(structuredClone(target.refs));
        }
        if (command === IPC_COMMANDS.REPO_BRANCH_CREATE) {
          const req = readRequestArg<BranchCreateRequest>(args);
          createRequests.push(req);
          const nextSnap: RepoSnapshot = {
            ...structuredClone(repoB.snap),
            stateVersion: 3,
            headBranch: req.name,
          };
          const nextRefs: RefTreeSnapshot = {
            ...structuredClone(repoB.refs),
            stateVersion: 3,
            headRef: `refs/heads/${req.name}`,
          };
          return asIpcResult<T>({
            operationId: req.operationId,
            snapshot: nextSnap,
            refs: nextRefs,
          } satisfies BranchOperationResponse);
        }
        throw new Error(`Unhandled IPC in P1-04 test: ${command}`);
      },
    };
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

      // 1) A 仓右键远端分支打开跟踪弹窗
      await openRepoThroughToolbar(host, root, '/tmp/repo-p1-04-a');
      const remoteBtn = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/feature/login',
      )!;
      host.dispatchEvent(remoteBtn, 'contextmenu', { clientX: 60, clientY: 120 });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-create_tracking_branch')!,
        'click',
      );
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'new-branch-track-upstream-hint')).not.toBeNull();
      expect(host.findByTestId(root, 'new-branch-name-input')!.value).toBe('feature/login');

      // 2) 同窗切换至 B 仓 -> 原弹窗关闭
      await openRepoThroughToolbar(host, root, '/tmp/repo-p1-04-b');
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();

      // 3) 在 B 仓通过工具栏分支下拉打开普通 New Branch 对话框
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-trigger')!, 'click');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-new-entry')!, 'click');
      await flushAsyncTicks(8);

      expect(host.findByTestId(root, 'new-branch-dialog')).not.toBeNull();
      expect(host.findByTestId(root, 'new-branch-track-upstream-hint')).toBeNull();
      expect(host.findByTestId(root, 'new-branch-name-input')!.value).toBe('');
      expect(host.findByTestId(root, 'new-branch-start-point-select')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'new-branch-start-point-select')!.value).toBe('');

      const bNameInput = host.findByTestId(root, 'new-branch-name-input')!;
      bNameInput.value = 'feat/b-clean';
      host.dispatchEvent(bNameInput, 'input');
      flushSync();
      const bSubmit = host.findByTestId(root, 'new-branch-submit-btn')!;
      expect(bSubmit.disabled).toBe(false);
      host.dispatchEvent(bSubmit, 'click');
      await flushAsyncTicks(12);

      expect(createRequests).toHaveLength(1);
      expect(createRequests[0]).toMatchObject({
        repoId: 'repo-p1-04-b',
        name: 'feat/b-clean',
        startPoint: null,
        checkoutAfterCreate: true,
      });
      expect(createRequests[0]?.trackUpstream).toBeUndefined();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('P1-05：Promise 屏障下 A 仓迟到的成功提交响应绝不关闭 B 仓已打开的新建分支对话框', async () => {
    const oidA = makeOid(5101);
    const oidB = makeOid(5201);
    let resolveRepoACreate: ((resp: BranchOperationResponse) => void) | null = null;
    const createRequests: BranchCreateRequest[] = [];

    const repoA = {
      snap: makeSnapshot({
        repoId: 'repo-p1-05-a',
        worktreePath: '/tmp/repo-p1-05-a',
        gitDirPath: '/tmp/repo-p1-05-a/.git',
        stateVersion: 2,
        headKind: 'Normal',
        headBranch: 'main',
        headOid: oidA,
      }),
      refs: {
        repoId: 'repo-p1-05-a',
        stateVersion: 2,
        headRef: 'refs/heads/main',
        headOid: oidA,
        dirty: false,
        lastFetchTimestampMs: null,
        localBranches: [
          {
            fullName: 'refs/heads/main',
            shortName: 'main',
            kind: 'LocalBranch' as const,
            targetOid: oidA,
            isHead: true,
            upstreamFullName: null,
            aheadBehind: null,
            remoteName: null,
          },
        ],
        remoteBranches: [],
        tags: [],
      } satisfies RefTreeSnapshot,
    };
    const repoB = {
      snap: makeSnapshot({
        repoId: 'repo-p1-05-b',
        worktreePath: '/tmp/repo-p1-05-b',
        gitDirPath: '/tmp/repo-p1-05-b/.git',
        stateVersion: 2,
        headKind: 'Normal',
        headBranch: 'main',
        headOid: oidB,
      }),
      refs: {
        repoId: 'repo-p1-05-b',
        stateVersion: 2,
        headRef: 'refs/heads/main',
        headOid: oidB,
        dirty: false,
        lastFetchTimestampMs: null,
        localBranches: [
          {
            fullName: 'refs/heads/main',
            shortName: 'main',
            kind: 'LocalBranch' as const,
            targetOid: oidB,
            isHead: true,
            upstreamFullName: null,
            aheadBehind: null,
            remoteName: null,
          },
        ],
        remoteBranches: [],
        tags: [],
      } satisfies RefTreeSnapshot,
    };

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        const common = tryHandleCommonIpc<T>(command, args);
        if (common.handled) return common.value;
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const target = req.path === '/tmp/repo-p1-05-a' ? repoA : repoB;
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: target.snap.repoId,
            canonicalWorktreePath: target.snap.worktreePath,
            canonicalGitDirPath: target.snap.gitDirPath,
            snapshot: structuredClone(target.snap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = readRequestArg<{ repoId: string }>(args);
          const target = req.repoId === repoA.snap.repoId ? repoA : repoB;
          return asIpcResult<T>(structuredClone(target.refs));
        }
        if (command === IPC_COMMANDS.REPO_BRANCH_CREATE) {
          const req = readRequestArg<BranchCreateRequest>(args);
          createRequests.push(req);
          if (req.repoId === repoA.snap.repoId) {
            return await new Promise<T>((resolve) => {
              resolveRepoACreate = (resp) => resolve(asIpcResult<T>(resp));
            });
          }
          return asIpcResult<T>({
            operationId: req.operationId,
            snapshot: { ...structuredClone(repoB.snap), stateVersion: 3, headBranch: req.name },
            refs: { ...structuredClone(repoB.refs), stateVersion: 3, headRef: `refs/heads/${req.name}` },
          } satisfies BranchOperationResponse);
        }
        throw new Error(`Unhandled IPC in P1-05 test: ${command}`);
      },
    };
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

      // 1) A 仓打开对话框并提交，挂起在 Promise 屏障上
      await openRepoThroughToolbar(host, root, '/tmp/repo-p1-05-a');
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-trigger')!, 'click');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-new-entry')!, 'click');
      await flushAsyncTicks(6);
      const aInput = host.findByTestId(root, 'new-branch-name-input')!;
      aInput.value = 'feat/a-slow';
      host.dispatchEvent(aInput, 'input');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(resolveRepoACreate).not.toBeNull();

      // 2) A 仓请求仍挂起时切到 B 仓，并打开 B 仓的新建分支对话框且键入草稿
      await openRepoThroughToolbar(host, root, '/tmp/repo-p1-05-b');
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-trigger')!, 'click');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-new-entry')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'new-branch-dialog')).not.toBeNull();
      const bInput = host.findByTestId(root, 'new-branch-name-input')!;
      bInput.value = 'feat/b-stays-open';
      host.dispatchEvent(bInput, 'input');
      flushSync();

      // 3) 释放 A 仓迟到的成功响应
      resolveRepoACreate!({
        operationId: createRequests[0]!.operationId,
        snapshot: { ...structuredClone(repoA.snap), stateVersion: 3, headBranch: 'feat/a-slow' },
        refs: { ...structuredClone(repoA.refs), stateVersion: 3, headRef: 'refs/heads/feat/a-slow' },
      });
      await flushAsyncTicks(14);

      // 4) B 仓对话框必须仍保持打开、草稿完好，且能正常提交
      expect(host.findByTestId(root, 'new-branch-dialog')).not.toBeNull();
      expect(host.findByTestId(root, 'new-branch-name-input')!.value).toBe('feat/b-stays-open');
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(12);

      expect(createRequests).toHaveLength(2);
      expect(createRequests[1]).toMatchObject({
        repoId: 'repo-p1-05-b',
        name: 'feat/b-stays-open',
      });
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
      expect(repoStore.snapshot?.repoId).toBe('repo-p1-05-b');
      expect(repoStore.snapshot?.headBranch).toBe('feat/b-stays-open');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('P2-04 & P2-05 & P2-06 & P1-03：Unborn 已有远端跟踪建分支、畸形 OID 拦截、重试成功精准清错及部分写入收口', async () => {
    const remoteMainOid = makeOid(6001);
    const detachedOid = makeOid(6002);
    const createRequests: BranchCreateRequest[] = [];
    let branchCreateMode: 'ok' | 'fail_once' | 'partial_upstream_fail' = 'ok';
    let rescanCalls = 0;

    let unbornSnap = makeSnapshot({
      repoId: 'repo-unborn-f1',
      worktreePath: '/tmp/repo-unborn-f1',
      gitDirPath: '/tmp/repo-unborn-f1/.git',
      stateVersion: 1,
      headKind: 'Unborn',
      headBranch: 'main',
      headOid: null,
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: false,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: false,
      },
    });
    let unbornRefs: RefTreeSnapshot = {
      repoId: 'repo-unborn-f1',
      stateVersion: 1,
      headRef: null,
      headOid: null,
      dirty: false,
      lastFetchTimestampMs: null,
      localBranches: [],
      remoteBranches: [
        {
          fullName: 'refs/remotes/origin/main',
          shortName: 'origin/main',
          kind: 'RemoteBranch',
          targetOid: remoteMainOid,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
        },
      ],
      tags: [],
    };

    const malformedDetachedSnap = makeSnapshot({
      repoId: 'repo-malformed-oid',
      worktreePath: '/tmp/repo-malformed-oid',
      gitDirPath: '/tmp/repo-malformed-oid/.git',
      stateVersion: 2,
      headKind: 'Detached',
      headBranch: null,
      headOid: 'main',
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

    let retrySnap = makeSnapshot({
      repoId: 'repo-retry-clear',
      worktreePath: '/tmp/repo-retry-clear',
      gitDirPath: '/tmp/repo-retry-clear/.git',
      stateVersion: 3,
      headKind: 'Detached',
      headBranch: null,
      headOid: detachedOid,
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
    let retryRefs: RefTreeSnapshot = {
      repoId: 'repo-retry-clear',
      stateVersion: 3,
      headRef: null,
      headOid: detachedOid,
      dirty: false,
      lastFetchTimestampMs: null,
      localBranches: [],
      remoteBranches: [
        {
          fullName: 'refs/remotes/origin/feature/partial',
          shortName: 'origin/feature/partial',
          kind: 'RemoteBranch',
          targetOid: detachedOid,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
        },
      ],
      tags: [],
    };

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        const common = tryHandleCommonIpc<T>(command, args);
        if (common.handled) return common.value;

        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const snap =
            req.path === '/tmp/repo-unborn-f1'
              ? unbornSnap
              : req.path === '/tmp/repo-malformed-oid'
                ? malformedDetachedSnap
                : retrySnap;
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
          const req = readRequestArg<{ repoId: string }>(args);
          if (req.repoId === unbornSnap.repoId) {
            return asIpcResult<T>(structuredClone(unbornRefs));
          }
          if (req.repoId === malformedDetachedSnap.repoId) {
            return asIpcResult<T>({
              repoId: malformedDetachedSnap.repoId,
              stateVersion: 2,
              headRef: null,
              headOid: null,
              dirty: false,
              lastFetchTimestampMs: null,
              localBranches: [],
              remoteBranches: [],
              tags: [],
            } satisfies RefTreeSnapshot);
          }
          return asIpcResult<T>(structuredClone(retryRefs));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          rescanCalls += 1;
          return asIpcResult<T>(structuredClone(retrySnap));
        }
        if (command === IPC_COMMANDS.REPO_BRANCH_CREATE) {
          const req = readRequestArg<BranchCreateRequest>(args);
          createRequests.push(req);
          if (req.repoId === unbornSnap.repoId) {
            unbornSnap = {
              ...structuredClone(unbornSnap),
              stateVersion: 2,
              headKind: 'Normal',
              headBranch: req.name,
              headOid: remoteMainOid,
              allowedActions: {
                ...unbornSnap.allowedActions,
                canCreateBranchAtHead: true,
              },
            };
            unbornRefs = {
              ...structuredClone(unbornRefs),
              stateVersion: 2,
              headRef: `refs/heads/${req.name}`,
              headOid: remoteMainOid,
              localBranches: [
                {
                  fullName: `refs/heads/${req.name}`,
                  shortName: req.name,
                  kind: 'LocalBranch',
                  targetOid: remoteMainOid,
                  isHead: true,
                  upstreamFullName: req.startPoint,
                  aheadBehind: { ahead: 0, behind: 0, diverged: false },
                  remoteName: null,
                },
              ],
            };
            return asIpcResult<T>({
              operationId: req.operationId,
              snapshot: structuredClone(unbornSnap),
              refs: structuredClone(unbornRefs),
            } satisfies BranchOperationResponse);
          }

          if (branchCreateMode === 'fail_once') {
            branchCreateMode = 'ok';
            const err: CommandError = {
              code: 'GitCliFailed',
              message: '首次建分支临时失败',
              retryable: true,
              details: null,
            };
            throw err;
          }
          if (branchCreateMode === 'partial_upstream_fail') {
            retrySnap = {
              ...structuredClone(retrySnap),
              stateVersion: retrySnap.stateVersion + 1,
              headKind: 'Normal',
              headBranch: req.name,
            };
            retryRefs = {
              ...structuredClone(retryRefs),
              stateVersion: retrySnap.stateVersion,
              headRef: `refs/heads/${req.name}`,
            };
            const partialErr: CommandError = {
              code: 'ExternalLock',
              message: '本地分支已创建并检出，但配置上游跟踪关系失败（存在 config.lock），请勿重复创建分支',
              retryable: true,
              details: {
                writeSucceeded: true,
                partialWrite: true,
                upstreamConfigFailed: true,
                branchCreated: true,
                upstreamConfigured: false,
                headChanged: true,
              },
            };
            throw partialErr;
          }

          const nextVer = retrySnap.stateVersion + 1;
          retrySnap = {
            ...structuredClone(retrySnap),
            stateVersion: nextVer,
            headKind: 'Normal',
            headBranch: req.name,
          };
          retryRefs = {
            ...structuredClone(retryRefs),
            stateVersion: nextVer,
            headRef: `refs/heads/${req.name}`,
          };
          return asIpcResult<T>({
            operationId: req.operationId,
            snapshot: structuredClone(retrySnap),
            refs: structuredClone(retryRefs),
          } satisfies BranchOperationResponse);
        }
        throw new Error(`Unhandled IPC in P2-04/05/06/P1-03 test: ${command}`);
      },
    };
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

      // 1) P2-04：Unborn 仓存在远端分支 origin/main -> 右键菜单可点击、打开对话框并成功创建跟踪分支
      await openRepoThroughToolbar(host, root, '/tmp/repo-unborn-f1');
      const remoteMainBtn = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/main',
      )!;
      host.dispatchEvent(remoteMainBtn, 'contextmenu', { clientX: 60, clientY: 120 });
      flushSync();
      const trackAction = host.findByTestId(
        root,
        'branch-context-action-create_tracking_branch',
      )!;
      expect(trackAction.disabled).toBe(false);
      host.dispatchEvent(trackAction, 'click');
      await flushAsyncTicks(8);

      expect(host.findByTestId(root, 'new-branch-dialog')).not.toBeNull();
      expect(host.findByTestId(root, 'new-branch-name-input')!.value).toBe('main');
      const unbornSubmit = host.findByTestId(root, 'new-branch-submit-btn')!;
      expect(unbornSubmit.disabled).toBe(false);
      host.dispatchEvent(unbornSubmit, 'click');
      await flushAsyncTicks(14);

      expect(createRequests[0]).toMatchObject({
        repoId: 'repo-unborn-f1',
        name: 'main',
        startPoint: 'refs/remotes/origin/main',
        trackUpstream: true,
      });
      expect(repoStore.snapshot?.headKind).toBe('Normal');
      expect(repoStore.snapshot?.headBranch).toBe('main');

      // 2) P2-05：畸形 headOid="main" 的 Detached 仓 -> 横幅按钮禁用且不会打开对话框
      await openRepoThroughToolbar(host, root, '/tmp/repo-malformed-oid');
      const badOidBtn = host.findByTestId(root, 'status-banner-create-branch')!;
      expect(badOidBtn.disabled).toBe(true);
      host.dispatchEvent(badOidBtn, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();

      // 3) P2-06：F2a 首次失败产生错误横幅 -> 重试成功后旧同类错误横幅被清除
      await openRepoThroughToolbar(host, root, '/tmp/repo-retry-clear');
      branchCreateMode = 'fail_once';
      host.dispatchEvent(host.findByTestId(root, 'status-banner-create-branch')!, 'click');
      await flushAsyncTicks(8);
      const retryNameInput = host.findByTestId(root, 'new-branch-name-input')!;
      retryNameInput.value = 'feat/retry-ok';
      host.dispatchEvent(retryNameInput, 'input');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(12);

      // 首次失败后状态横幅呈现该错误
      expect(repoStore.lastError?.message).toContain('首次建分支临时失败');
      expect(host.findByTestId(root, 'status-banner-error')).not.toBeNull();

      // 再次点击提交重试成功 -> 旧错误横幅立即清除
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(14);
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
      expect(repoStore.lastError).toBeNull();
      expect(host.findByTestId(root, 'status-banner-error')).toBeNull();

      // 4) P1-03 前端部分写入收口：上游配置失败（writeSucceeded + partialWrite）关闭对话框、刷新快照并保留明确错误提示
      branchCreateMode = 'partial_upstream_fail';
      const partialRemoteBtn = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/feature/partial',
      )!;
      host.dispatchEvent(partialRemoteBtn, 'contextmenu', { clientX: 60, clientY: 160 });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-create_tracking_branch')!,
        'click',
      );
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'new-branch-dialog')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(14);

      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
      expect(rescanCalls).toBeGreaterThanOrEqual(1);
      expect(repoStore.lastError?.code).toBe('ExternalLock');
      expect(repoStore.lastError?.message).toContain('请勿重复创建分支');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('R2-P1-07 & R2-P2-03 & R2-P2-04：Unborn 同名不检出拦截、重命名失败不被建分支误清、部分写入刷新失败如实提示', async () => {
    const remoteMainOid = makeOid(7001);
    const mainOid = makeOid(7002);
    const featureOid = makeOid(7003);
    const createRequests: BranchCreateRequest[] = [];
    const renameRequests: BranchRenameRequest[] = [];
    let failRescanForPartial = false;
    let partialModeOnCreate = false;

    let unbornSnap = makeSnapshot({
      repoId: 'repo-r3-unborn',
      worktreePath: '/tmp/repo-r3-unborn',
      gitDirPath: '/tmp/repo-r3-unborn/.git',
      stateVersion: 1,
      headKind: 'Unborn',
      headBranch: 'main',
      headOid: null,
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: false,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: false,
      },
    });
    let unbornRefs: RefTreeSnapshot = {
      repoId: 'repo-r3-unborn',
      stateVersion: 1,
      headRef: null,
      headOid: null,
      dirty: false,
      lastFetchTimestampMs: null,
      localBranches: [],
      remoteBranches: [
        {
          fullName: 'refs/remotes/origin/main',
          shortName: 'origin/main',
          kind: 'RemoteBranch',
          targetOid: remoteMainOid,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
        },
      ],
      tags: [],
    };

    let normalSnap = makeSnapshot({
      repoId: 'repo-r3-normal',
      worktreePath: '/tmp/repo-r3-normal',
      gitDirPath: '/tmp/repo-r3-normal/.git',
      stateVersion: 2,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: mainOid,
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
    let normalRefs: RefTreeSnapshot = {
      repoId: 'repo-r3-normal',
      stateVersion: 2,
      headRef: 'refs/heads/main',
      headOid: mainOid,
      dirty: false,
      lastFetchTimestampMs: null,
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: mainOid,
          isHead: true,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
        {
          fullName: 'refs/heads/feat/rename-me',
          shortName: 'feat/rename-me',
          kind: 'LocalBranch',
          targetOid: featureOid,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
      ],
      remoteBranches: [
        {
          fullName: 'refs/remotes/origin/feature/partial-fail',
          shortName: 'origin/feature/partial-fail',
          kind: 'RemoteBranch',
          targetOid: featureOid,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
        },
      ],
      tags: [],
    };

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        const common = tryHandleCommonIpc<T>(command, args);
        if (common.handled) return common.value;

        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const snap = req.path === '/tmp/repo-r3-unborn' ? unbornSnap : normalSnap;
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
          const req = readRequestArg<{ repoId: string }>(args);
          return asIpcResult<T>(
            structuredClone(
              req.repoId === unbornSnap.repoId ? unbornRefs : normalRefs,
            ),
          );
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          if (failRescanForPartial) {
            const err: CommandError = {
              code: 'IoError',
              message: '模拟部分写入后快照刷新失败',
              retryable: true,
              details: null,
            };
            throw err;
          }
          return asIpcResult<T>(structuredClone(normalSnap));
        }
        if (command === IPC_COMMANDS.REPO_BRANCH_RENAME) {
          const req = readRequestArg<BranchRenameRequest>(args);
          renameRequests.push(req);
          const err: CommandError = {
            code: 'GitCliFailed',
            message: 'App 级重命名失败：分支名受钩子阻止',
            retryable: false,
            details: null,
          };
          throw err;
        }
        if (command === IPC_COMMANDS.REPO_BRANCH_CREATE) {
          const req = readRequestArg<BranchCreateRequest>(args);
          createRequests.push(req);
          if (req.repoId === unbornSnap.repoId) {
            unbornSnap = {
              ...structuredClone(unbornSnap),
              stateVersion: unbornSnap.stateVersion + 1,
              headKind: 'Normal',
              headBranch: req.name,
              headOid: remoteMainOid,
              allowedActions: {
                ...unbornSnap.allowedActions,
                canCreateBranchAtHead: true,
              },
            };
            unbornRefs = {
              ...structuredClone(unbornRefs),
              stateVersion: unbornSnap.stateVersion,
              headRef: `refs/heads/${req.name}`,
              headOid: remoteMainOid,
            };
            return asIpcResult<T>({
              operationId: req.operationId,
              snapshot: structuredClone(unbornSnap),
              refs: structuredClone(unbornRefs),
            } satisfies BranchOperationResponse);
          }

          if (partialModeOnCreate) {
            const partialErr: CommandError = {
              code: 'ExternalLock',
              message: '本地分支已创建并检出，但配置上游跟踪关系失败（config.lock）',
              retryable: true,
              details: {
                writeSucceeded: true,
                partialWrite: true,
                upstreamConfigFailed: true,
                branchCreated: true,
                headChanged: true,
              },
            };
            throw partialErr;
          }

          const nextVer = normalSnap.stateVersion + 1;
          normalSnap = {
            ...structuredClone(normalSnap),
            stateVersion: nextVer,
            headBranch: req.name,
          };
          normalRefs = {
            ...structuredClone(normalRefs),
            stateVersion: nextVer,
            headRef: `refs/heads/${req.name}`,
            localBranches: [
              ...normalRefs.localBranches.map((b) => ({ ...b, isHead: false })),
              {
                fullName: `refs/heads/${req.name}`,
                shortName: req.name,
                kind: 'LocalBranch',
                targetOid: mainOid,
                isHead: true,
                upstreamFullName: null,
                aheadBehind: null,
                remoteName: null,
              },
            ],
          };
          return asIpcResult<T>({
            operationId: req.operationId,
            snapshot: structuredClone(normalSnap),
            refs: structuredClone(normalRefs),
          } satisfies BranchOperationResponse);
        }
        throw new Error(`Unhandled IPC in R3 regression test: ${command}`);
      },
    };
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

      // 1) R2-P1-07：Unborn main 下右键 origin/main 打开创建跟踪分支弹窗，取消检出后同步提示并禁用提交
      await openRepoThroughToolbar(host, root, '/tmp/repo-r3-unborn');
      const remoteMainBtn = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/main',
      )!;
      host.dispatchEvent(remoteMainBtn, 'contextmenu', { clientX: 60, clientY: 120 });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-create_tracking_branch')!,
        'click',
      );
      await flushAsyncTicks(8);

      const checkoutBox = host.findByTestId(root, 'new-branch-checkout-checkbox')!;
      checkoutBox.checked = false;
      host.dispatchEvent(checkoutBox, 'change');
      flushSync();

      expect(host.findByTestId(root, 'new-branch-unborn-checkout-error')).not.toBeNull();
      expect(host.findByTestId(root, 'new-branch-submit-btn')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(createRequests).toHaveLength(0);

      // 重新勾选检出 -> 提交恢复可用并成功创建
      checkoutBox.checked = true;
      host.dispatchEvent(checkoutBox, 'change');
      flushSync();
      expect(host.findByTestId(root, 'new-branch-unborn-checkout-error')).toBeNull();
      expect(host.findByTestId(root, 'new-branch-submit-btn')!.disabled).toBe(false);
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(12);
      expect(createRequests).toHaveLength(1);
      expect(repoStore.snapshot?.headKind).toBe('Normal');

      // 2) R2-P2-03：切换正常仓，触发重命名失败 -> 再成功新建分支 -> 原重命名错误横幅仍保留不被清除
      await openRepoThroughToolbar(host, root, '/tmp/repo-r3-normal');
      const featBranchRow = host.findByTestId(
        root,
        'branches-tree-branch-feat/rename-me',
      )!;
      host.dispatchEvent(featBranchRow, 'contextmenu', { clientX: 80, clientY: 140 });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-rename')!,
        'click',
      );
      await flushAsyncTicks(8);

      const renameInput = host.findByTestId(root, 'branch-op-rename-input')!;
      renameInput.value = 'feat/renamed-target';
      host.dispatchEvent(renameInput, 'input');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-op-dialog-form')!, 'submit');
      await flushAsyncTicks(12);

      expect(renameRequests).toHaveLength(1);
      expect(repoStore.lastError?.message).toContain('App 级重命名失败');
      expect(host.findByTestId(root, 'status-banner-error')).not.toBeNull();
      // 关闭重命名对话框
      host.dispatchEvent(host.findByTestId(root, 'branch-op-cancel-btn')!, 'click');
      await flushAsyncTicks(6);

      // 成功新建另一个分支
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-trigger')!, 'click');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-new-entry')!, 'click');
      await flushAsyncTicks(8);
      const createInput = host.findByTestId(root, 'new-branch-name-input')!;
      createInput.value = 'feat/create-ok-after-rename-fail';
      host.dispatchEvent(createInput, 'input');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(12);

      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
      // 关键断言：建分支成功绝不能误清重命名失败错误横幅！
      expect(repoStore.lastError?.message).toContain('App 级重命名失败');
      expect(host.findByTestId(root, 'status-banner-error')).not.toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'status-banner-error')!),
      ).toContain('App 级重命名失败');

      // 3) R2-P2-04：部分写入 + 快照刷新 reject -> 绝不提示「已刷新」，而是明确提示刷新失败并触发恢复阻断
      partialModeOnCreate = true;
      failRescanForPartial = true;
      const partialRemote = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/feature/partial-fail',
      )!;
      host.dispatchEvent(partialRemote, 'contextmenu', { clientX: 60, clientY: 160 });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-create_tracking_branch')!,
        'click',
      );
      await flushAsyncTicks(8);
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(16);

      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
      const recoveryBanner = host.findByTestId(root, 'branch-recovery-banner')!;
      expect(recoveryBanner).not.toBeNull();
      const fullDomText = host.getTextContent(root);
      expect(fullDomText).not.toContain('已刷新最新仓库状态');
      expect(fullDomText).toContain('后续状态刷新失败');
      expect(fullDomText).toContain('手动刷新');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('R4 回归（R3-P1-06 / R3-P2-01 / R3-P2-02）：尾空白引用不裁剪误提交、自定义 refspec 直接 HEAD 显示跟踪菜单、部分写入快照与引用树不一致建立恢复阻断', async () => {
    const oidA = makeOid(401);
    const oidB = makeOid(402);
    const oidCustomHead = makeOid(403);
    const createRequests: BranchCreateRequest[] = [];
    let mismatchRefreshMode = false;

    const repoId = 'repo-r4-ui';
    const snapV2 = makeSnapshot({
      repoId,
      worktreePath: '/tmp/repo-r4-ui',
      gitDirPath: '/tmp/repo-r4-ui/.git',
      stateVersion: 2,
      headKind: 'Normal',
      headBranch: 'branch-a',
      headOid: oidA,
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
    const snapV3 = makeSnapshot({
      ...snapV2,
      stateVersion: 3,
      headKind: 'Normal',
      headBranch: 'branch-a',
      headOid: oidA,
    });
    const initialRefs: RefTreeSnapshot = {
      repoId,
      stateVersion: 2,
      headRef: 'refs/heads/branch-a',
      headOid: oidA,
      dirty: false,
      lastFetchTimestampMs: null,
      localBranches: [
        {
          fullName: 'refs/heads/branch-a',
          shortName: 'branch-a',
          kind: 'LocalBranch',
          targetOid: oidA,
          isHead: true,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
      ],
      remoteBranches: [
        {
          fullName: 'refs/remotes/origin/feature/login',
          shortName: 'origin/feature/login',
          kind: 'RemoteBranch',
          targetOid: oidA,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
        },
        {
          fullName: 'refs/remotes/origin/feature/login\u00A0',
          shortName: 'origin/feature/login\u00A0',
          kind: 'RemoteBranch',
          targetOid: oidB,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
        },
        {
          fullName: 'refs/remotes/origin/feature/HEAD',
          shortName: 'origin/feature/HEAD',
          kind: 'RemoteBranch',
          targetOid: oidCustomHead,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin/feature',
          trackableBranchName: 'release/HEAD',
        },
        {
          fullName: 'refs/remotes/origin/HEAD',
          shortName: 'origin/HEAD',
          kind: 'RemoteBranch',
          targetOid: oidA,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
        },
      ],
      tags: [],
    };
    const inconsistentRefsV4: RefTreeSnapshot = {
      repoId,
      stateVersion: 4,
      headRef: 'refs/heads/branch-b',
      headOid: oidB,
      dirty: false,
      lastFetchTimestampMs: null,
      localBranches: [
        {
          fullName: 'refs/heads/branch-b',
          shortName: 'branch-b',
          kind: 'LocalBranch',
          targetOid: oidB,
          isHead: true,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
      ],
      remoteBranches: initialRefs.remoteBranches,
      tags: [],
    };

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        const common = tryHandleCommonIpc<T>(command, args);
        if (common.handled) return common.value;

        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: snapV2.repoId,
            canonicalWorktreePath: snapV2.worktreePath,
            canonicalGitDirPath: snapV2.gitDirPath,
            snapshot: structuredClone(snapV2),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(
            structuredClone(mismatchRefreshMode ? inconsistentRefsV4 : initialRefs),
          );
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          return asIpcResult<T>(structuredClone(mismatchRefreshMode ? snapV3 : snapV2));
        }
        if (command === IPC_COMMANDS.REPO_BRANCH_CREATE) {
          const req = readRequestArg<BranchCreateRequest>(args);
          createRequests.push(req);
          if (mismatchRefreshMode) {
            const partialErr: CommandError = {
              code: 'ExternalLock',
              message: '本地分支已创建，但上游配置失败',
              retryable: true,
              details: {
                writeSucceeded: true,
                partialWrite: true,
                upstreamConfigFailed: true,
                branchCreated: true,
              },
            };
            throw partialErr;
          }
          const nextSnap = makeSnapshot({
            ...snapV2,
            stateVersion: 3,
            headBranch: req.name,
            headOid: oidCustomHead,
          });
          const nextRefs: RefTreeSnapshot = {
            ...structuredClone(initialRefs),
            stateVersion: 3,
            headRef: `refs/heads/${req.name}`,
            headOid: oidCustomHead,
            localBranches: [
              ...initialRefs.localBranches.map((b) => ({ ...b, isHead: false })),
              {
                fullName: `refs/heads/${req.name}`,
                shortName: req.name,
                kind: 'LocalBranch',
                targetOid: oidCustomHead,
                isHead: true,
                upstreamFullName: req.startPoint,
                aheadBehind: { ahead: 0, behind: 0, diverged: false },
                remoteName: null,
              },
            ],
          };
          return asIpcResult<T>({
            operationId: req.operationId,
            snapshot: nextSnap,
            refs: nextRefs,
          } satisfies BranchOperationResponse);
        }
        throw new Error(`Unhandled IPC in R4 regression test: ${command}`);
      },
    };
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
      await openRepoThroughToolbar(host, root, '/tmp/repo-r4-ui');

      // 1) R3-P1-06：右键含尾部 \u00A0 的远端分支打开跟踪弹窗 -> 保留原尾空白、校验报错、禁用提交且绝不发被裁剪的 IPC
      const nbspLeaf = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/feature/login\u00A0',
      )!;
      expect(nbspLeaf).not.toBeNull();
      host.dispatchEvent(nbspLeaf, 'contextmenu', { clientX: 60, clientY: 120 });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-create_tracking_branch')!,
        'click',
      );
      await flushAsyncTicks(8);

      const customStartInput = host.findByTestId(
        root,
        'new-branch-start-point-custom-input',
      )!;
      expect(customStartInput.value).toBe('refs/remotes/origin/feature/login\u00A0');
      expect(host.findByTestId(root, 'new-branch-start-point-error')).not.toBeNull();
      // 即使把本地分支名改成合法名，仍因起点非法禁提交
      const nameInput = host.findByTestId(root, 'new-branch-name-input')!;
      nameInput.value = 'feature/login-manual';
      host.dispatchEvent(nameInput, 'input');
      flushSync();
      expect(host.findByTestId(root, 'new-branch-submit-btn')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(createRequests).toHaveLength(0);
      host.dispatchEvent(host.findByTestId(root, 'new-branch-cancel-btn')!, 'click');
      await flushAsyncTicks(6);

      // 2) R3-P2-01：真实符号引用 origin/HEAD 隐藏跟踪菜单；自定义 refspec 直接 HEAD 显示跟踪菜单且默认名 release/HEAD
      const symOriginHead = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/HEAD',
      )!;
      expect(symOriginHead).not.toBeNull();
      host.dispatchEvent(symOriginHead, 'contextmenu', { clientX: 60, clientY: 140 });
      flushSync();
      expect(
        host.findByTestId(root, 'branch-context-action-create_tracking_branch'),
      ).toBeNull();

      const customHeadLeaf = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/feature/HEAD',
      )!;
      expect(customHeadLeaf).not.toBeNull();
      host.dispatchEvent(customHeadLeaf, 'contextmenu', { clientX: 60, clientY: 160 });
      flushSync();
      const customTrackBtn = host.findByTestId(
        root,
        'branch-context-action-create_tracking_branch',
      )!;
      expect(customTrackBtn).not.toBeNull();
      host.dispatchEvent(customTrackBtn, 'click');
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'new-branch-name-input')!.value).toBe(
        'release/HEAD',
      );
      expect(host.findByTestId(root, 'new-branch-submit-btn')!.disabled).toBe(false);
      host.dispatchEvent(host.findByTestId(root, 'new-branch-cancel-btn')!, 'click');
      await flushAsyncTicks(6);

      // 3) R3-P2-02：部分写入后重扫快照（v3, branch-a）与引用树（v4, branch-b）不一致 -> 不提示已刷新，提示尚未同步并建立恢复阻断
      mismatchRefreshMode = true;
      const cleanLoginLeaf = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/feature/login',
      )!;
      host.dispatchEvent(cleanLoginLeaf, 'contextmenu', { clientX: 60, clientY: 180 });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-create_tracking_branch')!,
        'click',
      );
      await flushAsyncTicks(8);
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(16);

      expect(createRequests).toHaveLength(1);
      expect(createRequests[0]?.startPoint).toBe('refs/remotes/origin/feature/login');
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
      const recoveryBanner = host.findByTestId(root, 'branch-recovery-banner');
      expect(recoveryBanner).not.toBeNull();
      const fullDomText = host.getTextContent(root);
      expect(fullDomText).not.toContain('已刷新最新仓库状态');
      expect(fullDomText).toContain('尚未同步');
      expect(fullDomText).toContain('手动刷新恢复');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});
