// UI-2（侧栏与分支树）专项端到端 UI 回归测试
//
// 严格挂载真实生产 `src/App.svelte`，覆盖：
// 1. 顶部工具栏与侧栏导航收拢（消除侧栏顶部重复 Bookmarks 按钮，保留单一仓库切换语义与五分区树）；
// 2. 斜杠层级折叠、含 HEAD 文件夹折叠可见提示、不误触切换与不破坏选中态；
// 3. 当前 HEAD 与正在浏览 Selected 同时清晰可见：单击只浏览不改仓，双击与右键 Checkout 才切分支；
// 4. 本地 main、远端 origin/main 与分离头（Detached HEAD）严格不混淆，分离头无虚假跟踪差值、不误标本地分支并可一键建分支退出；
// 5. 上下游差值、工作区/HEAD 脏标记、右键菜单方向文案/互斥、键盘导航与 900px 窄窗适配。

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_DIFF_THRESHOLDS,
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  MIN_SIDEBAR_WIDTH,
  MIN_WINDOW_WIDTH,
  setIpcTransportAdapter,
  type AppBootstrapResponse,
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
  BranchCreateRequest,
  BranchOperationResponse,
  CheckoutRefRequest,
  CommitHistoryPage,
  CommitHistoryRequest,
  ListRefsRequest,
  RefEntry,
  RefTreeSnapshot,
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

function makeBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-ui2',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-ui2-app-data',
    defaultLayout: { ...DEFAULT_MAIN_LAYOUT },
    gitAvailable: true,
    gitVersion: 'git version 2.49.0',
    diffThresholds: { ...DEFAULT_DIFF_THRESHOLDS },
  };
}

function makeEmptyDiff(req: DiffRequest): DiffResponse {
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
    sourceFingerprint: `fp-ui2-${req.repoPath}`,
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

async function flushAsyncTicks(rounds = 12): Promise<void> {
  await flushMicrotasks(rounds);
  flushSync();
}

let logicalNowMs = 1_766_600_000_000;

function installLogicalClock(): void {
  logicalNowMs = 1_766_600_000_000;
  vi.spyOn(Date, 'now').mockImplementation(() => logicalNowMs);
  if (typeof performance !== 'undefined' && typeof performance.now === 'function') {
    vi.spyOn(performance, 'now').mockImplementation(() => logicalNowMs);
  }
}

function advanceClock(deltaMs: number): void {
  logicalNowMs += deltaMs;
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

function createUi2Transport(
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
        const resp: PingResponse = {
          pong: 'pong',
          nonce: req.nonce,
          serverTimeMs: logicalNowMs,
          platform: 'macos',
        };
        return asIpcResult<T>(resp);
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
        return asIpcResult<T>(makeEmptyDiff(readRequestArg<DiffRequest>(args)));
      }
      if (command === IPC_COMMANDS.REPO_GET_AMEND_BASELINE) {
        return asIpcResult<T>({
          repoId: repoStore.activeRepoId ?? 'repo-ui2',
          headOid: repoStore.snapshot?.headOid ?? makeOid(1),
          parentOid: makeOid(0),
          subject: 'feat: seed',
          body: '',
          isRootCommit: false,
          isPushed: false,
          upstreamFullName: null,
        });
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
      throw new Error(`Unhandled IPC command in ui2-sidebar-branch-tree.test.ts: ${command}`);
    },
  };
}

async function openRepoViaToolbar(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  root: TestElementNode,
  repoPath: string,
): Promise<void> {
  advanceClock(120);
  const openBtn = host.findByTestId(root, 'toolbar-btn-open-repo')!;
  host.dispatchEvent(openBtn, 'click');
  await flushAsyncTicks(6);
  const pathInput = host.findByTestId(root, 'toolbar-open-repo-input')!;
  const pathForm = host.findByTestId(root, 'toolbar-open-repo-prompt')!;
  pathInput.value = repoPath;
  host.dispatchEvent(pathInput, 'input');
  flushSync();
  advanceClock(120);
  host.dispatchEvent(pathForm, 'submit');
  await flushAsyncTicks(14);
}

beforeEach(() => {
  installLogicalClock();
});

afterEach(() => {
  if (typeof document !== 'undefined' && document.documentElement?.dataset) {
    delete document.documentElement.dataset.theme;
  }
  vi.restoreAllMocks();
  setIpcTransportAdapter(null);
  repoStore.reset();
  draftStore.reset();
  layoutStore.reset();
  actionsStore.setFocusState('working_copy', false);
});

