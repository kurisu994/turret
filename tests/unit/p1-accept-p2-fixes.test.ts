// 第一阶段桌面验收第 1、2 步 P2 观察项单元测试：
// - P2-A：工作区错误卡片严格区分「脏工作区/未提交改动将被覆盖导致的切换拒绝」与「真实合并/变基/拣选冲突」；
// - P2-B：Activity 严格区分「进入可恢复冲突中间态（conflict）」与「真正失败/脏工作区拒绝（failed）」，确保状态映射穷尽、计数准确、完整保留冲突说明与终端输出。

import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type CommandError,
  type RepoSnapshot,
  type RefTreeSnapshot,
} from '$lib/ipc';
import { createActionsStore } from '$stores/actions.svelte';
import { repoStore } from '$stores/repo.svelte';
import { createBranchMergeOperations } from '../../src/app/branch-merge-operations';
import type { BranchOperationDeps } from '../../src/app/branch-operation-support';
import {
  classifyBranchCommandError,
  type ShellNoticePayload,
} from '../../src/app/branch-operation-feedback';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import { createRepoWriteOperations } from '../../src/app/repo-write-operations';
import { createSyncCancellation } from '../../src/app/sync-cancellation';
import { createSyncOperations } from '../../src/app/sync-operations';
import {
  classifyRepoConflictError,
  isDirtyWorktreeOverwriteError,
  isProtectiveRejectionError,
  type SyncActivityState,
} from '../../src/app/sync-outcome';
import Activity from '../../src/components/toolbar/Activity.svelte';
import { createActivityController } from '../../src/components/toolbar/Activity.controller';
import { isRecoverableConflictError } from '../../src/components/toolbar/Activity.taskModel';
import {
  getActivityStatusLabel,
  isTerminalActivityStatus,
  TERMINAL_ACTIVITY_STATUSES,
  type ActivityTaskStatus,
} from '../../src/components/toolbar/Activity.types';
import { createToolbarController } from '../../src/components/toolbar/Toolbar.controller';
import { createToolbarDockedFeedbackState } from '../../src/components/toolbar/Toolbar.feedbackState.svelte';
import ToolbarActivityToggle from '../../src/components/toolbar/ToolbarActivityToggle.svelte';
import StatusBanner from '../../src/components/working-copy/StatusBanner.svelte';
import {
  buildStatusBannerModel,
  classifyBannerErrorKind,
  getErrorGuidance,
} from '../../src/components/working-copy/statusBannerModel';

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: 'repo-p2-unit',
    worktreePath: '/tmp/turret-p2-unit',
    gitDirPath: '/tmp/turret-p2-unit/.git',
    stateVersion: 6,
    indexVersion: 2,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: '6c5b718000000000000000000000000000000001',
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [
      {
        repoPath: 'shared.txt',
        displayPath: 'shared.txt',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
        oldPath: null,
        isConflicted: false,
      },
    ],
    allowedActions: {
      hasStagedChanges: false,
      canCommit: false,
      canStage: true,
      canUnstage: false,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    },
    ...overrides,
  };
}

function makeRefs(repoId: string, headOid: string): RefTreeSnapshot {
  return {
    repoId,
    stateVersion: 6,
    headRef: 'refs/heads/main',
    headOid,
    dirty: true,
    lastFetchTimestampMs: null,
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: headOid,
        isHead: true,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
    ],
    remoteBranches: [],
    tags: [],
  };
}

afterEach(() => {
  setIpcTransportAdapter(null);
  repoStore.reset();
});

describe('P2-A：工作区错误卡片区分脏工作区覆盖拒绝与真实冲突', () => {
  const dirtyCheckoutErrWithReason: CommandError = {
    code: 'RepoConflict',
    message:
      'git switch 因工作区或暂存区存在会被覆盖的本地改动而拒绝执行: error: Your local changes to the following files would be overwritten by checkout: shared.txt Please commit your changes or stash them before you switch branches. Aborting',
    retryable: false,
    details: {
      reason: 'local_changes_would_be_overwritten',
      diagnostic:
        'error: Your local changes to the following files would be overwritten by checkout:\n\tshared.txt',
    },
    latestStateVersion: 6,
  };

  const dirtyCheckoutErrMessageOnly: CommandError = {
    code: 'RepoConflict',
    message:
      'error: Your local changes to the following files would be overwritten by checkout: shared.txt. Please commit your changes or stash them before you switch branches.',
    retryable: false,
    details: null,
    latestStateVersion: 6,
  };

  const realMergeConflictErr: CommandError = {
    code: 'RepoConflict',
    message:
      'git merge 进入冲突状态：CONFLICT (content): Merge conflict in shared.txt',
    retryable: false,
    details: {
      reason: 'merge_conflict',
      operationKind: 'Merging',
      conflictCount: 1,
      conflictedPaths: ['shared.txt'],
      diagnostic:
        'Auto-merging shared.txt\nCONFLICT (content): Merge conflict in shared.txt',
    },
    latestStateVersion: 7,
  };

  it('脏工作区覆盖拒绝（含结构化 reason 与纯消息兜底）均输出准确保护标题、标签与指引，且绝不出现“未解决冲突”', () => {
    const dirtyNoConflictSnap = makeSnapshot({
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });

    for (const err of [dirtyCheckoutErrWithReason, dirtyCheckoutErrMessageOnly]) {
      expect(isDirtyWorktreeOverwriteError(err, dirtyNoConflictSnap)).toBe(true);
      expect(classifyBannerErrorKind(err, dirtyNoConflictSnap)).toBe(
        'local_changes_overwritten',
      );

      const guidance = getErrorGuidance(err, dirtyNoConflictSnap);
      expect(guidance).toContain('本地改动');
      expect(guidance).toContain('完整保留');
      expect(guidance).toContain(
        '请先提交相关改动，或将改动安全保存到其他位置后重试。',
      );
      expect(guidance).not.toContain('暂存');
      expect(guidance).not.toContain('未解决冲突');

      const notice = classifyBranchCommandError('checkout', err, '检出 feature/x');
      expect(notice.level).toBe('error');
      expect(notice.category).toBe('rejected');
      expect(notice.nextStep).toContain(
        '请先提交相关改动，或将改动安全保存到其他位置后重试。',
      );
      expect(notice.nextStep).not.toContain('暂存');

      const model = buildStatusBannerModel(dirtyNoConflictSnap, err);
      expect(model.error).not.toBeNull();
      expect(model.error?.code).toBe('RepoConflict');
      expect(model.error?.kind).toBe('local_changes_overwritten');
      expect(model.error?.title).toBe('工作区改动保护（操作被拒绝）');
      expect(model.error?.codeLabel).toBe('本地改动保护');
      expect(model.error?.guidance).not.toContain('未解决冲突');

      const html = render(StatusBanner, {
        props: { snapshot: dirtyNoConflictSnap, lastError: err },
      }).body;
      expect(html).toContain('data-testid="status-banner-error"');
      expect(html).toContain('data-error-code="RepoConflict"');
      expect(html).toContain('data-error-kind="local_changes_overwritten"');
      expect(html).toContain('工作区改动保护（操作被拒绝）');
      expect(html).toContain('本地改动保护');
      expect(html).toContain('原有改动已完整保留');
      expect(html).not.toContain('未解决冲突');
    }
  });

  it('真实合并/变基/独立冲突场景仍保持原有冲突指引，不发生回归', () => {
    const mergingConflictSnap = makeSnapshot({
      operationKind: 'Merging',
      conflictCount: 1,
      conflictedPaths: ['shared.txt'],
      files: [
        {
          repoPath: 'shared.txt',
          displayPath: 'shared.txt',
          indexStatus: 'Conflicted',
          worktreeStatus: 'Conflicted',
          oldPath: null,
          isConflicted: true,
        },
      ],
    });
    const genericConflictErr: CommandError = {
      code: 'RepoConflict',
      message: 'working tree has unmerged paths',
      retryable: false,
      details: null,
    };

    for (const [snap, err] of [
      [mergingConflictSnap, realMergeConflictErr],
      [makeSnapshot(), realMergeConflictErr],
      [makeSnapshot(), genericConflictErr],
    ] as const) {
      expect(isDirtyWorktreeOverwriteError(err, snap)).toBe(false);
      expect(classifyBannerErrorKind(err, snap)).toBe('conflict');
      expect(getErrorGuidance(err, snap)).toBe(
        '工作区仍存在未解决冲突，请先完成冲突解决并暂存。',
      );
      const model = buildStatusBannerModel(snap, err);
      expect(model.error?.title).toBe('操作失败');
      expect(model.error?.codeLabel).toBe('RepoConflict');
      expect(model.error?.kind).toBe('conflict');
    }

    // P2-02 / R2-P2-06 独立裁决：即便快照正处于 Merging 冲突态，明确的本地覆盖保护拒绝仍判定为覆盖保护，并完整核验卡片模型与精确正向指引
    const expectedOverwriteGuidance =
      '工作区存在会被覆盖的本地改动，操作已安全拒绝且原有改动已完整保留。请先提交相关改动，或将改动安全保存到其他位置后重试。';
    expect(isDirtyWorktreeOverwriteError(dirtyCheckoutErrWithReason, mergingConflictSnap)).toBe(true);
    expect(classifyBannerErrorKind(dirtyCheckoutErrWithReason, mergingConflictSnap)).toBe(
      'local_changes_overwritten',
    );
    const overwriteGuidanceInMerging = getErrorGuidance(
      dirtyCheckoutErrWithReason,
      mergingConflictSnap,
    );
    expect(overwriteGuidanceInMerging).toBe(expectedOverwriteGuidance);
    expect(overwriteGuidanceInMerging).not.toContain('暂存');
    expect(overwriteGuidanceInMerging).not.toContain('未解决冲突');
    const overwriteModelInMerging = buildStatusBannerModel(
      mergingConflictSnap,
      dirtyCheckoutErrWithReason,
    );
    expect(overwriteModelInMerging.error).not.toBeNull();
    expect(overwriteModelInMerging.error?.code).toBe('RepoConflict');
    expect(overwriteModelInMerging.error?.kind).toBe('local_changes_overwritten');
    expect(overwriteModelInMerging.error?.title).toBe('工作区改动保护（操作被拒绝）');
    expect(overwriteModelInMerging.error?.codeLabel).toBe('本地改动保护');
    expect(overwriteModelInMerging.error?.guidance).toBe(expectedOverwriteGuidance);
    expect(overwriteModelInMerging.error?.guidance).not.toContain('暂存');
    expect(overwriteModelInMerging.error?.guidance).not.toContain('未解决冲突');

    const html = render(StatusBanner, {
      props: { snapshot: mergingConflictSnap, lastError: realMergeConflictErr },
    }).body;
    expect(html).toContain('data-error-kind="conflict"');
    expect(html).toContain('操作失败');
    expect(html).toContain('RepoConflict');
    expect(html).toContain('工作区仍存在未解决冲突，请先完成冲突解决并暂存。');
  });
});

