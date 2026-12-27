// UI-1（窗口与视觉基础）专项 UI 验收测试
//
// 严格挂载真实生产 `src/App.svelte`，覆盖：
// 1. 顶部重复标题与工具栏合并为单条主工具栏，保留主视图切换 tabs 与全部关键 data-testid 及 ARIA 角色；
// 2. 仓库名与当前分支在空仓、正常分支、分离头（Detached）、Unborn、进行中操作与冲突态下常驻清晰展示且切仓无残留脏状态；
// 3. 日常底栏与空仓视图不再暴露 focusScope / textInput / stateVersion / Diff Limits / IPC 等内部调试字段，同时保留错误提示、进度/取消入口与主题切换；
// 4. 工具栏按钮具备可访问名称、悬停提示（title）与键盘交互支持；
// 5. 900px 窄窗下三栏布局钳制（总宽 <= 900、三栏均可操作）与工具栏关键操作完整可见且可触发。

import fs from 'node:fs';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_DIFF_THRESHOLDS,
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  MIN_MIDDLE_WIDTH,
  MIN_RIGHT_PANEL_WIDTH,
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
  CommitHistoryPage,
  CommitHistoryRequest,
  FetchRequest,
  ListRefsRequest,
  RefEntry,
  RefTreeSnapshot,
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
  REPO_ROOT,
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

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, '0');
}

function makeBootstrap(overrides: Partial<AppBootstrapResponse> = {}): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-ui1',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-ui1-app-data',
    defaultLayout: { ...DEFAULT_MAIN_LAYOUT },
    gitAvailable: true,
    gitVersion: 'git version 2.49.0',
    diffThresholds: { ...DEFAULT_DIFF_THRESHOLDS },
    ...overrides,
  };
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
    sourceFingerprint: `fp-ui1-${req.repoPath}`,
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

let logicalNowMs = 1_766_500_000_000;

function installLogicalClock(): void {
  logicalNowMs = 1_766_500_000_000;
  vi.spyOn(Date, 'now').mockImplementation(() => logicalNowMs);
  if (typeof performance !== 'undefined' && typeof performance.now === 'function') {
    vi.spyOn(performance, 'now').mockImplementation(() => logicalNowMs);
  }
}

function advanceLogicalClockMs(deltaMs: number): void {
  logicalNowMs += deltaMs;
}

/** 构造适用于 UI-1 专项测试的受控 IPC 传输层 */
function createUi1Transport(
  handlers: Partial<
    Record<string, (args: Record<string, unknown> | undefined) => unknown | Promise<unknown>>
  > = {},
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
        const pingResp: PingResponse = {
          pong: 'pong',
          nonce: req.nonce,
          serverTimeMs: logicalNowMs,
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
      if (command === IPC_COMMANDS.REPO_LIST_HISTORY) {
        const req = readRequestArg<CommitHistoryRequest>(args);
        const page: CommitHistoryPage = {
          repoId: req.repoId,
          refName: req.refName,
          requestId: req.requestId,
          stateVersion: repoStore.stateVersion,
          entries: [],
          nextCursor: null,
          hasMore: false,
        };
        return asIpcResult<T>(page);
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
      throw new Error(`Unhandled IPC command in ui1-shell-visual-foundation.test.ts: ${command}`);
    },
  };
}

/** 通过工具栏 Open Repo 路径提示条在主壳中打开指定仓库路径 */
async function openRepoViaToolbar(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  root: TestElementNode,
  repoPath: string,
): Promise<void> {
  advanceLogicalClockMs(120);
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
  flushSync();
  advanceLogicalClockMs(120);
  host.dispatchEvent(pathForm!, 'submit');
  await flushAsyncTicks(14);
}

/** 判断节点 node 是否为 ancestor 的后代节点 */
function isDescendantOf(node: TestElementNode | null, ancestor: TestElementNode | null): boolean {
  if (!node || !ancestor) {
    return false;
  }
  let current = node.parent;
  while (current !== null) {
    if (current === ancestor) {
      return true;
    }
    current = current.kind === 'element' ? current.parent : null;
  }
  return false;
}

