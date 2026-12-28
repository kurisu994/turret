// Turret M1.1 真机优化第五轮精准收口确定性回归测试（覆盖第四轮独立复审 P2-01～P2-05、P2-07）：
// - P2-01：补偿扫描显式以 repoStore.applySnapshot() 实际接纳结果裁决，覆盖路径 A（S1 被 S2 取代同版本未接纳不得登记确认/清告警）
//          与路径 B（S2 手动刷新清除告警后，S1 迟到扫描失败或引用树失败绝不得重新激活告警）以及正常接纳清除路径；
// - P2-02：旧选择代次补偿回调在 syncRepoSnapshot() 之前退出，旧代次返回更高版本冲突快照绝不修改 Activity 冲突计数与缓存，且取消旧任务不加载引用树；
// - P2-03：未实际调度补偿刷新（在途换分支/换头、切仓或 A→B→A 换代次）时，Activity 绝不出现「正在尝试补偿刷新」「已触发补偿刷新」，真实调度时保留原有文案与独立任务终态；
// - P2-04：完整工具栏常规短仓名（repo-main）+ 长 Ref 胶囊真实消费 CSS 变量验证（var(--toolbar-pill-min-width) 与常规摘要保底宽度）；
// - P2-05：History 八泳道 + 280px 中栏 + Merge 提交 + 多引用下，提交图列宽协调收紧且无裁切、CSS 真实绑定、提交标题保底 >= 96px，且双/四泳道与宽中栏零回退；
// - P2-07：点击「先 Pull 整合」在前置校验失败（上游 unknown）、引用树过期或仓库忙碌提前返回时完整保留拒推与刷新告警，真正发起 Pull 后按既有语义清理。

import fs from 'node:fs';
import path from 'node:path';
import { createRawSnippet } from 'svelte';
import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import {
  IPC_COMMANDS,
  emitLocalIpcEvent,
  setIpcTransportAdapter,
  type CommandError,
  type RepoSnapshot,
} from '$lib/ipc';
import type {
  CommitSummaryEntry,
  RefTreeSnapshot,
  SyncOperationResponse,
} from '$lib/ipc_m11';
import { createFocusStore } from '$stores/focus.svelte';
import { repoStore } from '$stores/repo.svelte';
import ShellViewBar from '../../src/app/ShellViewBar.svelte';
import { createRefsLoader } from '../../src/app/refs-loader';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import { createRepoSnapshotController } from '../../src/app/repo-snapshot-controller';
import { createShellViewState } from '../../src/app/shell-view-state.svelte';
import { attachShellIpcSubscriptions } from '../../src/app/shell-ipc-subscriptions';
import { createSnapshotSyncController } from '../../src/app/snapshot-sync-controller';
import { createSyncOperations } from '../../src/app/sync-operations';
import CommitListRow from '../../src/components/commit-list/CommitListRow.svelte';
import {
  COMMIT_GRAPH_MAX_COLUMN_WIDTH,
  COMMIT_GRAPH_MAX_NODE_OUTER_RADIUS,
  COMMIT_GRAPH_MIN_LANE_SPACING,
  computeCommitGraphGeometry,
  computeCommitGraphLayout,
  getCommitGraphLaneX,
  resolveEffectiveCommitGraphMaxColumnWidth,
} from '../../src/components/commit-list/commit-graph-layout';
import {
  COMMIT_KIND_TAG_WIDTH_PX,
  COMMIT_ROW_OVERFLOW_COMPACT_PAD_RIGHT_PX,
  COMMIT_SUBJECT_LINE_COMPACT_GAP_PX,
  COMMIT_SUBJECT_LINE_GAP_PX,
  MIN_COMMIT_SUBJECT_RESERVE_PX,
  estimateCommitRefOverflowPillWidthPx,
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
  const repoId = overrides.repoId ?? 'repo-r5-unit';
  return {
    repoId,
    worktreePath: overrides.worktreePath ?? `/tmp/${repoId}`,
    gitDirPath: overrides.gitDirPath ?? `/tmp/${repoId}/.git`,
    stateVersion: 11,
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
  options?: { upstream?: string | null; dirty?: boolean },
): RefTreeSnapshot {
  const upstreamFullName =
    options?.upstream === undefined
      ? `refs/remotes/origin/${branchName}`
      : options.upstream;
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
        upstreamFullName,
        aheadBehind: upstreamFullName
          ? { ahead: 1, behind: 1, diverged: true }
          : null,
        remoteName: upstreamFullName ? 'origin' : null,
      },
    ],
    remoteBranches: upstreamFullName
      ? [
          {
            kind: 'RemoteBranch',
            fullName: upstreamFullName,
            shortName: upstreamFullName.replace(/^refs\/remotes\//, ''),
            targetOid: headOid,
            isHead: false,
            upstreamFullName: null,
            aheadBehind: null,
            remoteName: 'origin',
          },
        ]
      : [],
    tags: [],
  };
}

function createSsrTestSnippet(html: string) {
  return createRawSnippet(() => ({
    render: () => html,
  }));
}

async function flushMicrotasks(rounds = 12): Promise<void> {
  for (let i = 0; i < rounds; i += 1) {
    await Promise.resolve();
  }
}