describe('P2-B：Activity 区分可恢复冲突中间态（conflict）与真正失败（failed）', () => {
  it('状态映射、终态集合、取消门控、汇总计数与诊断输出保留均穷尽覆盖', async () => {
    const allStatuses: readonly ActivityTaskStatus[] = [
      'running',
      'completed',
      'conflict',
      'failed',
      'cancelled',
    ];
    expect(allStatuses.map((s) => getActivityStatusLabel(s))).toEqual([
      '运行中',
      '已完成',
      '冲突待解决',
      '失败',
      '已取消',
    ]);
    expect(TERMINAL_ACTIVITY_STATUSES.has('conflict')).toBe(true);
    expect(isTerminalActivityStatus('conflict')).toBe(true);
    expect(isTerminalActivityStatus('running')).toBe(false);

    let clock = 1_000;
    const activity = createActivityController({ now: () => clock });
    let cleanupCount = 0;

    const mergeTask = activity.startTask({
      operationId: 'op-merge-conflict-1',
      repoId: 'repo-p2b',
      title: 'Merge feature/conflict',
      operationType: 'branch_merge',
      cancellable: true,
      backendCancellable: true,
    });
    activity.bindTaskCleanup(mergeTask.taskId, () => {
      cleanupCount += 1;
    });

    clock = 1_450;
    const conflictErr: CommandError = {
      code: 'RepoConflict',
      message: '合并 feature/conflict 进入冲突状态',
      retryable: false,
      details: {
        reason: 'merge_conflict',
        operationKind: 'Merging',
        conflictCount: 1,
        conflictedPaths: ['shared.txt'],
        diagnostic:
          'Auto-merging shared.txt\nCONFLICT (content): Merge conflict in shared.txt',
      },
    };
    expect(activity.markConflict(mergeTask.taskId, conflictErr)).toBe(true);

    // 终态解绑、禁取消、拒收迟到输出，但保留完整冲突说明与终端诊断输出
    expect(cleanupCount).toBe(1);
    expect(activity.canCancel(mergeTask.taskId)).toBe(false);
    expect(await activity.requestCancel(mergeTask.taskId)).toBe(false);
    expect(
      activity.appendOutput(mergeTask.taskId, {
        stream: 'stdout',
        text: 'LATE_AFTER_CONFLICT',
      }),
    ).toBe(false);
    expect(activity.failTask(mergeTask.taskId, 'late fail')).toBe(false);

    const record = activity.getTask(mergeTask.taskId)!;
    expect(record.status).toBe('conflict');
    expect(record.subscriptionActive).toBe(false);
    expect(record.errorCode).toBe('RepoConflict');
    expect(record.errorSummary).toContain('合并 feature/conflict 进入冲突状态');
    expect(
      record.lines.some((line) => line.text.includes('CONFLICT (content)')),
    ).toBe(true);
    expect(
      record.lines.some((line) => line.text.includes('LATE_AFTER_CONFLICT')),
    ).toBe(false);

    // 汇总计数：冲突不计入红色失败数
    const summaryOnlyConflict = activity.getSummary();
    expect(summaryOnlyConflict.conflictCount).toBe(1);
    expect(summaryOnlyConflict.hasConflict).toBe(true);
    expect(summaryOnlyConflict.failedCount).toBe(0);
    expect(summaryOnlyConflict.hasFailure).toBe(false);

    // Activity 面板与工具栏开关渲染：均展示琥珀色冲突徽标而非红色失败 1
    const panelHtml = render(Activity, {
      props: { controller: activity, open: true },
    }).body;
    expect(panelHtml).toContain('data-conflict-count="1"');
    expect(panelHtml).toContain('data-failed-count="0"');
    expect(panelHtml).toContain('activity-badge-conflict');
    expect(panelHtml).toContain('冲突待解决 1');
    expect(panelHtml).not.toContain('activity-badge-failed');
    expect(panelHtml).toContain('status-pill-conflict');
    expect(panelHtml).toContain('activity-conflict-banner');
    expect(panelHtml).toContain('[冲突待解决]');
    expect(panelHtml).toContain('CONFLICT (content): Merge conflict in shared.txt');

    const toggleConflictHtml = render(ToolbarActivityToggle, {
      props: {
        activityOpen: false,
        activityControlsId: 'turret-activity-panel',
        effectiveActivity: summaryOnlyConflict,
        onToggle: () => {},
      },
    }).body;
    expect(toggleConflictHtml).toContain('data-testid="toolbar-activity-conflict-badge"');
    expect(toggleConflictHtml).toContain('冲突 1');
    expect(toggleConflictHtml).not.toContain('data-testid="toolbar-activity-failed-badge"');
    expect(toggleConflictHtml).not.toContain('activity-toggle-btn-failed');

    // 再新增一次真正失败的操作（含脏工作区覆盖拒绝）：必须计入 failedCount 并恢复失败样式
    const dirtyTask = activity.startTask({
      operationId: 'op-dirty-checkout-1',
      repoId: 'repo-p2b',
      title: 'Checkout feature/overwrite',
      operationType: 'branch_checkout',
    });
    expect(
      activity.failTask(dirtyTask.taskId, {
        code: 'RepoConflict',
        message: 'local changes would be overwritten',
        retryable: false,
        details: { reason: 'local_changes_would_be_overwritten' },
      }),
    ).toBe(true);

    const summaryMixed = activity.getSummary();
    expect(summaryMixed.conflictCount).toBe(1);
    expect(summaryMixed.failedCount).toBe(1);
    expect(summaryMixed.hasConflict).toBe(true);
    expect(summaryMixed.hasFailure).toBe(true);

    const toggleFailedHtml = render(ToolbarActivityToggle, {
      props: {
        activityOpen: false,
        activityControlsId: 'turret-activity-panel',
        effectiveActivity: summaryMixed,
        onToggle: () => {},
      },
    }).body;
    expect(toggleFailedHtml).toContain('data-testid="toolbar-activity-failed-badge"');
    expect(toggleFailedHtml).toContain('失败 1');
    expect(toggleFailedHtml).toContain('activity-toggle-btn-failed');

    // 清理已完成会连同 conflict / failed 终态记录一并清理
    expect(activity.clearFinishedTasks()).toBe(2);
    expect(activity.getSummary().totalCount).toBe(0);
    activity.dispose();
  });

  it('流式失败帧与 isRecoverableConflictError 严格区分可恢复冲突与脏工作区覆盖拒绝', () => {
    const cleanSnap = makeSnapshot({ operationKind: 'None', conflictCount: 0 });
    const mergingSnap = makeSnapshot({
      operationKind: 'Merging',
      conflictCount: 1,
      conflictedPaths: ['shared.txt'],
    });
    const dirtyOverwriteErr: CommandError = {
      code: 'RepoConflict',
      message: 'Your local changes to shared.txt would be overwritten by merge',
      retryable: false,
      details: { reason: 'local_changes_would_be_overwritten' },
    };
    const mergeConflictErr: CommandError = {
      code: 'RepoConflict',
      message: 'Merge conflict in shared.txt',
      retryable: false,
      details: {
        reason: 'merge_conflict',
        operationKind: 'Merging',
        conflictCount: 1,
        conflictedPaths: ['shared.txt'],
        diagnostic: 'CONFLICT (content): Merge conflict in shared.txt',
      },
    };
    const genericRepoConflict: CommandError = {
      code: 'RepoConflict',
      message: 'target directory locked by concurrent clone',
      retryable: false,
      details: null,
    };

    expect(isRecoverableConflictError(mergeConflictErr, mergingSnap)).toBe(true);
    expect(isRecoverableConflictError(mergeConflictErr)).toBe(true);
    expect(isRecoverableConflictError(dirtyOverwriteErr, cleanSnap)).toBe(false);
    expect(isRecoverableConflictError(dirtyOverwriteErr)).toBe(false);
    expect(isRecoverableConflictError(genericRepoConflict, cleanSnap)).toBe(false);
    expect(isRecoverableConflictError(genericRepoConflict)).toBe(false);

    const activity = createActivityController();

    // 1. 流式帧收到明确可恢复冲突 -> conflict
    const t1 = activity.startTask({
      operationId: 'op-stream-conflict',
      requestId: 'req-1',
      title: 'Merge stream',
      operationType: 'branch_merge',
    });
    expect(
      activity.ingestStreamFrame(t1.taskId, {
        kind: 'failed',
        operationId: 'op-stream-conflict',
        requestId: 'req-1',
        seq: 1,
        error: mergeConflictErr,
      }),
    ).toBe(true);
    expect(activity.getTask(t1.taskId)?.status).toBe('conflict');
    expect(activity.getSummary().failedCount).toBe(0);
    expect(activity.getSummary().conflictCount).toBe(1);

    // 2. 流式帧收到脏工作区覆盖拒绝 -> 必须为 failed 而非 conflict
    const t2 = activity.startTask({
      operationId: 'op-stream-dirty',
      requestId: 'req-2',
      title: 'Merge dirty reject',
      operationType: 'branch_merge',
    });
    expect(
      activity.ingestStreamFrame(t2.taskId, {
        kind: 'failed',
        operationId: 'op-stream-dirty',
        requestId: 'req-2',
        seq: 1,
        error: dirtyOverwriteErr,
      }),
    ).toBe(true);
    expect(activity.getTask(t2.taskId)?.status).toBe('failed');
    expect(activity.getSummary().failedCount).toBe(1);
    expect(activity.getSummary().conflictCount).toBe(1);

    activity.dispose();
  });

  it('Merge/Rebase 与 Continue 操作层：进入可恢复冲突记为 conflict，脏工作区覆盖拒绝仍记为 failed', async () => {
    const repoId = 'repo-p2b-ops';
    const baseOid = '1111111111111111111111111111111111111111';
    const baseSnap = makeSnapshot({
      repoId,
      stateVersion: 10,
      indexVersion: 4,
      headOid: baseOid,
    });
    const conflictSnap = makeSnapshot({
      repoId,
      stateVersion: 11,
      indexVersion: 5,
      headOid: baseOid,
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
    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(baseSnap, { generation: gen });

    let mode: 'merge_err_conflict' | 'merge_err_dirty' | 'rebase_ok_conflict' =
      'merge_err_conflict';
    let rescanTarget: RepoSnapshot = conflictSnap;

    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_MERGE_BRANCH) {
          if (mode === 'merge_err_conflict') {
            const err: CommandError = {
              code: 'RepoConflict',
              message: 'git merge 进入冲突状态：CONFLICT in shared.txt',
              retryable: false,
              details: {
                reason: 'merge_conflict',
                operationKind: 'Merging',
                conflictCount: 1,
                conflictedPaths: ['shared.txt'],
                diagnostic: 'CONFLICT (content): Merge conflict in shared.txt',
              },
            };
            throw err;
          }
          const dirtyErr: CommandError = {
            code: 'RepoConflict',
            message:
              'git merge 因工作区存在会被覆盖的本地改动而拒绝执行: Your local changes to shared.txt would be overwritten by merge',
            retryable: false,
            details: { reason: 'local_changes_would_be_overwritten' },
          };
          throw dirtyErr;
        }
        if (command === IPC_COMMANDS.REPO_REBASE_BRANCH) {
          const rebaseConflictSnap = makeSnapshot({
            repoId,
            stateVersion: 12,
            indexVersion: 6,
            headOid: baseOid,
            operationKind: 'Rebasing',
            operationStep: 1,
            operationTotal: 2,
            conflictCount: 1,
            conflictedPaths: ['shared.txt'],
          });
          return {
            operationId: 'op-rb-conflict',
            snapshot: rebaseConflictSnap,
            refs: makeRefs(repoId, baseOid),
          } as T;
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const nextConflictErr: CommandError = {
            code: 'RepoConflict',
            message: 'CONFLICT (content): Merge conflict in step2.ts',
            retryable: false,
            details: {
              reason: 'rebase_conflict',
              operationKind: 'Rebasing',
              conflictCount: 1,
              conflictedPaths: ['step2.ts'],
            },
          };
          throw nextConflictErr;
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    });

    const activityController = createActivityController();
    const repoOperationState = createRepoOperationState();
    const notices: Array<ShellNoticePayload | null> = [];
    const deps: BranchOperationDeps = {
      activityController,
      sanitizeToolbarError: (e) => e,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      repoOperationState,
      setNotice: () => {},
      setStructuredNotice: (n) => notices.push(n),
      getHistoryRefName: () => null,
      setHistoryRefName: () => {},
      clearSelectedCommitOid: () => {},
      applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => ({
        snapshotApplied: repoStore.applySnapshot(snapshot, { generation: capturedGen }),
        refsApplied: true,
      }),
      loadRefsForActiveRepo: async () => null,
      rescanRepoSnapshot: async () => {
        repoStore.applySnapshot(rescanTarget, { generation: gen });
        return rescanTarget;
      },
      switchToWorkingCopyView: () => {},
      closeAllBranchDialogs: () => {},
      clearBranchDefaultStartPoint: () => {},
    };
    const mergeOps = createBranchMergeOperations(deps);

    // 1) Merge 遭遇真实冲突（形态 B）-> Activity 标为 conflict，failedCount 保持 0
    mode = 'merge_err_conflict';
    rescanTarget = conflictSnap;
    const mergeConflictRes = await mergeOps.executeMergeOrRebaseBranch({
      mode: 'merge',
      refArg: 'refs/heads/feature/conflict',
      displayRef: 'feature/conflict',
    });
    expect(mergeConflictRes).toEqual({ ok: false, conflictTakeover: true });
    expect(activityController.getSummary().conflictCount).toBe(1);
    expect(activityController.getSummary().failedCount).toBe(0);
    expect(activityController.getState().tasks[0]?.status).toBe('conflict');

    // 2) Rebase 返回冲突快照（形态 A）-> 保留 2 条历史冲突记录，但当前待解决仅反映最新一步（1），不累加
    mode = 'rebase_ok_conflict';
    const rebaseConflictRes = await mergeOps.executeMergeOrRebaseBranch({
      mode: 'rebase',
      refArg: 'refs/heads/main',
      displayRef: 'main',
    });
    expect(rebaseConflictRes).toEqual({ ok: false, conflictTakeover: true });
    expect(
      activityController.getState().tasks.filter((t) => t.status === 'conflict'),
    ).toHaveLength(2);
    expect(activityController.getSummary().conflictCount).toBe(1);
    expect(activityController.getSummary().failedCount).toBe(0);
    expect(activityController.getState().tasks[0]?.status).toBe('conflict');

    // 3) 多步 Rebase Continue 命中下一步冲突 -> 保留 3 条历史冲突记录，但当前待解决保持 1，不随历史累加
    const resolvedStep1 = makeSnapshot({
      repoId,
      stateVersion: 13,
      indexVersion: 7,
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
    const step2Conflict = makeSnapshot({
      repoId,
      stateVersion: 14,
      indexVersion: 8,
      operationKind: 'Rebasing',
      operationStep: 2,
      operationTotal: 2,
      conflictCount: 1,
      conflictedPaths: ['step2.ts'],
    });
    repoStore.applySnapshot(resolvedStep1, { generation: gen });
    rescanTarget = step2Conflict;
    const repoWriteOps = createRepoWriteOperations({
      activityController,
      repoOperationState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => {
        repoStore.applySnapshot(rescanTarget, { generation: gen });
        return rescanTarget;
      },
      syncStoresAfterSnapshotApplied: () => {},
      nextOperationId: (p) => `${p}-p2b`,
      setNotice: () => {},
    });
    await expect(repoWriteOps.runRepoOperationExit('continue')).resolves.toBeUndefined();
    expect(
      activityController.getState().tasks.filter((t) => t.status === 'conflict'),
    ).toHaveLength(3);
    expect(activityController.getSummary().conflictCount).toBe(1);
    expect(activityController.getSummary().failedCount).toBe(0);

    // 4) 脏工作区覆盖拒绝（Merge 形态 B 且仓库已无冲突态）-> Activity 必须记为 failed，且最新快照无冲突后待解决归零、3 条历史冲突记录仍保留
    const cleanNonConflictSnap = makeSnapshot({
      repoId,
      stateVersion: 15,
      indexVersion: 8,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });
    repoStore.applySnapshot(cleanNonConflictSnap, { generation: gen });
    mode = 'merge_err_dirty';
    rescanTarget = cleanNonConflictSnap;
    await expect(
      mergeOps.executeMergeOrRebaseBranch({
        mode: 'merge',
        refArg: 'refs/heads/feature/overwrite',
        displayRef: 'feature/overwrite',
      }),
    ).rejects.toMatchObject({ code: 'RepoConflict' });
    expect(
      activityController.getState().tasks.filter((t) => t.status === 'conflict'),
    ).toHaveLength(3);
    expect(activityController.getSummary().conflictCount).toBe(0);
    expect(activityController.getSummary().failedCount).toBe(1);
    expect(activityController.getState().tasks[0]?.status).toBe('failed');

    activityController.dispose();
  });
});

describe('第 2 轮闭环回归：P2-01 至 P2-05', () => {
  it('P2-01：真实操作层 + 内存 IPC 覆盖 Abort 成功、Continue 成功、多步 Rebase 连续冲突与切仓隔离（历史冲突记录与日志完整保留）', async () => {
    const repoA = 'repo-p201-a';
    const repoB = 'repo-p201-b';
    const oidA = '2222222222222222222222222222222222222222';
    const oidB = '3333333333333333333333333333333333333333';

    const cleanSnapA = (v: number): RepoSnapshot =>
      makeSnapshot({
        repoId: repoA,
        worktreePath: '/tmp/repo-p201-a',
        gitDirPath: '/tmp/repo-p201-a/.git',
        stateVersion: v,
        indexVersion: v,
        headOid: oidA,
        operationKind: 'None',
        conflictCount: 0,
        conflictedPaths: [],
        files: [],
      });

    const mergingConflictSnapA = (v: number): RepoSnapshot =>
      makeSnapshot({
        repoId: repoA,
        worktreePath: '/tmp/repo-p201-a',
        gitDirPath: '/tmp/repo-p201-a/.git',
        stateVersion: v,
        indexVersion: v,
        headOid: oidA,
        operationKind: 'Merging',
        conflictCount: 1,
        conflictedPaths: ['shared.txt'],
        files: [
          {
            repoPath: 'shared.txt',
            displayPath: 'shared.txt',
            indexStatus: 'Conflicted',
            worktreeStatus: 'Conflicted',
            oldPath: null,
            isConflicted: true,
          },
        ],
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

    const mergingReadySnapA = (v: number): RepoSnapshot =>
      makeSnapshot({
        repoId: repoA,
        worktreePath: '/tmp/repo-p201-a',
        gitDirPath: '/tmp/repo-p201-a/.git',
        stateVersion: v,
        indexVersion: v,
        headOid: oidA,
        operationKind: 'Merging',
        conflictCount: 0,
        conflictedPaths: [],
        files: [],
        allowedActions: {
          hasStagedChanges: true,
          canCommit: false,
          canStage: false,
          canUnstage: true,
          canContinueOperation: true,
          canSkipOperation: false,
          canAbortOperation: true,
          canCreateBranchAtHead: true,
        },
      });

    const rebasingStepSnapA = (
      v: number,
      step: number,
      total: number,
      conflicted: string[],
    ): RepoSnapshot =>
      makeSnapshot({
        repoId: repoA,
        worktreePath: '/tmp/repo-p201-a',
        gitDirPath: '/tmp/repo-p201-a/.git',
        stateVersion: v,
        indexVersion: v,
        headOid: oidA,
        operationKind: 'Rebasing',
        operationStep: step,
        operationTotal: total,
        conflictCount: conflicted.length,
        conflictedPaths: conflicted,
        files: conflicted.map((p) => ({
          repoPath: p,
          displayPath: p,
          indexStatus: 'Conflicted' as const,
          worktreeStatus: 'Conflicted' as const,
          oldPath: null,
          isConflicted: true,
        })),
        allowedActions: {
          hasStagedChanges: conflicted.length === 0,
          canCommit: false,
          canStage: conflicted.length > 0,
          canUnstage: conflicted.length === 0,
          canContinueOperation: conflicted.length === 0,
          canSkipOperation: true,
          canAbortOperation: true,
          canCreateBranchAtHead: true,
        },
      });

    const cleanSnapB = makeSnapshot({
      repoId: repoB,
      worktreePath: '/tmp/repo-p201-b',
      gitDirPath: '/tmp/repo-p201-b/.git',
      stateVersion: 1,
      indexVersion: 1,
      headOid: oidB,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
      files: [],
    });

    const activityController = createActivityController();
    const repoOperationState = createRepoOperationState();

    let rescanTarget: RepoSnapshot = cleanSnapA(1);
    let exitBehavior: 'ok' | 'next_rebase_conflict' = 'ok';
    let rebaseReturnStep1: RepoSnapshot = rebasingStepSnapA(20, 1, 2, ['step1.ts']);

    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_MERGE_BRANCH) {
          const err: CommandError = {
            code: 'RepoConflict',
            message: 'git merge 进入冲突状态：CONFLICT (content): Merge conflict in shared.txt',
            retryable: false,
            details: {
              reason: 'merge_conflict',
              operationKind: 'Merging',
              conflictCount: 1,
              conflictedPaths: ['shared.txt'],
              diagnostic: 'CONFLICT (content): Merge conflict in shared.txt',
            },
          };
          throw err;
        }
        if (command === IPC_COMMANDS.REPO_REBASE_BRANCH) {
          return {
            operationId: 'op-rebase-step1',
            snapshot: rebaseReturnStep1,
            refs: makeRefs(repoA, oidA),
          } as T;
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          if (exitBehavior === 'next_rebase_conflict') {
            const err: CommandError = {
              code: 'RepoConflict',
              message:
                'git rebase --continue: CONFLICT (content): Merge conflict in step2.ts',
              retryable: false,
              details: null,
            };
            throw err;
          }
          return null as T;
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    });

    const currentGen = () => repoStore.selectionGeneration;
    const mergeOps = createBranchMergeOperations({
      activityController,
      sanitizeToolbarError: (e) => e,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      repoOperationState,
      setNotice: () => {},
      setStructuredNotice: () => {},
      getHistoryRefName: () => null,
      setHistoryRefName: () => {},
      clearSelectedCommitOid: () => {},
      applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => ({
        snapshotApplied: repoStore.applySnapshot(snapshot, { generation: capturedGen }),
        refsApplied: true,
      }),
      loadRefsForActiveRepo: async () => null,
      rescanRepoSnapshot: async () => {
        repoStore.applySnapshot(rescanTarget, { generation: currentGen() });
        return rescanTarget;
      },
      switchToWorkingCopyView: () => {},
      closeAllBranchDialogs: () => {},
      clearBranchDefaultStartPoint: () => {},
    });

    const writeOps = createRepoWriteOperations({
      activityController,
      repoOperationState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => {
        repoStore.applySnapshot(rescanTarget, { generation: currentGen() });
        return rescanTarget;
      },
      syncStoresAfterSnapshotApplied: () => {},
      nextOperationId: (p) => `${p}-p201`,
      setNotice: () => {},
    });

    // 场景 A：Merge 冲突 -> 待解决 1 -> Abort 成功 -> 历史冲突记录保留且诊断仍在，当前待解决归零
    const genA1 = repoStore.selectRepo(repoA);
    repoStore.applySnapshot(cleanSnapA(1), { generation: genA1 });
    activityController.syncRepoSnapshot?.(cleanSnapA(1), { setActive: true });

    rescanTarget = mergingConflictSnapA(2);
    await mergeOps.executeMergeOrRebaseBranch({
      mode: 'merge',
      refArg: 'refs/heads/feature/conflict',
      displayRef: 'feature/conflict',
    });
    expect(activityController.getSummary().conflictCount).toBe(1);
    expect(activityController.getSummary().hasConflict).toBe(true);
    expect(activityController.getSummary().failedCount).toBe(0);
    const mergeConflictTaskId = activityController.getState().tasks[0]!.taskId;

    exitBehavior = 'ok';
    rescanTarget = cleanSnapA(3);
    await writeOps.runRepoOperationExit('abort');
    expect(activityController.getSummary().conflictCount).toBe(0);
    expect(activityController.getSummary().hasConflict).toBe(false);
    expect(activityController.getSummary().failedCount).toBe(0);
    // 历史冲突记录本身与诊断输出必须原样保留
    const preservedAbortHistory = activityController.getTask(mergeConflictTaskId)!;
    expect(preservedAbortHistory.status).toBe('conflict');
    expect(
      preservedAbortHistory.lines.some((l) => l.text.includes('CONFLICT (content)')),
    ).toBe(true);
    const abortPanelHtml = render(Activity, {
      props: {
        controller: activityController,
        open: true,
        activeRepoId: repoA,
        activeSnapshot: cleanSnapA(3),
      },
    }).body;
    expect(abortPanelHtml).toContain('data-conflict-count="0"');
    expect(abortPanelHtml).not.toContain('冲突待解决 1');
    expect(abortPanelHtml).not.toContain('activity-badge-conflict');

    // 场景 B：Merge 冲突 -> 解决并暂存 -> Continue 成功 -> 当前待解决归零
    rescanTarget = mergingConflictSnapA(4);
    await mergeOps.executeMergeOrRebaseBranch({
      mode: 'merge',
      refArg: 'refs/heads/feature/conflict',
      displayRef: 'feature/conflict',
    });
    expect(activityController.getSummary().conflictCount).toBe(1);

    const readyMerge = mergingReadySnapA(5);
    repoStore.applySnapshot(readyMerge, { generation: genA1 });
    activityController.syncRepoSnapshot?.(readyMerge, { setActive: true });
    // R2-P2-01：冲突文件已清零、仍在 Merging 等待 Continue 时，归为「等待继续」而非「未解决冲突」
    expect(activityController.getSummary().conflictCount).toBe(0);
    expect(activityController.getSummary().pendingContinueCount).toBe(1);
    expect(activityController.getSummary().hasPendingContinue).toBe(true);

    exitBehavior = 'ok';
    rescanTarget = cleanSnapA(6);
    await writeOps.runRepoOperationExit('continue');
    expect(activityController.getSummary().conflictCount).toBe(0);
    expect(activityController.getSummary().hasConflict).toBe(false);
    expect(
      activityController.getState().tasks.filter((t) => t.status === 'conflict'),
    ).toHaveLength(2);

    // 场景 C：多步 Rebase 连续冲突 -> 待解决恒为 1 不累加 -> 切到干净仓 B -> 待解决为 0 -> 切回冲突仓 A -> 待解决恢复 1 -> 最终 Continue 成功归零
    rebaseReturnStep1 = rebasingStepSnapA(7, 1, 2, ['step1.ts']);
    await mergeOps.executeMergeOrRebaseBranch({
      mode: 'rebase',
      refArg: 'refs/heads/main',
      displayRef: 'main',
    });
    expect(activityController.getSummary().conflictCount).toBe(1);

    // 解决第 1 步，Continue 遇到第 2 步冲突
    const step1Resolved = rebasingStepSnapA(8, 1, 2, []);
    repoStore.applySnapshot(step1Resolved, { generation: genA1 });
    activityController.syncRepoSnapshot?.(step1Resolved, { setActive: true });
    exitBehavior = 'next_rebase_conflict';
    rescanTarget = rebasingStepSnapA(9, 2, 2, ['step2.ts']);
    await writeOps.runRepoOperationExit('continue');
    expect(
      activityController.getState().tasks.filter((t) => t.status === 'conflict'),
    ).toHaveLength(4);
    expect(activityController.getSummary().conflictCount).toBe(1);
    expect(activityController.getSummary().failedCount).toBe(0);

    // 切换到仓库 B（无冲突）：绝不把旧仓 A 的历史冲突计入新仓 B
    const genB = repoStore.selectRepo(repoB);
    repoStore.applySnapshot(cleanSnapB, { generation: genB });
    activityController.setActiveRepo?.(repoB);
    activityController.syncRepoSnapshot?.(cleanSnapB, { setActive: true });
    expect(activityController.getSummary().conflictCount).toBe(0);
    expect(activityController.getSummary().hasConflict).toBe(false);
    const repoBPanelHtml = render(Activity, {
      props: {
        controller: activityController,
        open: true,
        activeRepoId: repoB,
        activeSnapshot: cleanSnapB,
      },
    }).body;
    expect(repoBPanelHtml).toContain('data-conflict-count="0"');
    expect(repoBPanelHtml).not.toContain('activity-badge-conflict');

    // 切回仓库 A（仍在第 2 步冲突中）：当前待解决仍准确为 1
    const genA2 = repoStore.selectRepo(repoA);
    const step2Conflict = rebasingStepSnapA(9, 2, 2, ['step2.ts']);
    repoStore.applySnapshot(step2Conflict, { generation: genA2 });
    activityController.setActiveRepo?.(repoA);
    activityController.syncRepoSnapshot?.(step2Conflict, { setActive: true });
    expect(activityController.getSummary().conflictCount).toBe(1);

    // 解决第 2 步并 Continue 完成 Rebase -> 待解决归零，且真正失败与运行中不受影响
    const step2Resolved = rebasingStepSnapA(10, 2, 2, []);
    repoStore.applySnapshot(step2Resolved, { generation: genA2 });
    exitBehavior = 'ok';
    rescanTarget = cleanSnapA(11);
    await writeOps.runRepoOperationExit('continue');
    expect(activityController.getSummary().conflictCount).toBe(0);
    expect(activityController.getSummary().hasConflict).toBe(false);

    // 验证真正失败与运行中状态仍正常
    const runningTask = activityController.startTask({
      operationId: 'op-run-check',
      repoId: repoA,
      title: 'Git Fetch',
      operationType: 'sync_fetch',
    });
    expect(activityController.getSummary().hasRunning).toBe(true);
    expect(activityController.getSummary().runningCount).toBe(1);
    activityController.failTask(runningTask.taskId, {
      code: 'AuthFailed',
      message: 'authentication failed',
      retryable: false,
      details: null,
    });
    expect(activityController.getSummary().hasRunning).toBe(false);
    expect(activityController.getSummary().hasFailure).toBe(true);
    expect(activityController.getSummary().failedCount).toBe(1);

    activityController.dispose();
  });

  it('P2-02：保护性拒绝、缺少重扫快照、背景冲突与“Merging 但冲突文件为 0”四类实测场景绝不误判为可恢复冲突', async () => {
    const repoId = 'repo-p202';
    const baseOid = '4444444444444444444444444444444444444444';
    const cleanSnap = makeSnapshot({
      repoId,
      stateVersion: 1,
      indexVersion: 1,
      headOid: baseOid,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const otherConflictSnap = makeSnapshot({
      repoId,
      stateVersion: 2,
      indexVersion: 2,
      headOid: baseOid,
      operationKind: 'Merging',
      conflictCount: 1,
      conflictedPaths: ['unrelated.txt'],
      files: [
        {
          repoPath: 'unrelated.txt',
          displayPath: 'unrelated.txt',
          indexStatus: 'Conflicted',
          worktreeStatus: 'Conflicted',
          oldPath: null,
          isConflicted: true,
        },
      ],
    });
    const mergingZeroConflictsSnap = makeSnapshot({
      repoId,
      stateVersion: 3,
      indexVersion: 3,
      headOid: baseOid,
      operationKind: 'Merging',
      conflictCount: 0,
      conflictedPaths: [],
      files: [],
    });

    const ignoredProtectionErr: CommandError = {
      code: 'RepoConflict',
      message:
        '当前工作区存在被忽略的本地文件或目录，且无法可靠判定 merge 最终写入工作树的全部输出路径（merge-tree unavailable），已保守中止以保护本地改动',
      retryable: false,
      details: {
        reason: 'ignored_protection_output_paths_unverifiable',
        operation: 'merge',
      },
    };
    const localOverwriteErr: CommandError = {
      code: 'RepoConflict',
      message:
        'git merge 因工作区或暂存区存在会被覆盖的本地改动而拒绝执行: Your local changes to shared.txt would be overwritten by merge',
      retryable: false,
      details: {
        reason: 'local_changes_would_be_overwritten',
      },
    };
    const mergeCommitRejectedErr: CommandError = {
      code: 'RepoConflict',
      message: 'merge commit rejected by repository state policy',
      retryable: false,
      details: null,
    };

    // 纯分类断言
    expect(classifyRepoConflictError(ignoredProtectionErr)).toBe(
      'protective_rejection',
    );
    expect(isProtectiveRejectionError(ignoredProtectionErr)).toBe(true);
    expect(isRecoverableConflictError(ignoredProtectionErr, cleanSnap)).toBe(false);
    expect(isRecoverableConflictError(ignoredProtectionErr, null)).toBe(false);
    expect(isRecoverableConflictError(localOverwriteErr, otherConflictSnap)).toBe(
      false,
    );
    expect(
      isRecoverableConflictError(mergeCommitRejectedErr, mergingZeroConflictsSnap),
    ).toBe(false);
    expect(isRecoverableConflictError(mergeCommitRejectedErr, null)).toBe(false);

    // 卡片分类、标题、错误标签、卡片类型与精确正向指引完整断言（R2-P2-06：四场景均绝不得提示“未解决冲突”）
    const expectedProtectiveGuidance =
      '为保护工作区本地改动或被忽略文件，本次操作已保守中止且未修改仓库状态。请核对下方详细信息并妥善处理相关文件后重试。';
    const expectedOverwriteGuidance =
      '工作区存在会被覆盖的本地改动，操作已安全拒绝且原有改动已完整保留。请先提交相关改动，或将改动安全保存到其他位置后重试。';
    const expectedGenericRejectGuidance =
      '本次仓库操作被拒绝或未能完成，请查看下方详细诊断信息并核对当前仓库状态后重试。';

    expect(classifyBannerErrorKind(ignoredProtectionErr, cleanSnap)).toBe(
      'protective_rejection',
    );
    expect(getErrorGuidance(ignoredProtectionErr, cleanSnap)).toBe(
      expectedProtectiveGuidance,
    );
    const card1 = buildStatusBannerModel(cleanSnap, ignoredProtectionErr).error!;
    expect(card1.code).toBe('RepoConflict');
    expect(card1.kind).toBe('protective_rejection');
    expect(card1.title).toBe('写前安全保护（操作已中止）');
    expect(card1.codeLabel).toBe('写前保护拒绝');
    expect(card1.guidance).toBe(expectedProtectiveGuidance);
    expect(card1.guidance).not.toContain('未解决冲突');

    expect(classifyBannerErrorKind(ignoredProtectionErr, null)).toBe(
      'protective_rejection',
    );
    expect(getErrorGuidance(ignoredProtectionErr, null)).toBe(
      expectedProtectiveGuidance,
    );
    const card2 = buildStatusBannerModel(null, ignoredProtectionErr).error!;
    expect(card2.code).toBe('RepoConflict');
    expect(card2.kind).toBe('protective_rejection');
    expect(card2.title).toBe('写前安全保护（操作已中止）');
    expect(card2.codeLabel).toBe('写前保护拒绝');
    expect(card2.guidance).toBe(expectedProtectiveGuidance);
    expect(card2.guidance).not.toContain('未解决冲突');

    expect(classifyBannerErrorKind(localOverwriteErr, otherConflictSnap)).toBe(
      'local_changes_overwritten',
    );
    expect(getErrorGuidance(localOverwriteErr, otherConflictSnap)).toBe(
      expectedOverwriteGuidance,
    );
    const card3 = buildStatusBannerModel(otherConflictSnap, localOverwriteErr).error!;
    expect(card3.code).toBe('RepoConflict');
    expect(card3.kind).toBe('local_changes_overwritten');
    expect(card3.title).toBe('工作区改动保护（操作被拒绝）');
    expect(card3.codeLabel).toBe('本地改动保护');
    expect(card3.guidance).toBe(expectedOverwriteGuidance);
    expect(card3.guidance).not.toContain('暂存');
    expect(card3.guidance).not.toContain('未解决冲突');

    expect(
      classifyBannerErrorKind(mergeCommitRejectedErr, mergingZeroConflictsSnap),
    ).toBe('error');
    expect(
      getErrorGuidance(mergeCommitRejectedErr, mergingZeroConflictsSnap),
    ).toBe(expectedGenericRejectGuidance);
    const card4 = buildStatusBannerModel(
      mergingZeroConflictsSnap,
      mergeCommitRejectedErr,
    ).error!;
    expect(card4.code).toBe('RepoConflict');
    expect(card4.kind).toBe('error');
    expect(card4.title).toBe('操作失败');
    expect(card4.codeLabel).toBe('RepoConflict');
    expect(card4.guidance).toBe(expectedGenericRejectGuidance);
    expect(card4.guidance).not.toContain('未解决冲突');

    // 操作层实测全部 4 个场景
    let currentError: CommandError = ignoredProtectionErr;
    let rescanMode: 'clean' | 'fail' | 'other_conflict' | 'merging_zero' = 'clean';

    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_MERGE_BRANCH) {
          throw currentError;
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    });

    const runScenario = async (
      err: CommandError,
      mode: 'clean' | 'fail' | 'other_conflict' | 'merging_zero',
    ) => {
      repoStore.reset();
      const gen = repoStore.selectRepo(repoId);
      repoStore.applySnapshot(cleanSnap, { generation: gen });
      const activity = createActivityController();
      activity.syncRepoSnapshot?.(cleanSnap, { setActive: true });
      const opState = createRepoOperationState();
      currentError = err;
      rescanMode = mode;

      const mergeOps = createBranchMergeOperations({
        activityController: activity,
        sanitizeToolbarError: (e) => e,
        invokeCancelBackendOperation: async () => {},
        isSameActiveRepoSession: (id, g) =>
          repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
        isAnyOperationBusy: () => false,
        repoOperationState: opState,
        setNotice: () => {},
        setStructuredNotice: () => {},
        getHistoryRefName: () => null,
        setHistoryRefName: () => {},
        clearSelectedCommitOid: () => {},
        applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => ({
          snapshotApplied: repoStore.applySnapshot(snapshot, { generation: capturedGen }),
          refsApplied: true,
        }),
        loadRefsForActiveRepo: async () => null,
        rescanRepoSnapshot: async () => {
          if (rescanMode === 'fail') {
            throw new Error('rescan failed');
          }
          const next =
            rescanMode === 'other_conflict'
              ? otherConflictSnap
              : rescanMode === 'merging_zero'
                ? mergingZeroConflictsSnap
                : cleanSnap;
          repoStore.applySnapshot(next, { generation: gen });
          return next;
        },
        switchToWorkingCopyView: () => {},
        closeAllBranchDialogs: () => {},
        clearBranchDefaultStartPoint: () => {},
      });

      await expect(
        mergeOps.executeMergeOrRebaseBranch({
          mode: 'merge',
          refArg: 'refs/heads/feature/x',
          displayRef: 'feature/x',
        }),
      ).rejects.toMatchObject({ code: 'RepoConflict' });

      const summary = activity.getSummary();
      const tasks = activity.getState().tasks;
      const taskStatus = tasks[0]?.status;
      const conflictTaskCount = tasks.filter((t) => t.status === 'conflict').length;
      const bannerModel = buildStatusBannerModel(
        repoStore.snapshot,
        repoStore.lastError,
      );
      activity.dispose();
      return { summary, taskStatus, conflictTaskCount, bannerModel };
    };

    // 场景 1：保护性拒绝，重扫成功且无冲突
    const s1 = await runScenario(ignoredProtectionErr, 'clean');
    expect(s1.taskStatus).toBe('failed');
    expect(s1.summary.failedCount).toBe(1);
    expect(s1.summary.conflictCount).toBe(0);
    expect(s1.bannerModel.error).not.toBeNull();
    expect(s1.bannerModel.error?.code).toBe('RepoConflict');
    expect(s1.bannerModel.error?.kind).toBe('protective_rejection');
    expect(s1.bannerModel.error?.title).toBe('写前安全保护（操作已中止）');
    expect(s1.bannerModel.error?.codeLabel).toBe('写前保护拒绝');
    expect(s1.bannerModel.error?.guidance).toBe(expectedProtectiveGuidance);
    expect(s1.bannerModel.error?.guidance).not.toContain('未解决冲突');

    // 场景 2：保护性拒绝，重扫失败
    const s2 = await runScenario(ignoredProtectionErr, 'fail');
    expect(s2.taskStatus).toBe('failed');
    expect(s2.summary.failedCount).toBe(1);
    expect(s2.summary.conflictCount).toBe(0);
    expect(s2.bannerModel.error).not.toBeNull();
    expect(s2.bannerModel.error?.code).toBe('RepoConflict');
    expect(s2.bannerModel.error?.kind).toBe('protective_rejection');
    expect(s2.bannerModel.error?.title).toBe('写前安全保护（操作已中止）');
    expect(s2.bannerModel.error?.codeLabel).toBe('写前保护拒绝');
    expect(s2.bannerModel.error?.guidance).toBe(expectedProtectiveGuidance);
    expect(s2.bannerModel.error?.guidance).not.toContain('未解决冲突');

    // 场景 3：本地覆盖拒绝，重扫出现其他外部冲突：
    // 本次覆盖拒绝任务本身必须为 failed（绝不产生 conflict 任务），同时按 R3-P2-05 语义，
    // 仓库级摘要 conflictCount 独立于任务列表准确反映权威快照 otherConflictSnap 中已存在的外部真实冲突（1）
    const s3 = await runScenario(localOverwriteErr, 'other_conflict');
    expect(s3.taskStatus).toBe('failed');
    expect(s3.conflictTaskCount).toBe(0);
    expect(s3.summary.failedCount).toBe(1);
    expect(s3.summary.conflictCount).toBe(1);
    expect(s3.bannerModel.error).not.toBeNull();
    expect(s3.bannerModel.error?.code).toBe('RepoConflict');
    expect(s3.bannerModel.error?.kind).toBe('local_changes_overwritten');
    expect(s3.bannerModel.error?.title).toBe('工作区改动保护（操作被拒绝）');
    expect(s3.bannerModel.error?.codeLabel).toBe('本地改动保护');
    expect(s3.bannerModel.error?.guidance).toBe(expectedOverwriteGuidance);
    expect(s3.bannerModel.error?.guidance).not.toContain('暂存');
    expect(s3.bannerModel.error?.guidance).not.toContain('未解决冲突');

    // 场景 4：合并提交被拒，Merging 且冲突文件为 0
    const s4 = await runScenario(mergeCommitRejectedErr, 'merging_zero');
    expect(s4.taskStatus).toBe('failed');
    expect(s4.summary.failedCount).toBe(1);
    expect(s4.summary.conflictCount).toBe(0);
    expect(s4.bannerModel.error).not.toBeNull();
    expect(s4.bannerModel.error?.code).toBe('RepoConflict');
    expect(s4.bannerModel.error?.kind).toBe('error');
    expect(s4.bannerModel.error?.title).toBe('操作失败');
    expect(s4.bannerModel.error?.codeLabel).toBe('RepoConflict');
    expect(s4.bannerModel.error?.guidance).toBe(expectedGenericRejectGuidance);
    expect(s4.bannerModel.error?.guidance).not.toContain('未解决冲突');
  });

  it('P2-03：Continue 再次冲突在真实后端错误结构（details 为 null、诊断在 message）下保留终端日志且不重复追加', async () => {
    const repoId = 'repo-p203';
    const readyStep1 = makeSnapshot({
      repoId,
      stateVersion: 5,
      indexVersion: 3,
      operationKind: 'Rebasing',
      operationStep: 1,
      operationTotal: 2,
      conflictCount: 0,
      conflictedPaths: [],
      files: [],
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
    const step2Conflict = makeSnapshot({
      repoId,
      stateVersion: 6,
      indexVersion: 4,
      operationKind: 'Rebasing',
      operationStep: 2,
      operationTotal: 2,
      conflictCount: 1,
      conflictedPaths: ['step2.ts'],
      files: [
        {
          repoPath: 'step2.ts',
          displayPath: 'step2.ts',
          indexStatus: 'Conflicted',
          worktreeStatus: 'Conflicted',
          oldPath: null,
          isConflicted: true,
        },
      ],
    });

    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(readyStep1, { generation: gen });

    // 与后端 write_errors.rs:387-391 一致的真实错误结构：code=RepoConflict, details=null, message 含脱敏 Git 诊断
    const realContinueConflictErr: CommandError = {
      code: 'RepoConflict',
      message:
        'git rebase --continue: Auto-merging step2.ts\nCONFLICT (content): Merge conflict in step2.ts\nerror: could not apply 1a2b3c4... step2 commit',
      retryable: false,
      details: null,
    };

    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          throw realContinueConflictErr;
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    });

    const activity = createActivityController();
    const opState = createRepoOperationState();
    const writeOps = createRepoWriteOperations({
      activityController: activity,
      repoOperationState: opState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => {
        repoStore.applySnapshot(step2Conflict, { generation: gen });
        return step2Conflict;
      },
      syncStoresAfterSnapshotApplied: () => {},
      nextOperationId: (p) => `${p}-p203`,
      setNotice: () => {},
    });

    await expect(writeOps.runRepoOperationExit('continue')).resolves.toBeUndefined();

    const task = activity.getState().tasks[0]!;
    expect(task.status).toBe('conflict');
    expect(activity.getSummary().conflictCount).toBe(1);
    expect(activity.getSummary().failedCount).toBe(0);
    expect(task.lines.length).toBeGreaterThan(0);
    expect(
      task.lines.some((line) =>
        line.text.includes('CONFLICT (content): Merge conflict in step2.ts'),
      ),
    ).toBe(true);

    // 渲染 Activity 面板：必须展示诊断输出，不得出现“本次操作未产生终端输出”
    const panelHtml = render(Activity, {
      props: {
        controller: activity,
        open: true,
        selectedTaskId: task.taskId,
        activeRepoId: repoId,
        activeSnapshot: step2Conflict,
      },
    }).body;
    expect(panelHtml).toContain('CONFLICT (content): Merge conflict in step2.ts');
    expect(panelHtml).not.toContain('本次操作未产生终端输出');

    // 对照去重：当 details.stderr 与 details.diagnostic 已含相同诊断时，不重复追加
    const dedupTask = activity.startTask({
      operationId: 'op-dedup-p203',
      repoId,
      title: 'Merge dedup check',
      operationType: 'branch_merge',
    });
    const sameDiag = 'CONFLICT (content): Merge conflict in shared.txt';
    activity.markConflict(
      dedupTask.taskId,
      {
        code: 'RepoConflict',
        message: sameDiag,
        retryable: false,
        details: {
          reason: 'merge_conflict',
          stderr: sameDiag,
          diagnostic: sameDiag,
        },
      },
      { message: sameDiag },
    );
    const dedupLines = activity
      .getTask(dedupTask.taskId)!
      .lines.filter((line) => line.text.includes(sameDiag));
    expect(dedupLines).toHaveLength(1);

    activity.dispose();
  });

  it('P2-04：纯消息兜底优先识别标准覆盖拒绝并排除文件名干扰（含四例特殊路径与真实冲突对照）', () => {
    const cleanSnap = makeSnapshot({
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });

    const trickyPaths = [
      'shared.txt',
      'src/merge_head.ts',
      'docs/Merge Conflict.md',
      'app/冲突文件.svg',
    ];

    // 1. details: null 纯消息兜底：四例均必须识别为覆盖保护而非冲突
    for (const filePath of trickyPaths) {
      const errNullDetails: CommandError = {
        code: 'RepoConflict',
        message: `error: Your local changes to the following files would be overwritten by checkout:\n\t${filePath}\nPlease commit your changes or stash them before you switch branches.\nAborting`,
        retryable: false,
        details: null,
      };
      expect(classifyRepoConflictError(errNullDetails)).toBe(
        'dirty_worktree_overwrite',
      );
      expect(isDirtyWorktreeOverwriteError(errNullDetails, cleanSnap)).toBe(true);
      expect(isRecoverableConflictError(errNullDetails, cleanSnap)).toBe(false);
      expect(classifyBannerErrorKind(errNullDetails, cleanSnap)).toBe(
        'local_changes_overwritten',
      );
      expect(getErrorGuidance(errNullDetails, cleanSnap)).toContain(
        '请先提交相关改动，或将改动安全保存到其他位置后重试。',
      );
      expect(getErrorGuidance(errNullDetails, cleanSnap)).not.toContain(
        '未解决冲突',
      );

      // 单行拼接形式同样不能被文件名误导
      const singleLineErr: CommandError = {
        code: 'RepoConflict',
        message: `error: Your local changes to the following files would be overwritten by checkout: ${filePath} Please commit your changes or stash them before you switch branches.`,
        retryable: false,
        details: null,
      };
      expect(classifyRepoConflictError(singleLineErr)).toBe(
        'dirty_worktree_overwrite',
      );
      expect(isDirtyWorktreeOverwriteError(singleLineErr, cleanSnap)).toBe(true);

      // 2. 结构化 reason: local_changes_would_be_overwritten 下四例均正确
      const structuredErr: CommandError = {
        ...errNullDetails,
        details: { reason: 'local_changes_would_be_overwritten' },
      };
      expect(classifyRepoConflictError(structuredErr)).toBe(
        'dirty_worktree_overwrite',
      );
      expect(isDirtyWorktreeOverwriteError(structuredErr, cleanSnap)).toBe(true);
    }

    // 3. 标准 untracked 文件覆盖拒绝携带敏感词文件名同样识别为覆盖保护
    const untrackedOverwriteErr: CommandError = {
      code: 'RepoConflict',
      message:
        'error: The following untracked working tree files would be overwritten by checkout:\n\tdocs/Merge Conflict.md\nPlease move or remove them before you switch branches.\nAborting',
      retryable: false,
      details: null,
    };
    expect(classifyRepoConflictError(untrackedOverwriteErr)).toBe(
      'dirty_worktree_overwrite',
    );
    expect(isDirtyWorktreeOverwriteError(untrackedOverwriteErr, cleanSnap)).toBe(
      true,
    );

    // 4. 真实冲突消息绝不被误判为覆盖保护（即使文件名特殊）
    const realConflictMsgOnly: CommandError = {
      code: 'RepoConflict',
      message:
        'Auto-merging app/冲突文件.svg\nCONFLICT (content): Merge conflict in app/冲突文件.svg\nAutomatic merge failed; fix conflicts and then commit the result.',
      retryable: false,
      details: null,
    };
    expect(classifyRepoConflictError(realConflictMsgOnly)).toBe(
      'recoverable_conflict',
    );
    expect(isDirtyWorktreeOverwriteError(realConflictMsgOnly, cleanSnap)).toBe(
      false,
    );
    expect(isRecoverableConflictError(realConflictMsgOnly)).toBe(true);
    expect(classifyBannerErrorKind(realConflictMsgOnly, cleanSnap)).toBe(
      'conflict',
    );
  });
});

describe('R2-P1-01：外置同步反馈作用域隔离与关闭守卫单元测试', () => {
  it('ToolbarDockedFeedbackState 拒绝旧仓库、旧选择代次（含 A→B→A）、旧操作令牌与迟到取消结果回写', async () => {
    const snapA = makeSnapshot({ repoId: 'repo-a', stateVersion: 1 });
    const snapB = makeSnapshot({ repoId: 'repo-b', stateVersion: 1 });

    let activeSnapshot: RepoSnapshot | null = snapA;
    let activeGeneration = 1;
    let externalSyncState: SyncActivityState | null = {
      active: true,
      operationId: 'op-a-1',
      repoId: 'repo-a',
      selectionGeneration: 1,
      kind: 'fetch',
      phase: 'Fetching',
      percent: 40,
      message: null,
      authWaiting: false,
      authPromptHint: null,
      cancelling: false,
      refreshFailed: false,
      refreshError: null,
      lastError: null,
      lastNotice: null,
    };

    let resolveCancelSync!: (value: boolean) => void;
    let rejectCancelPush!: (reason?: unknown) => void;
    let cancelMode: 'sync' | 'push' = 'sync';

    const state = createToolbarDockedFeedbackState({
      getEnabled: () => true,
      getSnapshot: () => activeSnapshot,
      getSelectionGeneration: () => activeGeneration,
      getSyncState: () => externalSyncState,
      getRejectedNonFastForward: () => false,
      getNonFastForwardDetail: () => null,
      getOnCancelSync: () => async () => {
        if (cancelMode === 'sync') {
          return await new Promise<boolean>((resolve) => {
            resolveCancelSync = resolve;
          });
        }
        return await new Promise<boolean>((_resolve, reject) => {
          rejectCancelPush = reject;
        });
      },
      getOnDismissSyncError: () => undefined,
    });

    const errA: CommandError = {
      code: 'AuthFailed',
      message: 'ONLY_A_STALE',
      retryable: false,
      details: null,
    };
    const errB: CommandError = {
      code: 'GitCliFailed',
      message: 'ONLY_B_ACTIVE',
      retryable: true,
      details: null,
    };

    // 1. A(G1) 启动取消请求但尚未返回，随后切到 B(G2)
    const pendingSyncCancel = state.cancelSync();
    activeSnapshot = snapB;
    activeGeneration = 2;
    externalSyncState = null;
    state.resetOnRepoSwitch();

    // B(G2) 写入自身错误
    state.setLocalSyncFeedback({
      repoId: 'repo-b',
      selectionGeneration: 2,
      operationToken: 'sync-pull-b-2-1',
      pendingKind: null,
      localCancelling: false,
      localError: errB,
    });
    expect(state.syncFeedback?.effectiveError?.message).toBe('ONLY_B_ACTIVE');

    // A(G1) 的旧写入、旧取消结果与旧 Push 非快进回写全部被拒绝
    resolveCancelSync(false);
    await pendingSyncCancel;
    state.setLocalSyncFeedback({
      repoId: 'repo-a',
      selectionGeneration: 1,
      operationToken: 'sync-fetch-a-1-1',
      pendingKind: 'fetch',
      localCancelling: true,
      localError: errA,
    });
    state.setLocalPushFeedback({
      repoId: 'repo-a',
      selectionGeneration: 1,
      operationToken: 'push-a-1-1',
      pendingPush: false,
      localCancelling: false,
      localError: errA,
      localNonFastForwardRecord: {
        repoId: 'repo-a',
        branchName: 'main',
        headOid: snapA.headOid,
        detail: 'stale nff',
      },
    });
    expect(state.syncFeedback?.isRunning).toBe(false);
    expect(state.syncFeedback?.isCancelling).toBe(false);
    expect(state.syncFeedback?.effectiveError?.message).toBe('ONLY_B_ACTIVE');
    expect(state.pushFeedback?.effectiveError).toBeNull();
    expect(state.pushFeedback?.showNonFastForward).toBe(false);

    // 2. 切回同名仓 A(G3)：A(G1) 旧代次迟到写入与迟到取消异常均被拒绝
    activeSnapshot = snapA;
    activeGeneration = 3;
    externalSyncState = {
      active: true,
      operationId: 'op-a-push-3',
      repoId: 'repo-a',
      selectionGeneration: 3,
      kind: 'push',
      phase: 'Pushing',
      percent: 50,
      message: null,
      authWaiting: false,
      authPromptHint: null,
      cancelling: false,
      refreshFailed: false,
      refreshError: null,
      lastError: null,
      lastNotice: null,
    };
    state.resetOnRepoSwitch();

    cancelMode = 'push';
    const pendingPushCancel = state.cancelPush();
    // 再次切仓推进代次至 G4
    activeSnapshot = snapB;
    activeGeneration = 4;
    externalSyncState = null;
    state.resetOnRepoSwitch();

    rejectCancelPush(new Error('LATE_CANCEL_ERROR'));
    await pendingPushCancel;
    expect(state.pushFeedback?.effectiveError).toBeNull();
    expect(state.pushFeedback?.isCancelling).toBe(false);

    // 回到 A(G5) 后，A(G1) 旧代次错误依然被拒绝
    activeSnapshot = snapA;
    activeGeneration = 5;
    state.resetOnRepoSwitch();
    state.setLocalSyncFeedback({
      repoId: 'repo-a',
      selectionGeneration: 1,
      operationToken: 'sync-fetch-a-1-1',
      pendingKind: null,
      localCancelling: false,
      localError: errA,
    });
    expect(state.syncFeedback?.effectiveError).toBeNull();
  });

  it('handleDismissSyncError 仅清理归属当前活跃仓库、当前代次与对应通道的同步错误，绝不误清其他错误', () => {
    const repoB = 'repo-dismiss-b';
    const snapB = makeSnapshot({ repoId: repoB, stateVersion: 2 });
    const genB = repoStore.selectRepo(repoB);
    repoStore.applySnapshot(snapB, { generation: genB });

    const activity = createActivityController();
    const opState = createRepoOperationState();
    const syncOps = createSyncOperations({
      activityController: activity,
      sanitizeToolbarError: (e) => e,
      redactActivityText: (t) => t,
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      getActiveRepoRefs: () => null,
      getActivePullStrategy: () => 'merge',
      repoOperationState: opState,
      setNotice: () => {},
      switchToWorkingCopyView: () => {},
      loadRefsForActiveRepo: async () => null,
      rescanRepoSnapshot: async () => snapB,
      applyTransactionalRepoAndRefs: () => ({
        snapshotApplied: true,
        refsApplied: true,
      }),
      cancelActiveSyncOperation: async () => false,
    });

    const errBFetch: CommandError = {
      code: 'GitCliFailed',
      message: 'ONLY_B_FETCH',
      retryable: true,
      details: null,
    };
    const errAFetch: CommandError = {
      code: 'AuthFailed',
      message: 'ONLY_A_FETCH',
      retryable: false,
      details: null,
    };

    repoStore.setError(errBFetch, { repoId: repoB, source: 'sync' });
    opState.updateRepoSyncActivity(repoB, (prev) => ({
      ...prev,
      repoId: repoB,
      selectionGeneration: genB,
      kind: 'fetch',
      lastError: errBFetch,
    }));

    // 1. 旧仓库、旧代次、异通道（push / push_nff）与不匹配错误对象均不得清空 B 仓错误
    syncOps.handleDismissSyncError({
      repoId: 'repo-dismiss-a',
      selectionGeneration: genB,
      channel: 'sync',
      error: errBFetch,
    });
    expect(repoStore.lastError?.message).toBe('ONLY_B_FETCH');
    expect(opState.getSyncActivity(repoB).lastError?.message).toBe('ONLY_B_FETCH');

    syncOps.handleDismissSyncError({
      repoId: repoB,
      selectionGeneration: genB - 1,
      channel: 'sync',
      error: errBFetch,
    });
    expect(repoStore.lastError?.message).toBe('ONLY_B_FETCH');

    syncOps.handleDismissSyncError({
      repoId: repoB,
      selectionGeneration: genB,
      channel: 'push',
      error: errBFetch,
    });
    expect(repoStore.lastError?.message).toBe('ONLY_B_FETCH');
    expect(opState.getSyncActivity(repoB).lastError?.message).toBe('ONLY_B_FETCH');

    syncOps.handleDismissSyncError({
      repoId: repoB,
      selectionGeneration: genB,
      channel: 'push_nff',
      error: null,
    });
    expect(repoStore.lastError?.message).toBe('ONLY_B_FETCH');
    expect(opState.getSyncActivity(repoB).lastError?.message).toBe('ONLY_B_FETCH');

    syncOps.handleDismissSyncError({
      repoId: repoB,
      selectionGeneration: genB,
      channel: 'sync',
      error: errAFetch,
    });
    expect(repoStore.lastError?.message).toBe('ONLY_B_FETCH');
    expect(opState.getSyncActivity(repoB).lastError?.message).toBe('ONLY_B_FETCH');

    // 2. 归属当前活跃仓库、当前代次、匹配 sync 通道与错误身份的关闭请求正常清零
    syncOps.handleDismissSyncError({
      repoId: repoB,
      selectionGeneration: genB,
      channel: 'sync',
      error: errBFetch,
    });
    expect(repoStore.lastError).toBeNull();
    expect(opState.getSyncActivity(repoB).lastError).toBeNull();

    activity.dispose();
  });

  it('r2c-路径1：Toolbar.controller 按钮、快捷键、原生菜单与直接调用在切仓或换代次后拒绝写入过期 lastError', async () => {
    let activeRepoId: string | null = 'repo-ctrl-a';
    let activeGen = 1;
    const rejectors: {
      fetchA: ((err: unknown) => void) | null;
      pullA: ((err: unknown) => void) | null;
      refreshDirect: ((err: unknown) => void) | null;
    } = {
      fetchA: null,
      pullA: null,
      refreshDirect: null,
    };

    const actions = createActionsStore({
      deliveredWaves: new Set(['10P', '10E.3', '11C.3']),
    });
    const controller = createToolbarController({
      actions,
      getActiveRepoId: () => activeRepoId,
      getSelectionEpoch: () => activeGen,
      getRepoGeneration: () => activeGen,
      deliveredWaves: new Set(['10P', '10E.3', '11C.3']),
      dedupWindowMs: 0,
      getContext: () => ({
        focusScope: 'working_copy',
        isTextInputFocused: false,
        hasRepo: activeRepoId !== null,
        hasSelection: false,
        hasStagedChanges: false,
        hasUnstagedChanges: false,
        hasActiveOperation: false,
        hasUpstream: true,
        isBusy: false,
      }),
      onFetchRepo: () =>
        new Promise<void>((_resolve, reject) => {
          rejectors.fetchA = reject;
        }),
      onPullRepo: () =>
        new Promise<void>((_resolve, reject) => {
          rejectors.pullA = reject;
        }),
      onRefreshRepo: () =>
        new Promise<void>((_resolve, reject) => {
          rejectors.refreshDirect = reject;
        }),
    });

    // 1. A(G1) 通过快捷键发起 Fetch 并挂起，切到 B(G2) 后 A 迟到失败，绝不写入 lastError
    const fetchPromise = controller.handleKeyDown(
      { key: 'f', code: 'KeyF', metaKey: true, altKey: true },
      { platform: 'macos' },
    );
    activeRepoId = 'repo-ctrl-b';
    activeGen = 2;
    rejectors.fetchA?.({
      code: 'AuthFailed',
      message: '甲仓快捷键迟到错误',
      retryable: false,
      details: null,
      operationId: 'op-ctrl-a-fetch',
    } satisfies CommandError);
    await fetchPromise;
    expect(controller.getState().lastError).toBeNull();

    // 2. B(G2) 通过原生菜单发起 Pull 并挂起，回切到 B(G4)（同仓不同代次）后迟到失败，绝不写入 lastError
    const menuPullPromise = controller.dispatch('remote.pull', 'native_menu', {
      targetRepoId: 'repo-ctrl-b',
      expectedSelectionEpoch: 2,
    });
    activeGen = 4;
    rejectors.pullA?.({
      code: 'GitCliFailed',
      message: '旧代次菜单拉取迟到错误',
      retryable: true,
      details: null,
      operationId: 'op-ctrl-b-pull',
    } satisfies CommandError);
    await menuPullPromise;
    expect(controller.getState().lastError).toBeNull();

    // 3. 经 actionsStore.dispatchAction 直接调用在途失败但已换代次，同样拒绝写入 lastError
    const directPromise = actions.dispatchAction('repo.refresh', {
      focusScope: 'working_copy',
      isTextInputFocused: false,
      hasRepo: true,
      hasSelection: false,
      hasStagedChanges: false,
      hasUnstagedChanges: false,
      hasActiveOperation: false,
      hasUpstream: true,
      isBusy: false,
    });
    activeGen = 5;
    rejectors.refreshDirect?.({
      code: 'GitCliFailed',
      message: '旧代次直接刷新迟到错误',
      retryable: true,
      details: null,
    } satisfies CommandError);
    await directPromise;
    expect(controller.getState().lastError).toBeNull();

    // 4. 当前仓库当前代次自身失败仍正常写入并可关闭
    const ownRefreshPromise = controller.triggerFromButton('repo.refresh');
    rejectors.refreshDirect?.({
      code: 'GitCliFailed',
      message: '当前仓刷新失败',
      retryable: true,
      details: null,
    } satisfies CommandError);
    await ownRefreshPromise;
    expect(controller.getState().lastError?.message).toBe('当前仓刷新失败');
    controller.clearError();
    expect(controller.getState().lastError).toBeNull();

    controller.dispose();
  });

  it('r2c-路径3：A→B→A 回切后外置反馈隐藏旧代次进度与取消按钮，且 sync-cancellation 拒绝旧代次取消并阻断迟到取消错误', async () => {
    const repoA = 'repo-r2c-unit-cancel-a';
    const repoB = 'repo-r2c-unit-cancel-b';
    const snapA = makeSnapshot({ repoId: repoA, stateVersion: 1 });
    const snapB = makeSnapshot({ repoId: repoB, stateVersion: 1 });
    const genA1 = repoStore.selectRepo(repoA);
    repoStore.applySnapshot(snapA, { generation: genA1 });

    const activity = createActivityController();
    const opState = createRepoOperationState();
    const cancelInvocations: Array<{ opId: string; repoId: string | null }> = [];

    const cancellation = createSyncCancellation({
      activityController: activity,
      sanitizeToolbarError: (e) => e,
      invokeCancelBackendOperation: async (opId, repoId) => {
        cancelInvocations.push({ opId, repoId });
      },
      repoOperationState: opState,
    });

    opState.updateRepoSyncActivity(repoA, () => ({
      active: true,
      operationId: 'op-g1-fetch',
      repoId: repoA,
      selectionGeneration: genA1,
      kind: 'fetch',
      phase: 'Fetching',
      percent: 45,
      message: '正在获取远端对象',
      authWaiting: false,
      authPromptHint: null,
      cancelling: false,
      refreshFailed: false,
      refreshError: null,
      lastError: null,
      lastNotice: null,
    }));

    // 切 B 再切回 A（G3 > G1）
    const genB = repoStore.selectRepo(repoB);
    repoStore.applySnapshot(snapB, { generation: genB });
    const genA3 = repoStore.selectRepo(repoA);
    repoStore.applySnapshot(snapA, { generation: genA3 });
    expect(genA3).toBeGreaterThan(genA1);

    // 1. 外置反馈不得暴露旧代次活跃进度
    const docked = createToolbarDockedFeedbackState({
      getEnabled: () => true,
      getSnapshot: () => snapA,
      getSelectionGeneration: () => genA3,
      getSyncState: () => opState.getSyncActivity(repoA),
      getRejectedNonFastForward: () => false,
      getNonFastForwardDetail: () => null,
      getOnCancelSync: () => (opId) => cancellation.cancelActiveSyncOperation(opId),
      getOnDismissSyncError: () => undefined,
    });
    expect(docked.syncFeedback?.isRunning).toBe(false);
    expect(docked.syncFeedback?.activeOperationId).toBeNull();

    // 2. 在 G3 直接调用 cancelActiveSyncOperation 尝试取消 G1 操作，必须拒绝且零 IPC 派发
    const rejectedInG3 = await cancellation.cancelActiveSyncOperation('op-g1-fetch');
    expect(rejectedInG3).toBe(false);
    expect(cancelInvocations).toHaveLength(0);

    // 3. 在 G3 发起新操作并在 G3 触发取消（挂起）→ 再切到 B → 取消失败迟到返回，不得写入 lastError
    opState.updateRepoSyncActivity(repoA, () => ({
      active: true,
      operationId: 'op-g3-fetch',
      repoId: repoA,
      selectionGeneration: genA3,
      kind: 'fetch',
      phase: 'Fetching',
      percent: 30,
      message: '正在获取远端对象',
      authWaiting: false,
      authPromptHint: null,
      cancelling: false,
      refreshFailed: false,
      refreshError: null,
      lastError: null,
      lastNotice: null,
    }));

    const lateCancelRejector: { reject: ((err: unknown) => void) | null } = {
      reject: null,
    };
    const lateCancellation = createSyncCancellation({
      activityController: activity,
      sanitizeToolbarError: (e) => e,
      invokeCancelBackendOperation: async (opId, repoId) => {
        cancelInvocations.push({ opId, repoId });
        await new Promise<void>((_resolve, reject) => {
          lateCancelRejector.reject = reject;
        });
      },
      repoOperationState: opState,
    });

    const inFlightCancel = lateCancellation.cancelActiveSyncOperation('op-g3-fetch');
    expect(cancelInvocations).toHaveLength(1);
    expect(cancelInvocations[0]?.opId).toBe('op-g3-fetch');

    // 切 B 再切回 A（G5 > G3），然后 G3 的取消请求失败返回
    repoStore.selectRepo(repoB);
    const genA5 = repoStore.selectRepo(repoA);
    repoStore.applySnapshot(snapA, { generation: genA5 });
    lateCancelRejector.reject?.({
      code: 'Internal',
      message: '旧代次取消请求迟到失败',
      retryable: true,
      details: null,
    } satisfies CommandError);
    const lateCancelOk = await inFlightCancel;
    expect(lateCancelOk).toBe(false);
    expect(opState.getStoredSyncActivity(repoA)?.cancelling).toBe(false);
    expect(opState.getStoredSyncActivity(repoA)?.lastError).toBeNull();

    activity.dispose();
  });

  it('r2c-路径4：同 code+message 且均无 operationId 的不同同步错误，关闭旧错误绝不误清最新错误', async () => {
    const repoId = 'repo-r2c-same-err-unit';
    const snap = makeSnapshot({ repoId, stateVersion: 10 });
    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(snap, { generation: gen });

    const activity = createActivityController();
    const opState = createRepoOperationState();
    let stageSeq = 0;

    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_FETCH || command === IPC_COMMANDS.REPO_PULL) {
          stageSeq += 1;
          throw {
            code: 'GitCliFailed',
            message: '远端同步执行失败',
            retryable: true,
            details: { stage: stageSeq === 1 ? '旧' : '新' },
          } satisfies CommandError;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const syncOps = createSyncOperations({
      activityController: activity,
      sanitizeToolbarError: (e) => e,
      redactActivityText: (t) => t,
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      getActiveRepoRefs: () => makeRefs(repoId, snap.headOid!),
      getActivePullStrategy: () => 'merge',
      repoOperationState: opState,
      setNotice: () => {},
      switchToWorkingCopyView: () => {},
      loadRefsForActiveRepo: async () => makeRefs(repoId, snap.headOid!),
      rescanRepoSnapshot: async () => snap,
      applyTransactionalRepoAndRefs: () => ({
        snapshotApplied: true,
        refsApplied: true,
      }),
      cancelActiveSyncOperation: async () => false,
    });

    // 第 1 次同步失败（无 operationId，details.stage === '旧'）
    let firstErr: CommandError | null = null;
    try {
      await syncOps.runSyncFetch();
    } catch (err) {
      firstErr = err as CommandError;
    }
    expect(firstErr).not.toBeNull();
    const firstSyncState = opState.getSyncActivity(repoId);

    // 第 2 次同步失败（同 code+message、无 operationId，details.stage === '新'）
    let secondErr: CommandError | null = null;
    try {
      await syncOps.runSyncFetch();
    } catch (err) {
      secondErr = err as CommandError;
    }
    expect(secondErr).not.toBeNull();
    const secondSyncState = opState.getSyncActivity(repoId);
    expect(repoStore.lastError).not.toBeNull();
    expect(Reflect.get(repoStore.lastError!.details as object, 'stage')).toBe('新');

    // 用第 1 次失败的旧错误与旧操作/错误令牌调用关闭，绝不得清空第 2 次的 repoStore.lastError
    syncOps.handleDismissSyncError({
      repoId,
      selectionGeneration: gen,
      channel: 'sync',
      operationId: firstSyncState.lastOperationId ?? firstSyncState.operationId,
      operationToken: 'sync-fetch-old-token',
      errorToken: firstSyncState.lastErrorToken ?? null,
      error: firstErr,
    });
    expect(repoStore.lastError).not.toBeNull();
    expect(Reflect.get(repoStore.lastError!.details as object, 'stage')).toBe('新');
    expect(opState.getSyncActivity(repoId).lastError).not.toBeNull();

    // 使用无法确认归属的同文案克隆错误调用关闭，同样绝不得误清
    syncOps.handleDismissSyncError({
      repoId,
      selectionGeneration: gen,
      channel: 'sync',
      error: {
        code: 'GitCliFailed',
        message: '远端同步执行失败',
        retryable: true,
        details: { stage: '未知来源' },
      },
    });
    expect(repoStore.lastError).not.toBeNull();
    expect(Reflect.get(repoStore.lastError!.details as object, 'stage')).toBe('新');

    // 使用第 2 次失败自身的令牌与操作 ID 关闭，能够正常清零
    syncOps.handleDismissSyncError({
      repoId,
      selectionGeneration: gen,
      channel: 'sync',
      operationId: secondSyncState.lastOperationId ?? secondSyncState.operationId,
      errorToken: secondSyncState.lastErrorToken ?? null,
      error: secondErr,
    });
    expect(repoStore.lastError).toBeNull();
    expect(opState.getSyncActivity(repoId).lastError).toBeNull();

    activity.dispose();
  });
});
