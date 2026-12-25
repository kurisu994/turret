// 分支写操作共享依赖契约与部分成功/恢复阻断协同（11C R2 收口）。
import {
  type CommandError,
  type RefTreeSnapshot,
  type RepoSnapshot,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import type { ActivityController } from './activity-types';
import { parseBranchWritePartialOutcome } from './branch-input';
import type { RepoOperationState } from './repo-operation-state.svelte';

/** 事务性快照/引用写入入参 */
export interface TransactionalApplyParams {
  targetRepoId: string;
  capturedGen: number;
  snapshot: RepoSnapshot;
  refs: RefTreeSnapshot;
  refreshFailed?: boolean;
  invalidateHistory?: boolean;
}

/** 引用树刷新选项 */
export interface LoadRefsOptions {
  invalidateHistoryOnRefChange?: boolean;
  snapshotOverride?: RepoSnapshot;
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
  switchToWorkingCopyView: () => void;
  closeAllBranchDialogs: () => void;
  clearBranchDefaultStartPoint: () => void;
}

/** 创建分支写操作共享协同辅助 */
export function createBranchOperationSupport(deps: BranchOperationDeps) {
  /**
   * 统一处理分支写操作的「实际已写入成功但后续状态刷新/Hook 失败」语义（C-R1-P1-04）：
   * - `writeSucceeded && needsRecovery`：按仓库登记恢复阻断（阻止重复分支写入直到手动/恢复刷新成功）、关闭弹窗并明确提示；
   * - `writeSucceeded && hookFailed`（如 `post-checkout` 非零退出但 HEAD 已切换）：关闭弹窗、立即刷新快照与 refs 并明确提示实际已写入成功但 Hook 失败；
   * 返回 `true` 表示已按部分成功收口，调用方不再伪装成普通未写入失败。
   */
  function handleBranchWritePartialOutcomeError(params: {
    targetRepoId: string;
    capturedGen: number;
    taskId: string;
    actionLabel: string;
    error: CommandError;
  }): boolean {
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
        repoStore.setError(params.error);
        deps.setNotice(recoveryNotice);
      }
      return true;
    }

    if (partial.hookFailed) {
      const hookLabel = partial.hookName ?? 'Git Hook';
      const hookNotice = `${params.actionLabel}分支写入已成功，但 ${hookLabel} Hook 执行失败（${params.error.message}），已刷新最新仓库状态。`;
      deps.activityController.failTask(params.taskId, params.error);
      if (deps.isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
        deps.closeAllBranchDialogs();
        void deps.rescanRepoSnapshot(params.targetRepoId).catch(() => {});
        void deps.loadRefsForActiveRepo(params.targetRepoId, params.capturedGen, {
          invalidateHistoryOnRefChange: true,
        });
        deps.setNotice(hookNotice);
      }
      return true;
    }

    return false;
  }

  /** 若当前仓库因写后刷新失败处于恢复阻断态，拦截重复分支写操作并提示用户先刷新恢复（C-R1-P1-04） */
  function guardBranchRecoveryBlocked(repoId: string): boolean {
    const reason = deps.repoOperationState.getRecoveryReason(repoId);
    if (reason === null) {
      return false;
    }
    if (repoStore.activeRepoId === repoId) {
      deps.setNotice(reason);
    }
    return true;
  }

  return {
    handleBranchWritePartialOutcomeError,
    guardBranchRecoveryBlocked,
  };
}