describe('UI-2 · 侧栏与分支树端到端 UI 回归验收', () => {
  it('1. 收拢重复导航、区分当前 HEAD 与正在浏览 Selected、验证单击浏览 vs 双击/右键 Checkout 及含 HEAD 文件夹折叠指示', async () => {
    const repoId = 'repo-ui2-flow';
    const repoPath = `/tmp/${repoId}`;
    const mainOid = makeOid(101);
    const loginOid = makeOid(102);
    const oauthOid = makeOid(103);
    const remoteMainOid = makeOid(104);

    let currentSnap: RepoSnapshot = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 2,
      indexVersion: 2,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: mainOid,
      files: [
        {
          repoPath: 'src/auth.ts',
          displayPath: 'src/auth.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
          oldPath: null,
          isConflicted: false,
        },
      ],
    });

    let currentRefs: RefTreeSnapshot = {
      repoId,
      stateVersion: 2,
      headRef: 'refs/heads/main',
      headOid: mainOid,
      dirty: true,
      lastFetchTimestampMs: logicalNowMs - 120_000,
      localBranches: [
        makeRefEntry('main', mainOid, {
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: { ahead: 2, behind: 1, diverged: true },
        }),
        makeRefEntry('feature/auth/login', loginOid, {
          upstreamFullName: 'refs/remotes/origin/feature/auth/login',
          aheadBehind: { ahead: 1, behind: 0, diverged: false },
        }),
        makeRefEntry('feature/auth/oauth', oauthOid),
      ],
      remoteBranches: [
        makeRefEntry('origin/main', remoteMainOid, {
          fullName: 'refs/remotes/origin/main',
          kind: 'RemoteBranch',
          remoteName: 'origin',
        }),
        makeRefEntry('origin/release/v1', makeOid(105), {
          fullName: 'refs/remotes/origin/release/v1',
          kind: 'RemoteBranch',
          remoteName: 'origin',
        }),
      ],
      tags: [
        makeRefEntry('v1.0.0', mainOid, {
          fullName: 'refs/tags/v1.0.0',
          kind: 'Tag',
        }),
      ],
    };

    const historyCalls: CommitHistoryRequest[] = [];
    const checkoutCalls: CheckoutRefRequest[] = [];

    setIpcTransportAdapter(
      createUi2Transport({
        [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
          outcome: 'OpenedNew',
          windowLabel: 'main',
          repoId,
          canonicalWorktreePath: repoPath,
          canonicalGitDirPath: `${repoPath}/.git`,
          snapshot: structuredClone(currentSnap),
        }),
        [IPC_COMMANDS.REPO_LIST_REFS]: (args): RefTreeSnapshot => {
          const req = readRequestArg<ListRefsRequest>(args);
          expect(req.repoId).toBe(repoId);
          return structuredClone(currentRefs);
        },
        [IPC_COMMANDS.REPO_LIST_HISTORY]: (args): CommitHistoryPage => {
          const req = readRequestArg<CommitHistoryRequest>(args);
          historyCalls.push(req);
          return {
            repoId: req.repoId,
            refName: req.refName,
            requestId: req.requestId,
            stateVersion: currentSnap.stateVersion,
            entries: [],
            nextCursor: null,
            hasMore: false,
          };
        },
        [IPC_COMMANDS.REPO_CHECKOUT_REF]: (args): BranchOperationResponse => {
          const req = readRequestArg<CheckoutRefRequest>(args);
          checkoutCalls.push(req);
          const nextVer = currentSnap.stateVersion + 1;
          const nextBranch = req.targetRef.startsWith('refs/heads/')
            ? req.targetRef.slice('refs/heads/'.length)
            : null;
          const matched = currentRefs.localBranches.find(
            (b) => b.fullName === req.targetRef,
          );
          const nextOid = matched?.targetOid ?? loginOid;
          currentSnap = makeSnapshot({
            ...currentSnap,
            stateVersion: nextVer,
            indexVersion: nextVer,
            headKind: nextBranch !== null ? 'Normal' : 'Detached',
            headBranch: nextBranch,
            headOid: nextOid,
          });
          currentRefs = {
            ...currentRefs,
            stateVersion: nextVer,
            headRef: nextBranch !== null ? `refs/heads/${nextBranch}` : null,
            headOid: nextOid,
            localBranches: currentRefs.localBranches.map((b) => ({
              ...b,
              isHead: nextBranch !== null && b.shortName === nextBranch,
            })),
          };
          return {
            operationId: req.operationId,
            snapshot: structuredClone(currentSnap),
            refs: structuredClone(currentRefs),
          };
        },
      }),
    );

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
      flushSync();
      await flushAsyncTicks(12);
      await openRepoViaToolbar(host, root, repoPath);

      // (1) 收拢重复导航：顶部保留唯一 Bookmarks tab，侧栏不再重复渲染 Bookmarks 按钮
      expect(host.findByTestId(root, 'shell-view-tab-bookmarks')).not.toBeNull();
      expect(host.findByTestId(root, 'sidebar-bookmarks-bar')).toBeNull();
      expect(host.findByTestId(root, 'sidebar-item-bookmarks')).toBeNull();

      // (2) 工作区条目与 HEAD 行双处脏标记与上下游差值清晰可见
      const wcItem = host.findByTestId(root, 'sidebar-item-working-copy')!;
      expect(wcItem.getAttribute('data-dirty')).toBe('true');
      expect(host.findByTestId(root, 'working-copy-dirty-indicator')).not.toBeNull();
      expect(host.findByTestId(root, 'working-copy-badge')).not.toBeNull();

      const localMainRow = host.findByTestId(root, 'branches-tree-branch-main')!;
      expect(localMainRow.getAttribute('data-head')).toBe('true');
      expect(localMainRow.getAttribute('data-dirty')).toBe('true');
      expect(host.findByTestId(root, 'branches-tree-head-indicator')).not.toBeNull();
      expect(host.findByTestId(root, 'branches-tree-dirty-indicator')).not.toBeNull();
      expect(host.getTextContent(localMainRow)).toContain('↑2');
      expect(host.getTextContent(localMainRow)).toContain('↓1');

      // (3) 单击 feature/auth/login：仅浏览历史（Selected），HEAD 仍稳留在 main，零 checkout 调用
      const loginRow = host.findByTestId(root, 'branches-tree-branch-feature/auth/login')!;
      host.dispatchEvent(loginRow, 'click');
      await flushAsyncTicks(10);

      expect(checkoutCalls).toHaveLength(0);
      expect(repoStore.snapshot?.headBranch).toBe('main');
      expect(historyCalls.some((c) => c.refName === 'refs/heads/feature/auth/login')).toBe(
        true,
      );
      expect(
        host
          .findByTestId(root, 'branches-tree-branch-feature/auth/login')!
          .getAttribute('aria-selected'),
      ).toBe('true');
      expect(
        host
          .findByTestId(root, 'branches-tree-branch-feature/auth/login')!
          .getAttribute('data-browsing'),
      ).toBe('true');
      expect(
        host.findByTestId(root, 'branches-tree-branch-main')!.getAttribute('data-head'),
      ).toBe('true');
      expect(
        host.findByTestId(root, 'branches-tree-branch-main')!.getAttribute('aria-selected'),
      ).toBe('false');

      // (4) 单击远端 origin/main：仅浏览远端引用，本地 main 绝不被误标选中
      const remoteMainRow = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/main',
      )!;
      expect(remoteMainRow.getAttribute('data-ref-kind')).toBe('RemoteBranch');
      expect(remoteMainRow.getAttribute('title')).toContain('远端分支');
      host.dispatchEvent(remoteMainRow, 'click');
      await flushAsyncTicks(10);

      expect(checkoutCalls).toHaveLength(0);
      expect(
        host
          .findByTestId(root, 'remotes-tree-remote-branch-origin/main')!
          .getAttribute('aria-selected'),
      ).toBe('true');
      expect(
        host.findByTestId(root, 'branches-tree-branch-main')!.getAttribute('aria-selected'),
      ).toBe('false');
      expect(
        host.findByTestId(root, 'branches-tree-branch-main')!.getAttribute('data-head'),
      ).toBe('true');

      // (5) 右键 feature/auth/login 验证明确合并/变基方向提示；再右键远端 origin/main 验证跨实例互斥与角色徽标
      host.dispatchEvent(
        host.findByTestId(root, 'branches-tree-branch-feature/auth/login')!,
        'contextmenu',
        { clientX: 70, clientY: 160 },
      );
      flushSync();
      expect(host.findAllByTestId(root, 'branch-context-menu')).toHaveLength(1);
      expect(
        host.getTextContent(host.findByTestId(root, 'branch-context-role-badge')!),
      ).toContain('本地');
      expect(
        host.getTextContent(
          host.findByTestId(root, 'branch-context-hint-merge_into_current')!,
        ),
      ).toContain('将 feature/auth/login 合入当前分支 main');
      expect(
        host.getTextContent(
          host.findByTestId(root, 'branch-context-hint-rebase_current_onto')!,
        ),
      ).toContain('将当前分支 main 的提交重放到 feature/auth/login 上');

      host.dispatchEvent(remoteMainRow, 'contextmenu', { clientX: 70, clientY: 240 });
      flushSync();
      expect(host.findAllByTestId(root, 'branch-context-menu')).toHaveLength(1);
      expect(
        host.getTextContent(host.findByTestId(root, 'branch-context-role-badge')!),
      ).toContain('远端');
      expect(
        host.getTextContent(host.findByTestId(root, 'branch-context-action-checkout')!),
      ).toContain('检出（分离头）');

      // Escape 关闭菜单并将焦点归还触发节点
      host.dispatchWindowEvent('keydown', { key: 'Escape', preventDefault: () => {} });
      flushSync();
      expect(host.findByTestId(root, 'branch-context-menu')).toBeNull();
      expect(document.activeElement).toBe(remoteMainRow);

      // (6) 双击 feature/auth/login 才显式 Checkout 切换 HEAD，随后折叠 feature/auth 展示含 HEAD 折叠提示
      host.dispatchEvent(
        host.findByTestId(root, 'branches-tree-branch-feature/auth/login')!,
        'dblclick',
      );
      await flushAsyncTicks(12);
      expect(checkoutCalls).toHaveLength(1);
      expect(checkoutCalls[0]).toMatchObject({
        repoId,
        targetRef: 'refs/heads/feature/auth/login',
        intent: 'Checkout',
      });
      expect(repoStore.snapshot?.headBranch).toBe('feature/auth/login');
      expect(
        host
          .findByTestId(root, 'branches-tree-branch-feature/auth/login')!
          .getAttribute('data-head'),
      ).toBe('true');

      const authFolder = host.findByTestId(root, 'branches-tree-folder-feature/auth')!;
      host.dispatchEvent(authFolder, 'click');
      flushSync();
      expect(authFolder.getAttribute('aria-expanded')).toBe('false');
      expect(authFolder.getAttribute('data-contains-head')).toBe('true');
      expect(
        host.findByTestId(root, 'branches-tree-folder-head-indicator'),
      ).not.toBeNull();
      expect(checkoutCalls).toHaveLength(1);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('2. 分离头（Detached HEAD）在主壳侧栏清晰展示且绝不误标本地分支或显示跟踪差值，可直接建分支退出并适配 900px 窄窗', async () => {
    const repoId = 'repo-ui2-detached';
    const repoPath = `/tmp/${repoId}`;
    const detachedOid = 'cafebabe1234567890abcdef1234567890abcdef';
    const mainOid = makeOid(201);

    let currentSnap: RepoSnapshot = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 3,
      indexVersion: 3,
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

    let currentRefs: RefTreeSnapshot = {
      repoId,
      stateVersion: 3,
      headRef: null,
      headOid: detachedOid,
      dirty: false,
      lastFetchTimestampMs: logicalNowMs - 60_000,
      localBranches: [
        makeRefEntry('main', mainOid, {
          isHead: false,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: { ahead: 1, behind: 0, diverged: false },
        }),
      ],
      remoteBranches: [
        makeRefEntry('origin/main', mainOid, {
          fullName: 'refs/remotes/origin/main',
          kind: 'RemoteBranch',
          remoteName: 'origin',
        }),
      ],
      tags: [],
    };

    const createCalls: BranchCreateRequest[] = [];

    setIpcTransportAdapter(
      createUi2Transport({
        [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
          outcome: 'OpenedNew',
          windowLabel: 'main',
          repoId,
          canonicalWorktreePath: repoPath,
          canonicalGitDirPath: `${repoPath}/.git`,
          snapshot: structuredClone(currentSnap),
        }),
        [IPC_COMMANDS.REPO_LIST_REFS]: (): RefTreeSnapshot => structuredClone(currentRefs),
        [IPC_COMMANDS.REPO_LIST_HISTORY]: (args): CommitHistoryPage => {
          const req = readRequestArg<CommitHistoryRequest>(args);
          return {
            repoId: req.repoId,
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
          currentSnap = makeSnapshot({
            ...currentSnap,
            stateVersion: nextVer,
            indexVersion: nextVer,
            headKind: 'Normal',
            headBranch: req.name,
            headOid: detachedOid,
          });
          currentRefs = {
            ...currentRefs,
            stateVersion: nextVer,
            headRef: `refs/heads/${req.name}`,
            headOid: detachedOid,
            localBranches: [
              ...currentRefs.localBranches,
              makeRefEntry(req.name, detachedOid, { isHead: true }),
            ],
          };
          return {
            operationId: req.operationId,
            snapshot: structuredClone(currentSnap),
            refs: structuredClone(currentRefs),
          };
        },
      }),
    );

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
      flushSync();
      await flushAsyncTicks(12);

      // 模拟 900px 窄窗视口
      const workspaceCols = host.findByTestId(root, 'workspace-columns')!;
      workspaceCols.clientWidth = MIN_WINDOW_WIDTH;
      layoutStore.setViewportWidth(MIN_WINDOW_WIDTH);
      flushSync();

      await openRepoViaToolbar(host, root, repoPath);

      // 900px 窄窗下侧栏列宽满足最小宽度保障
      expect(layoutStore.columnWidths.sidebarWidth).toBeGreaterThanOrEqual(MIN_SIDEBAR_WIDTH);

      // 分离头卡片清晰可见，绝不显示上游跟踪差值，且本地 main 绝不被标为 HEAD
      const detachedCard = host.findByTestId(root, 'sidebar-detached-head')!;
      expect(detachedCard).not.toBeNull();
      expect(detachedCard.getAttribute('data-has-upstream')).toBe('false');
      expect(host.getTextContent(detachedCard)).toContain('cafebab');
      expect(host.getTextContent(detachedCard)).toContain('分离头');
      expect(detachedCard.getAttribute('title')).toContain('HEAD (detached @ cafebab)');
      expect(detachedCard.getAttribute('aria-label')).toContain('Detached HEAD @ cafebab');
      expect(detachedCard.querySelector('[data-testid*="sync-badge"]')).toBeNull();
      expect(host.findByTestId(root, 'branches-tree-head-indicator')).toBeNull();
      expect(
        host.findByTestId(root, 'branches-tree-branch-main')?.getAttribute('data-head'),
      ).toBeNull();

      // 在分离头状态下右键本地 main -> 合并/变基方向文案清晰指明作用于当前分离头
      host.dispatchEvent(
        host.findByTestId(root, 'branches-tree-branch-main')!,
        'contextmenu',
        { clientX: 60, clientY: 160 },
      );
      flushSync();
      expect(
        host.getTextContent(
          host.findByTestId(root, 'branch-context-hint-merge_into_current')!,
        ),
      ).toContain('当前分离头（detached @ cafebab）');

      // 点击合并打开 BranchOpDialog -> 确认框同样明确写出当前分离头
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-merge_into_current')!,
        'click',
      );
      flushSync();
      const mergeDialog = host.findByTestId(root, 'branch-op-dialog')!;
      expect(host.getTextContent(mergeDialog)).toContain('当前分离头');
      expect(host.getTextContent(mergeDialog)).toContain('detached @ cafebab');
      host.dispatchEvent(host.findByTestId(root, 'branch-op-cancel-btn')!, 'click');
      flushSync();

      // 从侧栏分离头入口一键创建新本地分支并退出分离头状态
      const createBtn = host.findByTestId(root, 'sidebar-detached-head-create-branch')!;
      expect(createBtn.disabled).toBe(false);
      host.dispatchEvent(createBtn, 'click');
      await flushAsyncTicks(8);

      const newBranchDialog = host.findByTestId(root, 'new-branch-dialog')!;
      expect(newBranchDialog).not.toBeNull();
      const nameInput = host.findByTestId(root, 'new-branch-name-input')!;
      nameInput.value = 'rescue/from-detached';
      host.dispatchEvent(nameInput, 'input');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks(12);

      expect(createCalls).toHaveLength(1);
      expect(createCalls[0]).toMatchObject({
        repoId,
        name: 'rescue/from-detached',
        startPoint: detachedOid,
        checkoutAfterCreate: true,
      });

      // 成功退出分离头：分离头卡片消失，新分支 rescue/from-detached 标为 HEAD
      expect(host.findByTestId(root, 'sidebar-detached-head')).toBeNull();
      expect(
        host
          .findByTestId(root, 'branches-tree-branch-rescue/from-detached')!
          .getAttribute('data-head'),
      ).toBe('true');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('3. P1-01 & P1-02：900×600 下半屏与 1280×800 底部右键 7 项远端菜单自动重钳位不裁切，深层斜杠 HEAD 携带 * + ↑2 ↓1 无冗余 ⇅', async () => {
    const repoId = 'repo-ui2-p1-regressions';
    const repoPath = `/tmp/${repoId}`;
    const deepHeadOid = makeOid(301);
    const remoteOid = makeOid(302);

    const currentSnap: RepoSnapshot = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 5,
      indexVersion: 5,
      headKind: 'Normal',
      headBranch: 'team/platform/core/auth/login',
      headOid: deepHeadOid,
      files: [
        {
          repoPath: 'src/login.ts',
          displayPath: 'src/login.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
          oldPath: null,
          isConflicted: false,
        },
      ],
    });

    const currentRefs: RefTreeSnapshot = {
      repoId,
      stateVersion: 5,
      headRef: 'refs/heads/team/platform/core/auth/login',
      headOid: deepHeadOid,
      dirty: true,
      lastFetchTimestampMs: logicalNowMs - 90_000,
      localBranches: [
        makeRefEntry('team/platform/core/auth/login', deepHeadOid, {
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/team/platform/core/auth/login',
          aheadBehind: { ahead: 2, behind: 1, diverged: true },
        }),
      ],
      remoteBranches: [
        makeRefEntry('origin/release/v1', remoteOid, {
          fullName: 'refs/remotes/origin/release/v1',
          kind: 'RemoteBranch',
          remoteName: 'origin',
        }),
      ],
      tags: [],
    };

    setIpcTransportAdapter(
      createUi2Transport({
        [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
          outcome: 'OpenedNew',
          windowLabel: 'main',
          repoId,
          canonicalWorktreePath: repoPath,
          canonicalGitDirPath: `${repoPath}/.git`,
          snapshot: structuredClone(currentSnap),
        }),
        [IPC_COMMANDS.REPO_LIST_REFS]: (): RefTreeSnapshot => structuredClone(currentRefs),
        [IPC_COMMANDS.REPO_LIST_HISTORY]: (args): CommitHistoryPage => {
          const req = readRequestArg<CommitHistoryRequest>(args);
          return {
            repoId: req.repoId,
            refName: req.refName,
            requestId: req.requestId,
            stateVersion: currentSnap.stateVersion,
            entries: [],
            nextCursor: null,
            hasMore: false,
          };
        },
      }),
    );

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    const parsePosition = (styleText: string | null): { left: number; top: number } => {
      const m = /left:\s*(\d+)px;\s*top:\s*(\d+)px;/.exec(styleText ?? '');
      expect(m, `Expected left/top inline style, got: ${styleText}`).not.toBeNull();
      return { left: Number(m?.[1]), top: Number(m?.[2]) };
    };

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
      flushSync();
      await flushAsyncTicks(12);

      // 切换至 900×600 窄窗
      Object.assign(window, { innerWidth: MIN_WINDOW_WIDTH, innerHeight: 600 });
      const workspaceCols = host.findByTestId(root, 'workspace-columns')!;
      workspaceCols.clientWidth = MIN_WINDOW_WIDTH;
      layoutStore.setViewportWidth(MIN_WINDOW_WIDTH);
      flushSync();

      await openRepoViaToolbar(host, root, repoPath);

      // P1-02：深层斜杠 HEAD 分支（depth = 4）同时携带 HEAD + * + ↑2 ↓1，无冗余 ⇅ 字符，保留分叉无障碍说明
      const deepRow = host.findByTestId(
        root,
        'branches-tree-branch-team/platform/core/auth/login',
      )!;
      expect(deepRow).not.toBeNull();
      expect(deepRow.getAttribute('data-depth')).toBe('4');
      expect(deepRow.getAttribute('data-head')).toBe('true');
      expect(deepRow.getAttribute('data-dirty')).toBe('true');
      const deepText = host.getTextContent(deepRow);
      expect(deepText).toContain('login');
      expect(deepText).toContain('HEAD');
      expect(deepText).toContain('*');
      expect(deepText).toContain('↑2');
      expect(deepText).toContain('↓1');
      expect(deepText).not.toContain('⇅');
      const syncBadge = host.findByTestId(root, 'branches-tree-sync-badge')!;
      expect(syncBadge.getAttribute('data-diverged')).toBe('true');
      expect(syncBadge.getAttribute('aria-label')).toContain('与上游已分叉');

      // P1-01（900×600 下半屏 clientY = 540 右键 7 项远端分支）：模拟真实 244×375 尺寸重钳位后全部 7 项在视口内可达
      const remoteRow = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/release/v1',
      )!;
      host.dispatchEvent(remoteRow, 'contextmenu', { clientX: 84, clientY: 540 });
      flushSync();
      const menu900 = host.findByTestId(root, 'branch-context-menu')!;
      menu900.clientWidth = 244;
      menu900.clientHeight = 375;
      host.dispatchWindowEvent('resize', {});
      await flushAsyncTicks(6);

      const pos900 = parsePosition(menu900.getAttribute('style'));
      expect(pos900.left).toBeGreaterThanOrEqual(8);
      expect(pos900.top).toBeGreaterThanOrEqual(8);
      expect(pos900.left + 244).toBeLessThanOrEqual(900 - 8);
      expect(pos900.top + 375).toBeLessThanOrEqual(600 - 8);

      // 底部 Merge into current 与 Rebase current onto… 均可直接点击打开确认对话框
      expect(host.findByTestId(root, 'branch-context-action-merge_into_current')).not.toBeNull();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-rebase_current_onto')!,
        'click',
      );
      flushSync();
      expect(host.findByTestId(root, 'branch-op-dialog')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'branch-op-cancel-btn')!, 'click');
      flushSync();

      // P1-01（1280×800 底部 clientY = 720 右键 7 项远端分支）：模拟真实 280×375 尺寸重钳位后全部 7 项在视口内可达
      Object.assign(window, { innerWidth: 1280, innerHeight: 800 });
      workspaceCols.clientWidth = 1280;
      layoutStore.setViewportWidth(1280);
      host.dispatchEvent(remoteRow, 'contextmenu', { clientX: 90, clientY: 720 });
      flushSync();
      const menu1280 = host.findByTestId(root, 'branch-context-menu')!;
      menu1280.clientWidth = 280;
      menu1280.clientHeight = 375;
      host.dispatchWindowEvent('resize', {});
      await flushAsyncTicks(6);

      const pos1280 = parsePosition(menu1280.getAttribute('style'));
      expect(pos1280.left).toBeGreaterThanOrEqual(8);
      expect(pos1280.top).toBeGreaterThanOrEqual(8);
      expect(pos1280.left + 280).toBeLessThanOrEqual(1280 - 8);
      expect(pos1280.top + 375).toBeLessThanOrEqual(800 - 8);
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-merge_into_current')!,
        'click',
      );
      flushSync();
      expect(host.findByTestId(root, 'branch-op-dialog')).not.toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('4. P2-01 & P2-02：Unborn 空仓折叠 BRANCHES 不误显 HEAD 徽标；分离头态单击/Enter/Space 切回浏览当前分离头历史且零 checkout', async () => {
    const unbornRepoId = 'repo-ui2-unborn-fold';
    const unbornRepoPath = `/tmp/${unbornRepoId}`;
    const detachedRepoId = 'repo-ui2-detached-browse';
    const detachedRepoPath = `/tmp/${detachedRepoId}`;
    const detachedOid = 'faceb00c1234567890abcdef1234567890abcdef';
    const mainOid = makeOid(401);

    const unbornSnap: RepoSnapshot = makeSnapshot({
      repoId: unbornRepoId,
      worktreePath: unbornRepoPath,
      gitDirPath: `${unbornRepoPath}/.git`,
      stateVersion: 1,
      indexVersion: 1,
      headKind: 'Unborn',
      headBranch: 'main',
      headOid: null,
    });
    const unbornRefs: RefTreeSnapshot = {
      repoId: unbornRepoId,
      stateVersion: 1,
      headRef: 'refs/heads/main',
      headOid: null,
      dirty: false,
      lastFetchTimestampMs: null,
      localBranches: [],
      remoteBranches: [],
      tags: [],
    };

    const detachedSnap: RepoSnapshot = makeSnapshot({
      repoId: detachedRepoId,
      worktreePath: detachedRepoPath,
      gitDirPath: `${detachedRepoPath}/.git`,
      stateVersion: 2,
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
      repoId: detachedRepoId,
      stateVersion: 2,
      headRef: null,
      headOid: detachedOid,
      dirty: false,
      lastFetchTimestampMs: logicalNowMs - 30_000,
      localBranches: [makeRefEntry('main', mainOid, { isHead: false })],
      remoteBranches: [],
      tags: [],
    };

    const historyCalls: CommitHistoryRequest[] = [];
    const checkoutCalls: CheckoutRefRequest[] = [];

    setIpcTransportAdapter(
      createUi2Transport({
        [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (args): WindowFocusResponse => {
          const req = readRequestArg<{ path: string }>(args);
          if (req.path === unbornRepoPath) {
            return {
              outcome: 'OpenedNew',
              windowLabel: 'main',
              repoId: unbornRepoId,
              canonicalWorktreePath: unbornRepoPath,
              canonicalGitDirPath: `${unbornRepoPath}/.git`,
              snapshot: structuredClone(unbornSnap),
            };
          }
          return {
            outcome: 'OpenedNew',
            windowLabel: 'main',
            repoId: detachedRepoId,
            canonicalWorktreePath: detachedRepoPath,
            canonicalGitDirPath: `${detachedRepoPath}/.git`,
            snapshot: structuredClone(detachedSnap),
          };
        },
        [IPC_COMMANDS.REPO_LIST_REFS]: (args): RefTreeSnapshot => {
          const req = readRequestArg<ListRefsRequest>(args);
          return req.repoId === unbornRepoId
            ? structuredClone(unbornRefs)
            : structuredClone(detachedRefs);
        },
        [IPC_COMMANDS.REPO_LIST_HISTORY]: (args): CommitHistoryPage => {
          const req = readRequestArg<CommitHistoryRequest>(args);
          historyCalls.push(req);
          return {
            repoId: req.repoId,
            refName: req.refName,
            requestId: req.requestId,
            stateVersion: req.repoId === unbornRepoId ? 1 : 2,
            entries: [],
            nextCursor: null,
            hasMore: false,
          };
        },
        [IPC_COMMANDS.REPO_CHECKOUT_REF]: (args): BranchOperationResponse => {
          checkoutCalls.push(readRequestArg<CheckoutRefRequest>(args));
          throw new Error('浏览分离头历史绝不应触发 repo_checkout_ref');
        },
      }),
    );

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
      flushSync();
      await flushAsyncTicks(12);

      // (1) P2-01：打开 Unborn 空仓 -> 展开态显示 No local branches；折叠 BRANCHES 不误显 HEAD 徽标
      await openRepoViaToolbar(host, root, unbornRepoPath);
      expect(host.getTextContent(root)).toContain('No local branches');
      const branchesToggle = host.findByTestId(root, 'sidebar-section-toggle-branches')!;
      host.dispatchEvent(branchesToggle, 'click');
      flushSync();
      expect(branchesToggle.getAttribute('aria-expanded')).toBe('false');
      expect(branchesToggle.getAttribute('data-contains-head')).toBeNull();
      expect(
        host.findByTestId(root, 'sidebar-section-head-indicator-branches'),
      ).toBeNull();

      // 重新展开 BRANCHES 便于下一步验证分离头仓
      host.dispatchEvent(branchesToggle, 'click');
      flushSync();

      // (2) P2-02：切换到分离头仓 -> 先单击 main 浏览历史，再通过单击 / Enter / Space 激活 .detached-head-trigger 切回浏览当前分离头历史，且零 checkout
      await openRepoViaToolbar(host, root, detachedRepoPath);
      const mainRow = host.findByTestId(root, 'branches-tree-branch-main')!;
      const detachedTrigger = host.findByTestId(root, 'sidebar-detached-head-trigger')!;

      // 先浏览本地 main
      host.dispatchEvent(mainRow, 'click');
      await flushAsyncTicks(10);
      expect(historyCalls.at(-1)?.refName).toBe('refs/heads/main');
      expect(mainRow.getAttribute('aria-selected')).toBe('true');

      // 单击 .detached-head-trigger 切回浏览当前分离头提交历史
      host.dispatchEvent(detachedTrigger, 'click');
      await flushAsyncTicks(10);
      expect(historyCalls.at(-1)?.refName).toBeNull();
      expect(mainRow.getAttribute('aria-selected')).toBe('false');
      expect(detachedTrigger.getAttribute('data-browsing')).toBe('true');
      expect(checkoutCalls).toHaveLength(0);

      // 再切去浏览 main，随后用 Enter 键切回分离头历史
      host.dispatchEvent(mainRow, 'click');
      await flushAsyncTicks(10);
      expect(historyCalls.at(-1)?.refName).toBe('refs/heads/main');
      host.dispatchEvent(detachedTrigger, 'keydown', {
        key: 'Enter',
        preventDefault: () => {},
        stopPropagation: () => {},
      });
      await flushAsyncTicks(10);
      expect(historyCalls.at(-1)?.refName).toBeNull();
      expect(detachedTrigger.getAttribute('data-browsing')).toBe('true');
      expect(checkoutCalls).toHaveLength(0);

      // 再切去浏览 main，随后用 Space 键切回分离头历史
      host.dispatchEvent(mainRow, 'click');
      await flushAsyncTicks(10);
      expect(historyCalls.at(-1)?.refName).toBe('refs/heads/main');
      host.dispatchEvent(detachedTrigger, 'keydown', {
        key: ' ',
        code: 'Space',
        preventDefault: () => {},
        stopPropagation: () => {},
      });
      await flushAsyncTicks(10);
      expect(historyCalls.at(-1)?.refName).toBeNull();
      expect(detachedTrigger.getAttribute('data-browsing')).toBe('true');
      expect(checkoutCalls).toHaveLength(0);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});
