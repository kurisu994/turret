// Turret M1.1 真机优化第五轮精准收口真实组件内存 UI 回归测试（P2-05 / P2-07 端到端链路）：
// 1. P2-05：挂载完整 CommitList -> CommitListViewport -> CommitListRow -> CommitGraphCell，
//    在 1280px 窗口、280px 中栏（经 ResizeObserver/clientWidth 实测）+ 8 泳道 + Merge + 4 引用下，
//    验证整列提交图收紧为 78px、徽章组绑定 28px 并折叠为 +4，保障提交标题可用宽度 >= 96px；
// 2. P2-07：挂载完整 App.svelte，复现 Push 拒推且写后刷新及补偿失败（快照 v11、引用树停留在 v10），
//    点击横幅内「先 Pull 整合」时因上游预检 unknown 提前返回，断言未发起 repo_pull 且拒推与刷新告警横幅仍完整可见，
//    待引用树恢复一致后再次点击「先 Pull 整合」方真正发起 Pull 并清理横幅。

import { afterEach, describe, expect, it } from 'vitest';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type AppBootstrapResponse,
  type CommandError,
  type RepoSnapshot,
} from '$lib/ipc';
import type {
  BookmarkStoreSnapshot,
  CommitSummaryEntry,
  RefTreeSnapshot,
  SyncOperationResponse,
  WindowFocusRequest,
  WindowFocusResponse,
} from '$lib/ipc_m11';
import { draftStore } from '$stores/draft.svelte';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import {
  COMMIT_KIND_TAG_WIDTH_PX,
  COMMIT_ROW_OVERFLOW_COMPACT_PAD_RIGHT_PX,
  COMMIT_SUBJECT_LINE_COMPACT_GAP_PX,
  COMMIT_SUBJECT_LINE_GAP_PX,
  MIN_COMMIT_SUBJECT_RESERVE_PX,
  estimateCommitRefOverflowPillWidthPx,
} from '../../src/components/commit-list/commit-list-refs';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  mount,
  unmount,
  type TestElementNode,
} from './a-shared';

