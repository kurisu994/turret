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

  /** 按需拉取当前活动仓库的引用树快照（带代数与请求序号防竞态、拒收降级占位树、并在恢复成功后解除分支恢复阻断） */
  async function loadRefsForActiveRepo(
    targetRepoId: string,
    expectedGen: number,
    options?: {
      invalidateHistoryOnRefChange?: boolean;
      snapshotOverride?: RepoSnapshot;
    },
  ): Promise<RefTreeSnapshot | null> {
    if (
      !deps.isSameActiveRepoSession(targetRepoId, expectedGen) ||
      targetRepoId.trim().length === 0 ||
      (!isTauriRuntime() && getIpcTransportAdapter() === null)
    ) {
      return null;
    }
    const reqSeq = ++refsFetchSeq;
    try {
      const freshRefs = await repoListRefs({ repoId: targetRepoId });
      if (
        !deps.isSameActiveRepoSession(targetRepoId, expectedGen) ||
        reqSeq !== refsFetchSeq ||
        freshRefs.repoId !== targetRepoId
      ) {
        return null;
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
        return null;
      }
      // R2-P1-06 / C-R1-P1-13：拒绝迟到或落后于当前快照/已生效引用树版本的引用响应，绝不倒退 HEAD/上游状态
      if (
        minExpectedVersion > 0 &&
        freshRefs.stateVersion > 0 &&
        freshRefs.stateVersion < minExpectedVersion
      ) {
        return null;
      }
      if (
        referenceSnap !== null &&
        freshRefs.stateVersion === referenceSnap.stateVersion &&
        !isRefTreeConsistentWithSnapshot(referenceSnap, freshRefs)
      ) {
        return null;
      }
      const currentRefs = deps.getRepoRefs();
      if (
        currentRefs !== null &&
        currentRefs.repoId === targetRepoId &&
        freshRefs.stateVersion < currentRefs.stateVersion
      ) {
        return null;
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

      // R1-P2-05：同步远端引用与上游映射至 DraftStore，HEAD OID 不变时也能及时重验 Amend 已推送风险
      void draftStore.syncRepoRefs(freshRefs).catch(() => {});

      // R1-P1-15：同仓外部引用/远端分支/标签变化时定向刷新 CommitList（保留仍然有效的提交选择）
      if (refsChanged && options?.invalidateHistoryOnRefChange === true) {
        deps.bumpHistoryRefreshSeq();
      }
      return freshRefs;
    } catch {
      // 引用树查询失败时保留既有有效引用或降级展示，不阻断主工作区或历史列表渲染
      return null;
    }
  }

  /** 切仓时递增请求序号使旧仓在途引用响应失效并清空指纹 */
  function resetRefsForRepoSwitch(): void {
    refsFetchSeq += 1;
    lastRepoRefsFingerprint = null;
    deps.setRepoRefs(null);
  }

  /** 事务结果接收引用树后同步指纹与本地引用缓存 */
  function acceptTransactionalRefs(refs: RefTreeSnapshot): void {
    lastRepoRefsFingerprint = computeRefsFingerprint(refs);
    deps.setRepoRefs(refs);
  }

  return {
    loadRefsForActiveRepo,
    resetRefsForRepoSwitch,
    acceptTransactionalRefs,
  };
}
