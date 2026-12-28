// Turret M1.1 真机优化第四轮收口确定性回归测试（覆盖第三轮复审 P1-01 与 P2-01～P2-05）：
// - P1-01：Push 在途外部切换分支/换头后，三方快照校验拒绝将旧分支拒推挂到新分支（广播先到两端新分支、响应先到、广播先到响应旧分支），
//          并精准清理残留旧绿色 Push 成功通知而不误清非同步业务通知，保留 Activity 原拒推结果，且阻止错误分支 Pull；
// - P2-01：刷新告警采用「快照实际接纳 + 引用树实际接纳」双确认清除，覆盖同版本手动恢复、版本推进但 refs 失败、旧请求被新请求取代；
// - P2-02：A -> B -> A（HEAD 与 OID 不变）切回后旧代次拒推记录立即失效，迟到成功/失败补偿回调均被当前选择代次拦断，跳过 refs 绝不记为成功；
// - P2-03：保留真实 ActivityController 终态保护，通过独立补偿刷新任务完整落盘成功、引用树失败与快照扫描失败最终输出；
// - P2-04：真实挂载完整 Toolbar + ShellViewBar + 真实冲突 files（触发 Branch dirty *），核验四合一父容器对齐（210px）、13 处嵌套间距整行 <= 1264px 与短仓名宽度预算；
// - P2-05：1280px 窗口、280px 中栏、Merge 提交（双泳道 40px / 四泳道 68px）下 CSS 实际 max-width 硬约束、仅展示 +N 与提交标题保底 >= 96px。

import fs from 'node:fs';
import path from 'node:path';
import { createRawSnippet } from 'svelte';
import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type CommandError,
  type RepoSnapshot,
} from '$lib/ipc';
import type { RefTreeSnapshot, SyncOperationResponse } from '$lib/ipc_m11';
import { createFocusStore } from '$stores/focus.svelte';
import { repoStore } from '$stores/repo.svelte';
import ShellViewBar from '../../src/app/ShellViewBar.svelte';
import { createRefsLoader } from '../../src/app/refs-loader';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import { createRepoSnapshotController } from '../../src/app/repo-snapshot-controller';
import { createShellViewState } from '../../src/app/shell-view-state.svelte';
import { createSnapshotSyncController } from '../../src/app/snapshot-sync-controller';
import { createSyncOperations } from '../../src/app/sync-operations';
import CommitListRow from '../../src/components/commit-list/CommitListRow.svelte';
import {
  COMMIT_KIND_TAG_WIDTH_PX,
  COMMIT_SUBJECT_LINE_GAP_PX,
  MIN_COMMIT_SUBJECT_RESERVE_PX,
  parseCommitRefBadges,
  partitionCommitRefBadges,
  resolveCommitRefBadgeGroupBudgetPx,
} from '../../src/components/commit-list/commit-list-refs';
import { createActivityController } from '../../src/components/toolbar/Activity.controller';
import Toolbar from '../../src/components/toolbar/Toolbar.svelte';
import {
  createStaticStyleEngine,
  findStaticNodeByClass,
  findStaticNodeByTestId,
  parseCssPx,
  parseSsrHtmlToStaticDomTree,
  readComputedFlexShrink,
} from './css-static-cascade';

const REPO_ROOT = path.resolve(import.meta.dirname, '../..');

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  const repoId = overrides.repoId ?? 'repo-r4-unit';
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

