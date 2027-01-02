// 分支写操作共享依赖契约与部分成功/恢复阻断协同（11C R2 收口）。
import {
  type CommandError,
  type RefTreeSnapshot,
  type RepoSnapshot,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import type { ActivityController } from './activity-types';
import { parseBranchWritePartialOutcome } from './branch-input';
import {
  formatShellNoticePlainText,
  type ShellNoticePayload,
} from './branch-operation-feedback';
import {
  extractRecoveryDetailsFromError,
  formatProtectiveRejectionDisplayMessage,
} from './sync-outcome';
import { isRefTreeConsistentWithSnapshot } from './ref-tree';
import type { RepoOperationState } from './repo-operation-state.svelte';

/** 事务性快照/引用写入入参 */
export interface TransactionalApplyParams {
  targetRepoId: string;
  capturedGen: number;
  snapshot: RepoSnapshot;
  refs: RefTreeSnapshot;
  refreshFailed?: boolean;
  invalidateHistory?: boolean;
  /** 发起本次事务操作前捕获的工作副本恢复锁代次（防止建锁前发起的迟到事务解除后建恢复锁，R4-P1-02 路径 C） */
  initiatedLockSeq?: number;
  /** 发起本次核验刷新事务时同步推进的刷新尝试代次（用于强推不确定态下 Fetch 核验双确认原子解锁，W3B-R1-P1-05） */
  initiatedRefreshAttemptSeq?: number;
  /** 本次核验 Fetch 实际请求的远端别名（仅用于与强推恢复锁绑定的原强推目标远端比对，W3B-R1-P1-05） */
  verifiedRemoteName?: string | null;
  /** 可选：调用方已自行同步远端/标签元数据时跳过重复拉取（W4B-R1-P1-04） */
  skipRemotesReload?: boolean;
  skipTagsReload?: boolean;
}

/** 引用树刷新选项 */
export interface LoadRefsOptions {
  invalidateHistoryOnRefChange?: boolean;
  snapshotOverride?: RepoSnapshot;
  /** 绑定所属的非快进拒推刷新尝试序号，防止迟到引用结果回写更新的刷新尝试（P2-01） */
  refreshAttemptSeq?: number | null;
  /** 由补偿刷新任务单一位置确认非快进引用树恢复，避免加载器返回前提前置位导致任务误判被接管（P2-03） */
  deferNonFastForwardRefreshConfirm?: boolean;
  /** 绑定同一手动刷新恢复尝试与明确快照身份 `(stateVersion, headOid)` 的工作副本引用树恢复确认上下文（禁止后续无关广播继承，W3B-R1-P1-05） */
  workingCopyRefsRecovery?: {
    readonly lockSeq: number;
    readonly refreshAttemptSeq: number;
    readonly expectedStateVersion: number;
    readonly expectedHeadOid: string | null;
  } | null;
}

/** 分支写操作控制器显式依赖集合 */
export interface BranchOperationDeps {
  activityController: ActivityController;
  sanitizeToolbarError: (error: CommandError) => CommandError;
  invokeCancelBackendOperation: (operationId: string, repoId: string) => Promise<void>;
  isSameActiveRepoSession: (repoId: string, capturedGen: number) => boolean;
  isAnyOperationBusy: () => boolean;
  repoOperationState: RepoOperationState;
  setNotice: (notice: string | null) => void;
  /** 可选结构化通知写入通道（存在时保留精确分级与下一步指引，缺省回退至纯文本 setNotice） */
  setStructuredNotice?: (notice: ShellNoticePayload | null) => void;
  getHistoryRefName: () => string | null;
  setHistoryRefName: (ref: string | null) => void;
  clearSelectedCommitOid: () => void;
  applyTransactionalRepoAndRefs: (
    params: TransactionalApplyParams,
  ) => { snapshotApplied: boolean; refsApplied: boolean };
  loadRefsForActiveRepo: (
    repoId: string,
    expectedGen: number,
    options?: LoadRefsOptions,
  ) => Promise<RefTreeSnapshot | null>;
  rescanRepoSnapshot: (repoId: string) => Promise<RepoSnapshot>;
  /** 写操作完成后按原仓库与会话代次补发撤销摘要查询（防止先广播快照后入栈竞态，W1B-R1-P1-02） */
  refreshUndoStateForSession?: (repoId: string, capturedGen: number) => void;
  switchToWorkingCopyView: () => void;
  closeAllBranchDialogs: () => void;
  clearBranchDefaultStartPoint: () => void;
}

/** 统一发送分支操作结构化通知（向后兼容仅注入纯文本 setNotice 的测试调用方） */
export function emitBranchNotice(
  deps: Pick<BranchOperationDeps, 'setNotice' | 'setStructuredNotice'>,
  payload: ShellNoticePayload | null,
): void {
  if (deps.setStructuredNotice) {
    deps.setStructuredNotice(payload);
    return;
  }
  deps.setNotice(payload === null ? null : formatShellNoticePlainText(payload));
}

/** 创建分支写操作共享协同辅助 */
export function createBranchOperationSupport(deps: BranchOperationDeps) {
  /**
   * 统一处理分支写操作的「实际已写入成功但后续状态刷新/Hook 失败」语义（C-R1-P1-04 / R2-P2-04）：
   * - `writeSucceeded && needsRecovery`：按仓库登记恢复阻断（阻止重复分支写入直到手动/恢复刷新成功）、关闭弹窗并明确提示；
   * - `writeSucceeded && hookFailed` 或 `writeSucceeded && partialWrite`：关闭弹窗、真正 `await` 刷新快照与引用树，
   *   仅在双刷新均确认成功时提示「已刷新最新仓库状态」；任一刷新失败则如实提示状态可能未同步并登记恢复阻断，绝不误报已刷新；
   * 返回 `true` 表示已按部分成功收口，调用方不再伪装成普通未写入失败。
   */
  async function handleBranchWritePartialOutcomeError(params: {
    targetRepoId: string;
    capturedGen: number;
    taskId: string;
    actionLabel: string;
    error: CommandError;
  }): Promise<boolean> {
    const partial = parseBranchWritePartialOutcome(params.error);
    if (!partial.writeSucceeded) {
      return false;
    }

    if (partial.needsRecovery) {
      const recoveryNotice =
        '分支写入已成功，但后续状态刷新失败，请先刷新恢复后再继续操作。';
      deps.repoOperationState.markRepoNeedsRecovery(params.targetRepoId, recoveryNotice);
      deps.activityController.failTask(params.taskId, params.error);
      if (deps.isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
        deps.closeAllBranchDialogs();
        repoStore.setError(params.error, {
          repoId: params.targetRepoId,
          source: 'branch_recovery',
        });
        emitBranchNotice(deps, {
          level: 'warning',
          category: 'partial',
          title: '需刷新恢复',
          message: recoveryNotice,
          nextStep: '请点击顶部恢复横幅中的「刷新恢复」同步最新仓库状态后再继续操作。',
          errorCode: params.error.code,
        });
      }
      return true;
    }

    if (partial.hookFailed || partial.partialWrite) {
      deps.activityController.failTask(params.taskId, params.error);
      const isActiveBeforeRefresh = deps.isSameActiveRepoSession(
        params.targetRepoId,
        params.capturedGen,
      );
      if (isActiveBeforeRefresh) {
        deps.closeAllBranchDialogs();
        if (partial.partialWrite) {
          repoStore.setError(params.error, {
            repoId: params.targetRepoId,
            source: 'branch_partial_write',
          });
        }
      }

      let rescannedSnapshot: RepoSnapshot | null = null;
      let refreshedRefs: RefTreeSnapshot | null = null;
      if (isActiveBeforeRefresh) {
        try {
          rescannedSnapshot = await deps.rescanRepoSnapshot(params.targetRepoId);
          if (deps.isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
            try {
              refreshedRefs = await deps.loadRefsForActiveRepo(
                params.targetRepoId,
                params.capturedGen,
                {
                  invalidateHistoryOnRefChange: true,
                  snapshotOverride: rescannedSnapshot,
                },
              );
            } catch {
              refreshedRefs = null;
            }
          }
        } catch {
          rescannedSnapshot = null;
        }
      }

      // R3-P2-02：刷新后的快照与引用树必须严格满足事务一致性（stateVersion 与 HEAD 一致）；
      // 若任一刷新失败或快照与引用树版本/HEAD 不一致，绝不得提示“已刷新最新仓库状态”，必须提示状态尚未同步并建立恢复阻断。
      const activeSnapshotAfterRefresh =
        repoStore.snapshot !== null && repoStore.snapshot.repoId === params.targetRepoId
          ? repoStore.snapshot
          : null;
      const effectiveSnapshot =
        activeSnapshotAfterRefresh !== null &&
        rescannedSnapshot !== null &&
        activeSnapshotAfterRefresh.stateVersion >= rescannedSnapshot.stateVersion
          ? activeSnapshotAfterRefresh
          : rescannedSnapshot;
      const snapshotAndRefsFetched =
        rescannedSnapshot !== null && effectiveSnapshot !== null && refreshedRefs !== null;
      const fullyRefreshed =
        rescannedSnapshot !== null &&
        effectiveSnapshot !== null &&
        refreshedRefs !== null &&
        isRefTreeConsistentWithSnapshot(rescannedSnapshot, refreshedRefs) &&
        isRefTreeConsistentWithSnapshot(effectiveSnapshot, refreshedRefs);

      const hookLabel = partial.hookName ?? 'Git Hook';
      const successNotice = partial.hookFailed
        ? `${params.actionLabel}分支写入已成功，但 ${hookLabel} Hook 执行失败（${params.error.message}），已刷新最新仓库状态。`
        : partial.upstreamConfigFailed
          ? `${params.actionLabel}${params.error.message}（已刷新最新仓库状态，请勿重复创建分支。）`
          : `${params.actionLabel}已产生部分写入（${params.error.message}），已刷新最新仓库状态，请核对后再操作。`;
      const refreshFailedNotice = snapshotAndRefsFetched
        ? partial.hookFailed
          ? `${params.actionLabel}分支写入已成功，但 ${hookLabel} Hook 执行失败（${params.error.message}），且快照与引用树状态尚未同步，请先手动刷新恢复。`
          : partial.upstreamConfigFailed
            ? `${params.actionLabel}${params.error.message}（快照与引用树状态尚未同步，请勿重复创建分支并先手动刷新恢复。）`
            : `${params.actionLabel}已产生部分写入（${params.error.message}），但快照与引用树状态尚未同步，请先手动刷新恢复。`
        : partial.hookFailed
          ? `${params.actionLabel}分支写入已成功，但 ${hookLabel} Hook 执行失败（${params.error.message}），且后续状态刷新失败，仓库状态可能未同步，请手动刷新恢复。`
          : partial.upstreamConfigFailed
            ? `${params.actionLabel}${params.error.message}（后续状态刷新失败，仓库状态可能未同步，请勿重复创建分支并先手动刷新恢复。）`
            : `${params.actionLabel}已产生部分写入（${params.error.message}），但后续状态刷新失败，仓库状态可能未同步，请先手动刷新恢复。`;

      if (isActiveBeforeRefresh && !fullyRefreshed) {
        deps.repoOperationState.markRepoNeedsRecovery(
          params.targetRepoId,
          refreshFailedNotice,
        );
      }

      if (deps.isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
        if (!fullyRefreshed && partial.hookFailed) {
          repoStore.setError(params.error, {
            repoId: params.targetRepoId,
            source: 'branch_recovery',
          });
        }
        emitBranchNotice(deps, {
          level: 'warning',
          category: 'partial',
          title: fullyRefreshed ? '部分完成（已刷新状态）' : '部分完成（状态尚未同步）',
          message: fullyRefreshed ? successNotice : refreshFailedNotice,
          nextStep: fullyRefreshed
            ? '请核对最新分支与工作区状态后再决定后续操作。'
            : '请点击「刷新恢复」同步最新快照与引用树，勿重复提交。',
          errorCode: params.error.code,
        });
      }
      return true;
    }

    return false;
  }

  /**
   * 解耦处理「主操作失败（writeSucceeded: false）但写后重扫也失败（needsRecovery: true）」的双重错误（R4-P2-03）：
   * - 不假装为部分成功，也不关闭弹窗或丢弃原始失败诊断；
   * - 若尚未尝试补偿重扫，在当前活跃会话内尝试一次补偿重扫与引用树对齐；
   * - 只要补偿重扫失败、引用树未能同步一致或因切仓未能完成恢复，立即按仓库登记 `markRepoNeedsRecovery`，
   *   同时在恢复原因中保留清洗后的原始失败诊断，确保 `isRepoNeedsRecovery === true`。
   */
  async function ensureFailedWriteRecoveryState(params: {
    targetRepoId: string;
    capturedGen: number;
    actionLabel: string;
    error: CommandError;
    rescannedSnapshot?: RepoSnapshot | null;
    rescanAlreadyAttempted?: boolean;
  }): Promise<RepoSnapshot | null> {
    const recovery = extractRecoveryDetailsFromError(params.error);
    if (!recovery.needsRecovery || recovery.writeSucceeded) {
      return params.rescannedSnapshot ?? null;
    }

    let effectiveRescanned: RepoSnapshot | null = params.rescannedSnapshot ?? null;
    let refreshedRefs: RefTreeSnapshot | null = null;
    const activeBeforeRescan = deps.isSameActiveRepoSession(
      params.targetRepoId,
      params.capturedGen,
    );

    if (!params.rescanAlreadyAttempted && activeBeforeRescan) {
      try {
        effectiveRescanned = await deps.rescanRepoSnapshot(params.targetRepoId);
      } catch {
        effectiveRescanned = null;
      }
    }

    if (
      effectiveRescanned !== null &&
      deps.isSameActiveRepoSession(params.targetRepoId, params.capturedGen)
    ) {
      try {
        refreshedRefs = await deps.loadRefsForActiveRepo(
          params.targetRepoId,
          params.capturedGen,
          {
            invalidateHistoryOnRefChange: true,
            snapshotOverride: effectiveRescanned,
          },
        );
      } catch {
        refreshedRefs = null;
      }
    }

    const fullyRecovered =
      effectiveRescanned !== null &&
      refreshedRefs !== null &&
      isRefTreeConsistentWithSnapshot(effectiveRescanned, refreshedRefs);

    if (!fullyRecovered) {
      const detailSummary = formatProtectiveRejectionDisplayMessage(params.error);
      const recoveryReason = `${params.actionLabel}操作失败且写后状态重扫失败，请先点击「刷新恢复」同步最新仓库状态（${detailSummary}）。`;
      deps.repoOperationState.markRepoNeedsRecovery(
        params.targetRepoId,
        recoveryReason,
      );
    }

    return effectiveRescanned;
  }

  /** 若当前仓库因写后刷新失败处于恢复阻断态，拦截重复分支写操作并提示用户先刷新恢复（C-R1-P1-04） */
  function guardBranchRecoveryBlocked(repoId: string): boolean {
    const reason = deps.repoOperationState.getRecoveryReason(repoId);
    if (reason === null) {
      return false;
    }
    if (repoStore.activeRepoId === repoId) {
      emitBranchNotice(deps, {
        level: 'warning',
        category: 'rejected',
        title: '操作已拦截（等待刷新恢复）',
        message: reason,
        nextStep: '请先点击顶部恢复横幅中的「刷新恢复」，待状态一致后再重试分支写操作。',
      });
    }
    return true;
  }

  return {
    handleBranchWritePartialOutcomeError,
    ensureFailedWriteRecoveryState,
    guardBranchRecoveryBlocked,
  };
}
