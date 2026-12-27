// R5 定点收口回归测试：覆盖 R4 独立复审报告剩余全部 7 项 P2
// （R3-P2-06、R3-P2-07、R3-P2-10、R4-P2-01、R4-P2-02、R4-P2-03、R4-P2-04）。

import fs from 'node:fs';
import path from 'node:path';
import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type BranchOperationResponse,
  type CommandError,
  type RefEntry,
  type RefTreeSnapshot,
  type RepoSnapshot,
  type SyncOperationResponse,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import BranchOpDialog from '../../src/app/BranchOpDialog.svelte';
import { createBranchDialogController } from '../../src/app/branch-dialog-controller';
import type { BranchOpDialogState } from '../../src/app/branch-dialog-model';
import { createBranchMergeOperations } from '../../src/app/branch-merge-operations';
import {
  classifyBranchCommandError,
  type ShellNoticeInput,
  type ShellNoticePayload,
} from '../../src/app/branch-operation-feedback';
import { createBranchWriteOperations } from '../../src/app/branch-write-operations';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import { createRepoWriteOperations } from '../../src/app/repo-write-operations';
import { buildToolbarActivitySummary } from '../../src/app/shell-capabilities';
import ShellNotices from '../../src/app/ShellNotices.svelte';
import { createSyncOperations } from '../../src/app/sync-operations';
import {
  classifyRepoConflictError,
  classifySyncOperationOutcome,
  matchesStrictGitConflictDiagnosticText,
} from '../../src/app/sync-outcome';
import { createActivityController } from '../../src/components/toolbar/Activity.controller';
import { redactCommandError } from '../../src/components/toolbar/Activity.redact';
import {
  didOperationExitAdvanceToNextConflict,
  isRecoverableConflictError,
  resolveActivityTaskConflictDisplayState,
} from '../../src/components/toolbar/Activity.taskModel';
import { buildStatusBannerModel } from '../../src/components/working-copy/statusBannerModel';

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

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: 'repo-r5-unit',
    worktreePath: '/tmp/turret-r5-unit',
    gitDirPath: '/tmp/turret-r5-unit/.git',
    stateVersion: 1,
    indexVersion: 1,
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
  headOid: string,
  stateVersion = 1,
  extraLocalBranches: RefEntry[] = [],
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
        aheadBehind: { ahead: 0, behind: 0, diverged: false },
        remoteName: 'origin',
      },
      ...extraLocalBranches,
    ],
    remoteBranches: [],
    tags: [],
  };
}

function makeFeatureRef(shortName = 'feature/topic'): RefEntry {
  return {
    fullName: `refs/heads/${shortName}`,
    shortName,
    kind: 'LocalBranch',
    targetOid: '2222222222222222222222222222222222222222',
    isHead: false,
    upstreamFullName: null,
    aheadBehind: null,
    remoteName: null,
  };
}

function makeFakeSubmitEvent(): SubmitEvent {
  return {
    preventDefault: () => {},
  } as SubmitEvent;
}