/** 解析 style 属性中的自定义 CSS 数值变量 */
function parseCssCustomNumber(styleText: string, tokenName: string): number {
  const escaped = tokenName.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = new RegExp(`${escaped}:\\s*(-?\\d+(?:\\.\\d+)?)`).exec(styleText);
  expect(match, `Expected CSS variable ${tokenName} in "${styleText}"`).not.toBeNull();
  return Number(match![1]);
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

describe('UI-1 · 窗口与视觉基础专项验收', () => {
  it('1. 顶部重复标题与工具栏合并为单条主工具栏，保留主视图切换 tabs、ARIA 角色与全部关键 data-testid', async () => {
    const repoPath = '/tmp/turret-ui1/alpha-repo';
    const alphaSnap = makeSnapshot({
      repoId: 'repo-ui1-alpha',
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 2,
      indexVersion: 2,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: makeOid(11),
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

    setIpcTransportAdapter(
      createUi1Transport({
        [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
          outcome: 'OpenedNew',
          windowLabel: 'main',
          repoId: alphaSnap.repoId,
          canonicalWorktreePath: alphaSnap.worktreePath,
          canonicalGitDirPath: alphaSnap.gitDirPath,
          snapshot: structuredClone(alphaSnap),
        }),
        [IPC_COMMANDS.REPO_LIST_REFS]: (args): RefTreeSnapshot => {
          const req = readRequestArg<ListRefsRequest>(args);
          return {
            repoId: req.repoId,
            stateVersion: alphaSnap.stateVersion,
            headRef: 'refs/heads/main',
            headOid: alphaSnap.headOid,
            localBranches: [makeRefEntry('main', alphaSnap.headOid!, { isHead: true })],
            remoteBranches: [],
            tags: [],
            dirty: false,
            lastFetchTimestampMs: null,
          };
        },
        [IPC_COMMANDS.REPO_GET_AMEND_BASELINE]: () => ({
          repoId: alphaSnap.repoId,
          headOid: alphaSnap.headOid,
          parentOid: makeOid(10),
          subject: 'feat: seed commit',
          body: '',
          isRootCommit: false,
          isPushed: false,
          upstreamFullName: null,
        }),
      }),
    );

    const host = createInMemorySvelteRenderer();
    const ClientApp = await compileClientSvelteComponent<AppMountProps>(
      'src/App.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const mounted = mount(ClientApp, {
      target: root,
      renderer: host.renderer,
      props: { windowLabel: 'main' },
    });

    try {
      flushSync();
      await flushAsyncTicks(12);

      // 仅存在唯一一条主工具栏 <header data-testid="toolbar-root">
      const toolbarRoots = host.findAllByTestId(root, 'toolbar-root');
      expect(toolbarRoots).toHaveLength(1);
      const toolbarRoot = toolbarRoots[0];
      expect(toolbarRoot.tag).toBe('header');

      // 主视图切换条已收拢至单条主工具栏内部，而非独立第二层通栏
      const viewBars = host.findAllByTestId(root, 'shell-view-bar');
      expect(viewBars).toHaveLength(1);
      expect(isDescendantOf(viewBars[0], toolbarRoot)).toBe(true);
      expect(viewBars[0].getAttribute('data-embedded')).toBe('true');

      // 移除冗余的独立品牌标题 .toolbar-brand
      expect(toolbarRoot.querySelector('.toolbar-brand')).toBeNull();

      // 校验 ARIA tablist / tab / aria-selected 与核心 data-testid
      const tablist = viewBars[0].querySelector('[role="tablist"]');
      expect(tablist).not.toBeNull();
      const tabWc = host.findByTestId(root, 'shell-view-tab-working-copy');
      const tabHistory = host.findByTestId(root, 'shell-view-tab-history');
      const tabBookmarks = host.findByTestId(root, 'shell-view-tab-bookmarks');
      expect(tabWc?.getAttribute('role')).toBe('tab');
      expect(tabHistory?.getAttribute('role')).toBe('tab');
      expect(tabBookmarks?.getAttribute('role')).toBe('tab');
      expect(tabBookmarks?.getAttribute('aria-selected')).toBe('true');
      expect(tabHistory?.disabled).toBe(true);

      // 打开仓库后自动切入 Working Copy，验证 History 视图元信息徽标与 Working Copy Amend 徽标完整保留
      await openRepoViaToolbar(host, root, repoPath);
      expect(tabWc?.getAttribute('aria-selected')).toBe('true');
      expect(tabHistory?.disabled).toBe(false);

      host.dispatchEvent(tabHistory!, 'click');
      await flushAsyncTicks(8);
      expect(tabHistory?.getAttribute('aria-selected')).toBe('true');
      const refPill = host.findByTestId(root, 'history-active-ref-pill');
      expect(refPill).not.toBeNull();
      expect(host.getTextContent(refPill!)).toContain('main');

      host.dispatchEvent(tabWc!, 'click');
      await flushAsyncTicks(8);
      expect(tabWc?.getAttribute('aria-selected')).toBe('true');
      draftStore.setAmend(true);
      flushSync();
      const amendPill = host.findByTestId(root, 'shell-amend-indicator');
      expect(amendPill).not.toBeNull();
      expect(host.getTextContent(amendPill!)).toContain('Amend Mode');
    } finally {
      await unmount(mounted);
    }
  });

  it('2. 仓库名与当前分支在空仓、正常分支、分离头、Unborn、进行中操作与冲突态下常驻清晰展示且切仓无脏残留', async () => {
    const repoAPath = '/tmp/turret-ui1/repo-alpha';
    const repoBPath = '/tmp/turret-ui1/repo-beta';
    const snapMap = new Map<string, RepoSnapshot>([
      [
        repoAPath,
        makeSnapshot({
          repoId: 'repo-alpha',
          worktreePath: repoAPath,
          gitDirPath: `${repoAPath}/.git`,
          stateVersion: 1,
          indexVersion: 1,
          headKind: 'Normal',
          headBranch: 'feature/ui-foundation',
          headOid: makeOid(21),
        }),
      ],
      [
        repoBPath,
        makeSnapshot({
          repoId: 'repo-beta',
          worktreePath: repoBPath,
          gitDirPath: `${repoBPath}/.git`,
          stateVersion: 1,
          indexVersion: 1,
          headKind: 'Normal',
          headBranch: 'release/v2',
          headOid: makeOid(31),
          operationKind: 'None',
          conflictCount: 0,
        }),
      ],
    ]);

    setIpcTransportAdapter(
      createUi1Transport({
        [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (args): WindowFocusResponse => {
          const req = readRequestArg<WindowFocusRequest>(args);
          const snap = snapMap.get(req.path)!;
          return {
            outcome: 'OpenedNew',
            windowLabel: 'main',
            repoId: snap.repoId,
            canonicalWorktreePath: snap.worktreePath,
            canonicalGitDirPath: snap.gitDirPath,
            snapshot: structuredClone(snap),
          };
        },
        [IPC_COMMANDS.REPO_LIST_REFS]: (args): RefTreeSnapshot => {
          const req = readRequestArg<ListRefsRequest>(args);
          const snap =
            req.repoId === 'repo-alpha'
              ? snapMap.get(repoAPath)!
              : snapMap.get(repoBPath)!;
          return {
            repoId: req.repoId,
            stateVersion: snap.stateVersion,
            headRef: snap.headBranch ? `refs/heads/${snap.headBranch}` : null,
            headOid: snap.headOid,
            localBranches: snap.headBranch
              ? [makeRefEntry(snap.headBranch, snap.headOid!, { isHead: true })]
              : [],
            remoteBranches: [],
            tags: [],
            dirty: false,
            lastFetchTimestampMs: null,
          };
        },
      }),
    );

    const host = createInMemorySvelteRenderer();
    const ClientApp = await compileClientSvelteComponent<AppMountProps>(
      'src/App.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const mounted = mount(ClientApp, {
      target: root,
      renderer: host.renderer,
      props: { windowLabel: 'main' },
    });

    try {
      flushSync();
      await flushAsyncTicks(10);

      // (1) 空仓态：清晰显示未打开状态，无残留分支/操作/冲突徽标
      const emptyName = host.findByTestId(root, 'toolbar-repo-name')!;
      expect(host.getTextContent(emptyName)).toContain('No Repository Open');
      expect(host.findByTestId(root, 'toolbar-empty-badge')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-head-badge')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-operation-badge')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-conflict-badge')).toBeNull();

      // (2) 普通分支态
      await openRepoViaToolbar(host, root, repoAPath);
      expect(host.getTextContent(host.findByTestId(root, 'toolbar-repo-name')!)).toContain(
        'repo-alpha',
      );
      expect(host.findByTestId(root, 'toolbar-repo-name')!.getAttribute('title')).toContain(
        repoAPath,
      );
      const normalHead = host.findByTestId(root, 'toolbar-head-badge')!;
      expect(normalHead.getAttribute('data-head-kind')).toBe('Normal');
      expect(host.getTextContent(normalHead)).toContain('分支');
      expect(host.getTextContent(normalHead)).toContain('feature/ui-foundation');
      expect(normalHead.getAttribute('aria-label')).toContain('当前分支');

      // (3) 分离头（Detached）+ 进行中操作（Rebasing）+ 冲突计数态
      expect(
        repoStore.applySnapshot(
          makeSnapshot({
            repoId: 'repo-alpha',
            worktreePath: repoAPath,
            gitDirPath: `${repoAPath}/.git`,
            stateVersion: 2,
            indexVersion: 2,
            headKind: 'Detached',
            headBranch: null,
            headOid: 'deadbeef1234567890abcdef1234567890abcdef',
            operationKind: 'Rebasing',
            conflictCount: 3,
            conflictedPaths: ['a.ts', 'b.ts', 'c.ts'],
          }),
          { generation: repoStore.selectionGeneration },
        ),
      ).toBe(true);
      flushSync();
      const detachedHead = host.findByTestId(root, 'toolbar-head-badge')!;
      expect(detachedHead.getAttribute('data-head-kind')).toBe('Detached');
      expect(host.getTextContent(detachedHead)).toContain('分离头');
      expect(host.getTextContent(detachedHead)).toContain('deadbee');
      expect(host.getTextContent(detachedHead)).not.toContain('Detached @');
      expect(detachedHead.getAttribute('title')).toContain('Detached @ deadbee');
      expect(detachedHead.getAttribute('aria-label')).toContain('Detached @ deadbee');
      const opBadge = host.findByTestId(root, 'toolbar-operation-badge')!;
      expect(host.getTextContent(opBadge)).toContain('进行中');
      expect(host.getTextContent(opBadge)).toContain('Rebasing');
      const conflictBadge = host.findByTestId(root, 'toolbar-conflict-badge')!;
      expect(host.getTextContent(conflictBadge)).toContain('冲突 3');
      expect(conflictBadge.getAttribute('aria-label')).toContain('3 个冲突文件');

      // (4) Unborn 初始分支态
      expect(
        repoStore.applySnapshot(
          makeSnapshot({
            repoId: 'repo-alpha',
            worktreePath: repoAPath,
            gitDirPath: `${repoAPath}/.git`,
            stateVersion: 3,
            indexVersion: 3,
            headKind: 'Unborn',
            headBranch: 'main',
            headOid: null,
            operationKind: 'None',
            conflictCount: 0,
          }),
          { generation: repoStore.selectionGeneration },
        ),
      ).toBe(true);
      flushSync();
      const unbornHead = host.findByTestId(root, 'toolbar-head-badge')!;
      expect(unbornHead.getAttribute('data-head-kind')).toBe('Unborn');
      expect(host.getTextContent(unbornHead)).toContain('初始');
      expect(host.getTextContent(unbornHead)).toContain('Unborn (main)');
      expect(host.findByTestId(root, 'toolbar-operation-badge')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-conflict-badge')).toBeNull();

      // (5) 切仓（repo-alpha 冲突态 -> repo-beta 干净分支态）：确认旧仓操作/冲突无脏残留
      expect(
        repoStore.applySnapshot(
          makeSnapshot({
            repoId: 'repo-alpha',
            worktreePath: repoAPath,
            gitDirPath: `${repoAPath}/.git`,
            stateVersion: 4,
            indexVersion: 4,
            headKind: 'Normal',
            headBranch: 'main',
            headOid: makeOid(22),
            operationKind: 'Merging',
            conflictCount: 2,
          }),
          { generation: repoStore.selectionGeneration },
        ),
      ).toBe(true);
      flushSync();
      expect(host.findByTestId(root, 'toolbar-operation-badge')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-conflict-badge')).not.toBeNull();

      await openRepoViaToolbar(host, root, repoBPath);
      expect(host.getTextContent(host.findByTestId(root, 'toolbar-repo-name')!)).toContain(
        'repo-beta',
      );
      expect(host.getTextContent(host.findByTestId(root, 'toolbar-head-badge')!)).toContain(
        'release/v2',
      );
      expect(host.findByTestId(root, 'toolbar-operation-badge')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-conflict-badge')).toBeNull();
    } finally {
      await unmount(mounted);
    }
  });

  it('3. 日常底栏与空仓视图隐藏调试字段，完整闭环同步错误优先级、重试恢复、视图关闭、取消与主题同步清理', async () => {
    const repoPath = '/tmp/turret-ui1/sync-repo';
    const baseSyncSnap = makeSnapshot({
      repoId: 'repo-ui1-sync',
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 2,
      indexVersion: 2,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: makeOid(41),
    });

    const buildRefsForSnap = (snap: RepoSnapshot): RefTreeSnapshot => ({
      repoId: snap.repoId,
      stateVersion: snap.stateVersion,
      headRef: 'refs/heads/main',
      headOid: snap.headOid,
      localBranches: [
        makeRefEntry('main', snap.headOid!, {
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/main',
        }),
      ],
      remoteBranches: [
        makeRefEntry('origin/main', snap.headOid!, {
          fullName: 'refs/remotes/origin/main',
          kind: 'RemoteBranch',
          remoteName: 'origin',
        }),
      ],
      tags: [],
      dirty: false,
      lastFetchTimestampMs: null,
    });

    let fetchCallCount = 0;
    let latestStateVersion = baseSyncSnap.stateVersion;
    let currentFetchDeferred: Deferred<SyncOperationResponse> | null = null;
    const fetchTracker: {
      emit: ((frame: SyncStreamFrame) => void) | null;
      operationId: string | null;
    } = { emit: null, operationId: null };
    const cancelActionIds: string[] = [];

    setIpcTransportAdapter(
      createUi1Transport({
        [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
          outcome: 'OpenedNew',
          windowLabel: 'main',
          repoId: baseSyncSnap.repoId,
          canonicalWorktreePath: baseSyncSnap.worktreePath,
          canonicalGitDirPath: baseSyncSnap.gitDirPath,
          snapshot: structuredClone(baseSyncSnap),
        }),
        [IPC_COMMANDS.REPO_LIST_REFS]: (): RefTreeSnapshot =>
          buildRefsForSnap({
            ...baseSyncSnap,
            stateVersion: latestStateVersion,
            indexVersion: latestStateVersion,
          }),
        [IPC_COMMANDS.REPO_FETCH]: (args) => {
          fetchCallCount += 1;
          const req = readRequestArg<FetchRequest>(args);
          fetchTracker.operationId = req.operationId;
          fetchTracker.emit = readSyncChannelEmit(args);
          if (fetchCallCount === 1 || fetchCallCount === 3 || fetchCallCount === 4) {
            return Promise.reject({
              code: 'IoError',
              message: `第 ${fetchCallCount} 次拉取失败：无法连接远端服务器`,
              retryable: true,
              details: null,
            });
          }
          currentFetchDeferred = createDeferred<SyncOperationResponse>();
          return currentFetchDeferred.promise;
        },
        [IPC_COMMANDS.ACTION_DISPATCH]: (args) => {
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
          if (actionId.startsWith('operation.cancel:')) {
            cancelActionIds.push(actionId);
            return { accepted: true };
          }
          return null;
        },
      }),
    );

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    // 预置残留的脏 data-theme，验证挂载按初始 themeMode='auto' 自动对账清理
    document.documentElement.dataset.theme = 'dark';
    const ClientApp = await compileClientSvelteComponent<AppMountProps>(
      'src/App.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const mounted = mount(ClientApp, {
      target: root,
      renderer: host.renderer,
      props: { windowLabel: 'main' },
    });

    try {
      flushSync();
      await flushAsyncTicks(12);

      // (1) 挂载自动对账清除脏 dataset.theme
      expect(document.documentElement.dataset.theme).toBeUndefined();

      // (2) 空仓态底栏与空仓引导卡片绝不暴露内部调试字段
      const statusBar = host.findByTestId(root, 'statusbar-slot')!;
      const emptyStatusText = host.getTextContent(statusBar);
      for (const forbidden of ['focusScope', 'textInput', 'stateVersion', 'IPC', 'Non-Tauri']) {
        expect(emptyStatusText).not.toContain(forbidden);
      }

      const bootstrapCard = root.querySelector('.bootstrap-card');
      expect(bootstrapCard).not.toBeNull();
      const cardText = host.getTextContent(bootstrapCard!);
      for (const forbidden of [
        'Bootstrap & Diff Inspector',
        'Diff Limits',
        'bytes',
        'chars',
        'IPC',
        'app_bootstrap',
      ]) {
        expect(cardText).not.toContain(forbidden);
      }
      expect(cardText).toContain('Git 环境');
      expect(cardText).toContain('已就绪');

      // (3) 明暗主题切换器（auto / light / dark）实时同步 documentElement.dataset.theme
      const themeAuto = host.findByTestId(root, 'statusbar-theme-auto')!;
      const themeLight = host.findByTestId(root, 'statusbar-theme-light')!;
      const themeDark = host.findByTestId(root, 'statusbar-theme-dark')!;
      expect(themeAuto.getAttribute('aria-pressed')).toBe('true');

      host.dispatchEvent(themeDark, 'click');
      flushSync();
      expect(themeDark.getAttribute('aria-pressed')).toBe('true');
      expect(themeAuto.getAttribute('aria-pressed')).toBe('false');
      expect(document.documentElement.dataset.theme).toBe('dark');

      host.dispatchEvent(themeLight, 'click');
      flushSync();
      expect(themeLight.getAttribute('aria-pressed')).toBe('true');
      expect(document.documentElement.dataset.theme).toBe('light');

      host.dispatchEvent(themeAuto, 'click');
      flushSync();
      expect(themeAuto.getAttribute('aria-pressed')).toBe('true');
      expect(document.documentElement.dataset.theme).toBeUndefined();

      // (4) 打开仓库后验证底栏简洁状态
      await openRepoViaToolbar(host, root, repoPath);
      const openStatusText = host.getTextContent(statusBar);
      expect(openStatusText).toContain('sync-repo');
      expect(openStatusText).toContain('main');
      expect(host.findByTestId(root, 'statusbar-tone-badge')!.getAttribute('data-tone')).toBe(
        'ready',
      );
      for (const forbidden of ['focusScope', 'textInput', 'stateVersion', 'IPC']) {
        expect(openStatusText).not.toContain(forbidden);
      }

      // (5) 真实同步失败 -> 不手动清空错误直接重试 -> 运行中底栏实时展示 45% 而非旧错误 -> 成功后自动恢复就绪
      advanceLogicalClockMs(120);
      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(12);
      expect(host.findByTestId(root, 'statusbar-tone-badge')!.getAttribute('data-tone')).toBe(
        'error',
      );
      expect(host.getTextContent(statusBar)).toContain('第 1 次拉取失败');
      expect(host.findByTestId(root, 'sync-error-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'statusbar-dismiss-error-btn')).not.toBeNull();

      // 严禁手动 repoStore.setError(null)，直接点击 Fetch 发起第 2 次重试
      advanceLogicalClockMs(120);
      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(8);

      fetchTracker.emit?.({
        kind: 'progress',
        operationId: fetchTracker.operationId!,
        seq: 1,
        phase: 'ReceivingObjects',
        percent: 45,
        message: '接收远端对象中',
      });
      flushSync();

      expect(host.findByTestId(root, 'sync-progress-region')).not.toBeNull();
      expect(host.findByTestId(root, 'statusbar-tone-badge')!.getAttribute('data-tone')).toBe(
        'running',
      );
      expect(host.getTextContent(statusBar)).toContain('45%');
      expect(host.getTextContent(statusBar)).not.toContain('第 1 次拉取失败');

      // 第 2 次重试成功完成：底栏必须自动恢复就绪态
      latestStateVersion += 1;
      const nextSnap: RepoSnapshot = makeSnapshot({
        ...baseSyncSnap,
        stateVersion: latestStateVersion,
        indexVersion: latestStateVersion,
      });
      currentFetchDeferred!.resolve({
        operationId: fetchTracker.operationId!,
        rejectedNonFastForward: false,
        hasConflicts: false,
        diagnosticOutput: '',
        snapshot: structuredClone(nextSnap),
        refs: buildRefsForSnap(nextSnap),
      });
      await flushAsyncTicks(12);

      expect(repoStore.lastError).toBeNull();
      expect(host.findByTestId(root, 'statusbar-tone-badge')!.getAttribute('data-tone')).toBe(
        'ready',
      );
      expect(host.getTextContent(host.findByTestId(root, 'statusbar-tone-badge')!)).toContain(
        '就绪',
      );
      expect(host.findByTestId(root, 'statusbar-dismiss-error-btn')).toBeNull();

      // (6) 第 3 次同步失败 -> 点击工具栏 sync-error-dismiss 关闭错误 -> 底栏同步退出错误态恢复就绪
      advanceLogicalClockMs(120);
      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(12);
      expect(host.findByTestId(root, 'statusbar-tone-badge')!.getAttribute('data-tone')).toBe(
        'error',
      );
      const toolbarDismissBtn = host.findByTestId(root, 'sync-error-dismiss');
      expect(toolbarDismissBtn).not.toBeNull();
      host.dispatchEvent(toolbarDismissBtn!, 'click');
      await flushAsyncTicks(6);

      expect(repoStore.lastError).toBeNull();
      expect(host.findByTestId(root, 'statusbar-tone-badge')!.getAttribute('data-tone')).toBe(
        'ready',
      );
      expect(host.findByTestId(root, 'statusbar-dismiss-error-btn')).toBeNull();

      // (7) 第 4 次同步失败 -> 切换到 History 视图（StatusBanner 未挂载）-> 点击底栏关闭错误按钮退出错误态
      advanceLogicalClockMs(120);
      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(12);
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-history')!, 'click');
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'working-copy-status-banner')).toBeNull();

      const statusbarDismissBtn = host.findByTestId(root, 'statusbar-dismiss-error-btn');
      expect(statusbarDismissBtn).not.toBeNull();
      expect((statusbarDismissBtn!.getAttribute('aria-label') ?? '').length).toBeGreaterThan(0);
      expect((statusbarDismissBtn!.getAttribute('title') ?? '').length).toBeGreaterThan(0);
      host.dispatchEvent(statusbarDismissBtn!, 'click');
      await flushAsyncTicks(6);

      expect(repoStore.lastError).toBeNull();
      expect(host.findByTestId(root, 'statusbar-tone-badge')!.getAttribute('data-tone')).toBe(
        'ready',
      );
      expect(host.findByTestId(root, 'statusbar-dismiss-error-btn')).toBeNull();

      // 在 Bookmarks 视图下历史残留非同步错误也可通过底栏关闭按钮退出错误态
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-bookmarks')!, 'click');
      await flushAsyncTicks(6);
      repoStore.setError(
        {
          code: 'Internal',
          message: '后台书签状态异常',
          retryable: false,
          details: null,
        },
        { repoId: baseSyncSnap.repoId, source: 'bookmarks' },
      );
      flushSync();
      expect(host.findByTestId(root, 'statusbar-tone-badge')!.getAttribute('data-tone')).toBe(
        'error',
      );
      host.dispatchEvent(host.findByTestId(root, 'statusbar-dismiss-error-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(repoStore.lastError).toBeNull();
      expect(host.findByTestId(root, 'statusbar-tone-badge')!.getAttribute('data-tone')).toBe(
        'ready',
      );

      // (8) 切回 Working Copy 发起第 5 次 Fetch，同时存在历史非同步错误也不得遮蔽实时进度，且取消真实派发
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-working-copy')!, 'click');
      await flushAsyncTicks(6);
      repoStore.setError(
        {
          code: 'GitCliFailed',
          message: '历史分支检出失败',
          retryable: false,
          details: null,
        },
        { repoId: baseSyncSnap.repoId, source: 'branch_checkout' },
      );
      flushSync();

      advanceLogicalClockMs(120);
      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(8);
      fetchTracker.emit?.({
        kind: 'progress',
        operationId: fetchTracker.operationId!,
        seq: 2,
        phase: 'ReceivingObjects',
        percent: 62,
        message: '正在下载远端对象',
      });
      flushSync();

      expect(host.findByTestId(root, 'statusbar-tone-badge')!.getAttribute('data-tone')).toBe(
        'running',
      );
      expect(host.getTextContent(statusBar)).toContain('62%');
      expect(host.getTextContent(statusBar)).not.toContain('历史分支检出失败');

      const statusbarCancelBtn = host.findByTestId(root, 'statusbar-cancel-sync-btn');
      expect(statusbarCancelBtn).not.toBeNull();
      host.dispatchEvent(statusbarCancelBtn!, 'click');
      await flushAsyncTicks(6);
      expect(cancelActionIds).toContain(`operation.cancel:${fetchTracker.operationId}`);

      currentFetchDeferred!.reject({
        code: 'Cancelled',
        message: '用户取消了同步',
        retryable: true,
        details: null,
      });
      await flushAsyncTicks(8);

      // 切换为深色后卸载应用壳，验证卸载自动清理 document.documentElement.dataset.theme
      host.dispatchEvent(themeDark, 'click');
      flushSync();
      expect(document.documentElement.dataset.theme).toBe('dark');
    } finally {
      await unmount(mounted);
      expect(document.documentElement.dataset.theme).toBeUndefined();
      restoreGlobals();
    }
  });

  it('4. 工具栏按钮全部具备可访问名称、悬停提示与键盘交互支持，且样式满足焦点环与字体规范', async () => {
    const repoPath = '/tmp/turret-ui1/a11y-repo';
    const snap = makeSnapshot({
      repoId: 'repo-ui1-a11y',
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 1,
      indexVersion: 1,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: makeOid(51),
    });

    setIpcTransportAdapter(
      createUi1Transport({
        [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
          outcome: 'OpenedNew',
          windowLabel: 'main',
          repoId: snap.repoId,
          canonicalWorktreePath: snap.worktreePath,
          canonicalGitDirPath: snap.gitDirPath,
          snapshot: structuredClone(snap),
        }),
        [IPC_COMMANDS.REPO_LIST_REFS]: (): RefTreeSnapshot => ({
          repoId: snap.repoId,
          stateVersion: snap.stateVersion,
          headRef: 'refs/heads/main',
          headOid: snap.headOid,
          localBranches: [
            makeRefEntry('main', snap.headOid!, {
              isHead: true,
              upstreamFullName: 'refs/remotes/origin/main',
            }),
          ],
          remoteBranches: [
            makeRefEntry('origin/main', snap.headOid!, {
              fullName: 'refs/remotes/origin/main',
              kind: 'RemoteBranch',
              remoteName: 'origin',
            }),
          ],
          tags: [],
          dirty: false,
          lastFetchTimestampMs: null,
        }),
      }),
    );

    const host = createInMemorySvelteRenderer();
    const ClientApp = await compileClientSvelteComponent<AppMountProps>(
      'src/App.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const mounted = mount(ClientApp, {
      target: root,
      renderer: host.renderer,
      props: { windowLabel: 'main' },
    });

    try {
      flushSync();
      await flushAsyncTicks(10);
      await openRepoViaToolbar(host, root, repoPath);

      const toolbarRoot = host.findByTestId(root, 'toolbar-root')!;
      const allButtons = toolbarRoot.querySelectorAll('button');
      expect(allButtons.length).toBeGreaterThanOrEqual(9);

      for (const btn of allButtons) {
        const ariaLabel = btn.getAttribute('aria-label')?.trim() ?? '';
        const textContent = host.getTextContent(btn).trim();
        const title = btn.getAttribute('title')?.trim() ?? '';
        const testId = btn.getAttribute('data-testid') ?? btn.tag;
        expect(
          ariaLabel.length > 0 || textContent.length > 0,
          `Button ${testId} must have an accessible name`,
        ).toBe(true);
        expect(title.length > 0, `Button ${testId} must provide a non-empty title tooltip`).toBe(
          true,
        );
      }

      // 键盘方向键与 Home/End 在主视图 tablist 内切换并同步更新规范 Roving tabindex
      const tablist = toolbarRoot.querySelector('[role="tablist"]')!;
      const tabWc = host.findByTestId(root, 'shell-view-tab-working-copy')!;
      const tabHistory = host.findByTestId(root, 'shell-view-tab-history')!;
      const tabBookmarks = host.findByTestId(root, 'shell-view-tab-bookmarks')!;

      expect(tabWc.getAttribute('aria-selected')).toBe('true');
      expect(tabWc.getAttribute('tabindex')).toBe('0');
      expect(tabHistory.getAttribute('tabindex')).toBe('-1');
      expect(tabBookmarks.getAttribute('tabindex')).toBe('-1');

      let arrowRightPrevented = false;
      host.dispatchEvent(tablist, 'keydown', {
        key: 'ArrowRight',
        preventDefault: () => {
          arrowRightPrevented = true;
        },
      });
      await flushAsyncTicks(6);
      expect(arrowRightPrevented).toBe(true);
      expect(tabHistory.getAttribute('aria-selected')).toBe('true');
      expect(tabWc.getAttribute('tabindex')).toBe('-1');
      expect(tabHistory.getAttribute('tabindex')).toBe('0');
      expect(tabBookmarks.getAttribute('tabindex')).toBe('-1');

      host.dispatchEvent(tablist, 'keydown', { key: 'ArrowRight' });
      await flushAsyncTicks(6);
      expect(tabBookmarks.getAttribute('aria-selected')).toBe('true');
      expect(tabWc.getAttribute('tabindex')).toBe('-1');
      expect(tabHistory.getAttribute('tabindex')).toBe('-1');
      expect(tabBookmarks.getAttribute('tabindex')).toBe('0');

      host.dispatchEvent(tablist, 'keydown', { key: 'Home' });
      await flushAsyncTicks(6);
      expect(tabWc.getAttribute('aria-selected')).toBe('true');
      expect(tabWc.getAttribute('tabindex')).toBe('0');
      expect(tabHistory.getAttribute('tabindex')).toBe('-1');
      expect(tabBookmarks.getAttribute('tabindex')).toBe('-1');

      host.dispatchEvent(tablist, 'keydown', { key: 'End' });
      await flushAsyncTicks(6);
      expect(tabBookmarks.getAttribute('aria-selected')).toBe('true');
      expect(tabWc.getAttribute('tabindex')).toBe('-1');
      expect(tabHistory.getAttribute('tabindex')).toBe('-1');
      expect(tabBookmarks.getAttribute('tabindex')).toBe('0');

      // 静态 CSS 核查：统一字体变量、焦点环、明暗双主题与工具栏摘要最小宽度防裁切约束
      const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
      expect(appCss).toContain('--font-sans:');
      expect(appCss).toContain('--font-mono:');
      expect(appCss).toContain('--focus-ring:');
      expect(appCss).toContain(':root[data-theme="dark"]');
      expect(appCss).toContain(':root[data-theme="light"]');
      expect(appCss).toContain('@media (max-width: 960px)');
      expect(appCss).toContain('--toolbar-summary-min-width:');
      expect(appCss).toContain('--toolbar-repo-min-width:');
      expect(appCss).toContain('--toolbar-head-min-width:');
      expect(appCss).toContain('--toolbar-tracking-compact-max-width:');
    } finally {
      await unmount(mounted);
    }
  });

  it('5. 900px 窄窗下三栏布局钳制（总宽 <= 900、三栏均可操作）与工具栏关键操作完整可见且可触发', async () => {
    const repoPath = '/tmp/turret-ui1/narrow-repo';
    const snap = makeSnapshot({
      repoId: 'repo-ui1-narrow',
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 1,
      indexVersion: 1,
      headKind: 'Normal',
      headBranch: 'feature/very-long-narrow-viewport-branch-name',
      headOid: makeOid(61),
    });

    // 模拟在 1920px 宽屏下保存过的极窄左栏比例（0.10 * 900 = 90px < 160px）
    const wideScreenSavedLayout: LayoutSnapshot = {
      ...structuredClone(DEFAULT_MAIN_LAYOUT),
      repoId: snap.repoId,
      width: 1920,
      height: 1080,
      sidebarWidth: 192,
      rightPanelWidth: 384,
      sidebarRatio: 0.1,
      middleRatio: 0.7,
      rightRatio: 0.2,
    };

    let fetchTriggeredCount = 0;

    setIpcTransportAdapter(
      createUi1Transport({
        [IPC_COMMANDS.LAYOUT_LOAD]: (args): LayoutSnapshot => {
          const reqRepoId = readArgString(args, 'repoId');
          if (reqRepoId === snap.repoId) {
            return structuredClone(wideScreenSavedLayout);
          }
          return {
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: reqRepoId,
          };
        },
        [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
          outcome: 'OpenedNew',
          windowLabel: 'main',
          repoId: snap.repoId,
          canonicalWorktreePath: snap.worktreePath,
          canonicalGitDirPath: snap.gitDirPath,
          snapshot: structuredClone(snap),
        }),
        [IPC_COMMANDS.REPO_LIST_REFS]: (): RefTreeSnapshot => ({
          repoId: snap.repoId,
          stateVersion: snap.stateVersion,
          headRef: `refs/heads/${snap.headBranch}`,
          headOid: snap.headOid,
          localBranches: [
            makeRefEntry(snap.headBranch!, snap.headOid!, {
              isHead: true,
              upstreamFullName: `refs/remotes/origin/${snap.headBranch}`,
            }),
          ],
          remoteBranches: [
            makeRefEntry(`origin/${snap.headBranch}`, snap.headOid!, {
              fullName: `refs/remotes/origin/${snap.headBranch}`,
              kind: 'RemoteBranch',
              remoteName: 'origin',
            }),
          ],
          tags: [],
          dirty: false,
          lastFetchTimestampMs: null,
        }),
        [IPC_COMMANDS.REPO_FETCH]: (): SyncOperationResponse => {
          fetchTriggeredCount += 1;
          return {
            operationId: 'op-narrow-fetch',
            rejectedNonFastForward: false,
            hasConflicts: false,
            diagnosticOutput: '',
            snapshot: structuredClone(snap),
            refs: {
              repoId: snap.repoId,
              stateVersion: snap.stateVersion,
              headRef: `refs/heads/${snap.headBranch}`,
              headOid: snap.headOid,
              localBranches: [
                makeRefEntry(snap.headBranch!, snap.headOid!, {
                  isHead: true,
                  upstreamFullName: `refs/remotes/origin/${snap.headBranch}`,
                }),
              ],
              remoteBranches: [
                makeRefEntry(`origin/${snap.headBranch}`, snap.headOid!, {
                  fullName: `refs/remotes/origin/${snap.headBranch}`,
                  kind: 'RemoteBranch',
                  remoteName: 'origin',
                }),
              ],
              tags: [],
              dirty: false,
              lastFetchTimestampMs: logicalNowMs,
            },
          };
        },
      }),
    );

    const host = createInMemorySvelteRenderer();
    const ClientApp = await compileClientSvelteComponent<AppMountProps>(
      'src/App.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const mounted = mount(ClientApp, {
      target: root,
      renderer: host.renderer,
      props: { windowLabel: 'main' },
    });

    try {
      flushSync();
      await flushAsyncTicks(10);

      // 模拟 900px 窄窗容器宽度
      const workspaceCols = host.findByTestId(root, 'workspace-columns')!;
      workspaceCols.clientWidth = MIN_WINDOW_WIDTH;
      layoutStore.setViewportWidth(MIN_WINDOW_WIDTH);
      flushSync();

      await openRepoViaToolbar(host, root, repoPath);

      // 核验 900px 窄窗三栏钳位：总宽 === 900，三栏均 >= 最小列宽（160 / 280 / 260）
      const cols = layoutStore.columnWidths;
      expect(cols.sidebarWidth).toBeGreaterThanOrEqual(MIN_SIDEBAR_WIDTH);
      expect(cols.middleWidth).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH);
      expect(cols.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
      expect(cols.sidebarWidth + cols.middleWidth + cols.rightWidth + cols.splitterWidth).toBe(
        MIN_WINDOW_WIDTH,
      );

      // 核验应用壳内联 CSS 渲染比例已同步钳位，保证 900px 下右栏不溢出
      const shellEl = root.querySelector('.turret-shell')!;
      const shellStyle = shellEl.getAttribute('style') ?? '';
      const sidebarRatio = parseCssCustomNumber(shellStyle, '--sidebar-ratio');
      const middleRatio = parseCssCustomNumber(shellStyle, '--middle-ratio');
      const rightRatio = parseCssCustomNumber(shellStyle, '--right-ratio');
      expect(sidebarRatio + middleRatio + rightRatio).toBeCloseTo(1.0, 5);
      expect(sidebarRatio * (MIN_WINDOW_WIDTH - 2)).toBeGreaterThanOrEqual(MIN_SIDEBAR_WIDTH - 1);
      expect(middleRatio * (MIN_WINDOW_WIDTH - 2)).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH - 1);
      expect(rightRatio * (MIN_WINDOW_WIDTH - 2)).toBeGreaterThanOrEqual(
        MIN_RIGHT_PANEL_WIDTH - 1,
      );

      // 900px 窄窗下通过键盘调栏（Home / End / ArrowRight），三栏始终保持在合法可操作边界内
      const leftSplitter = host.findByTestId(root, 'splitter-left-center')!;
      host.dispatchEvent(leftSplitter, 'keydown', { key: 'End', preventDefault: () => {} });
      flushSync();
      const afterEnd = layoutStore.columnWidths;
      expect(afterEnd.sidebarWidth + afterEnd.middleWidth + afterEnd.rightWidth + 2).toBe(
        MIN_WINDOW_WIDTH,
      );
      expect(afterEnd.middleWidth).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH);
      expect(afterEnd.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);

      host.dispatchEvent(leftSplitter, 'keydown', { key: 'Home', preventDefault: () => {} });
      flushSync();
      const afterHome = layoutStore.columnWidths;
      expect(afterHome.sidebarWidth).toBe(MIN_SIDEBAR_WIDTH);
      expect(afterHome.sidebarWidth + afterHome.middleWidth + afterHome.rightWidth + 2).toBe(
        MIN_WINDOW_WIDTH,
      );

      // 900px 窄窗下工具栏全部关键操作完整存在且可触发
      for (const testId of [
        'toolbar-repo-name',
        'toolbar-head-badge',
        'shell-view-tab-working-copy',
        'shell-view-tab-history',
        'shell-view-tab-bookmarks',
        'toolbar-btn-open-repo',
        'toolbar-btn-refresh',
        'toolbar-branch-trigger',
        'sync-fetch-btn',
        'sync-pull-btn',
        'toolbar-push-btn',
        'toolbar-activity-toggle',
      ]) {
        expect(host.findByTestId(root, testId), `Missing ${testId} at 900px`).not.toBeNull();
      }

      // 实际触发 Fetch 与 Activity 开关验证在 900px 下交互畅通
      advanceLogicalClockMs(120);
      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(10);
      expect(fetchTriggeredCount).toBe(1);

      const activityToggle = host.findByTestId(root, 'toolbar-activity-toggle')!;
      expect(activityToggle.getAttribute('aria-expanded')).toBe('false');
      host.dispatchEvent(activityToggle, 'click');
      flushSync();
      expect(activityToggle.getAttribute('aria-expanded')).toBe('true');
    } finally {
      await unmount(mounted);
    }
  });

  it('6. 主工具栏紧凑模式下不重复渲染第 3 处本地分支名，保留 ahead/behind/分叉徽标且满足防挤压裁切布局约束', async () => {
    const repoPath = '/tmp/turret-ui1/compact-sync-repo';
    const snap = makeSnapshot({
      repoId: 'repo-ui1-compact',
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 1,
      indexVersion: 1,
      headKind: 'Normal',
      headBranch: 'feature/single-row-toolbar',
      headOid: makeOid(71),
    });

    setIpcTransportAdapter(
      createUi1Transport({
        [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
          outcome: 'OpenedNew',
          windowLabel: 'main',
          repoId: snap.repoId,
          canonicalWorktreePath: snap.worktreePath,
          canonicalGitDirPath: snap.gitDirPath,
          snapshot: structuredClone(snap),
        }),
        [IPC_COMMANDS.REPO_LIST_REFS]: (): RefTreeSnapshot => ({
          repoId: snap.repoId,
          stateVersion: snap.stateVersion,
          headRef: `refs/heads/${snap.headBranch}`,
          headOid: snap.headOid,
          localBranches: [
            makeRefEntry(snap.headBranch!, snap.headOid!, {
              isHead: true,
              upstreamFullName: `refs/remotes/origin/${snap.headBranch}`,
              aheadBehind: { ahead: 3, behind: 2, diverged: true },
            }),
          ],
          remoteBranches: [
            makeRefEntry(`origin/${snap.headBranch}`, snap.headOid!, {
              fullName: `refs/remotes/origin/${snap.headBranch}`,
              kind: 'RemoteBranch',
              remoteName: 'origin',
            }),
          ],
          tags: [],
          dirty: false,
          lastFetchTimestampMs: null,
        }),
      }),
    );

    const host = createInMemorySvelteRenderer();
    const ClientApp = await compileClientSvelteComponent<AppMountProps>(
      'src/App.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const mounted = mount(ClientApp, {
      target: root,
      renderer: host.renderer,
      props: { windowLabel: 'main' },
    });

    try {
      flushSync();
      await flushAsyncTicks(10);

      // 空仓态下紧凑模式不渲染空胶囊
      expect(host.findByTestId(root, 'sync-tracking-summary')).toBeNull();
      expect(host.findByTestId(root, 'sync-current-branch')).toBeNull();

      await openRepoViaToolbar(host, root, repoPath);

      // 主工具栏已由 ToolbarRepoSummary 与 Branch.svelte 展示分支，Sync 区处于 compact 模式且不再重复渲染第 3 处本地分支名
      expect(host.findByTestId(root, 'toolbar-head-badge')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-branch-current-label')).not.toBeNull();
      expect(host.findByTestId(root, 'sync-current-branch')).toBeNull();
      expect(host.findByTestId(root, 'sync-upstream-name')).toBeNull();

      // 同时保留 tests/ui/b.test.ts 依赖的 ahead/behind/diverged 计数节点
      const trackingSummary = host.findByTestId(root, 'sync-tracking-summary');
      expect(trackingSummary).not.toBeNull();
      expect(trackingSummary!.getAttribute('data-summary-mode')).toBe('compact');
      expect(host.getTextContent(host.findByTestId(root, 'sync-ahead-count')!).trim()).toBe('↑3');
      expect(host.getTextContent(host.findByTestId(root, 'sync-behind-count')!).trim()).toBe('↓2');
      expect(host.findByTestId(root, 'sync-diverged-badge')).not.toBeNull();

      // 核查 ToolbarRepoSummary 与 SyncTrackingSummary 源码 CSS 规则：无父容器硬裁切且具备最小可读宽度保护
      const repoSummarySrc = fs.readFileSync(
        path.join(REPO_ROOT, 'src/components/toolbar/ToolbarRepoSummary.svelte'),
        'utf8',
      );
      const repoSummaryBlock = /\.toolbar-repo-summary\s*\{[^}]*\}/.exec(repoSummarySrc)?.[0] ?? '';
      expect(repoSummaryBlock).not.toContain('overflow: hidden');
      expect(repoSummaryBlock).toContain('flex-wrap: wrap');
      expect(repoSummaryBlock).toContain('var(--toolbar-summary-min-width)');
      expect(repoSummarySrc).toContain('var(--toolbar-repo-min-width)');
      expect(repoSummarySrc).toContain('var(--toolbar-head-min-width)');

      const trackingSrc = fs.readFileSync(
        path.join(REPO_ROOT, 'src/components/toolbar/SyncTrackingSummary.svelte'),
        'utf8',
      );
      expect(trackingSrc).not.toContain('max-width: 320px');
      expect(trackingSrc).toContain('var(--toolbar-tracking-compact-max-width)');
    } finally {
      await unmount(mounted);
    }
  });

  it('7. 底栏、title 属性与空仓引导卡对含凭据 URL 与 Token 的错误信息统一前端脱敏', async () => {
    const rawSecretUrl = 'https://alice:top_secret_pwd_99@github.com/acme/private.git';
    const rawPat = 'ghp_1234567890abcdef1234567890';
    const rawBearer = 'Bearer sk-live-secret-token-888';

    // 先将共享单例 repoStore 复位为冷启动无 bootstrap 元数据状态（模拟首次冷启动失败场景）
    setIpcTransportAdapter(
      createUi1Transport({
        [IPC_COMMANDS.PING]: (): PingResponse => ({
          pong: 'mismatch',
          nonce: 'reset-bootstrap',
          serverTimeMs: logicalNowMs,
          platform: 'macos',
        }),
      }),
    );
    await repoStore.bootstrapApp();
    repoStore.reset();
    expect(repoStore.bootstrap).toBeNull();

    setIpcTransportAdapter(
      createUi1Transport({
        [IPC_COMMANDS.APP_BOOTSTRAP]: () =>
          Promise.reject({
            code: 'IoError',
            message: `访问 ${rawSecretUrl} 失败（${rawPat}，${rawBearer}）`,
            retryable: true,
            details: null,
          }),
      }),
    );

    const host = createInMemorySvelteRenderer();
    const ClientApp = await compileClientSvelteComponent<AppMountProps>(
      'src/App.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const mounted = mount(ClientApp, {
      target: root,
      renderer: host.renderer,
      props: { windowLabel: 'main' },
    });

    try {
      flushSync();
      await flushAsyncTicks(12);

      // (1) 空仓引导卡错误文案及 title 均已脱敏
      const bootstrapError = host.findByTestId(root, 'bootstrap-error-banner');
      expect(bootstrapError).not.toBeNull();
      const cardText = host.getTextContent(bootstrapError!);
      const cardTitle = bootstrapError!.getAttribute('title') ?? '';
      for (const secret of ['top_secret_pwd_99', rawPat, 'sk-live-secret-token-888']) {
        expect(cardText).not.toContain(secret);
        expect(cardTitle).not.toContain(secret);
      }
      expect(cardText).toContain('***:***@github.com/acme/private.git');

      // (2) 底栏状态文本与 title 属性均已脱敏
      const statusTextEl = host.findByTestId(root, 'statusbar-status-text')!;
      const statusText = host.getTextContent(statusTextEl);
      const statusTitle = statusTextEl.getAttribute('title') ?? '';
      for (const secret of ['top_secret_pwd_99', rawPat, 'sk-live-secret-token-888']) {
        expect(statusText).not.toContain(secret);
        expect(statusTitle).not.toContain(secret);
      }
      expect(statusText).toContain('***:***@github.com/acme/private.git');
      expect(statusTitle).toContain('***:***@github.com/acme/private.git');
    } finally {
      await unmount(mounted);
    }
  });
});
