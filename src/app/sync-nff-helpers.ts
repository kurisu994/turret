// Push 非快进拒推三方快照归属核验与独立 Activity 补偿刷新协调器（P1-01 / P2-01 / P2-02 / P2-03）。
import {
  normalizeCommandError,
  type CommandError,
  type RefTreeSnapshot,
  type RepoSnapshot,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import type { ActivityController } from './activity-types';
import type { LoadRefsOptions } from './branch-operation-support';
import { generateUniqueOperationId } from './operation-id';
import type { RefsLoadResult } from './refs-loader';
import type { RepoOperationState } from './repo-operation-state.svelte';
import {
  resolveRescanRepoSnapshotWithStatus,
  type RepoSnapshotRescanResult,
  type ReusedRefsLoadResolution,
} from './repo-snapshot-controller';
import {
  formatRefreshErrorForSyncOutcome,
  type SyncBusinessOutcomeKind,
  type SyncOperationKind,
} from './sync-outcome';

/** 用于归属核验的仓库快照最小投影字段 */
export type SnapshotIdentityProjection = Pick<
  RepoSnapshot,
  'repoId' | 'worktreePath' | 'gitDirPath' | 'headKind' | 'headBranch' | 'headOid'
>;

/** 核对两份仓库快照的仓库路径与 HEAD 指向（类型、分支名、OID）是否完全一致（P1-01） */
export function isSnapshotHeadAndPathAligned(
  left: SnapshotIdentityProjection,
  right: SnapshotIdentityProjection,
): boolean {
  return (
    left.repoId === right.repoId &&
    left.worktreePath === right.worktreePath &&
    left.gitDirPath === right.gitDirPath &&
    left.headKind === right.headKind &&
    left.headBranch === right.headBranch &&
    left.headOid === right.headOid
  );
}

/**
 * 三方核验 Push 非快进拒推结果是否仍适用于当前前端分支（P1-01）：
 * - 发起快照（initiatingSnapshot）：Push 启动前锁定的源仓库路径、HEAD 类型、分支名与 OID；
 * - 响应快照（responseSnapshot）：写后重扫返回的快照（若执行期间外部切分支，可能已是新分支）；
 * - 当前快照（currentSnapshot）：前端当前活跃快照（可能已提前收到广播的新分支快照）；
 * 必须同仓、同选择代次，且三方仓库路径与 HEAD 指向全部一致，方允许向当前分支挂载黄色拒推横幅与 Pull 快捷入口。
 */
export function isPushNonFastForwardApplicable(params: {
  sameActiveSession: boolean;
  businessOutcome: SyncBusinessOutcomeKind;
  initiatingSnapshot: SnapshotIdentityProjection;
  responseSnapshot: SnapshotIdentityProjection;
  currentSnapshot: SnapshotIdentityProjection | null;
}): boolean {
  if (
    !params.sameActiveSession ||
    params.businessOutcome !== 'rejected_non_fast_forward' ||
    params.currentSnapshot === null
  ) {
    return false;
  }
  return (
    isSnapshotHeadAndPathAligned(
      params.initiatingSnapshot,
      params.responseSnapshot,
    ) &&
    isSnapshotHeadAndPathAligned(
      params.initiatingSnapshot,
      params.currentSnapshot,
    ) &&
    isSnapshotHeadAndPathAligned(
      params.currentSnapshot,
      params.responseSnapshot,
    )
  );
}

/** 启动独立补偿刷新任务所需依赖与上下文 */
export interface CompensatingRefreshParams {
  kind: SyncOperationKind;
  title: string;
  operationId: string;
  targetRepoId: string;
  capturedGen: number;
  businessOutcome: SyncBusinessOutcomeKind;
  displayRefreshError: string | null;
  activityController: ActivityController;
  repoOperationState: RepoOperationState;
  sanitizeToolbarError: (error: CommandError) => CommandError;
  redactActivityText: (text: string) => string;
  isSameActiveRepoSession: (repoId: string, capturedGen: number) => boolean;
  rescanRepoSnapshot: (
    repoId: string,
    options?: { skipRefsReload?: boolean },
  ) => Promise<RepoSnapshot>;
  rescanRepoSnapshotWithStatus?: (
    repoId: string,
    options?: { skipRefsReload?: boolean },
  ) => Promise<RepoSnapshotRescanResult>;
  loadRefsForActiveRepo: (
    repoId: string,
    expectedGen: number,
    options?: LoadRefsOptions,
  ) => Promise<RefTreeSnapshot | null>;
  loadRefsForActiveRepoWithStatus?: (
    repoId: string,
    expectedGen: number,
    options?: LoadRefsOptions,
  ) => Promise<RefsLoadResult>;
}

/**
 * 启动独立 Activity 补偿刷新任务并管理其完整异步收口生命周期（P2-01 / P2-02 / P2-03）：
 * - 为补偿刷新创建独立 Activity 任务（不放宽原任务终态保护，确保完成/失败输出在内存 Activity 视图中完整可见，而非持久化落盘）；
 * - 每次 await 返回后严格核对当前活跃仓库与选择代次，切仓或 A→B→A 换代次后直接中止并标记已取消，绝不回写旧代次记录；
 * - 严格区分当前请求自行恢复、其他请求完成恢复与当前请求被更新刷新取代，以及引用树加载的 accepted / superseded / stale_session / failed。
 */
export function startCompensatingRefreshTask(
  params: CompensatingRefreshParams,
): void {
  const {
    kind,
    title,
    operationId,
    targetRepoId,
    capturedGen,
    businessOutcome,
    displayRefreshError,
    activityController,
    repoOperationState,
    sanitizeToolbarError,
    redactActivityText,
    isSameActiveRepoSession,
    rescanRepoSnapshot,
    rescanRepoSnapshotWithStatus,
    loadRefsForActiveRepo,
    loadRefsForActiveRepoWithStatus,
  } = params;

  // P2-01：为本次补偿刷新登记独立单调刷新尝试序号，供后续与手动刷新/恢复序号竞争时精确裁决
  const refreshAttemptSeq =
    repoOperationState.beginNonFastForwardRefreshAttempt(targetRepoId, {
      selectionGeneration: capturedGen,
      expectedOperationId: operationId,
    });

  const refreshOperationId = generateUniqueOperationId(`sync-${kind}-refresh`);
  const refreshTask = activityController.startTask({
    operationId: refreshOperationId,
    repoId: targetRepoId,
    selectionGeneration: capturedGen,
    title: `${title} 补偿刷新`,
    operationType: 'sync_compensating_refresh',
    cancellable: false,
    backendCancellable: false,
    phase: 'Refreshing',
    select: false,
  });

  activityController.appendOutput(refreshTask.taskId, {
    stream: 'system',
    text:
      displayRefreshError !== null
        ? `写后状态刷新失败（${displayRefreshError}），正在尝试补偿刷新仓库状态与引用树。`
        : '写后状态刷新失败，正在尝试补偿刷新仓库状态与引用树。',
  });

  /**
   * 区分本次补偿刷新尝试当前的归属状态（P2-03）：
   * - 'active'：仍归属本次补偿刷新尝试（或无非快进拒推刷新告警），尚未被取代或提前恢复；
   * - 'recovered_by_other'：同一拒推记录与刷新尝试序号下，告警已由其他请求提前完成恢复；
   * - 'superseded'：当前请求已被更新的刷新尝试取代，或原拒推记录已失效/被替换。
   */
  const inspectRefreshAttemptOwnership = ():
    | 'active'
    | 'recovered_by_other'
    | 'superseded' => {
    if (refreshAttemptSeq === null) {
      return 'active';
    }
    if (
      repoOperationState.isCurrentNonFastForwardRefreshAttempt(targetRepoId, {
        selectionGeneration: capturedGen,
        expectedOperationId: operationId,
        attemptSeq: refreshAttemptSeq,
      })
    ) {
      return 'active';
    }
    const currentEntry = repoOperationState.getActiveNffEntry(
      repoStore.snapshot,
      capturedGen,
    );
    if (
      currentEntry !== null &&
      currentEntry.operationId === operationId &&
      currentEntry.selectionGeneration === capturedGen &&
      (currentEntry.refreshAttemptSeq ?? 0) === refreshAttemptSeq &&
      (currentEntry.refreshRecovered === true ||
        (currentEntry.refreshFailed !== true &&
          (currentEntry.refreshStatus ?? 'idle') === 'idle'))
    ) {
      return 'recovered_by_other';
    }
    return 'superseded';
  };

  const runCompensatingRefresh = async (): Promise<void> => {
    let lastRescanResult: RepoSnapshotRescanResult | null = null;
    try {
      const resolvedRescanWithStatus =
        rescanRepoSnapshotWithStatus ??
        resolveRescanRepoSnapshotWithStatus(rescanRepoSnapshot);

      let rescanResult: RepoSnapshotRescanResult;
      if (resolvedRescanWithStatus !== undefined) {
        rescanResult = await resolvedRescanWithStatus(targetRepoId, {
          skipRefsReload: true,
        });
      } else {
        // 兼容仅传入自定义 mock rescanRepoSnapshot 的调用方，仍严格以 repoStore.applySnapshot() 接纳结果裁决
        const reloadToken = repoStore.issueReloadToken(targetRepoId);
        const rescannedSnap = await rescanRepoSnapshot(targetRepoId, {
          skipRefsReload: true,
        });
        if (!isSameActiveRepoSession(targetRepoId, capturedGen)) {
          rescanResult = {
            snapshot: rescannedSnap,
            applied: false,
            staleSession: true,
          };
        } else {
          const applied = repoStore.applySnapshot(rescannedSnap, {
            generation: capturedGen,
            reloadToken,
          });
          rescanResult = {
            snapshot: rescannedSnap,
            applied,
            staleSession: false,
          };
        }
      }
      lastRescanResult = rescanResult;

      const rescanned = rescanResult.snapshot;
      const stillSameSessionAfterRescan =
        !rescanResult.staleSession &&
        isSameActiveRepoSession(targetRepoId, capturedGen);

      // P2-02：必须在 syncRepoSnapshot 之前校验当前选择代次，切仓或 A→B→A 换代次后立即退出，
      // 绝不改动 Activity 的仓库冲突缓存，也不继续加载引用树或回写旧代次记录
      if (!stillSameSessionAfterRescan) {
        activityController.markCancelled(refreshTask.taskId, {
          message: '仓库会话或选择代次已变更，已中止旧代次补偿刷新。',
        });
        return;
      }

      // P2-01 / P2-03：仅当本次扫描快照确实被 repoStore.applySnapshot() 接纳且仍是当前有效刷新尝试时，
      // 才同步 Activity 快照、登记快照确认并继续加载引用树；未被接纳、已被更新刷新取代或已由其他请求恢复时分别准确收口
      const ownershipAfterRescan = inspectRefreshAttemptOwnership();
      if (!rescanResult.applied || ownershipAfterRescan !== 'active') {
        if (!rescanResult.applied || ownershipAfterRescan === 'superseded') {
          activityController.appendOutput(refreshTask.taskId, {
            stream: 'system',
            text: !rescanResult.applied
              ? '补偿扫描返回的快照未被当前仓库状态接纳（已被更新刷新或更高版本快照取代），已交由最新刷新结果裁决。'
              : '补偿刷新已被更新的刷新请求取代，已交由最新刷新结果裁决。',
          });
          activityController.completeTask(refreshTask.taskId, {
            message: '补偿刷新已交由更新的刷新请求接管',
          });
        } else {
          activityController.appendOutput(refreshTask.taskId, {
            stream: 'system',
            text: '仓库刷新告警已由其他刷新请求完成恢复，本次补偿刷新无需继续回写。',
          });
          activityController.completeTask(refreshTask.taskId, {
            message: '补偿刷新结束：仓库状态已由其他刷新请求完成恢复',
          });
        }
        return;
      }

      activityController.syncRepoSnapshot?.(rescanned, {
        setActive: true,
      });

      const snapshotAcceptedVersion = rescanned.stateVersion;
      const recoveredByCurrentSnapshot =
        repoOperationState.recordNonFastForwardSnapshotRefreshed(targetRepoId, {
          selectionGeneration: capturedGen,
          stateVersion: snapshotAcceptedVersion,
          expectedOperationId: operationId,
          expectedRefreshAttemptSeq: refreshAttemptSeq ?? undefined,
        });

      const reusedRefsLoad = rescanResult.reusedRefsLoad ?? null;
      let refsResult: RefsLoadResult;
      let reusedRefsResolution: ReusedRefsLoadResolution = 'original';
      if (reusedRefsLoad !== null) {
        // P2-2 / P2-B：同版本广播已直接承担引用树刷新（如快进 Pull 补偿推进 HEAD），复用该次加载结果，绝不竞发 R2 淘汰有效 R1；
        // 消费前区分「原请求完成」「更新请求接管」与「更新请求已成功恢复」三种情况，避免消费已结束的旧失败 Promise 误报失败
        if (reusedRefsLoad.isAlreadyRecoveredByNewer(rescanned)) {
          refsResult = reusedRefsLoad.getSettledResult() ?? {
            status: 'superseded',
            refs: null,
          };
          reusedRefsResolution = 'recovered_by_newer';
        } else {
          refsResult = await reusedRefsLoad.promise;
          if (
            isSameActiveRepoSession(targetRepoId, capturedGen) &&
            refsResult.status !== 'stale_session'
          ) {
            reusedRefsResolution = reusedRefsLoad.inspectResolution(
              rescanned,
              refsResult,
            );
          }
        }
      } else if (
        rescanResult.reusedRefsLoadPromise !== undefined &&
        rescanResult.reusedRefsLoadPromise !== null
      ) {
        // 兼容仅传入 reusedRefsLoadPromise 的调用方
        refsResult = await rescanResult.reusedRefsLoadPromise;
      } else if (loadRefsForActiveRepoWithStatus !== undefined) {
        refsResult = await loadRefsForActiveRepoWithStatus(
          targetRepoId,
          capturedGen,
          {
            invalidateHistoryOnRefChange: true,
            snapshotOverride: rescanned,
            refreshAttemptSeq,
            deferNonFastForwardRefreshConfirm: true,
          },
        );
      } else {
        const loaded = await loadRefsForActiveRepo(targetRepoId, capturedGen, {
          invalidateHistoryOnRefChange: true,
          snapshotOverride: rescanned,
          refreshAttemptSeq,
          deferNonFastForwardRefreshConfirm: true,
        });
        if (!isSameActiveRepoSession(targetRepoId, capturedGen)) {
          refsResult = { status: 'stale_session', refs: null };
        } else if (loaded !== null) {
          refsResult = { status: 'accepted', refs: loaded };
        } else {
          refsResult = { status: 'failed', refs: null };
        }
      }

      // 再次校验选择代次：防止 loadRefs 等待期间切仓或 A→B→A 回切
      if (
        !isSameActiveRepoSession(targetRepoId, capturedGen) ||
        refsResult.status === 'stale_session'
      ) {
        activityController.markCancelled(refreshTask.taskId, {
          message: '仓库会话或选择代次已变更，已忽略旧代次补偿刷新结果。',
        });
        return;
      }

      const ownershipAfterRefs = inspectRefreshAttemptOwnership();

      // 1. 复用的广播引用加载虽先失败或已被取代，但后续更新的引用请求已成功接纳与当前快照一致的引用树（P2-B）
      if (
        reusedRefsResolution === 'recovered_by_newer' &&
        ownershipAfterRefs !== 'superseded'
      ) {
        const effectiveRecoveredVersion =
          repoStore.snapshot?.repoId === targetRepoId
            ? repoStore.snapshot.stateVersion
            : snapshotAcceptedVersion;
        repoOperationState.recordNonFastForwardRefsRefreshed(targetRepoId, {
          selectionGeneration: capturedGen,
          stateVersion: effectiveRecoveredVersion,
          expectedOperationId: operationId,
          expectedRefreshAttemptSeq: refreshAttemptSeq ?? undefined,
        });
        repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
          prev.lastOperationId === operationId &&
          prev.selectionGeneration === capturedGen
            ? { ...prev, refreshFailed: false, refreshError: null }
            : prev,
        );
        activityController.appendOutput(refreshTask.taskId, {
          stream: 'system',
          text:
            refsResult.status === 'failed'
              ? '迟到的补偿引用树刷新失败已被后续引用树刷新恢复结果覆盖，已忽略过期失败。'
              : '仓库引用树已由后续刷新请求完成恢复，本次补偿刷新无需重复回写。',
        });
        activityController.completeTask(refreshTask.taskId, {
          message: '补偿刷新结束：引用树已由后续刷新请求完成恢复',
        });
        return;
      }

      // 2. 当前请求被更新的刷新请求取代（含非复用引用加载本身被 superseded、复用广播已有更新请求在途接管，或刷新尝试序号已推进 / 拒推记录已失效替换）
      if (
        reusedRefsResolution === 'superseded_by_newer' ||
        (reusedRefsLoad === null && refsResult.status === 'superseded') ||
        ownershipAfterRefs === 'superseded'
      ) {
        activityController.appendOutput(refreshTask.taskId, {
          stream: 'system',
          text: '补偿刷新引用树请求已被更新的刷新请求取代，状态将由最新刷新结果裁决。',
        });
        activityController.completeTask(refreshTask.taskId, {
          message: '补偿刷新快照已完成，引用树已交由更新的刷新请求接管',
        });
        return;
      }

      // 2. 当前请求自行完成恢复（由单一位置在此确认引用树恢复，不再因加载器提前置位而误判被接管）
      if (
        refsResult.status === 'accepted' &&
        (ownershipAfterRefs === 'active' || recoveredByCurrentSnapshot)
      ) {
        const effectiveRefsVersion =
          refsResult.refs !== null && refsResult.refs.stateVersion > 0
            ? refsResult.refs.stateVersion
            : snapshotAcceptedVersion;
        repoOperationState.recordNonFastForwardRefsRefreshed(targetRepoId, {
          selectionGeneration: capturedGen,
          stateVersion: effectiveRefsVersion,
          expectedOperationId: operationId,
          expectedRefreshAttemptSeq: refreshAttemptSeq ?? undefined,
        });
        repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
          prev.lastOperationId === operationId &&
          prev.selectionGeneration === capturedGen
            ? { ...prev, refreshFailed: false, refreshError: null }
            : prev,
        );
        activityController.appendOutput(refreshTask.taskId, {
          stream: 'stdout',
          text: '补偿刷新仓库状态已完成。',
        });
        activityController.completeTask(refreshTask.taskId, {
          message: `补偿刷新仓库状态已完成 (state v${rescanned.stateVersion})`,
        });
        return;
      }

      // 3. 未被更新刷新序号取代，但告警在本次引用树返回前已由其他请求完成恢复（覆盖迟到成功与迟到失败保护）
      if (ownershipAfterRefs === 'recovered_by_other') {
        activityController.appendOutput(refreshTask.taskId, {
          stream: 'system',
          text:
            refsResult.status === 'failed'
              ? '迟到的补偿引用树刷新失败已被其他刷新请求的恢复结果覆盖，已忽略过期失败。'
              : '仓库刷新告警已由其他刷新请求完成恢复，本次补偿刷新无需重复回写。',
        });
        activityController.completeTask(refreshTask.taskId, {
          message: '补偿刷新结束：仓库状态已由其他刷新请求完成恢复',
        });
        return;
      }

      // refsResult.status === 'failed'（仅当当前仍是最新未恢复尝试时才标记失败）
      repoOperationState.updateRepoNonFastForwardRefreshState(
        targetRepoId,
        {
          expectedOperationId: operationId,
          expectedSelectionGeneration: capturedGen,
          expectedRefreshAttemptSeq: refreshAttemptSeq ?? undefined,
        },
        {
          refreshFailed: true,
          refreshError: displayRefreshError,
          refreshStatus: 'failed',
        },
      );
      const refsFailText =
        '补偿刷新引用树再次失败，请点击工具栏「刷新」手动核对仓库状态后再操作。';
      activityController.failTask(refreshTask.taskId, {
        code: 'GitCliFailed',
        message: refsFailText,
        retryable: true,
        details: {
          reason: 'compensating_refs_refresh_failed',
          sourceOperationId: operationId,
        },
      } satisfies CommandError);
    } catch (rescanErr) {
      if (!isSameActiveRepoSession(targetRepoId, capturedGen)) {
        activityController.markCancelled(refreshTask.taskId, {
          message: '仓库会话或选择代次已变更，已忽略旧代次补偿扫描失败。',
        });
        return;
      }
      // P2-01 / P2-03：告警已被后续手动刷新恢复清除或已被更新刷新尝试取代时，迟到的补偿扫描失败绝不得重新激活告警
      const ownershipOnError = inspectRefreshAttemptOwnership();
      if (ownershipOnError !== 'active') {
        activityController.appendOutput(refreshTask.taskId, {
          stream: 'system',
          text:
            ownershipOnError === 'recovered_by_other'
              ? '迟到的补偿扫描失败已被其他刷新请求的恢复结果覆盖，已忽略过期失败。'
              : '迟到的补偿扫描失败已被更新的刷新请求取代，已忽略过期失败。',
        });
        activityController.markCancelled(refreshTask.taskId, {
          message:
            ownershipOnError === 'recovered_by_other'
              ? '补偿扫描已中止：仓库状态已由其他刷新请求完成恢复'
              : '补偿扫描已被更新的刷新请求取代',
        });
        return;
      }
      const normalizedRescanErr = sanitizeToolbarError(
        normalizeCommandError(rescanErr),
      );
      const safeRescanMsg = formatRefreshErrorForSyncOutcome(
        redactActivityText(normalizedRescanErr.message),
        businessOutcome,
      );
      repoOperationState.updateRepoNonFastForwardRefreshState(
        targetRepoId,
        {
          expectedOperationId: operationId,
          expectedSelectionGeneration: capturedGen,
          expectedRefreshAttemptSeq: refreshAttemptSeq ?? undefined,
        },
        {
          refreshFailed: true,
          refreshError: safeRescanMsg ?? displayRefreshError,
          refreshStatus: 'failed',
        },
      );
      const rescanFailText =
        safeRescanMsg !== null
          ? `补偿扫描仓库状态再次失败（${safeRescanMsg}），请点击工具栏「刷新」手动核对仓库状态后再操作。`
          : '补偿扫描仓库状态再次失败，请点击工具栏「刷新」手动核对仓库状态后再操作。';
      activityController.failTask(refreshTask.taskId, {
        ...normalizedRescanErr,
        message: rescanFailText,
      } satisfies CommandError);
    } finally {
      // P2-1：无论补偿任务因拒推记录失效、被取代、取消、失败还是其他原因提前退出，
      // 只要同仓同代次仍存在未被实际引用请求履行的被延后广播引用树刷新且无其他活跃刷新接棒，立即补发一次
      lastRescanResult?.flushDeferredBroadcastRefs?.();
    }
  };

  void runCompensatingRefresh();
}