describe('R5 定点收口回归：R3-P2-06/07/10 与 R4-P2-01～04', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    repoStore.reset();
  });

  it('R3-P2-06(a)：v9 发起 Pull/Merge、先收 v12 干净快照、后收 v10 Merging 冲突响应时，不重新激活冲突/不发通知/不切视图', async () => {
    const repoId = 'repo-r5-p2-06-stale';
    const oid = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
    const snapV9 = makeSnapshot({
      repoId,
      stateVersion: 9,
      indexVersion: 4,
      headOid: oid,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const staleConflictV10 = makeSnapshot({
      repoId,
      stateVersion: 10,
      indexVersion: 5,
      headOid: oid,
      operationKind: 'Merging',
      conflictCount: 1,
      conflictedPaths: ['stale.ts'],
    });
    const cleanV12 = makeSnapshot({
      repoId,
      stateVersion: 12,
      indexVersion: 6,
      headOid: oid,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });

    // 1. 远端 Pull 路径
    const gen = repoStore.selectRepo(repoId);
    expect(repoStore.applySnapshot(snapV9, { generation: gen })).toBe(true);

    const pullDeferred = createDeferred<SyncOperationResponse>();
    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_PULL) {
          return (await pullDeferred.promise) as T;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const activity = createActivityController({ activeRepoId: repoId });
    activity.syncRepoSnapshot?.(snapV9, { setActive: true });
    const opState = createRepoOperationState();
    const notices: ShellNoticeInput[] = [];
    let switchCount = 0;

    const syncOps = createSyncOperations({
      activityController: activity,
      sanitizeToolbarError: redactCommandError,
      redactActivityText: (t) => t,
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      getActiveRepoRefs: () => makeRefs(repoId, oid, repoStore.stateVersion),
      getActivePullStrategy: () => 'merge',
      repoOperationState: opState,
      setNotice: (n) => {
        notices.push(n);
      },
      switchToWorkingCopyView: () => {
        switchCount += 1;
      },
      loadRefsForActiveRepo: async () => makeRefs(repoId, oid, 12),
      rescanRepoSnapshot: async () => cleanV12,
      applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => {
        const applied = repoStore.applySnapshot(snapshot, {
          generation: capturedGen,
        });
        return { snapshotApplied: applied, refsApplied: applied };
      },
      cancelActiveSyncOperation: async () => true,
    });

    const pullPromise = syncOps.runSyncPull({ strategy: 'merge' });
    await Promise.resolve();

    // 在旧 Pull 响应回来之前，仓库已推进到 v12 干净快照
    expect(repoStore.applySnapshot(cleanV12, { generation: gen })).toBe(true);
    activity.syncRepoSnapshot?.(cleanV12, { setActive: true });

    // 旧 Pull 迟到返回 v10 Merging 冲突响应
    pullDeferred.resolve({
      operationId: 'op-stale-pull-v10',
      snapshot: staleConflictV10,
      refs: makeRefs(repoId, oid, 10),
      rejectedNonFastForward: false,
      hasConflicts: true,
      diagnosticOutput: 'CONFLICT (content): Merge conflict in stale.ts',
    });
    await pullPromise;

    const trackingAfterStalePull = activity
      .getState()
      .repoConflictTracking?.get(repoId);
    expect(repoStore.stateVersion).toBe(12);
    expect(trackingAfterStalePull?.snapshotStateVersion).toBe(12);
    expect(trackingAfterStalePull?.pendingRescanConflict).toBe(false);
    expect(activity.getSummary().conflictCount).toBe(0);
    expect(
      buildToolbarActivitySummary(activity.getState(), {
        activeRepoId: repoId,
        activeSnapshot: cleanV12,
      }).conflictCount,
    ).toBe(0);
    expect(notices).toHaveLength(0);
    expect(switchCount).toBe(0);

    const stalePullTask = activity.getState().tasks[0]!;
    expect(stalePullTask.status).toBe('conflict');
    expect(
      resolveActivityTaskConflictDisplayState(
        stalePullTask,
        activity.getState().tasks,
        {
          activeRepoId: repoId,
          activeSnapshot: cleanV12,
          repoConflictTracking: activity.getState().repoConflictTracking,
        },
      ),
    ).toBe('resolved_history');

    // 2. 分支 Merge 路径同样校验版本守卫延伸至 markConflict
    repoStore.reset();
    const mergeGen = repoStore.selectRepo(repoId);
    expect(repoStore.applySnapshot(snapV9, { generation: mergeGen })).toBe(true);
    const mergeActivity = createActivityController({ activeRepoId: repoId });
    mergeActivity.syncRepoSnapshot?.(snapV9, { setActive: true });
    const mergeOpState = createRepoOperationState();
    const mergeNotices: ShellNoticePayload[] = [];
    let mergeSwitchCount = 0;

    const mergeDeferred = createDeferred<BranchOperationResponse>();
    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_MERGE_BRANCH) {
          return (await mergeDeferred.promise) as T;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const mergeOps = createBranchMergeOperations({
      activityController: mergeActivity,
      sanitizeToolbarError: redactCommandError,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      repoOperationState: mergeOpState,
      setNotice: () => {},
      setStructuredNotice: (n) => {
        if (n !== null) {
          mergeNotices.push(n);
        }
      },
      getHistoryRefName: () => null,
      setHistoryRefName: () => {},
      clearSelectedCommitOid: () => {},
      applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => {
        const applied = repoStore.applySnapshot(snapshot, {
          generation: capturedGen,
        });
        return { snapshotApplied: applied, refsApplied: applied };
      },
      loadRefsForActiveRepo: async () => makeRefs(repoId, oid, 12),
      rescanRepoSnapshot: async () => cleanV12,
      switchToWorkingCopyView: () => {
        mergeSwitchCount += 1;
      },
      closeAllBranchDialogs: () => {},
      clearBranchDefaultStartPoint: () => {},
    });

    const mergePromise = mergeOps.executeMergeOrRebaseBranch({
      mode: 'merge',
      refArg: 'refs/heads/feature/stale',
      displayRef: 'feature/stale',
    });
    await Promise.resolve();

    expect(repoStore.applySnapshot(cleanV12, { generation: mergeGen })).toBe(true);
    mergeActivity.syncRepoSnapshot?.(cleanV12, { setActive: true });

    mergeDeferred.resolve({
      operationId: 'op-stale-merge-v10',
      snapshot: staleConflictV10,
      refs: makeRefs(repoId, oid, 10),
    });
    const mergeOutcome = await mergePromise;
    expect(mergeOutcome.conflictTakeover).toBe(false);
    expect(
      mergeActivity.getState().repoConflictTracking?.get(repoId)
        ?.pendingRescanConflict,
    ).toBe(false);
    expect(mergeActivity.getSummary().conflictCount).toBe(0);
    expect(mergeNotices).toHaveLength(0);
    expect(mergeSwitchCount).toBe(0);

    activity.dispose();
    mergeActivity.dispose();
  });

  it('R3-P2-06(b)：切仓期间外部中止 Merge 并转为新 Rebase 冲突（无中间干净快照）时，旧 Merge 任务保持 resolved_history 不复活', () => {
    const repoA = 'repo-r5-p2-06-a';
    const repoB = 'repo-r5-p2-06-b';
    const mergeConflictA = makeSnapshot({
      repoId: repoA,
      stateVersion: 10,
      indexVersion: 4,
      operationKind: 'Merging',
      conflictCount: 1,
      conflictedPaths: ['merge-only.ts'],
    });
    const cleanB = makeSnapshot({
      repoId: repoB,
      stateVersion: 3,
      indexVersion: 1,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const rebaseConflictA = makeSnapshot({
      repoId: repoA,
      stateVersion: 11,
      indexVersion: 5,
      operationKind: 'Rebasing',
      operationStep: 1,
      operationTotal: 2,
      conflictCount: 1,
      conflictedPaths: ['rebase-new.ts'],
    });
    const laterMergeConflictA = makeSnapshot({
      repoId: repoA,
      stateVersion: 12,
      indexVersion: 6,
      operationKind: 'Merging',
      conflictCount: 1,
      conflictedPaths: ['merge-later.ts'],
    });

    const activity = createActivityController({ activeRepoId: repoA });
    activity.syncRepoSnapshot?.(mergeConflictA, { setActive: true });

    const oldMergeTask = activity.startTask({
      operationId: 'op-merge-a-1',
      repoId: repoA,
      title: 'Merge feature/legacy',
      operationType: 'branch_merge',
    });
    activity.markConflict(
      oldMergeTask.taskId,
      {
        code: 'RepoConflict',
        message: 'CONFLICT (content): Merge conflict in merge-only.ts',
        retryable: false,
        details: {
          reason: 'merge_conflict',
          operationKind: 'Merging',
          conflictCount: 1,
          conflictedPaths: ['merge-only.ts'],
        },
      },
      {
        snapshotStateVersion: mergeConflictA.stateVersion,
        snapshotIndexVersion: mergeConflictA.indexVersion,
        operationKind: 'Merging',
      },
    );
    expect(
      resolveActivityTaskConflictDisplayState(
        activity.getTask(oldMergeTask.taskId)!,
        activity.getState().tasks,
        {
          activeRepoId: repoA,
          activeSnapshot: mergeConflictA,
          repoConflictTracking: activity.getState().repoConflictTracking,
        },
      ),
    ).toBe('active_conflict');

    // 切仓到 B
    activity.syncRepoSnapshot?.(cleanB, { setActive: true });
    expect(activity.getSummary().conflictCount).toBe(0);

    // 返回 A 时未观察到中间干净快照，直接看到新的 Rebase 冲突
    activity.syncRepoSnapshot?.(rebaseConflictA, { setActive: true });
    expect(activity.getSummary().conflictCount).toBe(1);
    expect(
      buildToolbarActivitySummary(activity.getState(), {
        activeRepoId: repoA,
        activeSnapshot: rebaseConflictA,
      }).conflictCount,
    ).toBe(1);
    expect(
      resolveActivityTaskConflictDisplayState(
        activity.getTask(oldMergeTask.taskId)!,
        activity.getState().tasks,
        {
          activeRepoId: repoA,
          activeSnapshot: rebaseConflictA,
          repoConflictTracking: activity.getState().repoConflictTracking,
        },
      ),
    ).toBe('resolved_history');

    // 即便后续再切到另一次 Merge 冲突，已被中断的旧 Merge 历史任务依然不可逆保持 resolved_history
    activity.syncRepoSnapshot?.(laterMergeConflictA, { setActive: true });
    expect(
      resolveActivityTaskConflictDisplayState(
        activity.getTask(oldMergeTask.taskId)!,
        activity.getState().tasks,
        {
          activeRepoId: repoA,
          activeSnapshot: laterMergeConflictA,
          repoConflictTracking: activity.getState().repoConflictTracking,
        },
      ),
    ).toBe('resolved_history');

    activity.dispose();
  });

  it('R3-P2-07：分支弹窗在补扫干净、补扫失败通用 reason: "conflict" 与 Checkout 覆盖保护三场景下，分类与正文均与主壳一致且无「发生冲突」前缀', async () => {
    const repoId = 'repo-r5-p2-07';
    const oid = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';
    const cleanSnap = makeSnapshot({
      repoId,
      stateVersion: 5,
      indexVersion: 2,
      headOid: oid,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const featureRef = makeFeatureRef('feature/hook-check');
    const refs = makeRefs(repoId, oid, 5, [featureRef]);

    const hookGenericConflictErr: CommandError = {
      code: 'RepoConflict',
      message: 'git merge 发生冲突：fatal: hook rejected docs/unmerged files.md',
      retryable: false,
      details: {
        reason: 'conflict',
        diagnostic: 'fatal: hook rejected docs/unmerged files.md',
      },
    };

    // 纯分类护栏：无有效冲突快照且仅凭通用 reason: "conflict" 不得误判为可恢复冲突
    expect(classifyRepoConflictError(hookGenericConflictErr, null)).toBe(
      'other_failure',
    );
    expect(isRecoverableConflictError(hookGenericConflictErr, null)).toBe(false);

    // 场景 1 & 2：Merge 返回上述错误，分别验证补扫成功干净与补扫失败
    for (const rescanShouldFail of [false, true]) {
      repoStore.reset();
      const gen = repoStore.selectRepo(repoId);
      repoStore.applySnapshot(cleanSnap, { generation: gen });

      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command === IPC_COMMANDS.REPO_MERGE_BRANCH) {
            throw hookGenericConflictErr;
          }
          throw new Error(`未预期的 IPC 命令：${command}`);
        },
      });

      const activity = createActivityController({ activeRepoId: repoId });
      activity.syncRepoSnapshot?.(cleanSnap, { setActive: true });
      const opState = createRepoOperationState();
      const shellNotices: ShellNoticePayload[] = [];
      let switchCount = 0;

      const mergeOps = createBranchMergeOperations({
        activityController: activity,
        sanitizeToolbarError: redactCommandError,
        invokeCancelBackendOperation: async () => {},
        isSameActiveRepoSession: (id, g) =>
          repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
        isAnyOperationBusy: () => false,
        repoOperationState: opState,
        setNotice: () => {},
        setStructuredNotice: (n) => {
          if (n !== null) {
            shellNotices.push(n);
          }
        },
        getHistoryRefName: () => null,
        setHistoryRefName: () => {},
        clearSelectedCommitOid: () => {},
        applyTransactionalRepoAndRefs: () => ({
          snapshotApplied: true,
          refsApplied: true,
        }),
        loadRefsForActiveRepo: async () => refs,
        rescanRepoSnapshot: async () => {
          if (rescanShouldFail) {
            throw new Error('模拟补偿重扫失败');
          }
          return cleanSnap;
        },
        switchToWorkingCopyView: () => {
          switchCount += 1;
        },
        closeAllBranchDialogs: () => {},
        clearBranchDefaultStartPoint: () => {},
      });

      let dialogState: BranchOpDialogState | null = null;
      const dialogCtrl = createBranchDialogController({
        guardBranchRecoveryBlocked: () => false,
        isAnyOperationBusy: () => false,
        isCanNewBranchNow: () => true,
        isCanCreateBranchFromExplicitRefNow: () => true,
        isCanCheckoutBranchNow: () => true,
        getActiveRepoRefs: () => refs,
        getActiveLocalBranchNames: () => ['main', 'feature/hook-check'],
        getBranchOpDialog: () => dialogState,
        setBranchOpDialog: (next) => {
          dialogState = next;
        },
        getBranchCreateOpenToken: () => 0,
        resetBranchCreateDialogState: () => {},
        openBranchCreateDialogState: () => 1,
        setNotice: () => {},
        setStructuredNotice: (n) => {
          if (n !== null) {
            shellNotices.push(n);
          }
        },
        switchToWorkingCopyView: () => {
          switchCount += 1;
        },
        sanitizeToolbarError: redactCommandError,
        isSameActiveRepoSession: (id, g) =>
          repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
        executeRenameBranch: async () => null,
        executeDeleteBranch: async () => null,
        executeMergeOrRebaseBranch: mergeOps.executeMergeOrRebaseBranch,
        executeCheckoutRef: async () => null,
      });

      dialogCtrl.openMergeBranchDialog(featureRef);
      expect(dialogState).not.toBeNull();
      await dialogCtrl.handleBranchOpDialogSubmit(makeFakeSubmitEvent());

      // 未错误接管冲突恢复流程
      expect(switchCount).toBe(0);
      expect(activity.getSummary().conflictCount).toBe(0);
      expect(activity.getState().tasks[0]?.status).toBe('failed');

      const lastShellNotice = shellNotices.at(-1)!;
      expect(lastShellNotice.category).toBe('rejected');
      expect(lastShellNotice.title).toContain('操作被拒绝');

      expect(dialogState).not.toBeNull();
      const renderedDialog = render(BranchOpDialog, {
        props: {
          dialog: dialogState!,
          checkoutOptions: [],
          renameValidation: { valid: true, error: null },
          headBranch: 'main',
          headKind: 'Normal',
          headOid: oid,
          onClose: () => {},
          onSubmit: () => {},
          onDialogChange: () => {},
        },
      }).body;

      expect(renderedDialog).toContain('data-error-category="rejected"');
      expect(renderedDialog).toContain('操作被拒绝（仓库状态受限）');
      expect(renderedDialog).not.toContain('存在未解决冲突');
      expect(renderedDialog).not.toContain('git merge 发生冲突');
      expect(renderedDialog).toContain(
        'fatal: hook rejected docs/unmerged files.md',
      );

      activity.dispose();
    }

    // 场景 3：Checkout 覆盖保护弹窗正文剥离「git checkout 发生冲突」前缀，且原始脱敏诊断保留在详情中
    repoStore.reset();
    const checkoutGen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(cleanSnap, { generation: checkoutGen });

    const overwriteRawStderr = [
      'error: Your local changes to the following files would be overwritten by checkout:',
      '\tdocs/Unresolved conflict.md',
      'Please commit your changes or stash them before you switch branches.',
      'Aborting (token=Bearer secret-checkout-token-xyz)',
    ].join('\n');
    const checkoutOverwriteErr: CommandError = {
      code: 'RepoConflict',
      message: `git checkout 发生冲突：${overwriteRawStderr}`,
      retryable: false,
      details: {
        reason: 'conflict',
        diagnostic: overwriteRawStderr,
      },
    };

    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_CHECKOUT_REF) {
          throw checkoutOverwriteErr;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const checkoutActivity = createActivityController({ activeRepoId: repoId });
    checkoutActivity.syncRepoSnapshot?.(cleanSnap, { setActive: true });
    const checkoutOpState = createRepoOperationState();
    const checkoutNotices: ShellNoticePayload[] = [];

    const writeOps = createBranchWriteOperations({
      activityController: checkoutActivity,
      sanitizeToolbarError: redactCommandError,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      repoOperationState: checkoutOpState,
      setNotice: () => {},
      setStructuredNotice: (n) => {
        if (n !== null) {
          checkoutNotices.push(n);
        }
      },
      getHistoryRefName: () => null,
      setHistoryRefName: () => {},
      clearSelectedCommitOid: () => {},
      applyTransactionalRepoAndRefs: () => ({
        snapshotApplied: true,
        refsApplied: true,
      }),
      loadRefsForActiveRepo: async () => refs,
      rescanRepoSnapshot: async () => cleanSnap,
      switchToWorkingCopyView: () => {},
      closeAllBranchDialogs: () => {},
      clearBranchDefaultStartPoint: () => {},
    });

    let checkoutDialogState: BranchOpDialogState | null = null;
    const checkoutDialogCtrl = createBranchDialogController({
      guardBranchRecoveryBlocked: () => false,
      isAnyOperationBusy: () => false,
      isCanNewBranchNow: () => true,
      isCanCreateBranchFromExplicitRefNow: () => true,
      isCanCheckoutBranchNow: () => true,
      getActiveRepoRefs: () => refs,
      getActiveLocalBranchNames: () => ['main', 'feature/hook-check'],
      getBranchOpDialog: () => checkoutDialogState,
      setBranchOpDialog: (next) => {
        checkoutDialogState = next;
      },
      getBranchCreateOpenToken: () => 0,
      resetBranchCreateDialogState: () => {},
      openBranchCreateDialogState: () => 1,
      setNotice: () => {},
      setStructuredNotice: (n) => {
        if (n !== null) {
          checkoutNotices.push(n);
        }
      },
      switchToWorkingCopyView: () => {},
      sanitizeToolbarError: redactCommandError,
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      executeRenameBranch: async () => null,
      executeDeleteBranch: async () => null,
      executeMergeOrRebaseBranch: async () => ({
        ok: false,
        conflictTakeover: false,
      }),
      executeCheckoutRef: writeOps.executeCheckoutRef,
    });

    checkoutDialogCtrl.openCheckoutBranchDialog();
    expect(checkoutDialogState).not.toBeNull();
    await checkoutDialogCtrl.handleBranchOpDialogSubmit(makeFakeSubmitEvent());

    const shellCheckoutNotice = checkoutNotices.at(-1)!;
    expect(shellCheckoutNotice.category).toBe('rejected');
    expect(shellCheckoutNotice.title).toBe('工作区改动保护（操作被拒绝）');

    const checkoutDialogHtml = render(BranchOpDialog, {
      props: {
        dialog: checkoutDialogState!,
        checkoutOptions: [],
        renameValidation: { valid: true, error: null },
        headBranch: 'main',
        headKind: 'Normal',
        headOid: oid,
        snapshot: cleanSnap,
        onClose: () => {},
        onSubmit: () => {},
        onDialogChange: () => {},
      },
    }).body;

    expect(checkoutDialogHtml).toContain('data-error-category="rejected"');
    expect(checkoutDialogHtml).toContain('工作区改动保护（操作被拒绝）');
    expect(checkoutDialogHtml).not.toContain('git checkout 发生冲突');
    expect(checkoutDialogHtml).not.toContain('发生冲突');
    expect(checkoutDialogHtml).toContain('branch-op-dialog-error-details');
    expect(checkoutDialogHtml).toContain(
      'Your local changes to the following files would be overwritten by checkout:',
    );
    expect(checkoutDialogHtml).not.toContain('secret-checkout-token-xyz');

    checkoutActivity.dispose();
  });

  it('R3-P2-10：进度账本顶部摘要与详细检查点口径一致，不残留高估完成度措辞且对齐全部待补项', () => {
    const repoRoot = process.cwd();
    const progressText = fs.readFileSync(
      path.join(repoRoot, 'docs/PROGRESS.md'),
      'utf8',
    );
    const topSection = progressText.split('\n').slice(0, 25).join('\n');

    expect(topSection).not.toContain('纯前端闭环');
    expect(topSection).not.toContain('本轮已修');
    expect(topSection).not.toContain('可闭环问题');
    expect(topSection).toContain('R3-P2-09');
    expect(topSection).toContain('并发别名打开');
    expect(topSection).toContain('Init');
    expect(topSection).toContain('G-M1.1 尚未通过');
    expect(topSection).toContain('SAFE-3');
    expect(topSection).toContain('12P');
  });

  it('R4-P2-01：成功 Fast-forward Pull 输出含 ` Merge conflict in README.md | 1 +` diffstat 时保持成功、不误判冲突', async () => {
    const repoId = 'repo-r5-p2-01';
    const oldOid = '1111111111111111111111111111111111111111';
    const newOid = '2222222222222222222222222222222222222222';
    const beforeSnap = makeSnapshot({
      repoId,
      stateVersion: 4,
      indexVersion: 2,
      headOid: oldOid,
      operationKind: 'None',
    });
    const afterCleanSnap = makeSnapshot({
      repoId,
      stateVersion: 5,
      indexVersion: 3,
      headOid: newOid,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const diffstatOutput = [
      'Updating 1111111..2222222',
      'Fast-forward',
      ' Merge conflict in README.md | 1 +',
      ' 1 file changed, 1 insertion(+)',
    ].join('\n');

    expect(matchesStrictGitConflictDiagnosticText(diffstatOutput)).toBe(false);

    const response: SyncOperationResponse = {
      operationId: 'op-r4p201-ff',
      snapshot: afterCleanSnap,
      refs: makeRefs(repoId, newOid, 5),
      rejectedNonFastForward: false,
      hasConflicts: false,
      diagnosticOutput: diffstatOutput,
      refreshFailed: false,
      refreshError: null,
    };

    const outcome = classifySyncOperationOutcome({
      kind: 'pull',
      title: 'Git Pull (Merge)',
      response,
      safeRefreshError: null,
    });
    expect(outcome.businessOutcome).toBe('success');
    expect(outcome.shouldSwitchToWorkingCopy).toBe(false);
    expect(outcome.notice.category).toBe('success');

    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(beforeSnap, { generation: gen });

    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_PULL) {
          return response as T;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const activity = createActivityController({ activeRepoId: repoId });
    activity.syncRepoSnapshot?.(beforeSnap, { setActive: true });
    const opState = createRepoOperationState();
    const notices: ShellNoticeInput[] = [];
    let switchCount = 0;

    const syncOps = createSyncOperations({
      activityController: activity,
      sanitizeToolbarError: redactCommandError,
      redactActivityText: (t) => t,
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      getActiveRepoRefs: () => makeRefs(repoId, oldOid, 4),
      getActivePullStrategy: () => 'merge',
      repoOperationState: opState,
      setNotice: (n) => {
        notices.push(n);
      },
      switchToWorkingCopyView: () => {
        switchCount += 1;
      },
      loadRefsForActiveRepo: async () => makeRefs(repoId, newOid, 5),
      rescanRepoSnapshot: async () => afterCleanSnap,
      applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => {
        const applied = repoStore.applySnapshot(snapshot, {
          generation: capturedGen,
        });
        return { snapshotApplied: applied, refsApplied: applied };
      },
      cancelActiveSyncOperation: async () => true,
    });

    await syncOps.runSyncPull({ strategy: 'merge' });

    expect(switchCount).toBe(0);
    expect(activity.getSummary().conflictCount).toBe(0);
    expect(
      activity.getState().repoConflictTracking?.get(repoId)
        ?.pendingRescanConflict,
    ).toBe(false);
    expect(activity.getState().tasks[0]?.status).toBe('completed');
    const notice = notices.at(-1);
    expect(notice !== undefined && notice !== null && typeof notice === 'object').toBe(
      true,
    );
    if (notice !== undefined && notice !== null && typeof notice === 'object') {
      expect(notice.category).toBe('success');
      expect(notice.level).toBe('success');
    }

    activity.dispose();
  });

  it('R4-P2-02：Pull 整合失败且写后补扫再次失败时 Activity 绝不显示已完成/exitCode 0；非成功刷新失败通知不含「同步写入已成功」', async () => {
    const repoId = 'repo-r5-p2-02';
    const oid = '3333333333333333333333333333333333333333';
    const staleCleanSnap = makeSnapshot({
      repoId,
      stateVersion: 6,
      indexVersion: 3,
      headOid: oid,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });

    // (a) Pull 整合失败 + refreshFailed: true + 空诊断 + 补偿重扫再次失败
    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(staleCleanSnap, { generation: gen });

    const pullResponse: SyncOperationResponse = {
      operationId: 'op-r4p202-pull',
      snapshot: staleCleanSnap,
      refs: makeRefs(repoId, oid, 6),
      rejectedNonFastForward: false,
      hasConflicts: true,
      diagnosticOutput: '',
      refreshFailed: true,
      refreshError: '同步写入已成功，但写后仓库快照刷新失败',
    };

    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_PULL) {
          return pullResponse as T;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const activity = createActivityController({ activeRepoId: repoId });
    activity.syncRepoSnapshot?.(staleCleanSnap, { setActive: true });
    const opState = createRepoOperationState();
    const notices: ShellNoticeInput[] = [];

    const syncOps = createSyncOperations({
      activityController: activity,
      sanitizeToolbarError: redactCommandError,
      redactActivityText: (t) => t,
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      getActiveRepoRefs: () => makeRefs(repoId, oid, 6),
      getActivePullStrategy: () => 'merge',
      repoOperationState: opState,
      setNotice: (n) => {
        notices.push(n);
      },
      switchToWorkingCopyView: () => {},
      loadRefsForActiveRepo: async () => null,
      rescanRepoSnapshot: async () => {
        throw new Error('模拟补偿重扫再次失败');
      },
      applyTransactionalRepoAndRefs: () => ({
        snapshotApplied: false,
        refsApplied: false,
      }),
      cancelActiveSyncOperation: async () => true,
    });

    await syncOps.runSyncPull({ strategy: 'merge' });

    const task = activity.getState().tasks[0]!;
    expect(task.status).toBe('failed');
    expect(task.status).not.toBe('completed');
    expect(task.exitCode).not.toBe(0);
    expect(task.percent).not.toBe(100);
    expect(activity.getSummary().completedCount).toBe(0);
    expect(activity.getSummary().failedCount).toBe(1);

    const lastNotice = notices.at(-1);
    if (lastNotice !== undefined && lastNotice !== null && typeof lastNotice === 'object') {
      expect(lastNotice.message).not.toContain('同步写入已成功');
    }

    // (b) 明确整合失败（零冲突 Merging + Hook 拒绝）且仅引用刷新失败：通知正文不含「同步写入已成功」
    const mergingZeroSnap = makeSnapshot({
      repoId,
      stateVersion: 7,
      indexVersion: 3,
      headOid: oid,
      operationKind: 'Merging',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const failedRefsOutcome = classifySyncOperationOutcome({
      kind: 'pull',
      title: 'Git Pull (Merge)',
      response: {
        operationId: 'op-r4p202-refs-fail',
        snapshot: mergingZeroSnap,
        refs: makeRefs(repoId, oid, 7),
        rejectedNonFastForward: false,
        hasConflicts: true,
        diagnosticOutput: 'fatal: cannot conclude merge (hook rejected)',
        refreshFailed: true,
        refreshError: '同步写入已成功，但后续引用树刷新失败',
      },
      safeRefreshError: '同步写入已成功，但后续引用树刷新失败',
    });
    expect(failedRefsOutcome.businessOutcome).toBe('failed');
    expect(failedRefsOutcome.notice.message).toContain('未能完成整合');
    expect(failedRefsOutcome.notice.message).toContain('后续引用树刷新失败');
    expect(failedRefsOutcome.notice.message).not.toContain('同步写入已成功');

    activity.dispose();
  });

  it('R4-P2-03：双重错误 { needsRecovery: true, writeSucceeded: false, primaryDetails: zeroConflict } 且补扫失败时，保留恢复状态并在主壳与错误卡片同时保留原 Hook 拒绝原因与刷新恢复提示', async () => {
    const repoId = 'repo-r5-p2-03';
    const oid = '4444444444444444444444444444444444444444';
    const beforeSnap = makeSnapshot({
      repoId,
      stateVersion: 8,
      indexVersion: 3,
      headOid: oid,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });

    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(beforeSnap, { generation: gen });

    const doubleErr: CommandError = {
      code: 'RepoConflict',
      message:
        "Write operation 'op-merge-double' failed (git merge 进入冲突状态：fatal: hook rejected merge commit) and post-write rescan also failed (index scan io error); recovery is required",
      retryable: false,
      details: {
        needsRecovery: true,
        writeSucceeded: false,
        operationId: 'op-merge-double',
        primaryError:
          'git merge 进入冲突状态：fatal: hook rejected merge commit',
        primaryErrorCode: 'RepoConflict',
        primaryDetails: {
          reason: 'merge_conflict',
          operationKind: 'Merging',
          conflictCount: 0,
          conflictedPaths: [],
          diagnostic: 'fatal: hook rejected merge commit',
        },
        rescanError: 'index scan io error',
        rescanErrorCode: 'IoError',
        rescanDetails: null,
      },
    };

    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_MERGE_BRANCH) {
          throw doubleErr;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const activity = createActivityController({ activeRepoId: repoId });
    activity.syncRepoSnapshot?.(beforeSnap, { setActive: true });
    const opState = createRepoOperationState();
    const shellNotices: ShellNoticePayload[] = [];

    const mergeOps = createBranchMergeOperations({
      activityController: activity,
      sanitizeToolbarError: redactCommandError,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      repoOperationState: opState,
      setNotice: () => {},
      setStructuredNotice: (n) => {
        if (n !== null) {
          shellNotices.push(n);
        }
      },
      getHistoryRefName: () => null,
      setHistoryRefName: () => {},
      clearSelectedCommitOid: () => {},
      applyTransactionalRepoAndRefs: () => ({
        snapshotApplied: false,
        refsApplied: false,
      }),
      loadRefsForActiveRepo: async () => null,
      rescanRepoSnapshot: async () => {
        throw new Error('模拟前端补偿重扫再次失败');
      },
      switchToWorkingCopyView: () => {},
      closeAllBranchDialogs: () => {},
      clearBranchDefaultStartPoint: () => {},
    });

    await expect(
      mergeOps.executeMergeOrRebaseBranch({
        mode: 'merge',
        refArg: 'refs/heads/feature/hook-double',
        displayRef: 'feature/hook-double',
      }),
    ).rejects.toMatchObject({ code: 'RepoConflict' });

    // 1. 恢复阻断状态必须保留
    expect(opState.isRepoNeedsRecovery(repoId)).toBe(true);
    expect(opState.getRecoveryReason(repoId)).toContain('刷新恢复');
    expect(opState.getRecoveryReason(repoId)).toContain(
      'fatal: hook rejected merge commit',
    );

    // 2. 主壳通知同时保留原始 Hook 拒绝原因与刷新恢复提示
    const shellNotice = shellNotices.at(-1)!;
    expect(shellNotice.category).toBe('rejected');
    expect(shellNotice.message).toContain('fatal: hook rejected merge commit');
    expect(shellNotice.message).toContain('刷新恢复');
    expect(shellNotice.message).not.toContain('进入冲突状态');
    expect(shellNotice.nextStep).toContain('刷新恢复');

    const noticesHtml = render(ShellNotices, {
      props: {
        showRecovery: opState.isRepoNeedsRecovery(repoId),
        recoveryReason: opState.getRecoveryReason(repoId),
        notice: shellNotice,
        noticeMeta: shellNotice,
        onRecover: () => {},
        onDismissNotice: () => {},
      },
    }).body;
    expect(noticesHtml).toContain('branch-recovery-banner');
    expect(noticesHtml).toContain('刷新恢复');
    expect(noticesHtml).toContain('fatal: hook rejected merge commit');

    // 3. Working Copy 错误卡片同时保留原始 Hook 拒绝原因与刷新恢复提示
    const bannerError = buildStatusBannerModel(
      beforeSnap,
      repoStore.lastError,
    ).error!;
    expect(bannerError.kind).toBe('error');
    expect(bannerError.message).toContain('fatal: hook rejected merge commit');
    expect(bannerError.message).toContain('刷新恢复');
    expect(bannerError.message).not.toContain('进入冲突状态');
    expect(bannerError.guidance).toContain('刷新恢复');

    activity.dispose();
  });

  it('R4-P2-04：Rebase 1/3 步已有冲突时 Skip 返回 Permission denied / Could not reset index file 且状态未推进，保留原冲突任务并展示实际失败诊断', async () => {
    const repoId = 'repo-r5-p2-04';
    const step1HeadOid = '5555555555555555555555555555555555555555';
    const rebaseStep1Conflict = makeSnapshot({
      repoId,
      stateVersion: 20,
      indexVersion: 7,
      headOid: step1HeadOid,
      operationKind: 'Rebasing',
      operationStep: 1,
      operationTotal: 3,
      conflictCount: 1,
      conflictedPaths: ['a'],
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: true,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: true,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });
    const rescanUnchangedSnap = makeSnapshot({
      ...rebaseStep1Conflict,
      stateVersion: 21,
      indexVersion: 7,
    });
    const skipFailedErr: CommandError = {
      code: 'RepoConflict',
      message: [
        "git rebase --skip: error: unable to unlink old 'a': Permission denied",
        "fatal: Could not reset index file to revision 'HEAD'.",
      ].join('\n'),
      retryable: false,
      details: null,
    };

    // 纯判断函数：步数/HEAD/Index/冲突路径均未变且报错为权限/重置失败 -> 必返回 false
    expect(
      didOperationExitAdvanceToNextConflict({
        action: 'skip',
        beforeSnapshot: rebaseStep1Conflict,
        afterSnapshot: rescanUnchangedSnap,
        error: skipFailedErr,
      }),
    ).toBe(false);

    // 正向对照：若步数推进到 2/3 并出现新冲突（含本地化诊断），仍返回 true
    const rebaseStep2Conflict = makeSnapshot({
      ...rebaseStep1Conflict,
      stateVersion: 21,
      indexVersion: 8,
      operationStep: 2,
      operationTotal: 3,
      conflictCount: 1,
      conflictedPaths: ['b'],
    });
    expect(
      didOperationExitAdvanceToNextConflict({
        action: 'skip',
        beforeSnapshot: rebaseStep1Conflict,
        afterSnapshot: rebaseStep2Conflict,
        error: {
          code: 'RepoConflict',
          message: 'git rebase --skip: 无法应用后续提交，存在冲突',
          retryable: false,
          details: null,
        },
      }),
    ).toBe(true);

    // 完整操作链路验证
    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(rebaseStep1Conflict, { generation: gen });

    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          throw skipFailedErr;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const activity = createActivityController({ activeRepoId: repoId });
    activity.syncRepoSnapshot?.(rebaseStep1Conflict, { setActive: true });

    // 先建立原有的 Rebase 第 1 步活跃冲突任务
    const origRebaseTask = activity.startTask({
      operationId: 'op-orig-rebase-step1',
      repoId,
      title: 'Rebase onto main',
      operationType: 'branch_rebase',
    });
    activity.markConflict(
      origRebaseTask.taskId,
      {
        code: 'RepoConflict',
        message: 'CONFLICT (content): Merge conflict in a',
        retryable: false,
        details: {
          reason: 'rebase_conflict',
          operationKind: 'Rebasing',
          conflictCount: 1,
          conflictedPaths: ['a'],
        },
      },
      {
        snapshotStateVersion: rebaseStep1Conflict.stateVersion,
        snapshotIndexVersion: rebaseStep1Conflict.indexVersion,
        operationKind: 'Rebasing',
      },
    );

    const opState = createRepoOperationState();
    const notices: ShellNoticeInput[] = [];

    const writeOps = createRepoWriteOperations({
      activityController: activity,
      repoOperationState: opState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => {
        repoStore.applySnapshot(rescanUnchangedSnap, { generation: gen });
        return rescanUnchangedSnap;
      },
      syncStoresAfterSnapshotApplied: () => {},
      nextOperationId: (p) => `${p}-r4p204`,
      setNotice: (n) => {
        notices.push(n);
      },
    });

    await expect(writeOps.runRepoOperationExit('skip')).rejects.toMatchObject({
      code: 'RepoConflict',
    });

    // 1. 原 Rebase 冲突任务严禁归档为 resolved_history，保持 active_conflict
    expect(
      resolveActivityTaskConflictDisplayState(
        activity.getTask(origRebaseTask.taskId)!,
        activity.getState().tasks,
        {
          activeRepoId: repoId,
          activeSnapshot: rescanUnchangedSnap,
          repoConflictTracking: activity.getState().repoConflictTracking,
        },
      ),
    ).toBe('active_conflict');
    expect(activity.getSummary().conflictCount).toBe(1);
    expect(activity.getSummary().failedCount).toBe(1);

    // 2. Skip 任务本身标记为 failed 并携带实际失败诊断
    const skipTask = activity.getState().tasks[0]!;
    expect(skipTask.operationType).toBe('operation_exit');
    expect(skipTask.status).toBe('failed');
    expect(skipTask.errorSummary).toContain('Permission denied');

    // 3. 主壳通知明确展示实际失败诊断，绝不误报「已执行跳过当前提交」或「后续提交仍存在」
    const latestNotice = notices.at(-1)!;
    expect(typeof latestNotice === 'object' && latestNotice !== null).toBe(true);
    if (typeof latestNotice === 'object' && latestNotice !== null) {
      expect(latestNotice.category).toBe('error');
      expect(latestNotice.level).toBe('error');
      expect(latestNotice.message).toContain('Permission denied');
      expect(latestNotice.message).toContain('Could not reset index file');
      expect(latestNotice.message).not.toContain('已执行跳过当前提交');
      expect(latestNotice.message).not.toContain('后续提交仍存在');
    }

    // 4. Working Copy 错误卡片收到实际失败错误且不误归类为 conflict
    expect(repoStore.lastError).not.toBeNull();
    const bannerError = buildStatusBannerModel(
      rescanUnchangedSnap,
      repoStore.lastError,
    ).error!;
    expect(bannerError.kind).toBe('error');
    expect(bannerError.message).toContain('Permission denied');
    expect(bannerError.message).toContain('Could not reset index file');

    // 补充检查 classifyBranchCommandError 对未推进执行失败的直接分类
    const directClassified = classifyBranchCommandError(
      'operation_exit',
      skipFailedErr,
      '跳过当前提交',
      rescanUnchangedSnap,
    );
    expect(directClassified.category).toBe('error');
    expect(directClassified.message).toContain('Permission denied');

    activity.dispose();
  });
});
