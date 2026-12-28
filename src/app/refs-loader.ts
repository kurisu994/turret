// 活动仓库引用树按需加载：会话代次与请求序号防竞态、降级占位树拒收、恢复阻断解除与历史定向失效。
import {
  getIpcTransportAdapter,
  isTauriRuntime,
  repoListRefs,
  type RefTreeSnapshot,
  type RepoSnapshot,
} from '$lib/ipc';
import { draftStore } from '$stores/draft.svelte';
import { repoStore } from '$stores/repo.svelte';
import type { RepoOperationState } from './repo-operation-state.svelte';
import {
  computeRefsFingerprint,
  isEmptyPlaceholderRefTree,
  isRefTreeConsistentWithSnapshot,
} from './ref-tree';

/** 引用树加载结果状态：严格区分成功接纳、被更新请求取代、会话已变更与真实失败（P2-01） */
export type RefsLoadStatus =
  | 'accepted'
  | 'superseded'
  | 'stale_session'
  | 'failed';

/** 引用树按需加载的结构化返回结果 */
export interface RefsLoadResult {
  status: RefsLoadStatus;
  refs: RefTreeSnapshot | null;
}

/** 引用树加载器显式依赖 */
export interface RefsLoaderDeps {
  isSameActiveRepoSession: (repoId: string, capturedGen: number) => boolean;
  getRepoRefs: () => RefTreeSnapshot | null;
  setRepoRefs: (refs: RefTreeSnapshot | null) => void;
  bumpHistoryRefreshSeq: () => void;
  repoOperationState: RepoOperationState;
}