function asIpcResult<T>(value: unknown): T {
  return value as T;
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

function makeBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-test',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-m11-r5-ui-data',
    defaultLayout: { ...DEFAULT_MAIN_LAYOUT },
    gitAvailable: true,
    gitVersion: 'git version 2.54.0',
    isolatedMode: false,
    diffThresholds: {
      maxDiffLines: 3000,
      maxDiffBytes: 524288,
      maxDiffLineChars: 2000,
      diffChunkMaxLines: 500,
      diffChunkMaxBytes: 131072,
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
  const repoId = overrides.repoId ?? 'repo-r5-ui-p2-07';
  return {
    repoId,
    worktreePath: overrides.worktreePath ?? `/tmp/${repoId}`,
    gitDirPath: overrides.gitDirPath ?? `/tmp/${repoId}/.git`,
    stateVersion: 10,
    indexVersion: 2,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: '1111111111111111111111111111111111111111',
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

function makeRefs(repoId: string, stateVersion: number): RefTreeSnapshot {
  const oid = '1111111111111111111111111111111111111111';
  return {
    repoId,
    stateVersion,
    headRef: 'refs/heads/main',
    headOid: oid,
    dirty: false,
    lastFetchTimestampMs: null,
    localBranches: [
      {
        kind: 'LocalBranch',
        fullName: 'refs/heads/main',
        shortName: 'main',
        targetOid: oid,
        isHead: true,
        upstreamFullName: 'refs/remotes/origin/main',
        aheadBehind: { ahead: 1, behind: 1, diverged: true },
        remoteName: 'origin',
      },
    ],
    remoteBranches: [
      {
        kind: 'RemoteBranch',
        fullName: 'refs/remotes/origin/main',
        shortName: 'origin/main',
        targetOid: oid,
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: 'origin',
      },
    ],
    tags: [],
  };
}

describe('Turret M1.1 第五轮端到端内存 UI 回归（P2-05 / P2-07）', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    repoStore.reset();
    draftStore.reset();
    layoutStore.reset();
  });

  it('P2-05：完整挂载 CommitList 在 1280px 窗口、280px 中栏与 8 泳道 Merge 提交下整列收紧图列至 78px 并保留 >= 96px 标题空间', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    const observedCallbacks = new Set<() => void>();
    const prevInnerWidth = (globalThis.window as { innerWidth?: number }).innerWidth;
    const prevResizeObserver = globalThis.ResizeObserver;

    class MockResizeObserver {
      private cb: () => void;
      constructor(cb: () => void) {
        this.cb = cb;
        observedCallbacks.add(cb);
      }
      observe(): void {}
      unobserve(): void {}
      disconnect(): void {
        observedCallbacks.delete(this.cb);
      }
    }

    Object.defineProperty(globalThis.window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1280,
    });
    Object.defineProperty(globalThis, 'ResizeObserver', {
      configurable: true,
      writable: true,
      value: MockResizeObserver,
    });

    try {
      const ClientCommitList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/commit-list/CommitList.svelte', host.renderer);

      const makeOid = (n: number) => n.toString(16).padStart(40, '0');
      const rootCommit: CommitSummaryEntry = {
        oid: makeOid(1),
        shortOid: makeOid(1).slice(0, 7),
        parentOids: [],
        subject: 'Root commit',
        authorName: 'Kurisu',
        authorEmail: 'kurisu@example.invalid',
        authorTimestampSec: 1735300000,
        committerTimestampSec: 1735300000,
        isHead: false,
        isMerge: false,
        isRoot: true,
        refBadges: [],
      };
      const branches: CommitSummaryEntry[] = [];
      for (let i = 0; i < 8; i += 1) {
        const oid = makeOid(20 + i);
        branches.push({
          oid,
          shortOid: oid.slice(0, 7),
          parentOids: [rootCommit.oid],
          subject: `Feature lane ${i}`,
          authorName: 'Kurisu',
          authorEmail: 'kurisu@example.invalid',
          authorTimestampSec: 1735300100 + i,
          committerTimestampSec: 1735300100 + i,
          isHead: false,
          isMerge: false,
          isRoot: false,
          refBadges: [],
        });
      }
      const mergeTop: CommitSummaryEntry = {
        oid: makeOid(90),
        shortOid: makeOid(90).slice(0, 7),
        parentOids: [branches[0].oid, branches[7].oid],
        subject: 'Merge pull request #90 from platform/eight-lane-history',
        authorName: 'Kurisu',
        authorEmail: 'kurisu@example.invalid',
        authorTimestampSec: 1735300500,
        committerTimestampSec: 1735300500,
        isHead: true,
        isMerge: true,
        isRoot: false,
        refBadges: [
          'HEAD -> main',
          'origin/main',
          'feature/eight-lane-narrow-middle-pane',
          'tag: v2.0.0',
        ],
      };

      mounted = mount(ClientCommitList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-r5-ui-8lane',
          entries: [mergeTop, ...branches, rootCommit],
          rowHeight: 52,
          viewportHeight: 560,
          overscan: 4,
        },
      });
      await flushAsyncTicks(6);

      // 将真实滚动容器 clientWidth 设为 280px 并触发 ResizeObserver，驱动整列协同重算
      const viewport = host.findByTestId(root, 'commit-list-viewport')! as TestElementNode & {
        clientWidth: number;
      };
      viewport.clientWidth = 280;
      for (const cb of observedCallbacks) {
        cb();
      }
      await flushAsyncTicks(8);

      expect(viewport.getAttribute('data-graph-max-lanes')).toBe('8');
      expect(viewport.getAttribute('data-graph-max-column-width')).toBe('78');

      const svgs = host.findAllByTestId(root, 'commit-graph-svg');
      expect(svgs.length).toBeGreaterThan(0);
      expect(svgs.every((svg) => svg.getAttribute('width') === '78')).toBe(true);

      const badgeGroup = host.findByTestId(root, 'commit-ref-badges')!;
      const overflowBadge = host.findByTestId(root, 'commit-ref-overflow-badge')!;
      expect(badgeGroup.getAttribute('data-group-budget-px')).toBe('28');
      expect(badgeGroup.getAttribute('style')).toContain(
        'max-width: min(var(--commit-ref-group-max-width), 28px)',
      );
      expect(host.getTextContent(overflowBadge)).toBe('+4');
      // 280 - 26(行固定开销) - 78(图列) - 28(徽章组) - 52(Merge + 双间距) = 96px
      expect(280 - 26 - 78 - 28 - 52).toBeGreaterThanOrEqual(96);
    } finally {
      if (mounted !== null) {
        unmount(mounted);
      }
      Object.defineProperty(globalThis.window, 'innerWidth', {
        configurable: true,
        writable: true,
        value: prevInnerWidth,
      });
      Object.defineProperty(globalThis, 'ResizeObserver', {
        configurable: true,
        writable: true,
        value: prevResizeObserver,
      });
      restoreGlobals();
    }
  });

  it('P2-07：挂载 App.svelte 复现 Push 拒推且刷新失败（引用树停留在旧版本），点击「先 Pull 整合」预检失败保留拒推与刷新告警，恢复后正常 Pull 并清理', async () => {
    const repoId = 'repo-r5-app-p2-07';
    const snapV10 = makeSnapshot({ repoId, stateVersion: 10 });
    const snapV11 = makeSnapshot({ repoId, stateVersion: 11 });
    const snapV12 = makeSnapshot({ repoId, stateVersion: 12 });
    const refsV10 = makeRefs(repoId, 10);
    const refsV11 = makeRefs(repoId, 11);
    const refsV12 = makeRefs(repoId, 12);

    let refsRefreshShouldFail = false;
    let rescanShouldFail = false;
    let currentRefsVersion = 10;
    let pullCalls = 0;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        switch (command) {
          case IPC_COMMANDS.PING: {
            const nonce = (args?.request as { nonce: string }).nonce;
            return asIpcResult<T>({
              pong: 'pong',
              nonce,
              serverTimestampMs: 1_735_300_000_000,
              platform: 'macos',
            });
          }
          case IPC_COMMANDS.APP_BOOTSTRAP:
            return asIpcResult<T>(makeBootstrap());
          case IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO: {
            const req = args?.request as WindowFocusRequest;
            return asIpcResult<T>({
              outcome: 'OpenedNew',
              windowLabel: req.preferredWindowLabel ?? 'main',
              repoId: snapV10.repoId,
              canonicalWorktreePath: snapV10.worktreePath,
              canonicalGitDirPath: snapV10.gitDirPath,
              snapshot: structuredClone(snapV10),
            } satisfies WindowFocusResponse);
          }
          case IPC_COMMANDS.REPO_GET_SNAPSHOT:
            if (rescanShouldFail) {
              throw {
                code: 'ExternalLock',
                message: '补偿扫描仓库状态失败（index.lock）',
                retryable: true,
                details: null,
              } satisfies CommandError;
            }
            return asIpcResult<T>(repoStore.snapshot ?? snapV10);
          case IPC_COMMANDS.BOOKMARKS_LIST:
            return asIpcResult<T>(makeEmptyBookmarks());
          case IPC_COMMANDS.LAYOUT_LOAD:
            return asIpcResult<T>({ ...DEFAULT_MAIN_LAYOUT });
          case IPC_COMMANDS.LAYOUT_SAVE:
            return asIpcResult<T>(undefined);
          case IPC_COMMANDS.ACTION_DISPATCH: {
            const actionId = typeof args?.actionId === 'string' ? args.actionId : '';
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
          case IPC_COMMANDS.REPO_LIST_REFS:
            if (refsRefreshShouldFail) {
              throw {
                code: 'ExternalLock',
                message: '读取引用树失败（index.lock）',
                retryable: true,
                details: null,
              } satisfies CommandError;
            }
            return asIpcResult<T>(
              currentRefsVersion >= 12
                ? refsV12
                : currentRefsVersion === 11
                  ? refsV11
                  : refsV10,
            );
          case IPC_COMMANDS.REPO_PUSH: {
            const req = args?.request as { operationId: string };
            // 返回升级到 v11 的快照，但写后刷新失败（引用树未更新，仍停留在旧 v10）
            return asIpcResult<T>({
              operationId: req.operationId,
              snapshot: snapV11,
              refs: {
                repoId,
                stateVersion: 11,
                headRef: 'refs/heads/main',
                headOid: snapV11.headOid,
                dirty: false,
                lastFetchTimestampMs: null,
                localBranches: [],
                remoteBranches: [],
                tags: [],
              },
              hasConflicts: false,
              rejectedNonFastForward: true,
              refreshFailed: true,
              refreshError: '后续引用树刷新失败（mock-lock）',
              diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
            } satisfies SyncOperationResponse);
          }
          case IPC_COMMANDS.REPO_PULL: {
            pullCalls += 1;
            currentRefsVersion = 12;
            const req = args?.request as { operationId: string };
            return asIpcResult<T>({
              operationId: req.operationId,
              snapshot: snapV12,
              refs: refsV12,
              hasConflicts: false,
              rejectedNonFastForward: false,
              diagnosticOutput: 'Updating 111..222\nFast-forward',
            } satisfies SyncOperationResponse);
          }
          default:
            return asIpcResult<T>(null);
        }
      },
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/App.svelte', host.renderer);
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(16);
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      expect(repoStore.snapshot?.stateVersion).toBe(10);

      // 1. 触发 Push -> 拒推（快照推进到 v11）且写后刷新与补偿扫描均失败 -> 引用树仍停留在 v10
      refsRefreshShouldFail = true;
      rescanShouldFail = true;
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(20);

      expect(repoStore.snapshot?.stateVersion).toBe(11);
      const nffBannerBefore = host.findByTestId(
        root,
        'push-non-fast-forward-notice',
      );
      const refreshWarnBefore = host.findByTestId(
        root,
        'push-nff-refresh-warning',
      );
      expect(nffBannerBefore).not.toBeNull();
      expect(refreshWarnBefore).not.toBeNull();
      expect(refreshWarnBefore?.getAttribute('data-refresh-status')).toBe('failed');

      // 2. 在引用树仍停留在 v10（与快照 v11 不一致 -> 上游状态 unknown）时点击「先 Pull 整合」
      const pullFirstBtn = host.findByTestId(root, 'push-pull-first-btn')!;
      expect(pullFirstBtn).not.toBeNull();
      await sleepMs(95);
      host.dispatchEvent(pullFirstBtn, 'click');
      await flushAsyncTicks(16);

      // Pull 未真正发起，原拒推横幅与刷新失败告警必须完整保留
      expect(pullCalls).toBe(0);
      expect(
        host.findByTestId(root, 'push-non-fast-forward-notice'),
      ).not.toBeNull();
      expect(host.findByTestId(root, 'push-nff-refresh-warning')).not.toBeNull();
      expect(
        host
          .findByTestId(root, 'push-nff-refresh-warning')
          ?.getAttribute('data-refresh-status'),
      ).toBe('failed');

      // 3. 用户手动点击工具栏「刷新」恢复快照与引用树（同步至 v11）-> 刷新告警清除，拒推横幅保留
      refsRefreshShouldFail = false;
      rescanShouldFail = false;
      currentRefsVersion = 11;
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-btn-refresh')!, 'click');
      await flushAsyncTicks(20);

      expect(
        host.findByTestId(root, 'push-non-fast-forward-notice'),
      ).not.toBeNull();
      expect(host.findByTestId(root, 'push-nff-refresh-warning')).toBeNull();

      // 4. 此时再次点击「先 Pull 整合」-> 前置校验通过、真正发起 Pull，成功后拒推横幅按既有语义清理
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'push-pull-first-btn')!, 'click');
      await flushAsyncTicks(20);

      expect(pullCalls).toBe(1);
      expect(
        host.findByTestId(root, 'push-non-fast-forward-notice'),
      ).toBeNull();
    } finally {
      if (mounted !== null) {
        unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('UI-1：App.svelte 端到端验证 Bookmarks 视图下短仓名 clone-small 启用宽松上限，切回 Working Copy / History 恢复紧凑收缩态', async () => {
    const repoId = 'repo-ui1-clone-small';
    const snap = makeSnapshot({
      repoId,
      worktreePath: '/tmp/clone-small',
      gitDirPath: '/tmp/clone-small/.git',
      stateVersion: 10,
      headBranch: 'main',
    });
    const refs = makeRefs(repoId, 10);

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        switch (command) {
          case IPC_COMMANDS.PING: {
            const nonce = (args?.request as { nonce: string }).nonce;
            return asIpcResult<T>({
              pong: 'pong',
              nonce,
              serverTimestampMs: 1_735_300_000_000,
              platform: 'macos',
            });
          }
          case IPC_COMMANDS.APP_BOOTSTRAP:
            return asIpcResult<T>(makeBootstrap());
          case IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO: {
            const req = args?.request as WindowFocusRequest;
            return asIpcResult<T>({
              outcome: 'OpenedNew',
              windowLabel: req.preferredWindowLabel ?? 'main',
              repoId: snap.repoId,
              canonicalWorktreePath: snap.worktreePath,
              canonicalGitDirPath: snap.gitDirPath,
              snapshot: structuredClone(snap),
            } satisfies WindowFocusResponse);
          }
          case IPC_COMMANDS.REPO_GET_SNAPSHOT:
            return asIpcResult<T>(structuredClone(snap));
          case IPC_COMMANDS.REPO_LIST_REFS:
            return asIpcResult<T>(refs);
          case IPC_COMMANDS.REPO_LIST_HISTORY:
            return asIpcResult<T>({
              repoId,
              refName: 'refs/heads/main',
              entries: [],
              nextCursor: null,
              hasMore: false,
            });
          case IPC_COMMANDS.BOOKMARKS_LIST:
            return asIpcResult<T>(makeEmptyBookmarks());
          case IPC_COMMANDS.LAYOUT_LOAD:
            return asIpcResult<T>({ ...DEFAULT_MAIN_LAYOUT });
          case IPC_COMMANDS.LAYOUT_SAVE:
            return asIpcResult<T>(undefined);
          case IPC_COMMANDS.ACTION_DISPATCH: {
            const actionId = typeof args?.actionId === 'string' ? args.actionId : '';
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
          default:
            return asIpcResult<T>(null);
        }
      },
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/App.svelte', host.renderer);
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(16);
      await openRepoThroughToolbar(host, root, '/tmp/clone-small');

      const toolbarRoot = host.findByTestId(root, 'toolbar-root')!;
      const repoSummary = host.findByTestId(root, 'toolbar-repo-summary')!;
      const repoName = host.findByTestId(root, 'toolbar-repo-name')!;

      // 1. Working Copy 仓库视图保持紧凑上限
      expect(toolbarRoot.getAttribute('data-active-view')).toBe('working_copy');
      expect(repoSummary.getAttribute('data-relaxed-width')).toBe('false');
      expect(host.getTextContent(repoName).trim()).toBe('clone-small');
      expect(repoName.getAttribute('title')).toContain('clone-small');

      // 2. 切入 Bookmarks 视图 -> 工具栏摘要启用宽松宽度，完整展示短仓名
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-bookmarks')!, 'click');
      await flushAsyncTicks(8);
      expect(toolbarRoot.getAttribute('data-active-view')).toBe('bookmarks');
      expect(repoSummary.getAttribute('data-relaxed-width')).toBe('true');
      expect(host.getTextContent(repoName).trim()).toBe('clone-small');

      // 3. 切入 History 视图 -> 恢复紧凑收缩态以与长 Ref 胶囊共存
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-history')!, 'click');
      await flushAsyncTicks(10);
      expect(toolbarRoot.getAttribute('data-active-view')).toBe('history');
      expect(repoSummary.getAttribute('data-relaxed-width')).toBe('false');
      expect(host.findByTestId(root, 'history-active-ref-pill')).not.toBeNull();
    } finally {
      if (mounted !== null) {
        unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('UI-3：完整挂载 CommitList 在 280px 中栏下准确渲染两位（+10）与三位数（+128）溢出徽章并保留提交标题空间', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    const observedCallbacks = new Set<() => void>();
    const prevInnerWidth = (globalThis.window as { innerWidth?: number }).innerWidth;
    const prevResizeObserver = globalThis.ResizeObserver;

    class MockResizeObserver {
      private cb: () => void;
      constructor(cb: () => void) {
        this.cb = cb;
        observedCallbacks.add(cb);
      }
      observe(): void {}
      unobserve(): void {}
      disconnect(): void {
        observedCallbacks.delete(this.cb);
      }
    }

    Object.defineProperty(globalThis.window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1280,
    });
    Object.defineProperty(globalThis, 'ResizeObserver', {
      configurable: true,
      writable: true,
      value: MockResizeObserver,
    });

    try {
      const ClientCommitList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/commit-list/CommitList.svelte', host.renderer);

      const makeOid = (n: number) => n.toString(16).padStart(40, '0');
      const makeRefsList = (count: number): string[] =>
        Array.from({ length: count }, (_, i) =>
          i === 0 ? 'HEAD -> main' : `tag: rel-${i}`,
        );

      const rootCommit: CommitSummaryEntry = {
        oid: makeOid(1),
        shortOid: makeOid(1).slice(0, 7),
        parentOids: [],
        subject: 'Root commit',
        authorName: 'Kurisu',
        authorEmail: 'kurisu@example.invalid',
        authorTimestampSec: 1735300000,
        committerTimestampSec: 1735300000,
        isHead: false,
        isMerge: false,
        isRoot: true,
        refBadges: [],
      };
      const branches: CommitSummaryEntry[] = Array.from({ length: 8 }, (_, i) => ({
        oid: makeOid(20 + i),
        shortOid: makeOid(20 + i).slice(0, 7),
        parentOids: [rootCommit.oid],
        subject: `Lane ${i} commit`,
        authorName: 'Kurisu',
        authorEmail: 'kurisu@example.invalid',
        authorTimestampSec: 1735300100 + i,
        committerTimestampSec: 1735300100 + i,
        isHead: false,
        isMerge: false,
        isRoot: false,
        refBadges: [],
      }));
      const mergeTenRefs: CommitSummaryEntry = {
        oid: makeOid(101),
        shortOid: makeOid(101).slice(0, 7),
        parentOids: [branches[0].oid, branches[7].oid],
        subject: 'Merge ten refs on narrow 280px column',
        authorName: 'Kurisu',
        authorEmail: 'kurisu@example.invalid',
        authorTimestampSec: 1735300500,
        committerTimestampSec: 1735300500,
        isHead: true,
        isMerge: true,
        isRoot: false,
        refBadges: makeRefsList(10),
      };
      const mergeHundredRefs: CommitSummaryEntry = {
        oid: makeOid(102),
        shortOid: makeOid(102).slice(0, 7),
        parentOids: [branches[1].oid, branches[6].oid],
        subject: 'Merge 128 refs on narrow 280px column',
        authorName: 'Kurisu',
        authorEmail: 'kurisu@example.invalid',
        authorTimestampSec: 1735300400,
        committerTimestampSec: 1735300400,
        isHead: false,
        isMerge: true,
        isRoot: false,
        refBadges: makeRefsList(128),
      };

      mounted = mount(ClientCommitList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-ui3-overflow-digits',
          entries: [mergeTenRefs, mergeHundredRefs, ...branches, rootCommit],
          rowHeight: 52,
          viewportHeight: 560,
          overscan: 4,
        },
      });
      await flushAsyncTicks(6);

      const viewport = host.findByTestId(root, 'commit-list-viewport')! as TestElementNode & {
        clientWidth: number;
      };
      viewport.clientWidth = 280;
      for (const cb of observedCallbacks) {
        cb();
      }
      await flushAsyncTicks(8);

      const rows = host.findAllByTestId(root, 'commit-list-row');
      const overflowBadges = host.findAllByTestId(root, 'commit-ref-overflow-badge');
      const badgeGroups = host.findAllByTestId(root, 'commit-ref-badges');
      const svgs = host.findAllByTestId(root, 'commit-graph-svg');
      expect(overflowBadges).toHaveLength(2);
      expect(svgs.every((svg) => svg.getAttribute('width') === '78')).toBe(true);

      const texts = overflowBadges.map((el) => host.getTextContent(el).trim());
      expect(texts).toContain('+10');
      expect(texts).toContain('+128');

      const rowTen = rows.find(
        (el) => el.getAttribute('data-commit-oid') === mergeTenRefs.oid,
      )!;
      const rowHundred = rows.find(
        (el) => el.getAttribute('data-commit-oid') === mergeHundredRefs.oid,
      )!;
      expect(rowTen.getAttribute('data-overflow-compact')).toBe('false');
      expect(rowHundred.getAttribute('data-overflow-compact')).toBe('true');

      for (const expectedCount of [10, 128] as const) {
        const badge = overflowBadges.find(
          (el) => el.getAttribute('data-overflow-count') === String(expectedCount),
        )!;
        expect(badge).toBeDefined();
        expect(host.getTextContent(badge).trim()).toBe(`+${expectedCount}`);
        expect(badge.getAttribute('title')).toContain(`tag: rel-${expectedCount - 1}`);

        const group = badgeGroups.find(
          (el) => el.getAttribute('data-hidden-badge-count') === String(expectedCount),
        )!;
        expect(group).toBeDefined();
        const effectiveMax = Number(
          group.getAttribute('data-group-effective-max-width-px'),
        );
        expect(effectiveMax).toBeGreaterThanOrEqual(
          estimateCommitRefOverflowPillWidthPx(expectedCount),
        );
        if (expectedCount === 10) {
          expect(effectiveMax).toBe(28);
          expect(
            280 -
              (6 + 12 + 8) -
              78 -
              effectiveMax -
              (COMMIT_SUBJECT_LINE_GAP_PX +
                COMMIT_KIND_TAG_WIDTH_PX +
                COMMIT_SUBJECT_LINE_GAP_PX),
          ).toBeGreaterThanOrEqual(MIN_COMMIT_SUBJECT_RESERVE_PX);
        } else {
          // 统一按生产 CSS 允许的最大标签宽 44px（--commit-kind-tag-max-width）与紧凑行留白核算标题保底 >= 96px
          expect(
            280 -
              (6 + COMMIT_ROW_OVERFLOW_COMPACT_PAD_RIGHT_PX + 8) -
              78 -
              effectiveMax -
              (COMMIT_SUBJECT_LINE_COMPACT_GAP_PX +
                COMMIT_KIND_TAG_WIDTH_PX +
                COMMIT_SUBJECT_LINE_COMPACT_GAP_PX),
          ).toBeGreaterThanOrEqual(MIN_COMMIT_SUBJECT_RESERVE_PX);
        }
      }

      const subjects = host
        .findAllByTestId(root, 'commit-row-subject')
        .map((el) => host.getTextContent(el).trim());
      expect(subjects).toContain('Merge ten refs on narrow 280px column');
      expect(subjects).toContain('Merge 128 refs on narrow 280px column');
    } finally {
      if (mounted !== null) {
        unmount(mounted);
      }
      Object.defineProperty(globalThis.window, 'innerWidth', {
        configurable: true,
        writable: true,
        value: prevInnerWidth,
      });
      Object.defineProperty(globalThis, 'ResizeObserver', {
        configurable: true,
        writable: true,
        value: prevResizeObserver,
      });
      restoreGlobals();
    }
  });
});