describe('Turret M1.1 第五轮精准收口回归（P2-01～P2-05 / P2-07）', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    repoStore.reset();
  });

  it('P2-01 路径 A：补偿扫描 S1 被手动刷新 S2 取代且同版本未被 store 接纳时，绝不登记快照确认也不得清除告警，待 S2 接纳后正常清除', async () => {
    const repoId = 'repo-r5-p2-01-path-a';
    const snapV11 = makeSnapshot({ repoId, stateVersion: 11 });
    const refsV11 = makeRefs(repoId, 11);

    const ui = createShellViewState();
    ui.isShellMounted = true;
    const focusStore = createFocusStore();
    const repoOperationState = createRepoOperationState();
    const activityController = createActivityController();
    const isSameSession = (id: string, gen: number) =>
      ui.isSameActiveRepoSession(id, gen);

    const pendingRescans: Array<{
      resolve: (snap: RepoSnapshot) => void;
      reject: (err: unknown) => void;
    }> = [];
    const pendingRefs: Array<{
      resolve: (refs: RefTreeSnapshot) => void;
      reject: (err: unknown) => void;
    }> = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.REPO_PUSH) {
          const req = args?.request as { operationId: string };
          return {
            operationId: req.operationId,
            snapshot: snapV11,
            refs: refsV11,
            hasConflicts: false,
            rejectedNonFastForward: true,
            refreshFailed: true,
            refreshError: '后续引用树刷新失败（mock-lock）',
            diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
          } satisfies SyncOperationResponse as T;
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return (await new Promise<RefTreeSnapshot>((resolve, reject) => {
            pendingRefs.push({ resolve, reject });
          })) as T;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const refsLoader = createRefsLoader({
      isSameActiveRepoSession: isSameSession,
      getRepoRefs: () => ui.repoRefs,
      setRepoRefs: (refs) => {
        ui.repoRefs = refs;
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
      resetBranchCreateDialogState: () => ui.resetBranchCreateDialogState(),
      setBranchOpDialog: (d) => {
        ui.branchOpDialog = d;
      },
      getActiveView: () => ui.activeView,
      setActiveView: (v) => {
        ui.activeView = v;
      },
      setBookmarksSnapshot: () => {},
      setExternalBookmarksSnapshot: () => {},
      getExternalOpenWindowRegistry: () => ui.externalOpenWindowRegistry,
      setExternalOpenWindowRegistry: (next) => {
        ui.externalOpenWindowRegistry = next;
      },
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
      invokeRefreshRepoSnapshot: async () =>
        await new Promise<RepoSnapshot>((resolve, reject) => {
          pendingRescans.push({ resolve, reject });
        }),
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
      rescanRepoSnapshotWithStatus: repoSnapshot.rescanRepoSnapshotWithStatus,
      applyTransactionalRepoAndRefs: repoSnapshot.applyTransactionalRepoAndRefs,
      cancelActiveSyncOperation: async () => true,
    });

    const gen = repoStore.selectRepo(repoId);
    expect(repoStore.applySnapshot(snapV11, { generation: gen })).toBe(true);
    snapshotSync.syncStoresAfterSnapshotApplied(snapV11, false, {
      skipRefsReload: true,
    });
    refsLoader.acceptTransactionalRefs(refsV11);

    // 1. Push 非快进拒推且刷新失败 -> 补偿扫描 S1 启动（拿到 token1）
    await syncOps.runSyncPush();
    await flushMicrotasks(4);
    expect(pendingRescans).toHaveLength(1);
    const s1 = pendingRescans[0];

    // 2. 用户发起手动刷新 S2（token2 取代 token1，且推进刷新尝试序号）
    const s2Promise = repoSnapshot.handleRefreshRepo(repoId);
    expect(pendingRescans).toHaveLength(2);
    const s2 = pendingRescans[1];

    // 3. S1 先返回相同版本 v11 -> store 因 token1 已被取代而拒绝应用，S1 绝不得登记快照确认或发起引用加载
    s1.resolve(snapV11);
    await flushMicrotasks(8);
    expect(pendingRefs).toHaveLength(0);
    let entry = repoOperationState.getActiveNffEntry(repoStore.snapshot, gen);
    expect(entry?.refreshFailed).toBe(true);
    expect(entry?.confirmedSnapshotStateVersion).toBeNull();

    // 即使此时独立触发一次引用树加载成功，因快照尚未被接纳（confirmedSnapshotStateVersion === null），告警仍不得清除
    const strayRefsPromise = refsLoader.loadRefsForActiveRepoWithStatus(
      repoId,
      gen,
      { snapshotOverride: snapV11 },
    );
    expect(pendingRefs).toHaveLength(1);
    pendingRefs[0].resolve(refsV11);
    const strayRefsRes = await strayRefsPromise;
    expect(strayRefsRes.status).toBe('accepted');
    entry = repoOperationState.getActiveNffEntry(repoStore.snapshot, gen);
    expect(entry?.refreshFailed).toBe(true);

    // 4. S2 最终完成且被 handleIncomingSnapshot 真正接纳，并由 S2 的引用树加载完成双确认 -> 告警正常清除
    s2.resolve(snapV11);
    const s2Snap = await s2Promise;
    expect(s2Snap?.stateVersion).toBe(11);
    repoSnapshot.handleIncomingSnapshot(s2Snap!);
    await flushMicrotasks(4);
    expect(pendingRefs).toHaveLength(2);
    pendingRefs[1].resolve(refsV11);
    await flushMicrotasks(8);

    entry = repoOperationState.getActiveNffEntry(repoStore.snapshot, gen);
    expect(entry).not.toBeNull();
    expect(entry?.rejected).toBe(true);
    expect(entry?.refreshFailed).toBe(false);
    expect(entry?.refreshStatus).toBe('idle');
  });

  it('P2-01 路径 B 与正常路径：S2 手动刷新清除告警后 S1 迟到扫描失败或引用失败绝不得重新激活告警；正常接纳路径告警正常清除', async () => {
    const repoId = 'repo-r5-p2-01-path-b';
    const snapV11 = makeSnapshot({ repoId, stateVersion: 11 });
    const refsV11 = makeRefs(repoId, 11);

    for (const mode of [
      'late_rescan_error',
      'late_refs_error',
      'normal_recovery',
    ] as const) {
      repoStore.reset();
      const ui = createShellViewState();
      ui.isShellMounted = true;
      const focusStore = createFocusStore();
      const repoOperationState = createRepoOperationState();
      const activityController = createActivityController();
      const isSameSession = (id: string, gen: number) =>
        ui.isSameActiveRepoSession(id, gen);

      const pendingRescans: Array<{
        resolve: (snap: RepoSnapshot) => void;
        reject: (err: unknown) => void;
      }> = [];
      const pendingRefs: Array<{
        resolve: (refs: RefTreeSnapshot) => void;
        reject: (err: unknown) => void;
      }> = [];

      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command === IPC_COMMANDS.REPO_PUSH) {
            const req = args?.request as { operationId: string };
            return {
              operationId: req.operationId,
              snapshot: snapV11,
              refs: refsV11,
              hasConflicts: false,
              rejectedNonFastForward: true,
              refreshFailed: true,
              refreshError: '写后引用树刷新超时（mock-timeout）',
              diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
            } satisfies SyncOperationResponse as T;
          }
          if (command === IPC_COMMANDS.REPO_LIST_REFS) {
            return (await new Promise<RefTreeSnapshot>((resolve, reject) => {
              pendingRefs.push({ resolve, reject });
            })) as T;
          }
          throw new Error(`未预期的 IPC 命令：${command}`);
        },
      });

      const refsLoader = createRefsLoader({
        isSameActiveRepoSession: isSameSession,
        getRepoRefs: () => ui.repoRefs,
        setRepoRefs: (refs) => {
          ui.repoRefs = refs;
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
        resetBranchCreateDialogState: () => ui.resetBranchCreateDialogState(),
        setBranchOpDialog: (d) => {
          ui.branchOpDialog = d;
        },
        getActiveView: () => ui.activeView,
        setActiveView: (v) => {
          ui.activeView = v;
        },
        setBookmarksSnapshot: () => {},
        setExternalBookmarksSnapshot: () => {},
        getExternalOpenWindowRegistry: () => ui.externalOpenWindowRegistry,
        setExternalOpenWindowRegistry: (next) => {
          ui.externalOpenWindowRegistry = next;
        },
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
        invokeRefreshRepoSnapshot: async () =>
          await new Promise<RepoSnapshot>((resolve, reject) => {
            pendingRescans.push({ resolve, reject });
          }),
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
        rescanRepoSnapshotWithStatus: repoSnapshot.rescanRepoSnapshotWithStatus,
        applyTransactionalRepoAndRefs: repoSnapshot.applyTransactionalRepoAndRefs,
        cancelActiveSyncOperation: async () => true,
      });

      const gen = repoStore.selectRepo(repoId);
      expect(repoStore.applySnapshot(snapV11, { generation: gen })).toBe(true);
      snapshotSync.syncStoresAfterSnapshotApplied(snapV11, false, {
        skipRefsReload: true,
      });
      refsLoader.acceptTransactionalRefs(refsV11);

      await syncOps.runSyncPush();
      await flushMicrotasks(4);
      expect(pendingRescans).toHaveLength(1);

      if (mode === 'normal_recovery') {
        // 正常路径：S1 扫描真正被接纳 + 真实引用加载器成功接纳 -> 告警清除、保留拒推且 Activity 准确记录成功终态（绝不误报被接管）
        pendingRescans[0].resolve(snapV11);
        await flushMicrotasks(6);
        expect(pendingRefs).toHaveLength(1);
        pendingRefs[0].resolve(refsV11);
        await flushMicrotasks(8);

        const recovered = repoOperationState.getActiveNffEntry(
          repoStore.snapshot,
          gen,
        );
        expect(recovered).not.toBeNull();
        expect(recovered?.rejected).toBe(true);
        expect(recovered?.refreshFailed).toBe(false);
        expect(recovered?.refreshStatus).toBe('idle');

        const refreshTask = activityController
          .getState()
          .tasks.find((t) => t.operationType === 'sync_compensating_refresh');
        expect(refreshTask).toBeDefined();
        expect(refreshTask?.status).toBe('completed');
        expect(refreshTask?.exitCode).toBe(0);
        const refreshOutput = refreshTask!.lines.map((l) => l.text).join('\n');
        expect(refreshOutput).toContain('补偿刷新仓库状态已完成。');
        expect(refreshOutput).toContain('补偿刷新仓库状态已完成 (state v11)');
        expect(refreshOutput).not.toContain('接管');
        expect(refreshOutput).not.toContain('取代');
        expect(refreshOutput).not.toContain('其他刷新请求');
        continue;
      }

      if (mode === 'late_rescan_error') {
        // 路径 B1：S1 扫描挂起 -> S2 手动刷新成功清除告警 -> S1 迟到抛扫描错误 -> 绝不得重新激活告警
        const s2Promise = repoSnapshot.handleRefreshRepo(repoId);
        expect(pendingRescans).toHaveLength(2);
        pendingRescans[1].resolve(snapV11);
        const s2Snap = await s2Promise;
        repoSnapshot.handleIncomingSnapshot(s2Snap!);
        await flushMicrotasks(4);
        expect(pendingRefs).toHaveLength(1);
        pendingRefs[0].resolve(refsV11);
        await flushMicrotasks(8);

        expect(
          repoOperationState.getActiveNffEntry(repoStore.snapshot, gen)
            ?.refreshFailed,
        ).toBe(false);

        pendingRescans[0].reject({
          code: 'ExternalLock',
          message: 'S1 迟到扫描失败（index.lock）',
          retryable: true,
          details: null,
        } satisfies CommandError);
        await flushMicrotasks(8);

        const afterLateFail = repoOperationState.getActiveNffEntry(
          repoStore.snapshot,
          gen,
        );
        expect(afterLateFail).not.toBeNull();
        expect(afterLateFail?.rejected).toBe(true);
        expect(afterLateFail?.refreshFailed).toBe(false);
        expect(afterLateFail?.refreshStatus).toBe('idle');
        continue;
      }

      // 路径 B2：S1 扫描返回但 refs R1 挂起 -> S2 手动刷新完成并清除告警 -> R1 迟到抛错 -> 绝不得重新激活告警
      pendingRescans[0].resolve(snapV11);
      await flushMicrotasks(6);
      expect(pendingRefs).toHaveLength(1);
      const r1 = pendingRefs[0];

      const s2Promise = repoSnapshot.handleRefreshRepo(repoId);
      expect(pendingRescans).toHaveLength(2);
      pendingRescans[1].resolve(snapV11);
      const s2Snap = await s2Promise;
      repoSnapshot.handleIncomingSnapshot(s2Snap!);
      await flushMicrotasks(4);
      expect(pendingRefs).toHaveLength(2);
      pendingRefs[1].resolve(refsV11);
      await flushMicrotasks(8);

      expect(
        repoOperationState.getActiveNffEntry(repoStore.snapshot, gen)
          ?.refreshFailed,
      ).toBe(false);

      r1.reject({
        code: 'GitCliFailed',
        message: 'S1 迟到引用树加载失败',
        retryable: true,
        details: null,
      } satisfies CommandError);
      await flushMicrotasks(8);

      const afterLateRefsFail = repoOperationState.getActiveNffEntry(
        repoStore.snapshot,
        gen,
      );
      expect(afterLateRefsFail).not.toBeNull();
      expect(afterLateRefsFail?.rejected).toBe(true);
      expect(afterLateRefsFail?.refreshFailed).toBe(false);
      expect(afterLateRefsFail?.refreshStatus).toBe('idle');
    }
  });

  it('P2-02：A -> B -> A 切回后旧代次补偿扫描返回更高版本冲突快照，绝不修改 Activity 冲突计数与冲突状态，并取消旧任务且不加载引用树', async () => {
    const repoA = 'repo-r5-p2-02-a';
    const repoB = 'repo-r5-p2-02-b';
    const oidA = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
    const oidB = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';

    const snapACleanV7 = makeSnapshot({
      repoId: repoA,
      stateVersion: 7,
      headOid: oidA,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const snapAConflictV8 = makeSnapshot({
      repoId: repoA,
      stateVersion: 8,
      headOid: oidA,
      operationKind: 'Merging',
      conflictCount: 2,
      conflictedPaths: ['src/conflict-1.ts', 'src/conflict-2.ts'],
    });
    const snapB = makeSnapshot({
      repoId: repoB,
      stateVersion: 3,
      headOid: oidB,
    });
    const refsA = makeRefs(repoA, 7, 'main', oidA);

    const ui = createShellViewState();
    ui.isShellMounted = true;
    const repoOperationState = createRepoOperationState();
    const activityController = createActivityController({ activeRepoId: repoA });

    let resolveRescan: ((snap: RepoSnapshot) => void) | null = null;
    let loadRefsCalls = 0;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command !== IPC_COMMANDS.REPO_PUSH) {
          throw new Error(`未预期的 IPC 命令：${command}`);
        }
        const req = args?.request as { operationId: string };
        return {
          operationId: req.operationId,
          snapshot: snapACleanV7,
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
      isSameActiveRepoSession: (id, gen) => ui.isSameActiveRepoSession(id, gen),
      isAnyOperationBusy: () => false,
      getActiveRepoRefs: () => refsA,
      getActivePullStrategy: () => 'merge',
      repoOperationState,
      setNotice: (n) => ui.setShellNotice(n),
      clearSyncNoticeForSession: (p) => ui.clearSyncNoticeForSession(p),
      switchToWorkingCopyView: () => {},
      loadRefsForActiveRepo: async () => {
        loadRefsCalls += 1;
        return refsA;
      },
      rescanRepoSnapshot: async () =>
        await new Promise<RepoSnapshot>((resolve) => {
          resolveRescan = resolve;
        }),
      applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => {
        const applied = repoStore.applySnapshot(snapshot, {
          generation: capturedGen,
        });
        return { snapshotApplied: applied, refsApplied: applied };
      },
      cancelActiveSyncOperation: async () => true,
    });

    // 1. 仓 A（gen1）持有 v7 干净快照，触发拒推并启动补偿扫描
    const genA1 = repoStore.selectRepo(repoA);
    expect(repoStore.applySnapshot(snapACleanV7, { generation: genA1 })).toBe(true);
    activityController.syncRepoSnapshot?.(snapACleanV7, { setActive: true });
    await syncOps.runSyncPush();
    expect(resolveRescan).not.toBeNull();

    // 2. 切到仓 B（gen2），再切回仓 A（gen3），当前代次仍保持 v7 干净状态
    const genB = repoStore.selectRepo(repoB);
    expect(repoStore.applySnapshot(snapB, { generation: genB })).toBe(true);
    activityController.syncRepoSnapshot?.(snapB, { setActive: true });

    const genA2 = repoStore.selectRepo(repoA);
    expect(genA2).toBeGreaterThan(genA1);
    activityController.syncRepoSnapshot?.(snapACleanV7, { setActive: true });
    expect(activityController.getState().summary.conflictCount).toBe(0);
    expect(activityController.getState().summary.hasConflict).toBe(false);

    // 3. 旧代次（gen1）补偿扫描迟到返回更高版本 v8 冲突快照
    resolveRescan!(snapAConflictV8);
    await flushMicrotasks(12);

    // 断言 Activity 冲突计数、冲突状态与版本水位完全未被旧代次污染，旧补偿任务已取消且未继续加载引用树
    const activityState = activityController.getState();
    expect(activityState.summary.conflictCount).toBe(0);
    expect(activityState.summary.hasConflict).toBe(false);
    expect(activityState.summary.hasPendingContinue ?? false).toBe(false);
    expect(activityController.isRepoSnapshotStale?.(snapACleanV7)).toBe(false);
    expect(loadRefsCalls).toBe(0);

    const refreshTask = activityState.tasks.find(
      (t) => t.operationType === 'sync_compensating_refresh',
    );
    expect(refreshTask?.status).toBe('cancelled');
  });

  it('P2-03：refreshFailed=true 时仅在真实调度补偿刷新时写入已触发/正在尝试文案，在途换分支与切仓（含 A->B->A）未调度时如实记录跳过补偿', async () => {
    const repoA = 'repo-r5-p2-03-a';
    const repoB = 'repo-r5-p2-03-b';
    const oidMain = '1111111111111111111111111111111111111111';
    const oidFeature = '2222222222222222222222222222222222222222';
    const snapMain = makeSnapshot({
      repoId: repoA,
      stateVersion: 10,
      headBranch: 'main',
      headOid: oidMain,
    });
    const snapFeature = makeSnapshot({
      repoId: repoA,
      stateVersion: 11,
      headBranch: 'feature',
      headOid: oidFeature,
    });
    const snapB = makeSnapshot({
      repoId: repoB,
      stateVersion: 4,
      headBranch: 'main',
      headOid: '3333333333333333333333333333333333333333',
    });
    const refsMain = makeRefs(repoA, 10, 'main', oidMain);
    const refsFeature = makeRefs(repoA, 11, 'feature', oidFeature);

    for (const scenario of [
      'head_changed',
      'switched_to_b',
      'switched_a_b_a',
      'scheduled_normally',
    ] as const) {
      repoStore.reset();
      const ui = createShellViewState();
      ui.isShellMounted = true;
      const repoOperationState = createRepoOperationState();
      const activityController = createActivityController({ activeRepoId: repoA });

      const genA1 = repoStore.selectRepo(repoA);
      expect(repoStore.applySnapshot(snapMain, { generation: genA1 })).toBe(true);

      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command !== IPC_COMMANDS.REPO_PUSH) {
            throw new Error(`未预期的 IPC 命令：${command}`);
          }
          const req = args?.request as { operationId: string };
          if (scenario === 'head_changed') {
            expect(
              repoStore.applySnapshot(snapFeature, { generation: genA1 }),
            ).toBe(true);
            return {
              operationId: req.operationId,
              snapshot: snapFeature,
              refs: refsFeature,
              hasConflicts: false,
              rejectedNonFastForward: true,
              refreshFailed: true,
              refreshError: '后续引用树刷新失败（mock-lock）',
              diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
            } satisfies SyncOperationResponse as T;
          }
          if (scenario === 'switched_to_b') {
            const genB = repoStore.selectRepo(repoB);
            expect(repoStore.applySnapshot(snapB, { generation: genB })).toBe(true);
          } else if (scenario === 'switched_a_b_a') {
            const genB = repoStore.selectRepo(repoB);
            expect(repoStore.applySnapshot(snapB, { generation: genB })).toBe(true);
            const genA2 = repoStore.selectRepo(repoA);
            expect(genA2).toBeGreaterThan(genA1);
          }
          return {
            operationId: req.operationId,
            snapshot: snapMain,
            refs: refsMain,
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
        isSameActiveRepoSession: (id, gen) => ui.isSameActiveRepoSession(id, gen),
        isAnyOperationBusy: () => false,
        getActiveRepoRefs: () => refsMain,
        getActivePullStrategy: () => 'merge',
        repoOperationState,
        setNotice: (n) => ui.setShellNotice(n),
        clearSyncNoticeForSession: (p) => ui.clearSyncNoticeForSession(p),
        switchToWorkingCopyView: () => {},
        loadRefsForActiveRepo: async () => refsMain,
        loadRefsForActiveRepoWithStatus: async () => ({
          status: 'accepted',
          refs: refsMain,
        }),
        rescanRepoSnapshot: async () => snapMain,
        applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => {
          const applied = repoStore.applySnapshot(snapshot, {
            generation: capturedGen,
          });
          return { snapshotApplied: applied, refsApplied: applied };
        },
        cancelActiveSyncOperation: async () => true,
      });

      await syncOps.runSyncPush();
      await flushMicrotasks(10);

      const tasks = activityController.getState().tasks;
      const pushTask = tasks.find((t) => t.operationType === 'sync_push')!;
      const refreshTask = tasks.find(
        (t) => t.operationType === 'sync_compensating_refresh',
      );
      const pushFullText = [
        pushTask.errorSummary ?? '',
        ...pushTask.lines.map((line) => line.text),
      ].join('\n');

      if (scenario === 'scheduled_normally') {
        expect(refreshTask).toBeDefined();
        expect(refreshTask?.status).toBe('completed');
        expect(pushFullText).toContain('已触发补偿刷新');
      } else {
        expect(refreshTask).toBeUndefined();
        expect(pushFullText).not.toContain('已触发补偿刷新');
        expect(pushFullText).not.toContain('正在尝试补偿刷新');
        expect(pushFullText).toContain('已跳过补偿刷新');
      }
    }
  });

  it('P2-07：点击「先 Pull 整合」在预检失败（上游 unknown）、引用树过期或仓库忙碌时保留拒推与刷新告警，真正发起 Pull 后再清理', async () => {
    const repoId = 'repo-r5-p2-07-pull-nff';
    const snapV11 = makeSnapshot({ repoId, stateVersion: 11 });
    const refsStaleV10 = makeRefs(repoId, 10);
    const refsFreshV11 = makeRefs(repoId, 11);

    const ui = createShellViewState();
    ui.isShellMounted = true;
    const repoOperationState = createRepoOperationState();
    const activityController = createActivityController({ activeRepoId: repoId });

    let activeRefs: RefTreeSnapshot | null = null;
    let externalBusy = false;
    let pullInvocations = 0;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.REPO_PULL) {
          pullInvocations += 1;
          const req = args?.request as { operationId: string };
          return {
            operationId: req.operationId,
            snapshot: makeSnapshot({ repoId, stateVersion: 12 }),
            refs: makeRefs(repoId, 12),
            hasConflicts: false,
            rejectedNonFastForward: false,
            diagnosticOutput: 'Updating 111..222\nFast-forward',
          } satisfies SyncOperationResponse as T;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const syncOps = createSyncOperations({
      activityController,
      sanitizeToolbarError: (err) => err,
      redactActivityText: (text) => text,
      isSameActiveRepoSession: (id, gen) => ui.isSameActiveRepoSession(id, gen),
      isAnyOperationBusy: () => externalBusy,
      getActiveRepoRefs: () => activeRefs,
      getActivePullStrategy: () => 'merge',
      repoOperationState,
      setNotice: (n) => ui.setShellNotice(n),
      clearSyncNoticeForSession: (p) => ui.clearSyncNoticeForSession(p),
      switchToWorkingCopyView: () => {},
      loadRefsForActiveRepo: async () => activeRefs,
      rescanRepoSnapshot: async () => repoStore.snapshot ?? snapV11,
      applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => {
        const applied = repoStore.applySnapshot(snapshot, {
          generation: capturedGen,
        });
        return { snapshotApplied: applied, refsApplied: applied };
      },
      cancelActiveSyncOperation: async () => true,
    });

    const gen = repoStore.selectRepo(repoId);
    expect(repoStore.applySnapshot(snapV11, { generation: gen })).toBe(true);

    // 预置带有刷新失败告警的非快进拒推记录
    repoOperationState.setRepoNonFastForwardState(
      repoId,
      true,
      '! [rejected] main -> main (non-fast-forward)',
      {
        operationId: 'sync-push-nff-07',
        selectionGeneration: gen,
        worktreePath: snapV11.worktreePath,
        gitDirPath: snapV11.gitDirPath,
        headKind: snapV11.headKind,
        branchName: snapV11.headBranch,
        headOid: snapV11.headOid,
        refreshFailed: true,
        refreshError: '补偿刷新引用树再次失败',
        refreshStatus: 'failed',
      },
    );

    // 1. 预检失败（上游 unknown：activeRefs === null）-> Pull 未发起，拒推与刷新告警完整保留
    activeRefs = null;
    await syncOps.handleRequestPullAfterNff();
    expect(pullInvocations).toBe(0);
    let currentNff = repoOperationState.getActiveNffEntry(repoStore.snapshot, gen);
    expect(currentNff?.rejected).toBe(true);
    expect(currentNff?.refreshFailed).toBe(true);
    expect(currentNff?.refreshStatus).toBe('failed');

    // 2. 引用树过期（快照 v11、引用树停留在 v10 -> 上游 unknown）-> Pull 未发起，告警完整保留
    activeRefs = refsStaleV10;
    await syncOps.handleRequestPullAfterNff();
    expect(pullInvocations).toBe(0);
    currentNff = repoOperationState.getActiveNffEntry(repoStore.snapshot, gen);
    expect(currentNff?.rejected).toBe(true);
    expect(currentNff?.refreshFailed).toBe(true);
    expect(currentNff?.refreshStatus).toBe('failed');

    // 3. 仓库忙碌（外部忙态或按仓在途写操作）-> Pull 未发起，告警完整保留
    activeRefs = refsFreshV11;
    externalBusy = true;
    await syncOps.handleRequestPullAfterNff();
    expect(pullInvocations).toBe(0);
    currentNff = repoOperationState.getActiveNffEntry(repoStore.snapshot, gen);
    expect(currentNff?.rejected).toBe(true);
    expect(currentNff?.refreshFailed).toBe(true);
    expect(currentNff?.refreshStatus).toBe('failed');

    externalBusy = false;
    repoOperationState.setInFlightWriteOp(repoId, 'write-busy-1');
    await syncOps.handleRequestPullAfterNff();
    expect(pullInvocations).toBe(0);
    expect(
      repoOperationState.getActiveNffEntry(repoStore.snapshot, gen)?.refreshStatus,
    ).toBe('failed');
    repoOperationState.clearInFlightWriteOp(repoId, 'write-busy-1');

    // 4. 刷新一致且仓库空闲后点击「先 Pull 整合」-> 真正发起 Pull 并清理拒推与告警
    await syncOps.handleRequestPullAfterNff();
    expect(pullInvocations).toBe(1);
    expect(
      repoOperationState.getActiveNffEntry(repoStore.snapshot, gen),
    ).toBeNull();
  });

  it('P2-04：完整工具栏常规短仓名（repo-main）+ 长 Ref 胶囊真实消费 CSS 下限变量并满足 1280px 整行预算 <= 1264px', () => {
    const loadSrc = (relPath: string) =>
      fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');
    const shellViewBarSrc = loadSrc('src/app/ShellViewBar.svelte');
    const repoSummarySrc = loadSrc(
      'src/components/toolbar/ToolbarRepoSummary.svelte',
    );

    // 强制断言生产样式真实消费目标 CSS 变量，杜绝只声明不消费
    expect(shellViewBarSrc).toContain('var(--toolbar-pill-min-width)');
    expect(repoSummarySrc).toContain('var(--toolbar-summary-normal-min-width)');
    expect(repoSummarySrc).toContain('var(--toolbar-normal-repo-min-width)');
    expect(repoSummarySrc).toContain('var(--toolbar-normal-head-min-width)');

    const longRef = 'feature/platform/long-ref-name-toolbar-budget-r5-check';
    const snap = makeSnapshot({
      repoId: 'repo-main',
      worktreePath: '/tmp/repo-main',
      gitDirPath: '/tmp/repo-main/.git',
      headBranch: 'main',
    });
    const navHtml = render(ShellViewBar, {
      props: {
        embedded: true,
        activeView: 'history',
        hasRepo: true,
        amendActive: false,
        activeHistoryRefLabel: longRef,
        onSwitchWorkingCopy: () => {},
        onSwitchHistory: () => {},
        onSwitchBookmarks: () => {},
      },
    }).body;
    const toolbarHtml = render(Toolbar, {
      props: {
        snapshot: snap,
        refs: makeRefs('repo-main', 11, 'main'),
        enableM11cControls: true,
        upstreamStatus: 'configured',
        pullStrategy: 'merge',
        bindNativeMenu: false,
        onOpenQuickly: () => {},
        viewNavigation: createSsrTestSnippet(navHtml),
      },
    }).body;

    expect(toolbarHtml).toContain('data-has-status-badges="false"');
    expect(toolbarHtml).toContain('repo-main');

    const rootNode = { tag: 'html', children: [] };
    parseSsrHtmlToStaticDomTree(toolbarHtml, {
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

    const engine1280 = createStaticStyleEngine(
      [
        { source: loadSrc('src/app.css') },
        { source: loadSrc('src/components/toolbar/Toolbar.svelte'), componentScope: 'Toolbar' },
        { source: repoSummarySrc, componentScope: 'ToolbarRepoSummary' },
        { source: shellViewBarSrc, componentScope: 'ShellViewBar' },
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
    const switcherNode = findStaticNodeByTestId(summaryNode, 'toolbar-repo-switcher')!;
    const headNode = findStaticNodeByTestId(summaryNode, 'toolbar-head-badge')!;
    const refMetaNode = findStaticNodeByClass(headerNode, 'shell-view-meta')!;
    const refPillNode = findStaticNodeByTestId(headerNode, 'history-active-ref-pill')!;

    const headerStyle = engine1280.computeStyle(headerNode);
    const summaryStyle = engine1280.computeStyle(summaryNode);
    const switcherStyle = engine1280.computeStyle(switcherNode);
    const headStyle = engine1280.computeStyle(headNode);
    const refMetaStyle = engine1280.computeStyle(refMetaNode);
    const refPillStyle = engine1280.computeStyle(refPillNode);

    const padX = parseCssPx(headerStyle.variables.get('--toolbar-pad-x'))!;
    const groupGap = parseCssPx(headerStyle.variables.get('--toolbar-group-gap'))!;
    const headerGap = parseCssPx(headerStyle.get('column-gap'))!;
    const pillMin = parseCssPx(headerStyle.variables.get('--toolbar-pill-min-width'))!;
    const normalSummaryMin = parseCssPx(
      summaryStyle.variables.get('--toolbar-summary-normal-min-width'),
    )!;
    const normalRepoMin = parseCssPx(
      switcherStyle.variables.get('--toolbar-normal-repo-min-width'),
    )!;
    const normalHeadMin = parseCssPx(
      headStyle.variables.get('--toolbar-normal-head-min-width'),
    )!;
    const branchLabelMin = parseCssPx(
      headerStyle.variables.get('--toolbar-branch-label-min-width'),
    )!;
    const trackingCompactMax = parseCssPx(
      headerStyle.variables.get('--toolbar-tracking-compact-max-width'),
    )!;

    // 真实 CSS 计算属性绑定校验
    expect(refMetaStyle.get('min-width')).toContain(`${pillMin}px`);
    expect(refMetaStyle.get('overflow')).toBe('hidden');
    expect(refPillStyle.get('min-width')).toContain(`${pillMin}px`);
    expect(summaryStyle.get('min-width')).toContain(`${normalSummaryMin}px`);
    expect(switcherStyle.get('min-width')).toContain(`${normalRepoMin}px`);
    expect(headStyle.get('min-width')).toContain(`${normalHeadMin}px`);
    expect(normalRepoMin + groupGap + normalHeadMin).toBe(normalSummaryMin);
    expect(normalRepoMin).toBeGreaterThanOrEqual(116);
    expect(readComputedFlexShrink(switcherStyle)).toBeLessThan(
      readComputedFlexShrink(headStyle),
    );

    // 常规短仓名 + 长 Ref（72px）+ 全部右侧控件（含最严格脏态 Branch 74px）整行预算严格 <= 1264px
    const branchDirtyMinWidth = 14 + branchLabelMin + 4 + 8 + 4 + 12;
    const totalNormalBudgetPx =
      normalSummaryMin +
      headerGap * 5 +
      1 +
      (226 + groupGap + pillMin) +
      1 +
      (58 +
        groupGap * 2 +
        branchDirtyMinWidth +
        1 +
        (trackingCompactMax + groupGap + 60 + 4 + 110) +
        100 +
        groupGap * 3 +
        46) +
      114;
    expect(totalNormalBudgetPx).toBeLessThanOrEqual(1280 - padX * 2);
  });

  it('P2-05：History 八泳道 + 280px 中栏 + Merge 提交 + 多引用下，提交图列宽与 CSS 真实绑定且标题保底 >= 96px，保留双/四泳道与宽中栏行为', () => {
    const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
    const rowSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/commit-list/CommitListRow.svelte'),
      'utf8',
    );
    const graphCellSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/commit-list/CommitGraphCell.svelte'),
      'utf8',
    );

    // 校验生产样式真实消费目标宽度 CSS 变量
    expect(graphCellSrc).toContain('var(--commit-graph-effective-max-width');
    expect(graphCellSrc).toContain('var(--commit-graph-col-max-width)');
    expect(rowSrc).toContain('var(--commit-ref-group-budget-px');
    expect(rowSrc).toContain('var(--commit-kind-tag-max-width)');

    // 1. 构造真实 8 泳道并发拓扑（1 个 8 路汇合/分叉历史片段）
    const makeOid = (n: number) => n.toString(16).padStart(40, '0');
    const baseCommit: CommitSummaryEntry = {
      oid: makeOid(1),
      shortOid: makeOid(1).slice(0, 7),
      parentOids: [],
      subject: 'Initial root commit',
      authorName: 'Kurisu',
      authorEmail: 'kurisu@example.invalid',
      authorTimestampSec: 1735300000,
      committerTimestampSec: 1735300000,
      isHead: false,
      isMerge: false,
      isRoot: true,
      refBadges: [],
    };
    const branchCommits: CommitSummaryEntry[] = [];
    for (let i = 0; i < 8; i += 1) {
      const oid = makeOid(10 + i);
      branchCommits.push({
        oid,
        shortOid: oid.slice(0, 7),
        parentOids: [baseCommit.oid],
        subject: `Lane ${i} feature commit`,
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
    const mergeHeadEntry: CommitSummaryEntry = {
      oid: makeOid(99),
      shortOid: makeOid(99).slice(0, 7),
      parentOids: [branchCommits[0].oid, branchCommits[7].oid],
      subject: 'Merge pull request #888 from platform/eight-lane-narrow-pane',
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
        'feature/super-long-eight-lane-branch-name',
        'tag: v2.0.0',
      ],
    };

    const layout8 = computeCommitGraphLayout([
      mergeHeadEntry,
      ...branchCommits,
      baseCommit,
    ]);
    expect(layout8.maxLanes).toBeGreaterThanOrEqual(8);

    // 2. 1280px 窗口 + 280px 极窄中栏：图列最大宽度协调收紧至 78px，8 泳道无裁切且保持 >= 8px 可读间距
    const effectiveMax280 = resolveEffectiveCommitGraphMaxColumnWidth({
      baseMaxColumnWidth: COMMIT_GRAPH_MAX_COLUMN_WIDTH,
      availableRowWidthPx: 280,
      isCompactViewport: false,
    });
    expect(effectiveMax280).toBe(78);

    const geom8Narrow = computeCommitGraphGeometry(8, 52, effectiveMax280);
    expect(geom8Narrow.width).toBe(78);
    expect(geom8Narrow.laneSpacing).toBeGreaterThanOrEqual(
      COMMIT_GRAPH_MIN_LANE_SPACING,
    );
    expect(
      getCommitGraphLaneX(0, geom8Narrow) - COMMIT_GRAPH_MAX_NODE_OUTER_RADIUS,
    ).toBeGreaterThanOrEqual(0);
    expect(
      getCommitGraphLaneX(7, geom8Narrow) + COMMIT_GRAPH_MAX_NODE_OUTER_RADIUS,
    ).toBeLessThanOrEqual(geom8Narrow.width);

    // 3. 渲染 CommitListRow（8 泳道 + 280px 中栏 + 1280px 窗口 + Merge + 4 枚引用），断言 CSS 实际绑定且标题可用宽度 >= 96px
    const rowHtml = render(CommitListRow, {
      props: {
        entry: mergeHeadEntry,
        virtualIndex: 0,
        top: 0,
        size: 52,
        activeSelectedOid: null,
        refs: null,
        graphRow: layout8.rows[0],
        graphMaxLanes: layout8.maxLanes,
        availableRowWidth: 280,
        windowWidth: 1280,
        onMouseDown: () => {},
        onActivate: () => {},
        onListKeyDown: () => {},
      },
    }).body;

    const rootNode = { tag: 'html', children: [] };
    parseSsrHtmlToStaticDomTree(rowHtml, {
      parent: rootNode,
      defaultScope: 'CommitListRow',
      scopeRules: [
        {
          componentScope: 'CommitGraphCell',
          match: ({ classes }) => classes.includes('commit-graph-cell'),
        },
      ],
    });
    const engine1280 = createStaticStyleEngine(
      [
        { source: appCss },
        { source: rowSrc, componentScope: 'CommitListRow' },
        { source: graphCellSrc, componentScope: 'CommitGraphCell' },
      ],
      { viewportWidth: 1280, colorScheme: 'light' },
    );

    const graphCellNode = findStaticNodeByTestId(rootNode, 'commit-graph-cell')!;
    const graphSvgNode = findStaticNodeByTestId(rootNode, 'commit-graph-svg')!;
    const badgeGroupNode = findStaticNodeByTestId(rootNode, 'commit-ref-badges')!;
    const overflowBadgeNode = findStaticNodeByTestId(
      rootNode,
      'commit-ref-overflow-badge',
    )!;
    const mergeTagNode = findStaticNodeByTestId(rootNode, 'commit-merge-badge')!;

    expect(graphCellNode.attributes?.['data-graph-max-column-width']).toBe('78');
    expect(graphCellNode.attributes?.style).toContain(
      '--commit-graph-effective-max-width: 78px',
    );
    expect(graphCellNode.attributes?.style).toContain('width: 78px');
    expect(graphSvgNode.attributes?.width).toBe('78');
    expect(overflowBadgeNode.attributes?.['data-overflow-count']).toBe('4');
    expect(overflowBadgeNode.attributes?.title).toContain('HEAD -> main');
    expect(overflowBadgeNode.attributes?.title).toContain('tag: v2.0.0');
    expect(badgeGroupNode.attributes?.['data-group-budget-px']).toBe('28');
    expect(badgeGroupNode.attributes?.style).toContain(
      'max-width: min(var(--commit-ref-group-max-width), 28px)',
    );

    const mergeTagStyle = engine1280.computeStyle(mergeTagNode);
    const kindTagMaxWidthPx = parseCssPx(
      mergeTagStyle.variables.get('--commit-kind-tag-max-width'),
    )!;
    expect(kindTagMaxWidthPx).toBe(COMMIT_KIND_TAG_WIDTH_PX);
    expect(mergeTagStyle.get('max-width')).toBe(`${COMMIT_KIND_TAG_WIDTH_PX}px`);

    const remainingSubjectWidth8Lane =
      280 -
      (6 + 12 + 8) -
      Number(graphSvgNode.attributes?.width) -
      Number(badgeGroupNode.attributes?.['data-group-budget-px']) -
      (COMMIT_SUBJECT_LINE_GAP_PX +
        kindTagMaxWidthPx +
        COMMIT_SUBJECT_LINE_GAP_PX);
    expect(remainingSubjectWidth8Lane).toBeGreaterThanOrEqual(
      MIN_COMMIT_SUBJECT_RESERVE_PX,
    );

    // 4. 保留双泳道与四泳道零回退，且宽中栏（480px）下 8 泳道维持舒适 124px 上限
    const geom2Narrow = computeCommitGraphGeometry(2, 52, effectiveMax280);
    expect(geom2Narrow.width).toBe(40);
    expect(
      resolveCommitRefBadgeGroupBudgetPx({
        availableRowWidthPx: 280,
        windowWidthPx: 1280,
        graphColumnWidthPx: geom2Narrow.width,
        hasKindTag: true,
      }).groupBudgetPx,
    ).toBe(66);

    const geom4Narrow = computeCommitGraphGeometry(4, 52, effectiveMax280);
    expect(geom4Narrow.width).toBe(68);
    expect(
      resolveCommitRefBadgeGroupBudgetPx({
        availableRowWidthPx: 280,
        windowWidthPx: 1280,
        graphColumnWidthPx: geom4Narrow.width,
        hasKindTag: true,
      }).groupBudgetPx,
    ).toBe(38);

    const effectiveMaxWide = resolveEffectiveCommitGraphMaxColumnWidth({
      baseMaxColumnWidth: COMMIT_GRAPH_MAX_COLUMN_WIDTH,
      availableRowWidthPx: 480,
      isCompactViewport: false,
    });
    expect(effectiveMaxWide).toBe(COMMIT_GRAPH_MAX_COLUMN_WIDTH);
    expect(computeCommitGraphGeometry(8, 52, effectiveMaxWide).width).toBe(124);
  });

  it('第六轮 P2-03：真实生产引用加载器组合下区分无并发自行恢复、并发更新刷新接管与其他请求提前恢复', async () => {
    const setupRealPipeline = (repoId: string) => {
      repoStore.reset();
      const snapV11 = makeSnapshot({ repoId, stateVersion: 11 });
      const refsV11 = makeRefs(repoId, 11);
      const ui = createShellViewState();
      ui.isShellMounted = true;
      const focusStore = createFocusStore();
      const repoOperationState = createRepoOperationState();
      const activityController = createActivityController({ activeRepoId: repoId });
      const isSameSession = (id: string, gen: number) =>
        ui.isSameActiveRepoSession(id, gen);

      const pendingRescans: Array<{
        resolve: (snap: RepoSnapshot) => void;
        reject: (err: unknown) => void;
      }> = [];
      const pendingRefs: Array<{
        resolve: (refs: RefTreeSnapshot) => void;
        reject: (err: unknown) => void;
      }> = [];

      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command === IPC_COMMANDS.REPO_PUSH) {
            const req = args?.request as { operationId: string };
            return {
              operationId: req.operationId,
              snapshot: snapV11,
              refs: refsV11,
              hasConflicts: false,
              rejectedNonFastForward: true,
              refreshFailed: true,
              refreshError: '后续引用树刷新失败（mock-lock）',
              diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
            } satisfies SyncOperationResponse as T;
          }
          if (command === IPC_COMMANDS.REPO_LIST_REFS) {
            return (await new Promise<RefTreeSnapshot>((resolve, reject) => {
              pendingRefs.push({ resolve, reject });
            })) as T;
          }
          throw new Error(`未预期的 IPC 命令：${command}`);
        },
      });

      const refsLoader = createRefsLoader({
        isSameActiveRepoSession: isSameSession,
        getRepoRefs: () => ui.repoRefs,
        setRepoRefs: (refs) => {
          ui.repoRefs = refs;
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
        resetBranchCreateDialogState: () => ui.resetBranchCreateDialogState(),
        setBranchOpDialog: (d) => {
          ui.branchOpDialog = d;
        },
        getActiveView: () => ui.activeView,
        setActiveView: (v) => {
          ui.activeView = v;
        },
        setBookmarksSnapshot: () => {},
        setExternalBookmarksSnapshot: () => {},
        getExternalOpenWindowRegistry: () => ui.externalOpenWindowRegistry,
        setExternalOpenWindowRegistry: (next) => {
          ui.externalOpenWindowRegistry = next;
        },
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
        invokeRefreshRepoSnapshot: async () =>
          await new Promise<RepoSnapshot>((resolve, reject) => {
            pendingRescans.push({ resolve, reject });
          }),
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
        rescanRepoSnapshotWithStatus: repoSnapshot.rescanRepoSnapshotWithStatus,
        applyTransactionalRepoAndRefs: repoSnapshot.applyTransactionalRepoAndRefs,
        cancelActiveSyncOperation: async () => true,
      });

      const gen = repoStore.selectRepo(repoId);
      expect(repoStore.applySnapshot(snapV11, { generation: gen })).toBe(true);
      snapshotSync.syncStoresAfterSnapshotApplied(snapV11, false, {
        skipRefsReload: true,
      });
      refsLoader.acceptTransactionalRefs(refsV11);

      return {
        snapV11,
        refsV11,
        gen,
        repoOperationState,
        activityController,
        refsLoader,
        repoSnapshot,
        syncOps,
        pendingRescans,
        pendingRefs,
      };
    };

    // 1. 无并发真实补偿刷新成功（当前请求自行恢复）：Activity 必须准确记录成功终态，严禁误报被其他请求接管
    {
      const repoId = 'repo-r6-p2-03-self-recovery';
      const ctx = setupRealPipeline(repoId);
      await ctx.syncOps.runSyncPush();
      await flushMicrotasks(4);
      expect(ctx.pendingRescans).toHaveLength(1);

      ctx.pendingRescans[0].resolve(ctx.snapV11);
      await flushMicrotasks(6);
      expect(ctx.pendingRefs).toHaveLength(1);

      ctx.pendingRefs[0].resolve(ctx.refsV11);
      await flushMicrotasks(8);

      const entry = ctx.repoOperationState.getActiveNffEntry(
        repoStore.snapshot,
        ctx.gen,
      );
      expect(entry).not.toBeNull();
      expect(entry?.rejected).toBe(true);
      expect(entry?.refreshFailed).toBe(false);
      expect(entry?.refreshStatus).toBe('idle');
      expect(entry?.refreshRecovered).toBe(true);
      expect(ctx.repoOperationState.getSyncActivity(repoId).refreshFailed).toBe(
        false,
      );

      const refreshTask = ctx.activityController
        .getState()
        .tasks.find((t) => t.operationType === 'sync_compensating_refresh')!;
      expect(refreshTask).toBeDefined();
      expect(refreshTask.status).toBe('completed');
      expect(refreshTask.exitCode).toBe(0);
      expect(
        refreshTask.lines.some(
          (line) =>
            line.stream === 'stdout' &&
            line.text === '补偿刷新仓库状态已完成。',
        ),
      ).toBe(true);
      expect(
        refreshTask.lines.some(
          (line) =>
            line.stream === 'system' &&
            line.text === '补偿刷新仓库状态已完成 (state v11)',
        ),
      ).toBe(true);
      const fullText = refreshTask.lines.map((line) => line.text).join('\n');
      expect(fullText).not.toContain('接管');
      expect(fullText).not.toContain('取代');
      expect(fullText).not.toContain('其他刷新请求');
    }

    // 2. 真正被并发手动刷新请求取代（R1 被 R2 取代）：只有并发取代时才报接管，不误标为成功或失败
    {
      const repoId = 'repo-r6-p2-03-superseded-by-r2';
      const ctx = setupRealPipeline(repoId);
      await ctx.syncOps.runSyncPush();
      await flushMicrotasks(4);
      ctx.pendingRescans[0].resolve(ctx.snapV11);
      await flushMicrotasks(6);
      expect(ctx.pendingRefs).toHaveLength(1);

      // 并发手动刷新 S2 发起并触发 R2，取代 R1
      const s2Promise = ctx.repoSnapshot.handleRefreshRepo(repoId);
      expect(ctx.pendingRescans).toHaveLength(2);
      ctx.pendingRescans[1].resolve(ctx.snapV11);
      const s2Snap = await s2Promise;
      ctx.repoSnapshot.handleIncomingSnapshot(s2Snap!);
      await flushMicrotasks(4);
      expect(ctx.pendingRefs).toHaveLength(2);

      // R1 迟到返回：已被 R2 取代，Activity 必须准确记录接管，且告警仍待 S2 的 R2 确认
      ctx.pendingRefs[0].resolve(ctx.refsV11);
      await flushMicrotasks(8);

      const refreshTask = ctx.activityController
        .getState()
        .tasks.find((t) => t.operationType === 'sync_compensating_refresh')!;
      expect(refreshTask.status).toBe('completed');
      const fullText = refreshTask.lines.map((line) => line.text).join('\n');
      expect(fullText).toContain('补偿刷新引用树请求已被更新的刷新请求取代');
      expect(fullText).toContain('补偿刷新快照已完成，引用树已交由更新的刷新请求接管');
      expect(fullText).not.toContain('补偿刷新仓库状态已完成。');
      expect(
        ctx.repoOperationState.getActiveNffEntry(repoStore.snapshot, ctx.gen)
          ?.refreshFailed,
      ).toBe(true);

      // R2 完成双确认后正常清除告警
      ctx.pendingRefs[1].resolve(ctx.refsV11);
      await flushMicrotasks(8);
      expect(
        ctx.repoOperationState.getActiveNffEntry(repoStore.snapshot, ctx.gen)
          ?.refreshFailed,
      ).toBe(false);
    }

    // 3. 并发手动刷新已推进刷新尝试序号但尚未发出 R2 时，R1 先返回 accepted 仍判定为被更新刷新接管
    {
      const repoId = 'repo-r6-p2-03-superseded-by-attempt-seq';
      const ctx = setupRealPipeline(repoId);
      await ctx.syncOps.runSyncPush();
      await flushMicrotasks(4);
      ctx.pendingRescans[0].resolve(ctx.snapV11);
      await flushMicrotasks(6);
      expect(ctx.pendingRefs).toHaveLength(1);

      // 手动刷新 S2 已开始（推进 refreshAttemptSeq），但扫描仍在途、尚未发起 R2
      const s2Promise = ctx.repoSnapshot.handleRefreshRepo(repoId);
      expect(ctx.pendingRescans).toHaveLength(2);

      ctx.pendingRefs[0].resolve(ctx.refsV11);
      await flushMicrotasks(8);

      const refreshTask = ctx.activityController
        .getState()
        .tasks.find((t) => t.operationType === 'sync_compensating_refresh')!;
      expect(refreshTask.status).toBe('completed');
      const fullText = refreshTask.lines.map((line) => line.text).join('\n');
      expect(fullText).toContain('补偿刷新快照已完成，引用树已交由更新的刷新请求接管');
      expect(fullText).not.toContain('补偿刷新仓库状态已完成。');
      // S2 尚未完成前，绝不得由被取代的 R1 提前清除告警
      expect(
        ctx.repoOperationState.getActiveNffEntry(repoStore.snapshot, ctx.gen)
          ?.refreshFailed,
      ).toBe(true);

      ctx.pendingRescans[1].resolve(ctx.snapV11);
      const s2Snap = await s2Promise;
      ctx.repoSnapshot.handleIncomingSnapshot(s2Snap!);
      await flushMicrotasks(4);
      expect(ctx.pendingRefs).toHaveLength(2);
      ctx.pendingRefs[1].resolve(ctx.refsV11);
      await flushMicrotasks(8);
      expect(
        ctx.repoOperationState.getActiveNffEntry(repoStore.snapshot, ctx.gen)
          ?.refreshFailed,
      ).toBe(false);
    }

    // 4. 其他请求在不推进刷新尝试序号的情况下提前完成恢复（acceptTransactionalRefs），分别验证迟到成功与迟到失败的准确收口
    for (const lateRefsOutcome of ['accepted', 'failed'] as const) {
      const repoId = `repo-r6-p2-03-recovered-by-other-${lateRefsOutcome}`;
      const ctx = setupRealPipeline(repoId);
      await ctx.syncOps.runSyncPush();
      await flushMicrotasks(4);
      ctx.pendingRescans[0].resolve(ctx.snapV11);
      await flushMicrotasks(6);
      expect(ctx.pendingRefs).toHaveLength(1);

      // 其他事务响应提前完成引用树确认并恢复告警（未推进 refreshAttemptSeq）
      ctx.refsLoader.acceptTransactionalRefs(ctx.refsV11);
      expect(
        ctx.repoOperationState.getActiveNffEntry(repoStore.snapshot, ctx.gen)
          ?.refreshRecovered,
      ).toBe(true);

      if (lateRefsOutcome === 'accepted') {
        ctx.pendingRefs[0].resolve(ctx.refsV11);
      } else {
        ctx.pendingRefs[0].reject({
          code: 'GitCliFailed',
          message: '迟到引用树加载失败',
          retryable: true,
          details: null,
        } satisfies CommandError);
      }
      await flushMicrotasks(8);

      const entry = ctx.repoOperationState.getActiveNffEntry(
        repoStore.snapshot,
        ctx.gen,
      );
      expect(entry?.rejected).toBe(true);
      expect(entry?.refreshFailed).toBe(false);
      expect(entry?.refreshStatus).toBe('idle');

      const refreshTask = ctx.activityController
        .getState()
        .tasks.find((t) => t.operationType === 'sync_compensating_refresh')!;
      expect(refreshTask.status).toBe('completed');
      const fullText = refreshTask.lines.map((line) => line.text).join('\n');
      expect(fullText).toContain('补偿刷新结束：仓库状态已由其他刷新请求完成恢复');
      expect(fullText).not.toContain('已交由更新的刷新请求接管');
      expect(fullText).not.toContain('补偿刷新仓库状态已完成。');
      if (lateRefsOutcome === 'failed') {
        expect(fullText).toContain('迟到的补偿引用树刷新失败已被其他刷新请求的恢复结果覆盖');
      } else {
        expect(fullText).toContain('仓库刷新告警已由其他刷新请求完成恢复');
      }
    }
  });

  it('P2-03 真机快照刷新失败路径：无并发下 recover_snapshot 广播先于 repo_get_snapshot 返回升版快照时，补偿刷新仍准确完成并清除告警；并发手动刷新或更高广播取代仍严格接管', async () => {
    const setupBroadcastPipeline = (repoId: string) => {
      repoStore.reset();
      const snapV1 = makeSnapshot({ repoId, stateVersion: 1, indexVersion: 1 });
      const snapV2 = makeSnapshot({ repoId, stateVersion: 2, indexVersion: 1 });
      const snapV3 = makeSnapshot({ repoId, stateVersion: 3, indexVersion: 1 });
      const refsV1 = makeRefs(repoId, 1);
      const refsV2 = makeRefs(repoId, 2);
      const refsV3 = makeRefs(repoId, 3);
      const ui = createShellViewState();
      ui.isShellMounted = true;
      const focusStore = createFocusStore();
      const repoOperationState = createRepoOperationState();
      const activityController = createActivityController({ activeRepoId: repoId });
      const isSameSession = (id: string, gen: number) =>
        ui.isSameActiveRepoSession(id, gen);

      const pendingRescans: Array<{
        resolve: (snap: RepoSnapshot) => void;
        reject: (err: unknown) => void;
      }> = [];
      const pendingRefs: Array<{
        resolve: (refs: RefTreeSnapshot) => void;
        reject: (err: unknown) => void;
      }> = [];

      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command === IPC_COMMANDS.REPO_PUSH) {
            const req = args?.request as { operationId: string };
            return {
              operationId: req.operationId,
              snapshot: snapV1,
              refs: {
                repoId,
                stateVersion: 1,
                headRef: 'refs/heads/main',
                headOid: snapV1.headOid,
                dirty: false,
                lastFetchTimestampMs: null,
                localBranches: [],
                remoteBranches: [],
                tags: [],
              },
              hasConflicts: false,
              rejectedNonFastForward: true,
              refreshFailed: true,
              refreshError: '写后状态扫描失败（git status 瞬时异常）',
              diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
            } satisfies SyncOperationResponse as T;
          }
          if (command === IPC_COMMANDS.REPO_LIST_REFS) {
            return (await new Promise<RefTreeSnapshot>((resolve, reject) => {
              pendingRefs.push({ resolve, reject });
            })) as T;
          }
          throw new Error(`未预期的 IPC 命令：${command}`);
        },
      });

      const emitBroadcastSnapshot = (snap: RepoSnapshot): void => {
        emitLocalIpcEvent({
          eventName: 'turret:repo-snapshot-updated',
          repoId: snap.repoId,
          stateVersion: snap.stateVersion,
          seq: snap.stateVersion,
          payload: { snapshot: snap },
        });
      };

      const refsLoader = createRefsLoader({
        isSameActiveRepoSession: isSameSession,
        getRepoRefs: () => ui.repoRefs,
        setRepoRefs: (refs) => {
          ui.repoRefs = refs;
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
        resetBranchCreateDialogState: () => ui.resetBranchCreateDialogState(),
        setBranchOpDialog: (d) => {
          ui.branchOpDialog = d;
        },
        getActiveView: () => ui.activeView,
        setActiveView: (v) => {
          ui.activeView = v;
        },
        setBookmarksSnapshot: () => {},
        setExternalBookmarksSnapshot: () => {},
        getExternalOpenWindowRegistry: () => ui.externalOpenWindowRegistry,
        setExternalOpenWindowRegistry: (next) => {
          ui.externalOpenWindowRegistry = next;
        },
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
        invokeRefreshRepoSnapshot: async () =>
          await new Promise<RepoSnapshot>((resolve, reject) => {
            pendingRescans.push({ resolve, reject });
          }),
      });
      const ipcSubscriptions = attachShellIpcSubscriptions({
        isMounted: () => ui.isShellMounted,
        handleWindowClosedLabel: () => {},
        handleRepoClosedId: () => {},
        syncStoresAfterSnapshotApplied: snapshotSync.syncStoresAfterSnapshotApplied,
        handleBroadcastSnapshot: repoSnapshot.handleBroadcastSnapshot,
        events: {
          snapshotUpdated: 'turret:repo-snapshot-updated',
          windowClosed: 'turret:window-closed',
          repoClosed: 'turret:repo-closed',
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
        rescanRepoSnapshotWithStatus: repoSnapshot.rescanRepoSnapshotWithStatus,
        applyTransactionalRepoAndRefs: repoSnapshot.applyTransactionalRepoAndRefs,
        cancelActiveSyncOperation: async () => true,
      });

      const gen = repoStore.selectRepo(repoId);
      expect(repoStore.applySnapshot(snapV1, { generation: gen })).toBe(true);
      snapshotSync.syncStoresAfterSnapshotApplied(snapV1, false, {
        skipRefsReload: true,
      });
      refsLoader.acceptTransactionalRefs(refsV1);

      return {
        snapV1,
        snapV2,
        snapV3,
        refsV2,
        refsV3,
        gen,
        ui,
        repoOperationState,
        activityController,
        repoSnapshot,
        syncOps,
        pendingRescans,
        pendingRefs,
        emitBroadcastSnapshot,
        cleanup: () => ipcSubscriptions.cleanup(),
      };
    };

    // 1. 快照刷新失败路径（无人工并发）：repo_get_snapshot 返回 v2 前后端先广播 v2，补偿刷新必须正常完成并清除刷新告警
    {
      const repoId = 'repo-p2-03-status-fail-broadcast-first';
      const ctx = setupBroadcastPipeline(repoId);
      try {
        await flushMicrotasks(4);
        await ctx.syncOps.runSyncPush();
        await flushMicrotasks(4);
        expect(ctx.pendingRescans).toHaveLength(1);

        // 后端 recover_snapshot 在 repo_get_snapshot 返回前同步发射 v2 广播
        ctx.emitBroadcastSnapshot(ctx.snapV2);
        await flushMicrotasks(4);
        expect(repoStore.snapshot?.stateVersion).toBe(2);
        // 广播等待补偿刷新接管引用树，避免竞发重复 repo_list_refs
        expect(ctx.pendingRefs).toHaveLength(0);

        // 随后 repo_get_snapshot 返回同一份 v2 快照
        ctx.pendingRescans[0].resolve(ctx.snapV2);
        await flushMicrotasks(6);
        expect(ctx.pendingRefs).toHaveLength(1);

        ctx.pendingRefs[0].resolve(ctx.refsV2);
        await flushMicrotasks(8);

        const entry = ctx.repoOperationState.getActiveNffEntry(
          repoStore.snapshot,
          ctx.gen,
        );
        expect(entry).not.toBeNull();
        expect(entry?.rejected).toBe(true);
        expect(entry?.refreshFailed).toBe(false);
        expect(entry?.refreshStatus).toBe('idle');
        expect(entry?.refreshRecovered).toBe(true);
        expect(ctx.repoOperationState.getSyncActivity(repoId).refreshFailed).toBe(
          false,
        );

        const refreshTask = ctx.activityController
          .getState()
          .tasks.find((t) => t.operationType === 'sync_compensating_refresh')!;
        expect(refreshTask).toBeDefined();
        expect(refreshTask.status).toBe('completed');
        expect(refreshTask.exitCode).toBe(0);
        const fullText = refreshTask.lines.map((line) => line.text).join('\n');
        expect(fullText).toContain('补偿刷新仓库状态已完成。');
        expect(fullText).toContain('补偿刷新仓库状态已完成 (state v2)');
        expect(fullText).not.toContain('未被当前仓库状态接纳');
        expect(fullText).not.toContain('已交由更新的刷新请求接管');
      } finally {
        ctx.cleanup();
      }
    }

    // 2. 真实并发保护：手动刷新 S2 已启动并取代 S1，即便期间收到 v2 广播，S1 仍必须判定被接管而非冒充自行完成
    {
      const repoId = 'repo-p2-03-concurrent-manual-supersedes-broadcast';
      const ctx = setupBroadcastPipeline(repoId);
      try {
        await flushMicrotasks(4);
        await ctx.syncOps.runSyncPush();
        await flushMicrotasks(4);
        expect(ctx.pendingRescans).toHaveLength(1);

        const s2Promise = ctx.repoSnapshot.handleRefreshRepo(repoId);
        expect(ctx.pendingRescans).toHaveLength(2);

        // S2 触发的 v2 广播到达，S1 随后返回 v2 -> S1 已被 S2 标记 superseded，严禁放行
        ctx.emitBroadcastSnapshot(ctx.snapV2);
        await flushMicrotasks(4);
        ctx.pendingRescans[0].resolve(ctx.snapV2);
        await flushMicrotasks(8);

        const refreshTask = ctx.activityController
          .getState()
          .tasks.find((t) => t.operationType === 'sync_compensating_refresh')!;
        const fullText = refreshTask.lines.map((line) => line.text).join('\n');
        expect(fullText).toContain('补偿刷新已交由更新的刷新请求接管');
        expect(fullText).not.toContain('补偿刷新仓库状态已完成。');

        // S2 完成后正常刷新引用树并清除告警
        ctx.pendingRescans[1].resolve(ctx.snapV2);
        const s2Snap = await s2Promise;
        ctx.repoSnapshot.handleIncomingSnapshot(s2Snap!);
        await flushMicrotasks(4);
        expect(ctx.pendingRefs.length).toBeGreaterThanOrEqual(1);
        ctx.pendingRefs[ctx.pendingRefs.length - 1].resolve(ctx.refsV2);
        await flushMicrotasks(8);
        expect(
          ctx.repoOperationState.getActiveNffEntry(repoStore.snapshot, ctx.gen)
            ?.refreshFailed,
        ).toBe(false);
      } finally {
        ctx.cleanup();
      }
    }

    // 3. 更高版本广播取代保护：等待期间先收 v2 再收 v3 广播，随后 S1 迟到返回 v2 仍被拒收，且补发 v3 引用树刷新不滞后
    {
      const repoId = 'repo-p2-03-higher-broadcast-v3-supersedes-v2';
      const ctx = setupBroadcastPipeline(repoId);
      try {
        await flushMicrotasks(4);
        await ctx.syncOps.runSyncPush();
        await flushMicrotasks(4);
        expect(ctx.pendingRescans).toHaveLength(1);

        ctx.emitBroadcastSnapshot(ctx.snapV2);
        ctx.emitBroadcastSnapshot(ctx.snapV3);
        await flushMicrotasks(4);
        expect(repoStore.snapshot?.stateVersion).toBe(3);

        ctx.pendingRescans[0].resolve(ctx.snapV2);
        await flushMicrotasks(8);

        const refreshTask = ctx.activityController
          .getState()
          .tasks.find((t) => t.operationType === 'sync_compensating_refresh')!;
        const fullText = refreshTask.lines.map((line) => line.text).join('\n');
        expect(fullText).toContain('补偿刷新已交由更新的刷新请求接管');
        expect(fullText).not.toContain('补偿刷新仓库状态已完成。');
        // 此前抑制的广播引用树刷新应自动补发，避免引用树滞后在 v1
        expect(ctx.pendingRefs).toHaveLength(1);
        ctx.pendingRefs[0].resolve(ctx.refsV3);
        await flushMicrotasks(8);
        expect(ctx.ui.repoRefs?.stateVersion).toBe(3);
      } finally {
        ctx.cleanup();
      }
    }

    // 4. P2-1 时序 A：Push NFF 补偿 S1 在途 -> 用户关闭拒推横幅删除 NFF 记录 -> 同 HEAD v2 广播抑制 loadRefs ->
    //    S1 返回 v2 判定 applied: true -> 补偿协调器因原拒推记录失效判定 superseded 退出，但仍补发一次引用树刷新到 v2
    {
      const repoId = 'repo-p2-1-seq-a-dismiss-nff-before-broadcast';
      const ctx = setupBroadcastPipeline(repoId);
      try {
        await flushMicrotasks(4);
        await ctx.syncOps.runSyncPush();
        await flushMicrotasks(4);
        expect(ctx.pendingRescans).toHaveLength(1);
        expect(ctx.ui.repoRefs?.stateVersion).toBe(1);

        // 用户关闭拒推横幅，删除 NFF 记录
        ctx.syncOps.handleDismissSyncError({
          repoId,
          selectionGeneration: ctx.gen,
          channel: 'push_nff',
          error: null,
        });
        expect(
          ctx.repoOperationState.getActiveNffEntry(repoStore.snapshot, ctx.gen),
        ).toBeNull();

        // 同 HEAD 的 v2 广播抵达：快照落库 v2，广播侧 loadRefs 被抑制
        ctx.emitBroadcastSnapshot(ctx.snapV2);
        await flushMicrotasks(4);
        expect(repoStore.snapshot?.stateVersion).toBe(2);
        expect(ctx.pendingRefs).toHaveLength(0);

        // S1 返回相同 v2 -> 补偿协调器发现原拒推记录已失效退出，必须自动补发一次引用树刷新
        ctx.pendingRescans[0].resolve(ctx.snapV2);
        await flushMicrotasks(8);
        expect(ctx.pendingRefs).toHaveLength(1);

        ctx.pendingRefs[0].resolve(ctx.refsV2);
        await flushMicrotasks(8);
        expect(ctx.ui.repoRefs?.stateVersion).toBe(2);
        // 绝不重复补发第二次
        expect(ctx.pendingRefs).toHaveLength(1);
      } finally {
        ctx.cleanup();
      }
    }

    // 5. P2-1 时序 B：先收到 v2 广播（抑制广播侧 loadRefs），再启动手动刷新 S2，随后 S2 失败；
    //    无论 S1 先返回还是 S2 先失败，均补发一次引用树刷新至 v2；且 S2 成功对照下不破坏并发接管且只发一次 loadRefs
    for (const order of [
      's1_returns_then_s2_fails',
      's2_fails_then_s1_returns',
      's1_returns_then_s2_succeeds',
    ] as const) {
      const repoId = `repo-p2-1-seq-b-${order}`;
      const ctx = setupBroadcastPipeline(repoId);
      try {
        await flushMicrotasks(4);
        await ctx.syncOps.runSyncPush();
        await flushMicrotasks(4);
        expect(ctx.pendingRescans).toHaveLength(1);

        // 先收到 v2 广播：快照落库 v2，广播侧 loadRefs 被抑制
        ctx.emitBroadcastSnapshot(ctx.snapV2);
        await flushMicrotasks(4);
        expect(repoStore.snapshot?.stateVersion).toBe(2);
        expect(ctx.pendingRefs).toHaveLength(0);

        // 再启动手动刷新 S2（取代 S1）
        const s2Promise = ctx.repoSnapshot.handleRefreshRepo(repoId);
        expect(ctx.pendingRescans).toHaveLength(2);

        if (order === 's1_returns_then_s2_fails') {
          // S1 先返回 v2：因被 S2 取代而返回 applied: false，且 S2 仍在途不抢发
          ctx.pendingRescans[0].resolve(ctx.snapV2);
          await flushMicrotasks(8);
          expect(ctx.pendingRefs).toHaveLength(0);

          const refreshTask = ctx.activityController
            .getState()
            .tasks.find((t) => t.operationType === 'sync_compensating_refresh')!;
          expect(refreshTask.lines.map((l) => l.text).join('\n')).toContain(
            '补偿刷新已交由更新的刷新请求接管',
          );

          // 随后 S2 失败 -> 立即补发一次被延后的引用树刷新，引用树更新到 v2，同时保留 S2 失败的刷新告警
          ctx.pendingRescans[1].reject({
            code: 'ExternalLock',
            message: '手动刷新 S2 失败（index.lock）',
            retryable: true,
            details: null,
          } satisfies CommandError);
          await expect(s2Promise).rejects.toMatchObject({ code: 'ExternalLock' });
          await flushMicrotasks(8);

          expect(ctx.pendingRefs).toHaveLength(1);
          ctx.pendingRefs[0].resolve(ctx.refsV2);
          await flushMicrotasks(8);
          expect(ctx.ui.repoRefs?.stateVersion).toBe(2);
          expect(
            ctx.repoOperationState.getActiveNffEntry(repoStore.snapshot, ctx.gen)
              ?.refreshFailed,
          ).toBe(true);
        } else if (order === 's2_fails_then_s1_returns') {
          // S2 先失败：S1 已被标 superseded 不会拉引用树，立即补发一次引用树刷新
          ctx.pendingRescans[1].reject({
            code: 'ExternalLock',
            message: '手动刷新 S2 失败（index.lock）',
            retryable: true,
            details: null,
          } satisfies CommandError);
          await expect(s2Promise).rejects.toMatchObject({ code: 'ExternalLock' });
          await flushMicrotasks(8);

          expect(ctx.pendingRefs).toHaveLength(1);
          ctx.pendingRefs[0].resolve(ctx.refsV2);
          await flushMicrotasks(8);
          expect(ctx.ui.repoRefs?.stateVersion).toBe(2);

          // 随后 S1 迟到返回 v2：仍判定被接管且不再重复发第二次 loadRefs
          ctx.pendingRescans[0].resolve(ctx.snapV2);
          await flushMicrotasks(8);
          expect(ctx.pendingRefs).toHaveLength(1);
          const refreshTask = ctx.activityController
            .getState()
            .tasks.find((t) => t.operationType === 'sync_compensating_refresh')!;
          expect(refreshTask.lines.map((l) => l.text).join('\n')).toContain(
            '补偿刷新已交由更新的刷新请求接管',
          );
        } else {
          // 对照：S1 返回被接管且不抢发，S2 成功后由 S2 发起唯一一次 loadRefs 并完成恢复
          ctx.pendingRescans[0].resolve(ctx.snapV2);
          await flushMicrotasks(8);
          expect(ctx.pendingRefs).toHaveLength(0);

          ctx.pendingRescans[1].resolve(ctx.snapV2);
          const s2Snap = await s2Promise;
          ctx.repoSnapshot.handleIncomingSnapshot(s2Snap!);
          await flushMicrotasks(6);
          expect(ctx.pendingRefs).toHaveLength(1);
          ctx.pendingRefs[0].resolve(ctx.refsV2);
          await flushMicrotasks(8);
          expect(ctx.ui.repoRefs?.stateVersion).toBe(2);
          expect(
            ctx.repoOperationState.getActiveNffEntry(repoStore.snapshot, ctx.gen)
              ?.refreshFailed,
          ).toBe(false);
        }
      } finally {
        ctx.cleanup();
      }
    }

    // 6. P2-2：快进 Pull 成功 + 写后扫描失败 -> 补偿恢复广播推进 HEAD 立即发起 R1；
    //    即使模拟第 2 次 REPO_LIST_REFS（R2）必然失败，补偿任务复用 R1 而不发起竞争请求 R2，引用树成功落库 v2
    {
      const repoId = 'repo-p2-2-ff-pull-head-changed-reuse-r1';
      repoStore.reset();
      const oldHeadOid = '1111111111111111111111111111111111111111';
      const newHeadOid = '2222222222222222222222222222222222222222';
      const snapV1 = makeSnapshot({
        repoId,
        stateVersion: 1,
        indexVersion: 1,
        headOid: oldHeadOid,
      });
      const snapV2NewHead = makeSnapshot({
        repoId,
        stateVersion: 2,
        indexVersion: 1,
        headOid: newHeadOid,
      });
      const refsV1 = makeRefs(repoId, 1, 'main', oldHeadOid);
      const refsV2NewHead = makeRefs(repoId, 2, 'main', newHeadOid);

      const ui = createShellViewState();
      ui.isShellMounted = true;
      const focusStore = createFocusStore();
      const repoOperationState = createRepoOperationState();
      const activityController = createActivityController({ activeRepoId: repoId });
      const isSameSession = (id: string, gen: number) =>
        ui.isSameActiveRepoSession(id, gen);

      const pendingRescans: Array<{
        resolve: (snap: RepoSnapshot) => void;
        reject: (err: unknown) => void;
      }> = [];
      const pendingR1Refs: Array<{
        resolve: (refs: RefTreeSnapshot) => void;
        reject: (err: unknown) => void;
      }> = [];
      let listRefsCallCount = 0;

      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command === IPC_COMMANDS.REPO_PULL) {
            const req = args?.request as { operationId: string };
            return {
              operationId: req.operationId,
              snapshot: snapV1,
              refs: {
                repoId,
                stateVersion: 1,
                headRef: 'refs/heads/main',
                headOid: oldHeadOid,
                dirty: false,
                lastFetchTimestampMs: null,
                localBranches: [],
                remoteBranches: [],
                tags: [],
              },
              hasConflicts: false,
              rejectedNonFastForward: false,
              refreshFailed: true,
              refreshError: '写后状态扫描失败（git status 瞬时异常）',
              diagnosticOutput: 'Updating 1111111..2222222\nFast-forward',
            } satisfies SyncOperationResponse as T;
          }
          if (command === IPC_COMMANDS.REPO_LIST_REFS) {
            listRefsCallCount += 1;
            if (listRefsCallCount === 1) {
              return (await new Promise<RefTreeSnapshot>((resolve, reject) => {
                pendingR1Refs.push({ resolve, reject });
              })) as T;
            }
            // 模拟若发生竞争请求 R2 则 R2 失败（且会因 reqSeq 淘汰有效 R1）
            throw {
              code: 'ExternalLock',
              message: '竞争引用请求 R2 失败（mock-r2-fail）',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
          throw new Error(`未预期的 IPC 命令：${command}`);
        },
      });

      const refsLoader = createRefsLoader({
        isSameActiveRepoSession: isSameSession,
        getRepoRefs: () => ui.repoRefs,
        setRepoRefs: (refs) => {
          ui.repoRefs = refs;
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
        resetBranchCreateDialogState: () => ui.resetBranchCreateDialogState(),
        setBranchOpDialog: (d) => {
          ui.branchOpDialog = d;
        },
        getActiveView: () => ui.activeView,
        setActiveView: (v) => {
          ui.activeView = v;
        },
        setBookmarksSnapshot: () => {},
        setExternalBookmarksSnapshot: () => {},
        getExternalOpenWindowRegistry: () => ui.externalOpenWindowRegistry,
        setExternalOpenWindowRegistry: (next) => {
          ui.externalOpenWindowRegistry = next;
        },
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
        invokeRefreshRepoSnapshot: async () =>
          await new Promise<RepoSnapshot>((resolve, reject) => {
            pendingRescans.push({ resolve, reject });
          }),
      });
      const ipcSubscriptions = attachShellIpcSubscriptions({
        isMounted: () => ui.isShellMounted,
        handleWindowClosedLabel: () => {},
        handleRepoClosedId: () => {},
        syncStoresAfterSnapshotApplied: snapshotSync.syncStoresAfterSnapshotApplied,
        handleBroadcastSnapshot: repoSnapshot.handleBroadcastSnapshot,
        events: {
          snapshotUpdated: 'turret:repo-snapshot-updated',
          windowClosed: 'turret:window-closed',
          repoClosed: 'turret:repo-closed',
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
        rescanRepoSnapshotWithStatus: repoSnapshot.rescanRepoSnapshotWithStatus,
        applyTransactionalRepoAndRefs: repoSnapshot.applyTransactionalRepoAndRefs,
        cancelActiveSyncOperation: async () => true,
      });

      try {
        const gen = repoStore.selectRepo(repoId);
        expect(repoStore.applySnapshot(snapV1, { generation: gen })).toBe(true);
        snapshotSync.syncStoresAfterSnapshotApplied(snapV1, false, {
          skipRefsReload: true,
        });
        refsLoader.acceptTransactionalRefs(refsV1);
        await flushMicrotasks(4);

        // 1. 快进 Pull 成功但写后扫描失败 -> 启动无 NFF 记录的补偿刷新 S1
        await syncOps.runSyncPull();
        await flushMicrotasks(4);
        expect(pendingRescans).toHaveLength(1);
        expect(listRefsCallCount).toBe(0);

        // 2. 补偿恢复广播推进 HEAD（v1 -> v2, oldHeadOid -> newHeadOid）-> 广播侧立即发起唯一引用请求 R1
        emitLocalIpcEvent({
          eventName: 'turret:repo-snapshot-updated',
          repoId,
          stateVersion: snapV2NewHead.stateVersion,
          seq: snapV2NewHead.stateVersion,
          payload: { snapshot: snapV2NewHead },
        });
        await flushMicrotasks(4);
        expect(repoStore.snapshot?.stateVersion).toBe(2);
        expect(repoStore.snapshot?.headOid).toBe(newHeadOid);
        expect(listRefsCallCount).toBe(1);
        expect(pendingR1Refs).toHaveLength(1);

        // 3. 同版本 v2 IPC 回包返回 -> 补偿任务复用 R1，绝不竞发 R2
        pendingRescans[0].resolve(snapV2NewHead);
        await flushMicrotasks(6);
        expect(listRefsCallCount).toBe(1);

        // 4. R1 成功返回 refsV2NewHead -> 有效结果不被淘汰，引用树成功落库 v2 且补偿完成
        pendingR1Refs[0].resolve(refsV2NewHead);
        await flushMicrotasks(8);
        expect(listRefsCallCount).toBe(1);
        expect(ui.repoRefs?.stateVersion).toBe(2);
        expect(ui.repoRefs?.headOid).toBe(newHeadOid);
        expect(repoOperationState.getSyncActivity(repoId).refreshFailed).toBe(false);

        const refreshTask = activityController
          .getState()
          .tasks.find((t) => t.operationType === 'sync_compensating_refresh')!;
        expect(refreshTask).toBeDefined();
        expect(refreshTask.status).toBe('completed');
        const fullText = refreshTask.lines.map((l) => l.text).join('\n');
        expect(fullText).toContain('补偿刷新仓库状态已完成。');
        expect(fullText).not.toContain('再次失败');
      } finally {
        ipcSubscriptions.cleanup();
      }
    }

    // 7. P2-3：同版本、同 HEAD、不同仓库（或不同仓库路径）的异常 IPC 回包严禁命中同版本广播兜底，必须返回 applied: false 且补发本仓引用树
    {
      const repoA = 'repo-p2-3-target-a';
      const repoB = 'repo-p2-3-foreign-b';
      const ctx = setupBroadcastPipeline(repoA);
      try {
        await flushMicrotasks(4);
        const rescanPromise = ctx.repoSnapshot.rescanRepoSnapshotWithStatus(
          repoA,
          { skipRefsReload: true },
        );
        expect(ctx.pendingRescans).toHaveLength(1);

        // 仓 A 收到 v2 广播：快照落库 v2，广播侧 loadRefs 被抑制
        ctx.emitBroadcastSnapshot(ctx.snapV2);
        await flushMicrotasks(4);
        expect(repoStore.snapshot?.repoId).toBe(repoA);
        expect(repoStore.snapshot?.stateVersion).toBe(2);
        expect(ctx.pendingRefs).toHaveLength(0);

        // IPC 异常返回仓库 B 的同版本、同 HEAD 快照
        const foreignSnapV2SameHead = makeSnapshot({
          repoId: repoB,
          worktreePath: `/tmp/${repoB}`,
          gitDirPath: `/tmp/${repoB}/.git`,
          stateVersion: ctx.snapV2.stateVersion,
          indexVersion: ctx.snapV2.indexVersion,
          headKind: ctx.snapV2.headKind,
          headBranch: ctx.snapV2.headBranch,
          headOid: ctx.snapV2.headOid,
        });
        ctx.pendingRescans[0].resolve(foreignSnapV2SameHead);
        const result = await rescanPromise;
        await flushMicrotasks(6);

        expect(result.applied).toBe(false);
        expect(result.staleSession).toBe(false);
        expect(repoStore.snapshot?.repoId).toBe(repoA);
        // 仓 A 被抑制的广播引用树刷新应自动补发，避免引用树滞后在 v1
        expect(ctx.pendingRefs).toHaveLength(1);
        ctx.pendingRefs[0].resolve(ctx.refsV2);
        await flushMicrotasks(8);
        expect(ctx.ui.repoRefs?.repoId).toBe(repoA);
        expect(ctx.ui.repoRefs?.stateVersion).toBe(2);
      } finally {
        ctx.cleanup();
      }
    }
  });

  it('P2-A：普通重扫 S2 取代补偿 S1 且 S1 先退出后，S2 同版本成功仍幂等补发唯一一次引用树刷新（升版成功不重复刷新）', async () => {
    for (const mode of ['same_version_v2', 'advanced_version_v3'] as const) {
      const repoId = `repo-p2-a-normal-rescan-${mode}`;
      repoStore.reset();
      const snapV1 = makeSnapshot({ repoId, stateVersion: 1, indexVersion: 1 });
      const snapV2 = makeSnapshot({ repoId, stateVersion: 2, indexVersion: 1 });
      const snapV3 = makeSnapshot({ repoId, stateVersion: 3, indexVersion: 1 });
      const refsV1 = makeRefs(repoId, 1);
      const refsV2 = makeRefs(repoId, 2);
      const refsV3 = makeRefs(repoId, 3);

      const ui = createShellViewState();
      ui.isShellMounted = true;
      const focusStore = createFocusStore();
      const repoOperationState = createRepoOperationState();
      const activityController = createActivityController({ activeRepoId: repoId });
      const isSameSession = (id: string, gen: number) =>
        ui.isSameActiveRepoSession(id, gen);

      const pendingRescans: Array<{
        resolve: (snap: RepoSnapshot) => void;
        reject: (err: unknown) => void;
      }> = [];
      const pendingRefs: Array<{
        resolve: (refs: RefTreeSnapshot) => void;
        reject: (err: unknown) => void;
      }> = [];

      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command === IPC_COMMANDS.REPO_PUSH) {
            const req = args?.request as { operationId: string };
            return {
              operationId: req.operationId,
              snapshot: snapV1,
              refs: {
                repoId,
                stateVersion: 1,
                headRef: 'refs/heads/main',
                headOid: snapV1.headOid,
                dirty: false,
                lastFetchTimestampMs: null,
                localBranches: [],
                remoteBranches: [],
                tags: [],
              },
              hasConflicts: false,
              rejectedNonFastForward: true,
              refreshFailed: true,
              refreshError: '写后状态扫描失败（git status 瞬时异常）',
              diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
            } satisfies SyncOperationResponse as T;
          }
          if (command === IPC_COMMANDS.REPO_LIST_REFS) {
            return (await new Promise<RefTreeSnapshot>((resolve, reject) => {
              pendingRefs.push({ resolve, reject });
            })) as T;
          }
          throw new Error(`未预期的 IPC 命令：${command}`);
        },
      });

      const refsLoader = createRefsLoader({
        isSameActiveRepoSession: isSameSession,
        getRepoRefs: () => ui.repoRefs,
        setRepoRefs: (refs) => {
          ui.repoRefs = refs;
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
        resetBranchCreateDialogState: () => ui.resetBranchCreateDialogState(),
        setBranchOpDialog: (d) => {
          ui.branchOpDialog = d;
        },
        getActiveView: () => ui.activeView,
        setActiveView: (v) => {
          ui.activeView = v;
        },
        setBookmarksSnapshot: () => {},
        setExternalBookmarksSnapshot: () => {},
        getExternalOpenWindowRegistry: () => ui.externalOpenWindowRegistry,
        setExternalOpenWindowRegistry: (next) => {
          ui.externalOpenWindowRegistry = next;
        },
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
        invokeRefreshRepoSnapshot: async () =>
          await new Promise<RepoSnapshot>((resolve, reject) => {
            pendingRescans.push({ resolve, reject });
          }),
      });
      const ipcSubscriptions = attachShellIpcSubscriptions({
        isMounted: () => ui.isShellMounted,
        handleWindowClosedLabel: () => {},
        handleRepoClosedId: () => {},
        syncStoresAfterSnapshotApplied: snapshotSync.syncStoresAfterSnapshotApplied,
        handleBroadcastSnapshot: repoSnapshot.handleBroadcastSnapshot,
        events: {
          snapshotUpdated: 'turret:repo-snapshot-updated',
          windowClosed: 'turret:window-closed',
          repoClosed: 'turret:repo-closed',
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
        rescanRepoSnapshotWithStatus: repoSnapshot.rescanRepoSnapshotWithStatus,
        applyTransactionalRepoAndRefs: repoSnapshot.applyTransactionalRepoAndRefs,
        cancelActiveSyncOperation: async () => true,
      });

      try {
        const gen = repoStore.selectRepo(repoId);
        expect(repoStore.applySnapshot(snapV1, { generation: gen })).toBe(true);
        snapshotSync.syncStoresAfterSnapshotApplied(snapV1, false, {
          skipRefsReload: true,
        });
        refsLoader.acceptTransactionalRefs(refsV1);
        await flushMicrotasks(4);

        // 1. 补偿扫描 S1 在途，同 HEAD 的 v2 广播到达 -> 广播侧引用刷新被延后
        await syncOps.runSyncPush();
        await flushMicrotasks(4);
        expect(pendingRescans).toHaveLength(1);

        emitLocalIpcEvent({
          eventName: 'turret:repo-snapshot-updated',
          repoId,
          stateVersion: snapV2.stateVersion,
          seq: snapV2.stateVersion,
          payload: { snapshot: snapV2 },
        });
        await flushMicrotasks(4);
        expect(repoStore.snapshot?.stateVersion).toBe(2);
        expect(ui.repoRefs?.stateVersion).toBe(1);
        expect(pendingRefs).toHaveLength(0);

        // 2. Working Copy 状态横幅错误重试触发普通 rescanRepoSnapshot() 启动 S2，取代 S1
        const s2Promise = repoSnapshot.rescanRepoSnapshot(repoId);
        expect(pendingRescans).toHaveLength(2);

        // 3. S1 先返回 v2：被 S2 取代，且 S2 仍在途，不抢发引用刷新（保留真实并发接管保护）
        pendingRescans[0].resolve(snapV2);
        await flushMicrotasks(8);
        expect(pendingRefs).toHaveLength(0);
        const refreshTask = activityController
          .getState()
          .tasks.find((t) => t.operationType === 'sync_compensating_refresh')!;
        expect(refreshTask.lines.map((l) => l.text).join('\n')).toContain(
          '补偿刷新已交由更新的刷新请求接管',
        );

        // 4. 普通 S2 返回（同版本 v2 或升版 v3）：
        //    - 同版本 v2 时 snapshotSync 不加载引用树，由普通重扫幂等补发唯一一次引用刷新；
        //    - 升版 v3 时 snapshotSync 已真实发起引用加载，幂等检查直接销账绝不重复刷新
        const s2TargetSnap = mode === 'same_version_v2' ? snapV2 : snapV3;
        const s2TargetRefs = mode === 'same_version_v2' ? refsV2 : refsV3;
        pendingRescans[1].resolve(s2TargetSnap);
        const s2ResultSnap = await s2Promise;
        expect(s2ResultSnap.stateVersion).toBe(s2TargetSnap.stateVersion);
        await flushMicrotasks(6);

        expect(pendingRefs).toHaveLength(1);
        pendingRefs[0].resolve(s2TargetRefs);
        await flushMicrotasks(8);

        expect(repoStore.snapshot?.stateVersion).toBe(s2TargetSnap.stateVersion);
        expect(ui.repoRefs?.stateVersion).toBe(s2TargetSnap.stateVersion);
        expect(pendingRefs).toHaveLength(1);
        expect(
          repoOperationState.getActiveNffEntry(repoStore.snapshot, gen)
            ?.refreshFailed,
        ).toBe(false);
      } finally {
        ipcSubscriptions.cleanup();
      }
    }
  });

  it('P2-B：复用已结束的广播引用 Promise R1 先失败后，后续引用请求 R2 成功恢复引用树不再误报失败；R2 在途判定接管；真正失败仍如实报告', async () => {
    for (const scenario of [
      'r1_failed_then_r2_recovered',
      'r1_failed_then_r2_in_flight',
      'r1_failed_without_r2',
      'r1_failed_and_r2_failed',
    ] as const) {
      const repoId = `repo-p2-b-${scenario}`;
      repoStore.reset();
      const oldHeadOid = '1111111111111111111111111111111111111111';
      const newHeadOid = '2222222222222222222222222222222222222222';
      const snapV1 = makeSnapshot({
        repoId,
        stateVersion: 1,
        indexVersion: 1,
        headOid: oldHeadOid,
      });
      const snapV2NewHead = makeSnapshot({
        repoId,
        stateVersion: 2,
        indexVersion: 1,
        headOid: newHeadOid,
      });
      const refsV2NewHead = makeRefs(repoId, 2, 'main', newHeadOid);

      const ui = createShellViewState();
      ui.isShellMounted = true;
      const focusStore = createFocusStore();
      const repoOperationState = createRepoOperationState();
      const activityController = createActivityController({ activeRepoId: repoId });
      const isSameSession = (id: string, gen: number) =>
        ui.isSameActiveRepoSession(id, gen);

      const pendingRescans: Array<{
        resolve: (snap: RepoSnapshot) => void;
        reject: (err: unknown) => void;
      }> = [];
      const pendingRefs: Array<{
        resolve: (refs: RefTreeSnapshot) => void;
        reject: (err: unknown) => void;
      }> = [];

      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command === IPC_COMMANDS.REPO_FETCH) {
            const req = args?.request as { operationId: string };
            return {
              operationId: req.operationId,
              snapshot: snapV1,
              refs: {
                repoId,
                stateVersion: 1,
                headRef: 'refs/heads/main',
                headOid: oldHeadOid,
                dirty: false,
                lastFetchTimestampMs: null,
                localBranches: [],
                remoteBranches: [],
                tags: [],
              },
              hasConflicts: false,
              rejectedNonFastForward: false,
              refreshFailed: true,
              refreshError: '写后状态扫描失败（git status 瞬时异常）',
              diagnosticOutput: 'From origin\n * branch main -> FETCH_HEAD',
            } satisfies SyncOperationResponse as T;
          }
          if (command === IPC_COMMANDS.REPO_LIST_REFS) {
            return (await new Promise<RefTreeSnapshot>((resolve, reject) => {
              pendingRefs.push({ resolve, reject });
            })) as T;
          }
          throw new Error(`未预期的 IPC 命令：${command}`);
        },
      });

      const refsLoader = createRefsLoader({
        isSameActiveRepoSession: isSameSession,
        getRepoRefs: () => ui.repoRefs,
        setRepoRefs: (refs) => {
          ui.repoRefs = refs;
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
        resetBranchCreateDialogState: () => ui.resetBranchCreateDialogState(),
        setBranchOpDialog: (d) => {
          ui.branchOpDialog = d;
        },
        getActiveView: () => ui.activeView,
        setActiveView: (v) => {
          ui.activeView = v;
        },
        setBookmarksSnapshot: () => {},
        setExternalBookmarksSnapshot: () => {},
        getExternalOpenWindowRegistry: () => ui.externalOpenWindowRegistry,
        setExternalOpenWindowRegistry: (next) => {
          ui.externalOpenWindowRegistry = next;
        },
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
        invokeRefreshRepoSnapshot: async () =>
          await new Promise<RepoSnapshot>((resolve, reject) => {
            pendingRescans.push({ resolve, reject });
          }),
      });
      const ipcSubscriptions = attachShellIpcSubscriptions({
        isMounted: () => ui.isShellMounted,
        handleWindowClosedLabel: () => {},
        handleRepoClosedId: () => {},
        syncStoresAfterSnapshotApplied: snapshotSync.syncStoresAfterSnapshotApplied,
        handleBroadcastSnapshot: repoSnapshot.handleBroadcastSnapshot,
        events: {
          snapshotUpdated: 'turret:repo-snapshot-updated',
          windowClosed: 'turret:window-closed',
          repoClosed: 'turret:repo-closed',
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
        rescanRepoSnapshotWithStatus: repoSnapshot.rescanRepoSnapshotWithStatus,
        applyTransactionalRepoAndRefs: repoSnapshot.applyTransactionalRepoAndRefs,
        cancelActiveSyncOperation: async () => true,
      });

      try {
        const gen = repoStore.selectRepo(repoId);
        expect(repoStore.applySnapshot(snapV1, { generation: gen })).toBe(true);
        snapshotSync.syncStoresAfterSnapshotApplied(snapV1, false, {
          skipRefsReload: true,
        });
        // 模拟此时引用树为空（或尚未加载）
        expect(ui.repoRefs).toBeNull();
        await flushMicrotasks(4);

        // 1. 无 NFF 记录的 Fetch 补偿 S1 在途（此时引用树为空），HEAD 变化广播启动 R1
        await syncOps.runSyncFetch();
        await flushMicrotasks(4);
        expect(pendingRescans).toHaveLength(1);
        expect(pendingRefs).toHaveLength(0);

        emitLocalIpcEvent({
          eventName: 'turret:repo-snapshot-updated',
          repoId,
          stateVersion: snapV2NewHead.stateVersion,
          seq: snapV2NewHead.stateVersion,
          payload: { snapshot: snapV2NewHead },
        });
        await flushMicrotasks(4);
        expect(repoStore.snapshot?.stateVersion).toBe(2);
        expect(pendingRefs).toHaveLength(1);

        // 2. R1 先失败结束（Promise 提前 settle 为 failed）
        pendingRefs[0].reject({
          code: 'ExternalLock',
          message: '广播引用请求 R1 瞬时失败',
          retryable: true,
          details: null,
        } satisfies CommandError);
        await flushMicrotasks(6);
        expect(ui.repoRefs).toBeNull();

        // 3. 按场景模拟切换 History 触发 R2（或不触发）
        let r2Promise: Promise<RefTreeSnapshot | null> | null = null;
        if (scenario !== 'r1_failed_without_r2') {
          r2Promise = refsLoader.loadRefsForActiveRepo(repoId, gen);
          expect(pendingRefs).toHaveLength(2);
          if (scenario === 'r1_failed_then_r2_recovered') {
            pendingRefs[1].resolve(refsV2NewHead);
            await r2Promise;
            await flushMicrotasks(4);
            expect(ui.repoRefs?.stateVersion).toBe(2);
            expect(ui.repoRefs?.headOid).toBe(newHeadOid);
          } else if (scenario === 'r1_failed_and_r2_failed') {
            pendingRefs[1].reject({
              code: 'GitCliFailed',
              message: '后续引用请求 R2 同样失败',
              retryable: true,
              details: null,
            } satisfies CommandError);
            await r2Promise;
            await flushMicrotasks(4);
            expect(ui.repoRefs).toBeNull();
          }
        }

        // 4. S1 随后返回 v2，补偿任务消费已结束的 R1 Promise
        pendingRescans[0].resolve(snapV2NewHead);
        await flushMicrotasks(10);

        const refreshTask = activityController
          .getState()
          .tasks.find((t) => t.operationType === 'sync_compensating_refresh')!;
        expect(refreshTask).toBeDefined();
        const fullText = refreshTask.lines.map((l) => l.text).join('\n');

        if (scenario === 'r1_failed_then_r2_recovered') {
          // 快照与引用树均已为 v2：绝不执行 failTask，绝不误报「补偿刷新引用树再次失败」
          expect(refreshTask.status).toBe('completed');
          expect(fullText).not.toContain('补偿刷新引用树再次失败');
          expect(fullText).toContain('补偿刷新结束：引用树已由后续刷新请求完成恢复');
          expect(repoOperationState.getSyncActivity(repoId).refreshFailed).toBe(
            false,
          );
          expect(ui.repoRefs?.stateVersion).toBe(2);
          expect(ui.repoRefs?.headOid).toBe(newHeadOid);
        } else if (scenario === 'r1_failed_then_r2_in_flight') {
          // R2 仍在途：准确识别为更新请求接管，绝不提前误报失败
          expect(refreshTask.status).toBe('completed');
          expect(fullText).not.toContain('补偿刷新引用树再次失败');
          expect(fullText).toContain(
            '补偿刷新快照已完成，引用树已交由更新的刷新请求接管',
          );
          // 随后 R2 返回后引用树成功落库 v2
          pendingRefs[1].resolve(refsV2NewHead);
          await r2Promise;
          await flushMicrotasks(4);
          expect(ui.repoRefs?.stateVersion).toBe(2);
        } else {
          // 真正的引用刷新失败（无 R2 或 R2 也失败）：必须如实执行 failTask 报告失败
          expect(refreshTask.status).toBe('failed');
          expect(fullText).toContain('补偿刷新引用树再次失败');
        }
      } finally {
        ipcSubscriptions.cleanup();
      }
    }
  });

  it('UI-1：Bookmarks 视图宽屏下短仓名 clone-small 无二阶段窃宽且放宽上限完整展示，仓库视图长仓名 + 长 Ref 在 1280px/900px 收缩共存', () => {
    const loadSrc = (relPath: string) =>
      fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');
    const appCss = loadSrc('src/app.css');
    const toolbarSrc = loadSrc('src/components/toolbar/Toolbar.svelte');
    const repoSummarySrc = loadSrc(
      'src/components/toolbar/ToolbarRepoSummary.svelte',
    );
    const shellViewBarSrc = loadSrc('src/app/ShellViewBar.svelte');

    const renderToolbarTree = (params: {
      activeView: 'bookmarks' | 'history';
      repoPath: string;
      branchName: string;
      historyRefLabel?: string;
    }) => {
      const snap = makeSnapshot({
        repoId: 'repo-ui1-bookmarks-check',
        worktreePath: params.repoPath,
        gitDirPath: `${params.repoPath}/.git`,
        headBranch: params.branchName,
      });
      const navHtml = render(ShellViewBar, {
        props: {
          embedded: true,
          activeView: params.activeView,
          hasRepo: true,
          amendActive: false,
          activeHistoryRefLabel: params.historyRefLabel ?? params.branchName,
          onSwitchWorkingCopy: () => {},
          onSwitchHistory: () => {},
          onSwitchBookmarks: () => {},
        },
      }).body;
      const html = render(Toolbar, {
        props: {
          activeView: params.activeView,
          snapshot: snap,
          refs: makeRefs(snap.repoId, 11, params.branchName),
          enableM11cControls: true,
          upstreamStatus: 'configured',
          pullStrategy: 'merge',
          bindNativeMenu: false,
          onOpenQuickly: () => {},
          viewNavigation: createSsrTestSnippet(navHtml),
        },
      }).body;
      const rootNode = { tag: 'html', children: [] };
      parseSsrHtmlToStaticDomTree(html, {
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
        ],
      });
      return { html, rootNode };
    };

    const sheets = [
      { source: appCss },
      { source: toolbarSrc, componentScope: 'Toolbar' },
      { source: repoSummarySrc, componentScope: 'ToolbarRepoSummary' },
      { source: shellViewBarSrc, componentScope: 'ShellViewBar' },
    ];
    const engine1280 = createStaticStyleEngine(sheets, {
      viewportWidth: 1280,
      colorScheme: 'light',
    });
    const engine900 = createStaticStyleEngine(sheets, {
      viewportWidth: 900,
      colorScheme: 'light',
    });

    // 1. Bookmarks 视图 + 短仓名 clone-small（11 字符）：放宽上限至 240px 且子项使用确定长度避免 Flex Pass 1/Pass 2 窃宽
    const bm = renderToolbarTree({
      activeView: 'bookmarks',
      repoPath: '/tmp/clone-small',
      branchName: 'main',
    });
    const bmHeader = findStaticNodeByTestId(bm.rootNode, 'toolbar-root')!;
    const bmSummary = findStaticNodeByTestId(bmHeader, 'toolbar-repo-summary')!;
    const bmSwitcher = findStaticNodeByTestId(bmSummary, 'toolbar-repo-switcher')!;
    const bmHead = findStaticNodeByTestId(bmSummary, 'toolbar-head-badge')!;
    const bmRepoName = findStaticNodeByTestId(bmSummary, 'toolbar-repo-name')!;

    expect(bmHeader.attributes?.['data-active-view']).toBe('bookmarks');
    expect(bmSummary.attributes?.['data-relaxed-width']).toBe('true');

    const bmSwitcherStyle1280 = engine1280.computeStyle(bmSwitcher);
    const bmHeadStyle1280 = engine1280.computeStyle(bmHead);
    const bmNameStyle1280 = engine1280.computeStyle(bmRepoName);
    const bmSwitcherMin1280 = parseCssPx(bmSwitcherStyle1280.get('min-width'))!;
    const bmSwitcherMax1280 = parseCssPx(bmSwitcherStyle1280.get('max-width'))!;
    const bmHeadMin1280 = parseCssPx(bmHeadStyle1280.get('min-width'))!;

    // 内部子项必须是纯确定像素（不含 100% 百分比包裹），彻底根除不定宽容器二阶段窃宽
    expect(bmSwitcherStyle1280.get('min-width')).not.toContain('%');
    expect(bmSwitcherStyle1280.get('max-width')).not.toContain('%');
    expect(bmHeadStyle1280.get('min-width')).not.toContain('%');
    // clone-small（11 字符 × ~7px + 48px 按钮固定占位 = 125px）严格 <= min-width(128px) <= max-width(240px)
    expect(bmSwitcherMin1280).toBeGreaterThanOrEqual(125);
    expect(bmSwitcherMax1280).toBeGreaterThanOrEqual(220);
    expect(bmHeadMin1280).toBeLessThanOrEqual(84);
    // 常规态分支徽章收紧左右内边距（4px×2=8px）与内部间距（2px×2=4px），压至 82px 下限时完整容纳「分支 main」（2+8+12+4+22+27=75px <= 82px）
    expect(bmHeadStyle1280.get('padding')).toBe('0 4px');
    expect(parseCssPx(bmHeadStyle1280.get('gap'))).toBe(2);
    expect(2 + 4 * 2 + 12 + 2 * 2 + 22 + 27).toBeLessThanOrEqual(bmHeadMin1280);
    expect(bmNameStyle1280.get('text-overflow')).toBe('ellipsis');
    expect(bmRepoName.attributes?.title).toContain('clone-small');

    // 2. History 仓库视图 + 超长仓名 + 长 Ref：保持紧凑上限、省略与 title，1280px 与 900px 收缩共存
    const longRepoName = 'super-long-enterprise-monorepo-workspace-name';
    const longRef = 'feature/platform/long-ref-name-ui1-regression-check';
    const hist = renderToolbarTree({
      activeView: 'history',
      repoPath: `/tmp/${longRepoName}`,
      branchName: longRef,
      historyRefLabel: longRef,
    });
    const histHeader = findStaticNodeByTestId(hist.rootNode, 'toolbar-root')!;
    const histSummary = findStaticNodeByTestId(histHeader, 'toolbar-repo-summary')!;
    const histSwitcher = findStaticNodeByTestId(histSummary, 'toolbar-repo-switcher')!;
    const histRepoName = findStaticNodeByTestId(histSummary, 'toolbar-repo-name')!;
    const histRefPill = findStaticNodeByTestId(histHeader, 'history-active-ref-pill')!;

    expect(histHeader.attributes?.['data-active-view']).toBe('history');
    expect(histSummary.attributes?.['data-relaxed-width']).toBe('false');
    expect(histRepoName.attributes?.title).toContain(longRepoName);
    expect(histRefPill.attributes?.title).toContain(longRef);

    const histSwitcherMax1280 = parseCssPx(
      engine1280.computeStyle(histSwitcher).get('max-width'),
    )!;
    const histSwitcherMax900 = parseCssPx(
      engine900.computeStyle(histSwitcher).get('max-width'),
    )!;
    expect(histSwitcherMax1280).toBeLessThan(bmSwitcherMax1280);
    expect(histSwitcherMax1280).toBeLessThanOrEqual(164);
    expect(histSwitcherMax900).toBeLessThanOrEqual(140);
  });

  it('UI-3 / P2-4：280px 中栏下两位（+10）与三位数（+128）溢出徽章完整展示，且统一按最大标签宽 44px 核算保住 >= 96px 提交标题预算', () => {
    const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
    const rowSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/commit-list/CommitListRow.svelte'),
      'utf8',
    );
    const graphCellSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/commit-list/CommitGraphCell.svelte'),
      'utf8',
    );
    const sheets = [
      { source: appCss },
      { source: rowSrc, componentScope: 'CommitListRow' },
      { source: graphCellSrc, componentScope: 'CommitGraphCell' },
    ];
    const engine1280 = createStaticStyleEngine(sheets, {
      viewportWidth: 1280,
      colorScheme: 'light',
    });
    const engine900 = createStaticStyleEngine(sheets, {
      viewportWidth: 900,
      colorScheme: 'light',
    });

    const parsePaddingHorizontal = (
      rawPadding: string | undefined,
    ): { left: number; right: number } => {
      const tokens = (rawPadding ?? '')
        .trim()
        .split(/\s+/)
        .map((t) => parseCssPx(t) ?? 0);
      if (tokens.length === 4) {
        return { right: tokens[1], left: tokens[3] };
      }
      if (tokens.length === 2) {
        return { right: tokens[1], left: tokens[1] };
      }
      const single = tokens[0] ?? 0;
      return { right: single, left: single };
    };

    const makeManyRefs = (count: number): string[] =>
      Array.from({ length: count }, (_, idx) =>
        idx === 0
          ? 'HEAD -> main'
          : idx === 1
            ? 'origin/main'
            : `tag: v1.0.${idx}`,
      );

    // 1. 8 泳道 Merge + 280px 中栏 + 10 枚引用（+10）与 128 枚引用（+128），同时覆盖 1280px 常规窗口与 900px 窄窗
    const makeOid = (n: number) => n.toString(16).padStart(40, '0');
    const baseEntry: CommitSummaryEntry = {
      oid: makeOid(1),
      shortOid: makeOid(1).slice(0, 7),
      parentOids: [],
      subject: 'Root',
      authorName: 'Kurisu',
      authorEmail: 'kurisu@example.invalid',
      authorTimestampSec: 1735300000,
      committerTimestampSec: 1735300000,
      isHead: false,
      isMerge: false,
      isRoot: true,
      refBadges: [],
    };
    const lanes: CommitSummaryEntry[] = Array.from({ length: 8 }, (_, i) => ({
      oid: makeOid(10 + i),
      shortOid: makeOid(10 + i).slice(0, 7),
      parentOids: [baseEntry.oid],
      subject: `Branch ${i}`,
      authorName: 'Kurisu',
      authorEmail: 'kurisu@example.invalid',
      authorTimestampSec: 1735300100 + i,
      committerTimestampSec: 1735300100 + i,
      isHead: false,
      isMerge: false,
      isRoot: false,
      refBadges: [],
    }));

    for (const viewportCase of [
      { windowWidth: 1280, engine: engine1280, expectedGraphWidth: 78 },
      { windowWidth: 900, engine: engine900, expectedGraphWidth: 86 },
    ] as const) {
      for (const totalRefs of [10, 128] as const) {
        const mergeEntry: CommitSummaryEntry = {
          oid: makeOid(200 + totalRefs),
          shortOid: makeOid(200 + totalRefs).slice(0, 7),
          parentOids: [lanes[0].oid, lanes[7].oid],
          subject: `Merge ${totalRefs} refs into main on narrow middle pane`,
          authorName: 'Kurisu',
          authorEmail: 'kurisu@example.invalid',
          authorTimestampSec: 1735300500,
          committerTimestampSec: 1735300500,
          isHead: true,
          isMerge: true,
          isRoot: false,
          refBadges: makeManyRefs(totalRefs),
        };
        const layout8 = computeCommitGraphLayout([mergeEntry, ...lanes, baseEntry]);
        const html = render(CommitListRow, {
          props: {
            entry: mergeEntry,
            virtualIndex: 0,
            top: 0,
            size: 52,
            activeSelectedOid: null,
            refs: null,
            graphRow: layout8.rows[0],
            graphMaxLanes: layout8.maxLanes,
            availableRowWidth: 280,
            windowWidth: viewportCase.windowWidth,
            onMouseDown: () => {},
            onActivate: () => {},
            onListKeyDown: () => {},
          },
        }).body;

        const root = { tag: 'html', children: [] };
        parseSsrHtmlToStaticDomTree(html, {
          parent: root,
          defaultScope: 'CommitListRow',
          scopeRules: [
            {
              componentScope: 'CommitGraphCell',
              match: ({ classes }) => classes.includes('commit-graph-cell'),
            },
          ],
        });
        const rowNode = findStaticNodeByTestId(root, 'commit-list-row')!;
        const graphSvgNode = findStaticNodeByTestId(root, 'commit-graph-svg')!;
        const subjectLineNode = findStaticNodeByClass(root, 'commit-subject-line')!;
        const groupNode = findStaticNodeByTestId(root, 'commit-ref-badges')!;
        const overflowNode = findStaticNodeByTestId(
          root,
          'commit-ref-overflow-badge',
        )!;
        const mergeTagNode = findStaticNodeByTestId(root, 'commit-merge-badge')!;

        const rowStyle = viewportCase.engine.computeStyle(rowNode);
        const subjectLineStyle = viewportCase.engine.computeStyle(subjectLineNode);
        const overflowStyle = viewportCase.engine.computeStyle(overflowNode);
        const mergeTagStyle = viewportCase.engine.computeStyle(mergeTagNode);

        const hiddenCount = Number(overflowNode.attributes?.['data-overflow-count']);
        expect(hiddenCount).toBe(totalRefs);
        expect(html).toContain(`+${totalRefs}`);

        // 溢出徽章彻底覆盖 .ref-badge 的截断样式，严禁压成 +…
        expect(readComputedFlexShrink(overflowStyle)).toBe(0);
        expect(overflowStyle.get('min-width')).toBe('max-content');
        expect(overflowStyle.get('max-width')).toBe('none');
        expect(overflowStyle.get('overflow')).toBe('visible');
        expect(overflowStyle.get('text-overflow')).toBe('clip');
        expect(overflowStyle.get('padding')).toBe('0 2px');

        // 提交图列宽不受多位数溢出徽章破坏，整列严格对齐
        const graphWidthPx = Number(graphSvgNode.attributes?.width);
        expect(graphWidthPx).toBe(viewportCase.expectedGraphWidth);

        const requiredOverflowPx = estimateCommitRefOverflowPillWidthPx(hiddenCount);
        const effectiveGroupMaxPx = Number(
          groupNode.attributes?.['data-group-effective-max-width-px'],
        );
        expect(effectiveGroupMaxPx).toBeGreaterThanOrEqual(requiredOverflowPx);

        // 统一使用生产 CSS 允许的最大标签宽度 44px（--commit-kind-tag-max-width）与真实计算出的行内边距/间距核算标题保底 >= 96px
        const kindTagMaxWidthPx = parseCssPx(mergeTagStyle.get('max-width'))!;
        expect(kindTagMaxWidthPx).toBe(COMMIT_KIND_TAG_WIDTH_PX);
        const rowPad = parsePaddingHorizontal(rowStyle.get('padding'));
        const rowGapPx = parseCssPx(rowStyle.get('gap'))!;
        const subjectLineGapPx = parseCssPx(subjectLineStyle.get('gap'))!;

        if (totalRefs === 10) {
          expect(rowNode.attributes?.['data-overflow-compact']).toBe('false');
          expect(effectiveGroupMaxPx).toBe(28);
          expect(subjectLineGapPx).toBe(COMMIT_SUBJECT_LINE_GAP_PX);
        } else {
          expect(rowNode.attributes?.['data-overflow-compact']).toBe('true');
          expect(effectiveGroupMaxPx).toBe(requiredOverflowPx);
          expect(rowPad.right).toBe(COMMIT_ROW_OVERFLOW_COMPACT_PAD_RIGHT_PX);
          expect(subjectLineGapPx).toBe(COMMIT_SUBJECT_LINE_COMPACT_GAP_PX);
        }

        const remainingSubjectPx =
          280 -
          (rowPad.left + rowPad.right + rowGapPx) -
          graphWidthPx -
          effectiveGroupMaxPx -
          (subjectLineGapPx + kindTagMaxWidthPx + subjectLineGapPx);
        expect(remainingSubjectPx).toBeGreaterThanOrEqual(
          MIN_COMMIT_SUBJECT_RESERVE_PX,
        );
      }
    }

    // 2. 单泳道普通提交 + 280px 中栏 + 129 枚引用（可见徽章 + +128 同显）：不激活紧凑模式、不增加组宽且保住 96px 标题
    const singleLaneManyEntry: CommitSummaryEntry = {
      oid: makeOid(500),
      shortOid: makeOid(500).slice(0, 7),
      parentOids: [baseEntry.oid],
      subject: 'Single lane commit with 129 refs on 280px middle pane',
      authorName: 'Kurisu',
      authorEmail: 'kurisu@example.invalid',
      authorTimestampSec: 1735300600,
      committerTimestampSec: 1735300600,
      isHead: true,
      isMerge: false,
      isRoot: false,
      refBadges: makeManyRefs(129),
    };
    const singleHtml = render(CommitListRow, {
      props: {
        entry: singleLaneManyEntry,
        virtualIndex: 0,
        top: 0,
        size: 52,
        activeSelectedOid: null,
        refs: null,
        availableRowWidth: 280,
        windowWidth: 1280,
        onMouseDown: () => {},
        onActivate: () => {},
        onListKeyDown: () => {},
      },
    }).body;
    const singleRoot = { tag: 'html', children: [] };
    parseSsrHtmlToStaticDomTree(singleHtml, {
      parent: singleRoot,
      defaultScope: 'CommitListRow',
    });
    const singleRow = findStaticNodeByTestId(singleRoot, 'commit-list-row')!;
    const singleGroup = findStaticNodeByTestId(singleRoot, 'commit-ref-badges')!;
    const singleOverflow = findStaticNodeByTestId(
      singleRoot,
      'commit-ref-overflow-badge',
    )!;
    const singleHiddenCount = Number(
      singleOverflow.attributes?.['data-overflow-count'],
    );
    expect(singleRow.attributes?.['data-overflow-compact']).toBe('false');
    expect(singleHiddenCount).toBeGreaterThanOrEqual(100);
    expect(Number(singleGroup.attributes?.['data-group-budget-px'])).toBe(128);
    expect(
      Number(singleGroup.attributes?.['data-group-effective-max-width-px']),
    ).toBe(128);
    expect(280 - 26 - 26 - 128 - COMMIT_SUBJECT_LINE_GAP_PX).toBeGreaterThanOrEqual(
      MIN_COMMIT_SUBJECT_RESERVE_PX,
    );
  });
});
