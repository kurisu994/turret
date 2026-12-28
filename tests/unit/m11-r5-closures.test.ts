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
  COMMIT_SUBJECT_LINE_GAP_PX,
  MIN_COMMIT_SUBJECT_RESERVE_PX,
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
});