/** 创建活动仓库引用树加载控制器 */
export function createRefsLoader(deps: RefsLoaderDeps) {
  let refsFetchSeq = 0;
  let lastRepoRefsFingerprint: string | null = null;

  /**
   * 按需拉取当前活动仓库的引用树快照并返回精确状态（P2-01）：
   * - accepted：校验全部通过且已实际接纳；
   * - superseded：同仓同代次已被更新的引用树请求取代（不视为失败）；
   * - stale_session：已切仓、卸载或选择代次已变更；
   * - failed：网络/IPC 失败、降级占位树、版本落后或与快照不一致而被拒收。
   */
  async function loadRefsForActiveRepoWithStatus(
    targetRepoId: string,
    expectedGen: number,
    options?: {
      invalidateHistoryOnRefChange?: boolean;
      snapshotOverride?: RepoSnapshot;
      refreshAttemptSeq?: number | null;
      deferNonFastForwardRefreshConfirm?: boolean;
    },
  ): Promise<RefsLoadResult> {
    if (!deps.isSameActiveRepoSession(targetRepoId, expectedGen)) {
      return { status: 'stale_session', refs: null };
    }
    const capturedRefreshAttemptSeq =
      options?.refreshAttemptSeq !== undefined
        ? options.refreshAttemptSeq
        : deps.repoOperationState.getNonFastForwardRefreshAttemptSeq(
            targetRepoId,
            expectedGen,
          );
    if (
      targetRepoId.trim().length === 0 ||
      (!isTauriRuntime() && getIpcTransportAdapter() === null)
    ) {
      deps.repoOperationState.recordNonFastForwardRefsRefreshFailed(
        targetRepoId,
        {
          selectionGeneration: expectedGen,
          expectedRefreshAttemptSeq: capturedRefreshAttemptSeq,
        },
      );
      return { status: 'failed', refs: null };
    }
    const reqSeq = ++refsFetchSeq;
    try {
      const freshRefs = await repoListRefs({ repoId: targetRepoId });
      if (!deps.isSameActiveRepoSession(targetRepoId, expectedGen)) {
        return { status: 'stale_session', refs: null };
      }
      if (reqSeq !== refsFetchSeq) {
        return { status: 'superseded', refs: null };
      }
      if (freshRefs.repoId !== targetRepoId) {
        deps.repoOperationState.recordNonFastForwardRefsRefreshFailed(
          targetRepoId,
          {
            selectionGeneration: expectedGen,
            expectedRefreshAttemptSeq: capturedRefreshAttemptSeq,
          },
        );
        return { status: 'failed', refs: null };
      }
      const referenceSnap =
        options?.snapshotOverride && options.snapshotOverride.repoId === targetRepoId
          ? options.snapshotOverride
          : repoStore.snapshot?.repoId === targetRepoId
            ? repoStore.snapshot
            : null;
      const minExpectedVersion = Math.max(
        repoStore.stateVersion,
        referenceSnap?.stateVersion ?? 0,
      );
      // C-R1-P1-14：绝不允许降级占位树（含 Normal 仓零本地分支）覆盖已有有效引用树
      if (isEmptyPlaceholderRefTree(freshRefs, referenceSnap)) {
        deps.repoOperationState.recordNonFastForwardRefsRefreshFailed(
          targetRepoId,
          {
            selectionGeneration: expectedGen,
            expectedRefreshAttemptSeq: capturedRefreshAttemptSeq,
          },
        );
        return { status: 'failed', refs: null };
      }
      // R2-P1-06 / C-R1-P1-13：拒绝迟到或落后于当前快照/已生效引用树版本的引用响应，绝不倒退 HEAD/上游状态
      if (
        minExpectedVersion > 0 &&
        freshRefs.stateVersion > 0 &&
        freshRefs.stateVersion < minExpectedVersion
      ) {
        deps.repoOperationState.recordNonFastForwardRefsRefreshFailed(
          targetRepoId,
          {
            selectionGeneration: expectedGen,
            expectedRefreshAttemptSeq: capturedRefreshAttemptSeq,
          },
        );
        return { status: 'failed', refs: null };
      }
      if (
        referenceSnap !== null &&
        freshRefs.stateVersion === referenceSnap.stateVersion &&
        !isRefTreeConsistentWithSnapshot(referenceSnap, freshRefs)
      ) {
        deps.repoOperationState.recordNonFastForwardRefsRefreshFailed(
          targetRepoId,
          {
            selectionGeneration: expectedGen,
            expectedRefreshAttemptSeq: capturedRefreshAttemptSeq,
          },
        );
        return { status: 'failed', refs: null };
      }
      const currentRefs = deps.getRepoRefs();
      if (
        currentRefs !== null &&
        currentRefs.repoId === targetRepoId &&
        freshRefs.stateVersion < currentRefs.stateVersion
      ) {
        deps.repoOperationState.recordNonFastForwardRefsRefreshFailed(
          targetRepoId,
          {
            selectionGeneration: expectedGen,
            expectedRefreshAttemptSeq: capturedRefreshAttemptSeq,
          },
        );
        return { status: 'failed', refs: null };
      }
      const nextFingerprint = computeRefsFingerprint(freshRefs);
      const refsChanged =
        lastRepoRefsFingerprint !== null &&
        nextFingerprint !== lastRepoRefsFingerprint;
      lastRepoRefsFingerprint = nextFingerprint;
      deps.setRepoRefs(freshRefs);

      // C-R1-P1-04：若该仓库处于写后刷新失败恢复阻断态，取得与最新快照一致的权威引用树后解除阻断
      if (
        deps.repoOperationState.isRepoNeedsRecovery(targetRepoId) &&
        (referenceSnap === null ||
          isRefTreeConsistentWithSnapshot(referenceSnap, freshRefs))
      ) {
        deps.repoOperationState.clearRepoNeedsRecovery(targetRepoId);
      }

      // P2-01 / P2-03：仅在引用树经完整校验并实际接纳后，按绑定刷新尝试序号登记引用树刷新成功（与快照刷新双确认后才清除拒推刷新告警）；
      // 当补偿刷新任务显式传入 deferNonFastForwardRefreshConfirm 时，由任务自身单一位置确认恢复，避免返回前提前置位导致误判被接管
      if (options?.deferNonFastForwardRefreshConfirm !== true) {
        const effectiveRefsVersion =
          freshRefs.stateVersion > 0
            ? freshRefs.stateVersion
            : (referenceSnap?.stateVersion ?? repoStore.stateVersion);
        deps.repoOperationState.recordNonFastForwardRefsRefreshed(targetRepoId, {
          selectionGeneration: expectedGen,
          stateVersion: effectiveRefsVersion,
          expectedRefreshAttemptSeq: capturedRefreshAttemptSeq,
        });
      }

      // R1-P2-05：同步远端引用与上游映射至 DraftStore，HEAD OID 不变时也能及时重验 Amend 已推送风险
      void draftStore.syncRepoRefs(freshRefs).catch(() => {});

      // R1-P1-15：同仓外部引用/远端分支/标签变化时定向刷新 CommitList（保留仍然有效的提交选择）
      if (refsChanged && options?.invalidateHistoryOnRefChange === true) {
        deps.bumpHistoryRefreshSeq();
      }
      return { status: 'accepted', refs: freshRefs };
    } catch {
      if (!deps.isSameActiveRepoSession(targetRepoId, expectedGen)) {
        return { status: 'stale_session', refs: null };
      }
      if (reqSeq !== refsFetchSeq) {
        return { status: 'superseded', refs: null };
      }
      deps.repoOperationState.recordNonFastForwardRefsRefreshFailed(
        targetRepoId,
        {
          selectionGeneration: expectedGen,
          expectedRefreshAttemptSeq: capturedRefreshAttemptSeq,
        },
      );
      // 引用树查询失败时保留既有有效引用或降级展示，不阻断主工作区或历史列表渲染
      return { status: 'failed', refs: null };
    }
  }

  /** 按需拉取当前活动仓库的引用树快照（兼容仅消费 RefTreeSnapshot | null 的调用方） */
  async function loadRefsForActiveRepo(
    targetRepoId: string,
    expectedGen: number,
    options?: {
      invalidateHistoryOnRefChange?: boolean;
      snapshotOverride?: RepoSnapshot;
      refreshAttemptSeq?: number | null;
      deferNonFastForwardRefreshConfirm?: boolean;
    },
  ): Promise<RefTreeSnapshot | null> {
    const result = await loadRefsForActiveRepoWithStatus(
      targetRepoId,
      expectedGen,
      options,
    );
    return result.refs;
  }

  /** 切仓时递增请求序号使旧仓在途引用响应失效并清空指纹 */
  function resetRefsForRepoSwitch(): void {
    refsFetchSeq += 1;
    lastRepoRefsFingerprint = null;
    deps.setRepoRefs(null);
  }

  /** 事务结果接收引用树后同步指纹、本地引用缓存并登记引用树刷新确认 */
  function acceptTransactionalRefs(refs: RefTreeSnapshot): void {
    lastRepoRefsFingerprint = computeRefsFingerprint(refs);
    deps.setRepoRefs(refs);
    if (repoStore.activeRepoId === refs.repoId) {
      const effectiveRefsVersion =
        refs.stateVersion > 0 ? refs.stateVersion : repoStore.stateVersion;
      deps.repoOperationState.recordNonFastForwardRefsRefreshed(refs.repoId, {
        selectionGeneration: repoStore.selectionGeneration,
        stateVersion: effectiveRefsVersion,
      });
    }
  }

  return {
    loadRefsForActiveRepo,
    loadRefsForActiveRepoWithStatus,
    resetRefsForRepoSwitch,
    acceptTransactionalRefs,
  };
}
