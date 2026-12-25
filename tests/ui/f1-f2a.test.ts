// F2a（分离头横幅建分支前端接线）与 F1（从远端引用创建本地跟踪分支）真实 App.svelte 端到端 UI 验收套件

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
  CheckoutRefRequest,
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

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, '0');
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
    appDataDir: '/tmp/turret-ui-f1-f2a-app-data',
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

/** 通过已挂载生产 Toolbar 打开指定路径仓库 */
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

describe('F2a & F1 App.svelte 端到端 UI 验收', () => {
  it('F2a：Detached HEAD 横幅按钮可见可用，点击打开建分支对话框并以当前 HEAD OID 创建并检出分支以退出分离头', async () => {
    const repoId = 'repo-f2a-e2e';
    const detachedOid = makeOid(2026);
    const mainOid = makeOid(2025);
    const createRequests: BranchCreateRequest[] = [];
    let failFirstCreate = true;

    const detachedSnap: RepoSnapshot = makeSnapshot({
      repoId,
      worktreePath: `/tmp/${repoId}`,
      gitDirPath: `/tmp/${repoId}/.git`,
      stateVersion: 3,
      indexVersion: 2,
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

    const detachedRefs: RefTreeSnapshot = {
      repoId,
      stateVersion: 3,
      headRef: null,
      headOid: detachedOid,
      dirty: false,
      lastFetchTimestampMs: 1_730_000_000_000,
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: mainOid,
          isHead: false,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: { ahead: 0, behind: 0, diverged: false },
          remoteName: null,
        },
      ],
      remoteBranches: [],
      tags: [],
    };

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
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
          return asIpcResult<T>(makeEmptyBookmarks());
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
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const resp: WindowFocusResponse = {
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId,
            canonicalWorktreePath: `/tmp/${repoId}`,
            canonicalGitDirPath: `/tmp/${repoId}/.git`,
            snapshot: structuredClone(detachedSnap),
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(detachedRefs));
        }
        if (command === IPC_COMMANDS.REPO_BRANCH_CREATE) {
          const req = readRequestArg<BranchCreateRequest>(args);
          createRequests.push(req);
          if (failFirstCreate) {
            failFirstCreate = false;
            const err: CommandError = {
              code: 'GitCliFailed',
              message: '后端拒绝创建该分支（测试错误路径）',
              retryable: false,
              details: null,
            };
            throw err;
          }
          const nextSnap: RepoSnapshot = {
            ...structuredClone(detachedSnap),
            stateVersion: 4,
            headKind: 'Normal',
            headBranch: req.name,
            headOid: detachedOid,
          };
          const nextRefs: RefTreeSnapshot = {
            ...structuredClone(detachedRefs),
            stateVersion: 4,
            headRef: `refs/heads/${req.name}`,
            headOid: detachedOid,
            localBranches: [
              ...detachedRefs.localBranches,
              {
                fullName: `refs/heads/${req.name}`,
                shortName: req.name,
                kind: 'LocalBranch',
                targetOid: detachedOid,
                isHead: true,
                upstreamFullName: null,
                aheadBehind: null,
                remoteName: null,
              },
            ],
          };
          const resp: BranchOperationResponse = {
            operationId: req.operationId,
            snapshot: nextSnap,
            refs: nextRefs,
          };
          return asIpcResult<T>(resp);
        }
        throw new Error(`Unhandled IPC command in F2a test: ${command}`);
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
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // 1) Detached HEAD 横幅与「在此创建分支」按钮可见且已接线启用
      expect(host.findByTestId(root, 'status-banner-detached')).not.toBeNull();
      const createBtn = host.findByTestId(root, 'status-banner-create-branch')!;
      expect(createBtn).not.toBeNull();
      expect(createBtn.disabled).toBe(false);

      // 2) 点击按钮打开新建分支对话框，并自动将当前 HEAD OID 预填为起点
      host.dispatchEvent(createBtn, 'click');
      await flushAsyncTicks(8);

      expect(host.findByTestId(root, 'new-branch-dialog')).not.toBeNull();
      expect(
        host.findByTestId(root, 'new-branch-start-point-custom-input')!.value,
      ).toBe(detachedOid);
      expect(host.findByTestId(root, 'new-branch-track-upstream-hint')).toBeNull();

      // 3) 首次提交模拟后端报错：保留结构化错误展示，不假退出分离头
      const nameInput = host.findByTestId(root, 'new-branch-name-input')!;
      nameInput.value = 'feat/save-detached';
      host.dispatchEvent(nameInput, 'input');
      flushSync();

      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(12);

      expect(createRequests).toHaveLength(1);
      expect(createRequests[0]).toMatchObject({
        repoId,
        name: 'feat/save-detached',
        startPoint: detachedOid,
        checkoutAfterCreate: true,
        expectedStateVersion: 3,
      });
      expect(createRequests[0]?.trackUpstream).toBeUndefined();
      expect(host.findByTestId(root, 'new-branch-submit-error')).not.toBeNull();
      expect(host.findByTestId(root, 'status-banner-detached')).not.toBeNull();

      // 4) 再次提交成功：退出分离头、横幅消失、工具栏显示新分支名
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(14);

      expect(createRequests).toHaveLength(2);
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
      expect(host.findByTestId(root, 'status-banner-detached')).toBeNull();
      expect(repoStore.snapshot?.headKind).toBe('Normal');
      expect(repoStore.snapshot?.headBranch).toBe('feat/save-detached');
      expect(
        host.getTextContent(host.findByTestId(root, 'toolbar-branch-current-label')!),
      ).toContain('feat/save-detached');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('F1：远端分支右键提供「创建本地跟踪分支…」且区分「检出（分离头）」，提交携带 trackUpstream:true 并刷新状态；直接检出远端仍进入 Detached HEAD', async () => {
    const repoId = 'repo-f1-e2e';
    const mainOid = makeOid(3001);
    const remoteLoginOid = makeOid(3002);
    const createRequests: BranchCreateRequest[] = [];
    const checkoutRequests: CheckoutRefRequest[] = [];

    let currentSnap: RepoSnapshot = makeSnapshot({
      repoId,
      worktreePath: `/tmp/${repoId}`,
      gitDirPath: `/tmp/${repoId}/.git`,
      stateVersion: 4,
      indexVersion: 2,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: mainOid,
    });

    let currentRefs: RefTreeSnapshot = {
      repoId,
      stateVersion: 4,
      headRef: 'refs/heads/main',
      headOid: mainOid,
      dirty: false,
      lastFetchTimestampMs: 1_730_000_000_000,
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: mainOid,
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: { ahead: 0, behind: 0, diverged: false },
          remoteName: null,
        },
      ],
      remoteBranches: [
        {
          fullName: 'refs/remotes/origin/feature/login',
          shortName: 'origin/feature/login',
          kind: 'RemoteBranch',
          targetOid: remoteLoginOid,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
        },
      ],
      tags: [
        {
          fullName: 'refs/tags/v1.0.0',
          shortName: 'v1.0.0',
          kind: 'Tag',
          targetOid: mainOid,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
      ],
    };

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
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
          return asIpcResult<T>(makeEmptyBookmarks());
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
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const resp: WindowFocusResponse = {
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId,
            canonicalWorktreePath: `/tmp/${repoId}`,
            canonicalGitDirPath: `/tmp/${repoId}/.git`,
            snapshot: structuredClone(currentSnap),
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(currentRefs));
        }
        if (command === IPC_COMMANDS.REPO_BRANCH_CREATE) {
          const req = readRequestArg<BranchCreateRequest>(args);
          createRequests.push(req);
          const nextVer = currentSnap.stateVersion + 1;
          currentSnap = {
            ...structuredClone(currentSnap),
            stateVersion: nextVer,
            headKind: 'Normal',
            headBranch: req.name,
            headOid: remoteLoginOid,
          };
          currentRefs = {
            ...structuredClone(currentRefs),
            stateVersion: nextVer,
            headRef: `refs/heads/${req.name}`,
            headOid: remoteLoginOid,
            localBranches: [
              ...currentRefs.localBranches.map((b) => ({ ...b, isHead: false })),
              {
                fullName: `refs/heads/${req.name}`,
                shortName: req.name,
                kind: 'LocalBranch',
                targetOid: remoteLoginOid,
                isHead: true,
                upstreamFullName: req.trackUpstream ? req.startPoint : null,
                aheadBehind: req.trackUpstream
                  ? { ahead: 0, behind: 0, diverged: false }
                  : null,
                remoteName: null,
              },
            ],
          };
          const resp: BranchOperationResponse = {
            operationId: req.operationId,
            snapshot: structuredClone(currentSnap),
            refs: structuredClone(currentRefs),
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_CHECKOUT_REF) {
          const req = readRequestArg<CheckoutRefRequest>(args);
          checkoutRequests.push(req);
          const nextVer = currentSnap.stateVersion + 1;
          currentSnap = {
            ...structuredClone(currentSnap),
            stateVersion: nextVer,
            headKind: 'Detached',
            headBranch: null,
            headOid: remoteLoginOid,
          };
          currentRefs = {
            ...structuredClone(currentRefs),
            stateVersion: nextVer,
            headRef: null,
            headOid: remoteLoginOid,
            localBranches: currentRefs.localBranches.map((b) => ({
              ...b,
              isHead: false,
            })),
          };
          const resp: BranchOperationResponse = {
            operationId: req.operationId,
            snapshot: structuredClone(currentSnap),
            refs: structuredClone(currentRefs),
          };
          return asIpcResult<T>(resp);
        }
        throw new Error(`Unhandled IPC command in F1 test: ${command}`);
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
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // 1) 本地分支与标签右键菜单绝不出现「创建本地跟踪分支」
      const localMainBtn = host.findByTestId(root, 'branches-tree-branch-main')!;
      host.dispatchEvent(localMainBtn, 'contextmenu', { clientX: 60, clientY: 100 });
      flushSync();
      expect(
        host.findByTestId(root, 'branch-context-action-create_tracking_branch'),
      ).toBeNull();

      const tagBtn = host.findByTestId(root, 'tags-tree-tag-v1.0.0')!;
      host.dispatchEvent(tagBtn, 'contextmenu', { clientX: 60, clientY: 140 });
      flushSync();
      expect(
        host.findByTestId(root, 'branch-context-action-create_tracking_branch'),
      ).toBeNull();

      // 2) 远端分支右键：区分「检出（分离头）」与「创建本地跟踪分支…」
      const remoteLoginBtn = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/feature/login',
      )!;
      expect(remoteLoginBtn).not.toBeNull();
      host.dispatchEvent(remoteLoginBtn, 'contextmenu', { clientX: 70, clientY: 180 });
      flushSync();

      const checkoutDetachedBtn = host.findByTestId(
        root,
        'branch-context-action-checkout',
      )!;
      const createTrackBtn = host.findByTestId(
        root,
        'branch-context-action-create_tracking_branch',
      )!;
      expect(host.getTextContent(checkoutDetachedBtn)).toContain('检出（分离头）');
      expect(host.getTextContent(createTrackBtn)).toContain('创建本地跟踪分支');

      // 3) 点击「创建本地跟踪分支…」-> 自动建议 feature/login 并提示上游 origin/feature/login
      host.dispatchEvent(createTrackBtn, 'click');
      await flushAsyncTicks(8);

      expect(host.findByTestId(root, 'new-branch-dialog')).not.toBeNull();
      const nameInput = host.findByTestId(root, 'new-branch-name-input')!;
      expect(nameInput.value).toBe('feature/login');
      const hint = host.findByTestId(root, 'new-branch-track-upstream-hint')!;
      expect(hint).not.toBeNull();
      expect(host.getTextContent(hint)).toContain('将跟踪上游远端分支：origin/feature/login');

      // 允许修改建议名并提交 -> 核对出站载荷携带规范远端引用与 trackUpstream: true
      nameInput.value = 'feature/login-local';
      host.dispatchEvent(nameInput, 'input');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(14);

      expect(createRequests).toHaveLength(1);
      expect(createRequests[0]).toMatchObject({
        repoId,
        name: 'feature/login-local',
        startPoint: 'refs/remotes/origin/feature/login',
        checkoutAfterCreate: true,
        trackUpstream: true,
        expectedStateVersion: 4,
      });
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
      expect(repoStore.snapshot?.headKind).toBe('Normal');
      expect(repoStore.snapshot?.headBranch).toBe('feature/login-local');
      expect(
        host.findByTestId(root, 'branches-tree-branch-feature/login-local'),
      ).not.toBeNull();

      // 4) 直接通过远端右键「检出（分离头）」仍走 repo_checkout_ref 进入 Detached HEAD
      host.dispatchEvent(remoteLoginBtn, 'contextmenu', { clientX: 70, clientY: 180 });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-checkout')!,
        'click',
      );
      await flushAsyncTicks(14);

      expect(checkoutRequests).toHaveLength(1);
      expect(checkoutRequests[0]).toMatchObject({
        repoId,
        targetRef: 'refs/remotes/origin/feature/login',
        intent: 'Checkout',
      });
      expect(repoStore.snapshot?.headKind).toBe('Detached');
      expect(host.findByTestId(root, 'status-banner-detached')).not.toBeNull();
      expect(
        host.findByTestId(root, 'status-banner-create-branch')!.disabled,
      ).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});