function makeRefs(
  repoId: string,
  stateVersion: number,
  branchName = 'main',
  headOid = '1111111111111111111111111111111111111111',
  options?: { dirty?: boolean; ahead?: number; behind?: number; diverged?: boolean },
): RefTreeSnapshot {
  return {
    repoId,
    stateVersion,
    headRef: `refs/heads/${branchName}`,
    headOid,
    dirty: options?.dirty ?? false,
    lastFetchTimestampMs: null,
    localBranches: [
      {
        kind: 'LocalBranch',
        fullName: `refs/heads/${branchName}`,
        shortName: branchName,
        targetOid: headOid,
        isHead: true,
        upstreamFullName: `refs/remotes/origin/${branchName}`,
        aheadBehind: {
          ahead: options?.ahead ?? 1,
          behind: options?.behind ?? 0,
          diverged: options?.diverged ?? false,
        },
        remoteName: 'origin',
      },
    ],
    remoteBranches: [
      {
        kind: 'RemoteBranch',
        fullName: `refs/remotes/origin/${branchName}`,
        shortName: `origin/${branchName}`,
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

function createSsrTestSnippet(html: string) {
  return createRawSnippet(() => ({
    render: () => html,
  }));
}

async function flushMicrotasks(rounds = 8): Promise<void> {
  for (let i = 0; i < rounds; i += 1) {
    await Promise.resolve();
  }
}

describe('Turret M1.1 第四轮精准收口回归（P1-01 / P2-01～P2-05）', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    repoStore.reset();
  });

  it('P1-01：Push 在途外部切分支后，无论广播先到（两端均新分支）、响应先到或响应仍旧分支，拒推绝不挂到新分支并精准清理旧绿色 Push 成功通知', async () => {
    const repoId = 'repo-p1-01-branch-switch';
    const oidMain = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
    const oidFeature = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';

    // 场景 A：核心反例 — 在 main 发起 Push -> 外部切到 feature -> 广播 feature v12 先到 -> 写后重扫 feature v11 拒推响应后到
    {
      repoStore.reset();
      const ui = createShellViewState();
      ui.isShellMounted = true;
      const repoOperationState = createRepoOperationState();
      const activityController = createActivityController();

      const snapMainV10 = makeSnapshot({
        repoId,
        stateVersion: 10,
        headBranch: 'main',
        headOid: oidMain,
      });
      const snapFeatureV11 = makeSnapshot({
        repoId,
        stateVersion: 11,
        headBranch: 'feature',
        headOid: oidFeature,
      });
      const snapFeatureV12 = makeSnapshot({
        repoId,
        stateVersion: 12,
        headBranch: 'feature',
        headOid: oidFeature,
      });
      let currentRefs = makeRefs(repoId, 10, 'main', oidMain);
      const gen = repoStore.selectRepo(repoId);
      expect(repoStore.applySnapshot(snapMainV10, { generation: gen })).toBe(true);

      let pushRound = 0;
      let pullCalls = 0;
      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command === IPC_COMMANDS.REPO_PULL) {
            pullCalls += 1;
            throw new Error('不应针对切换后的错误分支发起 Pull');
          }
          if (command !== IPC_COMMANDS.REPO_PUSH) {
            throw new Error(`未预期的 IPC 命令：${command}`);
          }
          const req = args?.request as { operationId: string };
          pushRound += 1;
          if (pushRound === 1) {
            return {
              operationId: req.operationId,
              snapshot: snapMainV10,
              refs: currentRefs,
              hasConflicts: false,
              rejectedNonFastForward: false,
              diagnosticOutput: 'To origin\n   000..aaa main -> main',
            } satisfies SyncOperationResponse as T;
          }
          // 在途外部切换至 feature，且广播快照 feature v12 抢先进入前端；随后返回写后重扫得到的 feature v11 拒推响应
          currentRefs = makeRefs(repoId, 12, 'feature', oidFeature);
          expect(repoStore.applySnapshot(snapFeatureV12, { generation: gen })).toBe(
            true,
          );
          return {
            operationId: req.operationId,
            snapshot: snapFeatureV11,
            refs: makeRefs(repoId, 11, 'feature', oidFeature),
            hasConflicts: false,
            rejectedNonFastForward: true,
            diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
          } satisfies SyncOperationResponse as T;
        },
      });

      const syncOps = createSyncOperations({
        activityController,
        sanitizeToolbarError: (err) => err,
        redactActivityText: (text) => text,
        isSameActiveRepoSession: (id, g) => ui.isSameActiveRepoSession(id, g),
        isAnyOperationBusy: () => false,
        getActiveRepoRefs: () => currentRefs,
        getActivePullStrategy: () => 'merge',
        repoOperationState,
        setNotice: (notice) => ui.setShellNotice(notice),
        clearSyncNoticeForSession: (params) => ui.clearSyncNoticeForSession(params),
        switchToWorkingCopyView: () => {},
        loadRefsForActiveRepo: async () => currentRefs,
        rescanRepoSnapshot: async () => repoStore.snapshot ?? snapFeatureV12,
        applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => {
          const applied = repoStore.applySnapshot(snapshot, {
            generation: capturedGen,
          });
          return { snapshotApplied: applied, refsApplied: applied };
        },
        cancelActiveSyncOperation: async () => true,
      });

      // 第 1 次 Push 成功，顶部留存绿色推送成功通知
      await syncOps.runSyncPush();
      expect(ui.activeShellNoticeMeta?.level).toBe('success');
      expect(ui.activeShellNoticeMeta?.origin?.operationKind).toBe('push');

      // 第 2 次 Push 在途换到 feature，且当前快照与响应快照均为 feature（核心反例）
      const resp = await syncOps.runSyncPush();
      expect(repoStore.snapshot?.headBranch).toBe('feature');
      expect(repoStore.snapshot?.stateVersion).toBe(12);
      expect(resp?.rejectedNonFastForward).toBe(false);
      // 严禁将原 main 的拒推挂到 feature
      expect(
        repoOperationState.getActiveNffEntry(
          repoStore.snapshot,
          repoStore.selectionGeneration,
        ),
      ).toBeNull();
      // 原有绿色 Push 成功通知必须已被清理
      expect(ui.activeShellNoticeMeta).toBeNull();
      // 点击快捷 Pull 也不得针对错误分支发起 Pull
      await syncOps.handleRequestPullAfterNff();
      expect(pullCalls).toBe(0);
      // Activity 仍完整保留原 main Push 的拒推失败记录
      const latestPushTask = activityController
        .getState()
        .tasks.find((task) => task.operationType === 'sync_push');
      expect(latestPushTask?.status).toBe('failed');
      const taskLogs = latestPushTask!.lines
        .map((line) => line.text)
        .join('\n');
      expect(taskLogs).toContain('非快进');
    }

    // 场景 B：响应先到 — 当前仍为 main v10，写后重扫响应先返回 feature v11 拒推
    {
      repoStore.reset();
      const ui = createShellViewState();
      ui.isShellMounted = true;
      const repoOperationState = createRepoOperationState();
      const activityController = createActivityController();
      const snapMainV10 = makeSnapshot({
        repoId,
        stateVersion: 10,
        headBranch: 'main',
        headOid: oidMain,
      });
      const snapFeatureV11 = makeSnapshot({
        repoId,
        stateVersion: 11,
        headBranch: 'feature',
        headOid: oidFeature,
      });
      const refsMain = makeRefs(repoId, 10, 'main', oidMain);
      const refsFeature = makeRefs(repoId, 11, 'feature', oidFeature);
      const gen = repoStore.selectRepo(repoId);
      expect(repoStore.applySnapshot(snapMainV10, { generation: gen })).toBe(true);

      let round = 0;
      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command !== IPC_COMMANDS.REPO_PUSH) {
            throw new Error(`未预期的 IPC 命令：${command}`);
          }
          const req = args?.request as { operationId: string };
          round += 1;
          if (round === 1) {
            return {
              operationId: req.operationId,
              snapshot: snapMainV10,
              refs: refsMain,
              hasConflicts: false,
              rejectedNonFastForward: false,
              diagnosticOutput: 'To origin\n   000..aaa main -> main',
            } satisfies SyncOperationResponse as T;
          }
          return {
            operationId: req.operationId,
            snapshot: snapFeatureV11,
            refs: refsFeature,
            hasConflicts: false,
            rejectedNonFastForward: true,
            diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
          } satisfies SyncOperationResponse as T;
        },
      });

      const syncOps = createSyncOperations({
        activityController,
        sanitizeToolbarError: (err) => err,
        redactActivityText: (text) => text,
        isSameActiveRepoSession: (id, g) => ui.isSameActiveRepoSession(id, g),
        isAnyOperationBusy: () => false,
        getActiveRepoRefs: () => refsMain,
        getActivePullStrategy: () => 'merge',
        repoOperationState,
        setNotice: (notice) => ui.setShellNotice(notice),
        clearSyncNoticeForSession: (params) => ui.clearSyncNoticeForSession(params),
        switchToWorkingCopyView: () => {},
        loadRefsForActiveRepo: async () => refsFeature,
        rescanRepoSnapshot: async () => snapFeatureV11,
        applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => {
          const applied = repoStore.applySnapshot(snapshot, {
            generation: capturedGen,
          });
          return { snapshotApplied: applied, refsApplied: applied };
        },
        cancelActiveSyncOperation: async () => true,
      });

      await syncOps.runSyncPush();
      expect(ui.activeShellNoticeMeta?.level).toBe('success');

      const resp = await syncOps.runSyncPush();
      expect(repoStore.snapshot?.headBranch).toBe('feature');
      expect(resp?.rejectedNonFastForward).toBe(false);
      expect(
        repoOperationState.getActiveNffEntry(
          repoStore.snapshot,
          repoStore.selectionGeneration,
        ),
      ).toBeNull();
      expect(ui.activeShellNoticeMeta).toBeNull();
    }

    // 场景 C：广播先到（当前为 feature v12，响应为旧 main v11），期间产生的非同步业务通知绝不被误清
    {
      repoStore.reset();
      const ui = createShellViewState();
      ui.isShellMounted = true;
      const repoOperationState = createRepoOperationState();
      const activityController = createActivityController();
      const snapMainV10 = makeSnapshot({
        repoId,
        stateVersion: 10,
        headBranch: 'main',
        headOid: oidMain,
      });
      const snapMainV11 = makeSnapshot({
        repoId,
        stateVersion: 11,
        headBranch: 'main',
        headOid: oidMain,
      });
      const snapFeatureV12 = makeSnapshot({
        repoId,
        stateVersion: 12,
        headBranch: 'feature',
        headOid: oidFeature,
      });
      const refsMain = makeRefs(repoId, 10, 'main', oidMain);
      const gen = repoStore.selectRepo(repoId);
      expect(repoStore.applySnapshot(snapMainV10, { generation: gen })).toBe(true);

      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command !== IPC_COMMANDS.REPO_PUSH) {
            throw new Error(`未预期的 IPC 命令：${command}`);
          }
          const req = args?.request as { operationId: string };
          expect(repoStore.applySnapshot(snapFeatureV12, { generation: gen })).toBe(
            true,
          );
          return {
            operationId: req.operationId,
            snapshot: snapMainV11,
            refs: refsMain,
            hasConflicts: false,
            rejectedNonFastForward: true,
            diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
          } satisfies SyncOperationResponse as T;
        },
      });

      const syncOps = createSyncOperations({
        activityController,
        sanitizeToolbarError: (err) => err,
        redactActivityText: (text) => text,
        isSameActiveRepoSession: (id, g) => ui.isSameActiveRepoSession(id, g),
        isAnyOperationBusy: () => false,
        getActiveRepoRefs: () => refsMain,
        getActivePullStrategy: () => 'merge',
        repoOperationState,
        setNotice: (notice) => ui.setShellNotice(notice),
        clearSyncNoticeForSession: (params) => ui.clearSyncNoticeForSession(params),
        switchToWorkingCopyView: () => {},
        loadRefsForActiveRepo: async () => refsMain,
        rescanRepoSnapshot: async () => snapFeatureV12,
        applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => {
          const applied = repoStore.applySnapshot(snapshot, {
            generation: capturedGen,
          });
          return { snapshotApplied: applied, refsApplied: applied };
        },
        cancelActiveSyncOperation: async () => true,
      });

      ui.setShellNotice({
        level: 'info',
        title: '单仓身份已更新',
        message: '非同步业务通知必须保留',
        nextStep: null,
      });
      const resp = await syncOps.runSyncPush();
      expect(resp?.rejectedNonFastForward).toBe(false);
      expect(
        repoOperationState.getActiveNffEntry(
          repoStore.snapshot,
          repoStore.selectionGeneration,
        ),
      ).toBeNull();
      expect(ui.activeShellNoticeMeta?.title).toBe('单仓身份已更新');
    }
  });

  it('P2-01：刷新告警由快照与引用树双确认决定（覆盖同版本手动恢复、版本推进但 refs 失败、旧请求被新请求取代）', async () => {
    const repoId = 'repo-p2-01-refresh-confirm';
    const oid = 'cccccccccccccccccccccccccccccccccccccccc';
    const snapV11 = makeSnapshot({ repoId, stateVersion: 11, headOid: oid });
    const snapV12 = makeSnapshot({ repoId, stateVersion: 12, headOid: oid });
    const refsV11 = makeRefs(repoId, 11, 'main', oid);
    const refsV12 = makeRefs(repoId, 12, 'main', oid);

    const ui = createShellViewState();
    ui.isShellMounted = true;
    const focusStore = createFocusStore();
    const repoOperationState = createRepoOperationState();
    const activityController = createActivityController();

    let nextRefreshSnapshot: RepoSnapshot = snapV11;
    let shouldRefreshThrow = false;
    type Deferred<T> = {
      promise: Promise<T>;
      resolve: (value: T) => void;
      reject: (err: unknown) => void;
    };
    const createDeferred = <T,>(): Deferred<T> => {
      let resolve!: (value: T) => void;
      let reject!: (err: unknown) => void;
      const promise = new Promise<T>((res, rej) => {
        resolve = res;
        reject = rej;
      });
      return { promise, resolve, reject };
    };

    let refsMode: 'ok_v11' | 'ok_v12' | 'fail' | 'queue' = 'fail';
    const deferredRefsQueue: Array<Deferred<RefTreeSnapshot>> = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          if (refsMode === 'fail') {
            throw {
              code: 'ExternalLock',
              message: '引用树加载失败（index.lock 占用）',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
          if (refsMode === 'queue') {
            const d = createDeferred<RefTreeSnapshot>();
            deferredRefsQueue.push(d);
            return (await d.promise) as T;
          }
          return (refsMode === 'ok_v12' ? refsV12 : refsV11) as T;
        }
        if (command === IPC_COMMANDS.REPO_PUSH) {
          const req = args?.request as { operationId: string };
          return {
            operationId: req.operationId,
            snapshot: repoStore.snapshot ?? snapV11,
            refs: refsV11,
            hasConflicts: false,
            rejectedNonFastForward: true,
            refreshFailed: true,
            refreshError: '后续引用树刷新失败（index.lock 占用）',
            diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
          } satisfies SyncOperationResponse as T;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const isSameSession = (id: string, g: number) =>
      ui.isSameActiveRepoSession(id, g);
    const refsLoader = createRefsLoader({
      isSameActiveRepoSession: isSameSession,
      getRepoRefs: () => ui.repoRefs,
      setRepoRefs: (r) => {
        ui.repoRefs = r;
      },
      bumpHistoryRefreshSeq: () => {
        ui.historyRefreshSeq += 1;
      },
      repoOperationState,
    });
    const snapshotSync = createSnapshotSyncController({
      focusStore,
      repoOperationState,
      getHasUpstream: () => true,
      getIsAnyOperationBusy: () => false,
      getSelectedFilePath: () => ui.selectedFilePath,
      setSelectedFilePath: (p) => {
        ui.selectedFilePath = p;
      },
      getDiffBasis: () => ui.diffBasis,
      setDiffBasis: (b) => {
        ui.diffBasis = b;
      },
      getLastAppliedRepoMeta: () => ui.lastAppliedRepoMeta,
      setLastAppliedRepoMeta: (m) => {
        ui.lastAppliedRepoMeta = m;
      },
      cancelVerticalDrag: () => {},
      resetRefsForRepoSwitch: refsLoader.resetRefsForRepoSwitch,
      bumpHistoryRefreshSeq: () => {
        ui.historyRefreshSeq += 1;
      },
      setHistoryRefName: (r) => {
        ui.historyRefName = r;
      },
      setSelectedCommitOid: (o) => {
        ui.selectedCommitOid = o;
      },
      resetBranchCreateDialogState: () => {},
      setBranchOpDialog: () => {},
      getActiveView: () => ui.activeView,
      setBookmarksSnapshot: () => {},
      setExternalBookmarksSnapshot: () => {},
      getExternalOpenWindowRegistry: () => ui.externalOpenWindowRegistry,
      setExternalOpenWindowRegistry: () => {},
      loadRefsForActiveRepo: refsLoader.loadRefsForActiveRepo,
      loadAndRestoreRepoLayout: async () => {},
    });
    const repoSnapshot = createRepoSnapshotController({
      activityController,
      repoOperationState,
      isSameActiveRepoSession: isSameSession,
      getRepoRefs: () => ui.repoRefs,
      acceptTransactionalRefs: refsLoader.acceptTransactionalRefs,
      syncStoresAfterSnapshotApplied: snapshotSync.syncStoresAfterSnapshotApplied,
      bumpHistoryRefreshSeq: () => {
        ui.historyRefreshSeq += 1;
      },
      getExternalOpenWindowRegistry: () => ui.externalOpenWindowRegistry,
      getWindowLabel: () => 'main',
      setNotice: (n) => ui.setShellNotice(n),
      getPendingManualRefresh: () => ui.pendingManualRefresh,
      setPendingManualRefresh: (n) => {
        ui.pendingManualRefresh = n;
      },
      loadRefsForActiveRepo: refsLoader.loadRefsForActiveRepo,
      nextOperationId: (prefix) => `${prefix}-${Date.now()}`,
      invokeRefreshRepoSnapshot: async () => {
        if (shouldRefreshThrow) {
          throw {
            code: 'ExternalLock',
            message: '快照扫描失败（index.lock 占用）',
            retryable: true,
            details: null,
          } satisfies CommandError;
        }
        return nextRefreshSnapshot;
      },
    });
    const syncOps = createSyncOperations({
      activityController,
      sanitizeToolbarError: (err) => err,
      redactActivityText: (text) => text,
      isSameActiveRepoSession: isSameSession,
      isAnyOperationBusy: () => false,
      getActiveRepoRefs: () => ui.repoRefs,
      getActivePullStrategy: () => 'merge',
      repoOperationState,
      setNotice: (n) => ui.setShellNotice(n),
      clearSyncNoticeForSession: (p) => ui.clearSyncNoticeForSession(p),
      switchToWorkingCopyView: () => {},
      loadRefsForActiveRepo: refsLoader.loadRefsForActiveRepo,
      loadRefsForActiveRepoWithStatus: refsLoader.loadRefsForActiveRepoWithStatus,
      rescanRepoSnapshot: repoSnapshot.rescanRepoSnapshot,
      applyTransactionalRepoAndRefs: repoSnapshot.applyTransactionalRepoAndRefs,
      cancelActiveSyncOperation: async () => true,
    });

    const gen = repoStore.selectRepo(repoId);
    expect(repoStore.applySnapshot(snapV11, { generation: gen })).toBe(true);
    snapshotSync.syncStoresAfterSnapshotApplied(snapV11, false, {
      skipRefsReload: true,
    });
    refsLoader.acceptTransactionalRefs(refsV11);

    // 1. 触发拒推且补偿刷新失败（refs 失败）-> 进入 failed 告警
    refsMode = 'fail';
    shouldRefreshThrow = false;
    nextRefreshSnapshot = snapV11;
    await syncOps.runSyncPush();
    await flushMicrotasks(10);

    let entry = repoOperationState.getActiveNffEntry(repoStore.snapshot, gen);
    expect(entry?.refreshFailed).toBe(true);
    expect(entry?.refreshStatus).toBe('failed');

    // 2. 同版本手动恢复：仓库内容未变（仍为 stateVersion = 11），手动刷新快照与 refs 均成功 -> 告警必须清除
    refsMode = 'ok_v11';
    const manualSnap = await repoSnapshot.handleRefreshRepo(repoId);
    expect(manualSnap?.stateVersion).toBe(11);
    repoSnapshot.handleIncomingSnapshot(manualSnap!);
    await flushMicrotasks(10);

    entry = repoOperationState.getActiveNffEntry(repoStore.snapshot, gen);
    expect(entry).not.toBeNull();
    expect(entry?.rejected).toBe(true);
    expect(entry?.refreshFailed).toBe(false);
    expect(entry?.refreshStatus).toBe('idle');

    // 3. 版本推进但引用树加载失败：再次拒推并失败后，普通编辑推进快照到 v12，但 repoListRefs 失败 -> 告警绝不得提前清除
    refsMode = 'fail';
    await syncOps.runSyncPush();
    await flushMicrotasks(10);
    expect(
      repoOperationState.getActiveNffEntry(repoStore.snapshot, gen)?.refreshStatus,
    ).toBe('failed');

    repoSnapshot.handleIncomingSnapshot(snapV12);
    await flushMicrotasks(10);
    expect(repoStore.snapshot?.stateVersion).toBe(12);
    entry = repoOperationState.getActiveNffEntry(repoStore.snapshot, gen);
    expect(entry?.refreshFailed).toBe(true);
    expect(entry?.refreshStatus).toBe('failed');

    // 4. 旧请求被新请求取代（superseded）：补偿刷新发起的 R1 被更新的手动刷新 R2 取代 -> R1 返回 null 不得误判失败，由 R2 成功清除告警
    refsMode = 'queue';
    nextRefreshSnapshot = snapV12;
    await syncOps.runSyncPush();
    await flushMicrotasks(6);
    expect(deferredRefsQueue).toHaveLength(1);
    const r1 = deferredRefsQueue[0];

    // 发起更新的 refs 加载请求 R2（取代 R1）
    const r2Promise = refsLoader.loadRefsForActiveRepoWithStatus(repoId, gen, {
      snapshotOverride: snapV12,
    });
    expect(deferredRefsQueue).toHaveLength(2);
    const r2 = deferredRefsQueue[1];

    // R1 先完成（被 R2 取代）：状态绝不得落为 failed
    r1.resolve(refsV12);
    await flushMicrotasks(8);
    entry = repoOperationState.getActiveNffEntry(repoStore.snapshot, gen);
    expect(entry?.refreshFailed).toBe(true);
    expect(entry?.refreshStatus).toBe('retrying');

    // 随后 R2 成功接纳 -> 双确认达成，告警清除为 idle
    r2.resolve(refsV12);
    const r2Result = await r2Promise;
    expect(r2Result.status).toBe('accepted');
    await flushMicrotasks(6);
    entry = repoOperationState.getActiveNffEntry(repoStore.snapshot, gen);
    expect(entry?.refreshFailed).toBe(false);
    expect(entry?.refreshStatus).toBe('idle');
  });

  it('P2-02：A -> B -> A 跨仓切回且 HEAD 与 OID 不变时，旧代次拒推记录立即失效且迟到成功/失败补偿回调均不得生效', async () => {
    const repoA = 'repo-p2-02-a';
    const repoB = 'repo-p2-02-b';
    const oidA = 'dddddddddddddddddddddddddddddddddddddddd';
    const oidB = 'eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee';
    const snapA = makeSnapshot({ repoId: repoA, stateVersion: 7, headOid: oidA });
    const snapB = makeSnapshot({ repoId: repoB, stateVersion: 3, headOid: oidB });
    const refsA = makeRefs(repoA, 7, 'main', oidA);

    for (const lateOutcome of ['success', 'failure'] as const) {
      repoStore.reset();
      const ui = createShellViewState();
      ui.isShellMounted = true;
      const repoOperationState = createRepoOperationState();
      const activityController = createActivityController();

      let resolveRescan: ((snap: RepoSnapshot) => void) | null = null;
      let rejectRescan: ((err: unknown) => void) | null = null;
      let loadRefsCalledAfterSwitch = 0;

      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command !== IPC_COMMANDS.REPO_PUSH) {
            throw new Error(`未预期的 IPC 命令：${command}`);
          }
          const req = args?.request as { operationId: string };
          return {
            operationId: req.operationId,
            snapshot: snapA,
            refs: refsA,
            hasConflicts: false,
            rejectedNonFastForward: true,
            refreshFailed: true,
            refreshError: '后续引用树刷新失败（mock-lock）',
            diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
          } satisfies SyncOperationResponse as T;
        },
      });

      const syncOps = createSyncOperations({
        activityController,
        sanitizeToolbarError: (err) => err,
        redactActivityText: (text) => text,
        isSameActiveRepoSession: (id, g) => ui.isSameActiveRepoSession(id, g),
        isAnyOperationBusy: () => false,
        getActiveRepoRefs: () => refsA,
        getActivePullStrategy: () => 'merge',
        repoOperationState,
        setNotice: (n) => ui.setShellNotice(n),
        clearSyncNoticeForSession: (p) => ui.clearSyncNoticeForSession(p),
        switchToWorkingCopyView: () => {},
        loadRefsForActiveRepo: async () => {
          loadRefsCalledAfterSwitch += 1;
          return refsA;
        },
        rescanRepoSnapshot: async () =>
          await new Promise<RepoSnapshot>((resolve, reject) => {
            resolveRescan = resolve;
            rejectRescan = reject;
          }),
        applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => {
          const applied = repoStore.applySnapshot(snapshot, {
            generation: capturedGen,
          });
          return { snapshotApplied: applied, refsApplied: applied };
        },
        cancelActiveSyncOperation: async () => true,
      });

      // 1. 仓库 A（gen1）发生拒推，补偿刷新挂起在途
      const genA1 = repoStore.selectRepo(repoA);
      expect(repoStore.applySnapshot(snapA, { generation: genA1 })).toBe(true);
      await syncOps.runSyncPush();
      expect(
        repoOperationState.getActiveNffEntry(repoStore.snapshot, genA1),
      ).not.toBeNull();

      // 2. 切到 B（gen2），再切回 A（gen3，分支与 OID 与 gen1 完全相同）
      const genB = repoStore.selectRepo(repoB);
      expect(repoStore.applySnapshot(snapB, { generation: genB })).toBe(true);
      const genA2 = repoStore.selectRepo(repoA);
      expect(genA2).toBeGreaterThan(genA1);
      expect(repoStore.snapshot?.headBranch).toBe('main');
      expect(repoStore.snapshot?.headOid).toBe(oidA);

      // 切回 A 后因选择代次已递增，旧代次拒推记录必须立即失效
      expect(
        repoOperationState.getActiveNffEntry(
          repoStore.snapshot,
          repoStore.selectionGeneration,
        ),
      ).toBeNull();
      // 直接拿旧代次调用 updateRepoNonFastForwardRefreshState 也必须被当前选择代次拒绝
      expect(
        repoOperationState.updateRepoNonFastForwardRefreshState(
          repoA,
          { expectedSelectionGeneration: genA1 },
          { refreshFailed: false, refreshError: null, refreshStatus: 'idle' },
        ),
      ).toBe(false);

      // 3. 放行旧代次迟到补偿回调（成功与失败两条路径）
      if (lateOutcome === 'success') {
        resolveRescan!(snapA);
      } else {
        rejectRescan!({
          code: 'ExternalLock',
          message: '迟到的旧代次补偿扫描失败',
          retryable: true,
          details: null,
        } satisfies CommandError);
      }
      await flushMicrotasks(10);

      // 跳过引用加载绝不记作成功，且旧代次回调绝不复活或改写 A 的拒推状态
      expect(loadRefsCalledAfterSwitch).toBe(0);
      expect(
        repoOperationState.getActiveNffEntry(
          repoStore.snapshot,
          repoStore.selectionGeneration,
        ),
      ).toBeNull();
      const refreshTask = activityController
        .getState()
        .tasks.find((t) => t.operationType === 'sync_compensating_refresh');
      expect(refreshTask?.status).toBe('cancelled');
    }
  });

  it('P2-03：保留 ActivityController 终态保护，并通过独立补偿刷新任务完整落盘成功、引用树失败与扫描失败最终输出', async () => {
    const repoId = 'repo-p2-03-activity';
    const snap = makeSnapshot({ repoId, stateVersion: 9 });
    const refs = makeRefs(repoId, 9);

    for (const scenario of ['success', 'refs_failed', 'rescan_failed'] as const) {
      repoStore.reset();
      const ui = createShellViewState();
      ui.isShellMounted = true;
      const repoOperationState = createRepoOperationState();
      const activityController = createActivityController();
      const gen = repoStore.selectRepo(repoId);
      expect(repoStore.applySnapshot(snap, { generation: gen })).toBe(true);

      let releaseRescan: (() => void) | null = null;
      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command !== IPC_COMMANDS.REPO_PUSH) {
            throw new Error(`未预期的 IPC 命令：${command}`);
          }
          const req = args?.request as { operationId: string };
          return {
            operationId: req.operationId,
            snapshot: snap,
            refs,
            hasConflicts: false,
            rejectedNonFastForward: true,
            refreshFailed: true,
            refreshError: '后续引用树刷新失败（index.lock 占用）',
            diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
          } satisfies SyncOperationResponse as T;
        },
      });

      const syncOps = createSyncOperations({
        activityController,
        sanitizeToolbarError: (err) => err,
        redactActivityText: (text) => text,
        isSameActiveRepoSession: (id, g) => ui.isSameActiveRepoSession(id, g),
        isAnyOperationBusy: () => false,
        getActiveRepoRefs: () => refs,
        getActivePullStrategy: () => 'merge',
        repoOperationState,
        setNotice: (n) => ui.setShellNotice(n),
        clearSyncNoticeForSession: (p) => ui.clearSyncNoticeForSession(p),
        switchToWorkingCopyView: () => {},
        loadRefsForActiveRepo: async () =>
          scenario === 'refs_failed' ? null : refs,
        loadRefsForActiveRepoWithStatus: async () =>
          scenario === 'refs_failed'
            ? { status: 'failed', refs: null }
            : { status: 'accepted', refs },
        rescanRepoSnapshot: async () =>
          await new Promise<RepoSnapshot>((resolve, reject) => {
            releaseRescan = () => {
              if (scenario === 'rescan_failed') {
                reject({
                  code: 'ExternalLock',
                  message: '外部锁占用导致扫描再次失败',
                  retryable: true,
                  details: null,
                } satisfies CommandError);
              } else {
                resolve(snap);
              }
            };
          }),
        applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => {
          const applied = repoStore.applySnapshot(snapshot, {
            generation: capturedGen,
          });
          return { snapshotApplied: applied, refsApplied: applied };
        },
        cancelActiveSyncOperation: async () => true,
      });

      await syncOps.runSyncPush();

      // 1. 保留现有 Activity 终态保护：原 Push 任务已进入 failed 终态，绝不允许再向其追加输出
      const pushTask = activityController
        .getState()
        .tasks.find((t) => t.operationType === 'sync_push')!;
      expect(pushTask.status).toBe('failed');
      expect(
        activityController.appendOutput(pushTask.taskId, {
          stream: 'stdout',
          text: '终态后追加必须被拒绝',
        }),
      ).toBe(false);

      // 2. 独立补偿刷新任务在放行前处于 running，放行后准确写入最终成功或失败输出并进入终态
      const refreshTaskBefore = activityController
        .getState()
        .tasks.find((t) => t.operationType === 'sync_compensating_refresh')!;
      expect(refreshTaskBefore).toBeDefined();
      expect(refreshTaskBefore.status).toBe('running');

      releaseRescan!();
      await flushMicrotasks(10);

      const refreshTaskAfter = activityController.getTask(
        refreshTaskBefore.taskId,
      )!;
      const refreshLogs = refreshTaskAfter.lines
        .map((line) => line.text)
        .join('\n');

      if (scenario === 'success') {
        expect(refreshTaskAfter.status).toBe('completed');
        expect(refreshLogs).toContain('补偿刷新仓库状态已完成');
      } else if (scenario === 'refs_failed') {
        expect(refreshTaskAfter.status).toBe('failed');
        expect(refreshTaskAfter.errorSummary).toContain('补偿刷新引用树再次失败');
        expect(refreshLogs).toContain('补偿刷新引用树再次失败');
      } else {
        expect(refreshTaskAfter.status).toBe('failed');
        expect(refreshTaskAfter.errorSummary).toContain('补偿扫描仓库状态再次失败');
        expect(refreshLogs).toContain('补偿扫描仓库状态再次失败');
      }
    }
  });

  it('P2-04：真实挂载完整 Toolbar + ShellViewBar + 冲突文件列表（触发 Branch dirty *）核验 1280px 整行预算 <= 1264px', () => {
    const longBranch = 'feature/team-platform/very-long-branch-name-merging-2026';
    const conflictPaths = ['src/a.ts', 'src/b.ts', 'src/c.ts', 'src/d.ts'];
    const snap = makeSnapshot({
      repoId: 'repo-p2-04-full-toolbar',
      worktreePath: '/tmp/enterprise-monorepo-super-long-repository-name',
      headBranch: longBranch,
      operationKind: 'Merging',
      conflictCount: conflictPaths.length,
      conflictedPaths: conflictPaths,
      files: conflictPaths.map((filePath) => ({
        repoPath: filePath,
        displayPath: filePath,
        oldPath: null,
        indexStatus: 'Conflicted' as const,
        worktreeStatus: 'Conflicted' as const,
        isConflicted: true,
      })),
    });
    const refs = makeRefs(snap.repoId, snap.stateVersion, longBranch, snap.headOid!, {
      dirty: true,
      ahead: 87654321,
      behind: 12345678,
      diverged: true,
    });

    const embeddedHistoryNavHtml = render(ShellViewBar, {
      props: {
        embedded: true,
        activeView: 'history',
        hasRepo: true,
        amendActive: false,
        activeHistoryRefLabel: longBranch,
        onSwitchWorkingCopy: () => {},
        onSwitchHistory: () => {},
        onSwitchBookmarks: () => {},
      },
    }).body;

    const fullToolbarHtml = render(Toolbar, {
      props: {
        snapshot: snap,
        refs,
        upstreamStatus: 'configured',
        platform: 'macos',
        pullStrategy: 'merge',
        enableM11cControls: true,
        bindNativeMenu: false,
        activitySummary: {
          hasRunning: false,
          runningCount: 0,
          hasFailure: false,
          failedCount: 0,
          hasConflict: true,
          conflictCount: 4,
          activeTitle: null,
        },
        viewNavigation: createSsrTestSnippet(embeddedHistoryNavHtml),
      },
    }).body;

    const rootNode = { tag: 'html', children: [] };
    parseSsrHtmlToStaticDomTree(fullToolbarHtml, {
      parent: rootNode,
      defaultScope: 'Toolbar',
      scopeRules: [
        {
          componentScope: 'ToolbarRepoSummary',
          match: ({ classes }) => classes.includes('toolbar-repo-summary'),
        },
        {
          componentScope: 'ShellViewBar',
          match: ({ classes }) => classes.includes('shell-view-bar'),
        },
        {
          componentScope: 'ToolbarActionGroup',
          match: ({ classes }) => classes.includes('toolbar-action-group'),
        },
        {
          componentScope: 'Branch',
          match: ({ classes }) => classes.includes('toolbar-branch-root'),
        },
        {
          componentScope: 'Sync',
          match: ({ classes }) => classes.includes('toolbar-sync-root'),
        },
        {
          componentScope: 'SyncTrackingSummary',
          match: ({ classes }) => classes.includes('sync-tracking-summary'),
        },
        {
          componentScope: 'SyncPullSplitButton',
          match: ({ classes }) => classes.includes('sync-pull-split'),
        },
        {
          componentScope: 'Push',
          match: ({ classes }) => classes.includes('toolbar-push-root'),
        },
        {
          componentScope: 'ToolbarActivityToggle',
          match: ({ classes }) => classes.includes('toolbar-activity-area'),
        },
      ],
    });

    const loadSrc = (rel: string) =>
      fs.readFileSync(path.join(REPO_ROOT, rel), 'utf8');
    const engine1280 = createStaticStyleEngine(
      [
        { source: loadSrc('src/app.css') },
        { source: loadSrc('src/components/toolbar/Toolbar.svelte'), componentScope: 'Toolbar' },
        {
          source: loadSrc('src/components/toolbar/ToolbarRepoSummary.svelte'),
          componentScope: 'ToolbarRepoSummary',
        },
        { source: loadSrc('src/app/ShellViewBar.svelte'), componentScope: 'ShellViewBar' },
        {
          source: loadSrc('src/components/toolbar/ToolbarActionGroup.svelte'),
          componentScope: 'ToolbarActionGroup',
        },
        { source: loadSrc('src/components/toolbar/Branch.svelte'), componentScope: 'Branch' },
        { source: loadSrc('src/components/toolbar/Sync.svelte'), componentScope: 'Sync' },
        {
          source: loadSrc('src/components/toolbar/SyncTrackingSummary.svelte'),
          componentScope: 'SyncTrackingSummary',
        },
        {
          source: loadSrc('src/components/toolbar/SyncPullSplitButton.svelte'),
          componentScope: 'SyncPullSplitButton',
        },
        { source: loadSrc('src/components/toolbar/Push.svelte'), componentScope: 'Push' },
        {
          source: loadSrc('src/components/toolbar/ToolbarActivityToggle.svelte'),
          componentScope: 'ToolbarActivityToggle',
        },
      ],
      { viewportWidth: 1280, colorScheme: 'light' },
    );

    const headerNode = findStaticNodeByTestId(rootNode, 'toolbar-root')!;
    const summaryNode = findStaticNodeByTestId(headerNode, 'toolbar-repo-summary')!;
    const dirtyIndicatorNode = findStaticNodeByTestId(
      headerNode,
      'toolbar-branch-dirty-indicator',
    )!;
    const branchIconNode = findStaticNodeByClass(headerNode, 'branch-trigger-icon')!;
    const summaryIconNode = findStaticNodeByClass(summaryNode, 'summary-icon')!;
    const headNode = findStaticNodeByTestId(summaryNode, 'toolbar-head-badge')!;
    const headIconNode = findStaticNodeByClass(headNode, 'badge-icon')!;
    const headPrefixNode = findStaticNodeByClass(headNode, 'badge-prefix')!;

    // 真实冲突仓必然渲染不可收缩的 Branch dirty *，且 1280px 隐藏左侧装饰图标与重复前缀为有效文字腾空间
    expect(dirtyIndicatorNode).not.toBeNull();
    expect(readComputedFlexShrink(engine1280.computeStyle(dirtyIndicatorNode))).toBe(0);
    expect(engine1280.computeStyle(branchIconNode).get('display')).toBe('none');
    expect(engine1280.computeStyle(summaryIconNode).get('display')).toBe('none');
    expect(engine1280.computeStyle(headIconNode).get('display')).toBe('none');
    expect(engine1280.computeStyle(headPrefixNode).get('display')).toBe('none');

    // 从真实挂载树直接读取容器间距与最小宽度并逐项累加验证 <= 1264px
    const headerStyle = engine1280.computeStyle(headerNode);
    const summaryStyle = engine1280.computeStyle(summaryNode);
    const viewBarStyle = engine1280.computeStyle(
      findStaticNodeByTestId(headerNode, 'shell-view-bar')!,
    );
    const actionGroupStyle = engine1280.computeStyle(
      findStaticNodeByClass(headerNode, 'toolbar-action-group')!,
    );
    const m11cStyle = engine1280.computeStyle(
      findStaticNodeByTestId(headerNode, 'toolbar-m11c-controls')!,
    );
    const syncRootStyle = engine1280.computeStyle(
      findStaticNodeByTestId(headerNode, 'toolbar-sync-root')!,
    );
    const syncControlsStyle = engine1280.computeStyle(
      findStaticNodeByClass(headerNode, 'sync-controls')!,
    );

    const padX = parseCssPx(headerStyle.variables.get('--toolbar-pad-x'))!;
    const headerGap = parseCssPx(headerStyle.get('column-gap'))!;
    const viewBarGap = parseCssPx(viewBarStyle.get('gap'))!;
    const actionGroupGap = parseCssPx(actionGroupStyle.get('gap'))!;
    const m11cGap = parseCssPx(m11cStyle.get('gap'))!;
    const syncRootGap = parseCssPx(syncRootStyle.get('gap'))!;
    const syncControlsGap = parseCssPx(syncControlsStyle.get('gap'))!;

    const summaryStatusMinWidth = parseCssPx(
      summaryStyle.variables.get('--toolbar-summary-status-min-width'),
    )!;
    expect(summaryStyle.get('min-width')).toContain(`${summaryStatusMinWidth}px`);
    const branchLabelMin = parseCssPx(
      headerStyle.variables.get('--toolbar-branch-label-min-width'),
    )!;
    const pillMin = parseCssPx(
      headerStyle.variables.get('--toolbar-pill-min-width'),
    )!;
    const refPillNode = findStaticNodeByTestId(headerNode, 'history-active-ref-pill')!;
    const refMetaNode = findStaticNodeByClass(headerNode, 'shell-view-meta')!;
    const refPillStyle = engine1280.computeStyle(refPillNode);
    const refMetaStyle = engine1280.computeStyle(refMetaNode);
    // P2-04：断言生产样式真实消费 var(--toolbar-pill-min-width)，消除只声明不消费的未绑定预算假设
    expect(loadSrc('src/app/ShellViewBar.svelte')).toContain(
      'var(--toolbar-pill-min-width)',
    );
    expect(refMetaStyle.get('min-width')).toContain(`${pillMin}px`);
    expect(refMetaStyle.get('overflow')).toBe('hidden');
    expect(refPillStyle.get('min-width')).toContain(`${pillMin}px`);
    expect(refPillStyle.get('text-overflow')).toBe('ellipsis');
    const trackingCompactMax = parseCssPx(
      headerStyle.variables.get('--toolbar-tracking-compact-max-width'),
    )!;

    // 真实冲突脏态 Branch 最小宽（已隐藏 .branch-trigger-icon）：border/pad(14) + label(32) + gap(4) + *(8) + gap(4) + caret(12) = 74px
    const branchDirtyMinWidth = 14 + branchLabelMin + 4 + 8 + 4 + 12;
    const totalFullToolbarBudgetPx =
      summaryStatusMinWidth +
      headerGap * 5 + // 顶层 6 个子项之间的 5 处间距
      1 + // divider 1
      (226 + viewBarGap + pillMin) + // ShellViewBar（tabs + gap + Ref 胶囊）
      1 + // divider 2
      (58 + // Open Repo + Refresh 图标态
        actionGroupGap * 2 + // btn-cluster / m11c-controls / Stash 之间的 2 处间距
        branchDirtyMinWidth +
        1 + // sub-divider
        (trackingCompactMax + syncRootGap + 60 + syncControlsGap + 110) + // Sync（含 Fetch/Pull 内部间距）
        100 + // Push ↑999+
        m11cGap * 3 + // Branch / sub-divider / Sync / Push 之间的 3 处间距
        46) + // Stash
      114; // Activity + 冲突徽章

    const availableWidth1280 = 1280 - padX * 2;
    expect(availableWidth1280).toBe(1264);
    expect(totalFullToolbarBudgetPx).toBeLessThanOrEqual(availableWidth1280);
  });

  it('P2-05：1280px 窗口、280px 中栏、Merge 提交下 CSS 实际绑定组宽预算，单枚超长与多枚徽章均确保标题真正保住 >= 96px', () => {
    const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
    const rowSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/commit-list/CommitListRow.svelte'),
      'utf8',
    );
    const engine1280 = createStaticStyleEngine(
      [
        { source: appCss },
        { source: rowSrc, componentScope: 'CommitListRow' },
      ],
      { viewportWidth: 1280, colorScheme: 'light' },
    );

    // 1. 复审报告核心反例：1280px 窗口、280px 中栏、双泳道图列 40px、Merge 提交、单枚超长徽章
    const subjectLineWidth2Lane = 280 - 6 - 12 - 40 - 8; // 214px
    const mergeBudget2Lane = resolveCommitRefBadgeGroupBudgetPx({
      availableRowWidthPx: 280,
      windowWidthPx: 1280,
      graphColumnWidthPx: 40,
      hasKindTag: true,
    });
    expect(mergeBudget2Lane.groupBudgetPx).toBe(66);

    const singleLongMergeHtml = render(CommitListRow, {
      props: {
        entry: {
          oid: '5555555555555555555555555555555555555555',
          shortOid: '5555555',
          parentOids: [
            '4444444444444444444444444444444444444444',
            '3333333333333333333333333333333333333333',
          ],
          subject: 'Merge pull request #128 from platform/long-branch-subject-check',
          authorName: 'Kurisu',
          authorEmail: 'kurisu@example.invalid',
          authorTimestampSec: 1735300000,
          committerTimestampSec: 1735300000,
          isHead: false,
          isMerge: true,
          isRoot: false,
          refBadges: ['feature/super-long-branch-name-that-previously-stole-subject-space'],
        },
        virtualIndex: 0,
        top: 0,
        size: 52,
        activeSelectedOid: null,
        refs: null,
        graphMaxLanes: 2,
        availableRowWidth: 280,
        windowWidth: 1280,
        onMouseDown: () => {},
        onActivate: () => {},
        onListKeyDown: () => {},
      },
    }).body;

    const singleRoot = { tag: 'html', children: [] };
    parseSsrHtmlToStaticDomTree(singleLongMergeHtml, {
      parent: singleRoot,
      defaultScope: 'CommitListRow',
    });
    const singleGroupNode = findStaticNodeByTestId(
      singleRoot,
      'commit-ref-badges',
    )!;
    const singleGroupStyle = engine1280.computeStyle(singleGroupNode);
    const singleInlineStyle = singleGroupNode.attributes?.style ?? '';

    // 必须真正把 66px 写入 CSS max-width（而非仅写 data-group-budget-px 且 CSS 仍停留在 58% ≈ 124px）
    expect(singleGroupStyle.get('max-width')).toContain('min(');
    expect(singleInlineStyle).toContain('--commit-ref-group-budget-px: 66px');
    expect(singleInlineStyle).toContain(
      'max-width: min(var(--commit-ref-group-max-width), 66px)',
    );
    const cssPctCapPx = Math.floor(subjectLineWidth2Lane * 0.58);
    const actualCssMaxWidthPx = Math.min(cssPctCapPx, mergeBudget2Lane.groupBudgetPx);
    expect(actualCssMaxWidthPx).toBe(66);
    const remainingSubjectWidth2Lane =
      subjectLineWidth2Lane -
      actualCssMaxWidthPx -
      COMMIT_SUBJECT_LINE_GAP_PX -
      COMMIT_KIND_TAG_WIDTH_PX -
      COMMIT_SUBJECT_LINE_GAP_PX;
    expect(remainingSubjectWidth2Lane).toBeGreaterThanOrEqual(
      MIN_COMMIT_SUBJECT_RESERVE_PX,
    );

    // 2. 1280px / 280px / 双泳道 / Merge 提交 + 多枚徽章：极窄空间下允许仅展示 +N，标题保底 >= 96px
    const multiBadges = parseCommitRefBadges([
      'HEAD -> main',
      'origin/main',
      'tag: v2.0.0',
    ]);
    const multiPartition = partitionCommitRefBadges(multiBadges, {
      availableGroupWidthPx: mergeBudget2Lane.groupBudgetPx,
      maxBadgeWidthPx: mergeBudget2Lane.maxBadgeWidthPx,
    });
    expect(multiPartition.visible).toHaveLength(0);
    expect(multiPartition.hidden).toHaveLength(3);
    expect(multiPartition.overflowTitle).toContain('HEAD -> main');
    expect(multiPartition.overflowTitle).toContain('origin/main');
    expect(multiPartition.overflowTitle).toContain('tag: v2.0.0');

    // 3. 1280px / 280px / 四泳道图列 68px / Merge 提交 + 单枚超长徽章：极窄预算 38px，折叠为 +1 且标题仍保底 >= 96px
    const subjectLineWidth4Lane = 280 - 6 - 12 - 68 - 8; // 186px
    const mergeBudget4Lane = resolveCommitRefBadgeGroupBudgetPx({
      availableRowWidthPx: 280,
      windowWidthPx: 1280,
      graphColumnWidthPx: 68,
      hasKindTag: true,
    });
    expect(mergeBudget4Lane.groupBudgetPx).toBe(38);
    const singleLong4LanePartition = partitionCommitRefBadges(
      parseCommitRefBadges(['feature/super-long-4lane-merge-branch']),
      {
        availableGroupWidthPx: mergeBudget4Lane.groupBudgetPx,
        maxBadgeWidthPx: mergeBudget4Lane.maxBadgeWidthPx,
      },
    );
    expect(singleLong4LanePartition.visible).toHaveLength(0);
    expect(singleLong4LanePartition.hidden).toHaveLength(1);
    expect(singleLong4LanePartition.overflowTitle).toContain(
      'feature/super-long-4lane-merge-branch',
    );
    const remainingSubjectWidth4Lane =
      subjectLineWidth4Lane -
      mergeBudget4Lane.groupBudgetPx -
      COMMIT_SUBJECT_LINE_GAP_PX -
      COMMIT_KIND_TAG_WIDTH_PX -
      COMMIT_SUBJECT_LINE_GAP_PX;
    expect(remainingSubjectWidth4Lane).toBeGreaterThanOrEqual(
      MIN_COMMIT_SUBJECT_RESERVE_PX,
    );
  });
});
