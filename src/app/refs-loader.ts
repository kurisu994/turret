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

/** 仓库会话当前的引用树履行水位状态：供广播复用引用加载判断更新请求接管与恢复状态（P2-1 / P2-B） */
export interface RefsFulfillmentState {
  /** 最新一次实际发起引用加载或接纳事务性引用树的单调履行序号 */
  latestFulfillmentSeq: number;
  /** 最近一次经完整校验并实际接纳引用树（加载成功或事务接纳）的履行序号 */
  latestAcceptedSeq: number;
  /** 当前仍在途的最新引用加载请求对应的履行序号（无在途请求时为 null） */
  latestInFlightFulfillmentSeq: number | null;
  /** 当前同仓同代次已缓存的活跃引用树快照 */
  currentRefs: RefTreeSnapshot | null;
}

/** 引用树加载器内部协调桥接：供快照控制器复用同版本广播引用加载并核验真实履行状态（P2-1 / P2-2 / P2-B） */
export interface RefsLoaderBridge {
  loadRefsForActiveRepoWithStatus: (
    targetRepoId: string,
    expectedGen: number,
    options?: {
      invalidateHistoryOnRefChange?: boolean;
      snapshotOverride?: RepoSnapshot;
      refreshAttemptSeq?: number | null;
      deferNonFastForwardRefreshConfirm?: boolean;
      workingCopyRefsRecovery?: {
        readonly lockSeq: number;
        readonly refreshAttemptSeq: number;
        readonly expectedStateVersion: number;
        readonly expectedHeadOid: string | null;
      } | null;
    },
  ) => Promise<RefsLoadResult>;
  getRefsFulfillmentSeq: (repoId: string, generation: number) => number;
  getRefsFulfillmentState: (
    repoId: string,
    generation: number,
  ) => RefsFulfillmentState;
}

const refsLoaderBridgeRegistry = new WeakMap<object, RefsLoaderBridge>();

/** 解析由 createRefsLoader 创建的加载函数对应的内部协调桥接（自定义 mock 返回 undefined） */
export function resolveRefsLoaderBridge(
  loadRefsFn: object | undefined,
): RefsLoaderBridge | undefined {
  return loadRefsFn !== undefined
    ? refsLoaderBridgeRegistry.get(loadRefsFn)
    : undefined;
}

/** 创建活动仓库引用树加载控制器 */
export function createRefsLoader(deps: RefsLoaderDeps) {
  interface RepoRefsFulfillmentTracker {
    generation: number;
    latestFulfillmentSeq: number;
    latestAcceptedSeq: number;
    inFlightFulfillmentSeqs: Set<number>;
  }

  let refsFetchSeq = 0;
  let refsFulfillmentSeq = 0;
  const refsFulfillmentTrackerByRepo = new Map<
    string,
    RepoRefsFulfillmentTracker
  >();
  let lastRepoRefsFingerprint: string | null = null;

  /** 获取或初始化指定仓库会话的引用履行跟踪器（跨代次自动重置） */
  function getOrCreateFulfillmentTracker(
    repoId: string,
    generation: number,
  ): RepoRefsFulfillmentTracker {
    const existing = refsFulfillmentTrackerByRepo.get(repoId);
    if (existing !== undefined && existing.generation === generation) {
      return existing;
    }
    const created: RepoRefsFulfillmentTracker = {
      generation,
      latestFulfillmentSeq: 0,
      latestAcceptedSeq: 0,
      inFlightFulfillmentSeqs: new Set<number>(),
    };
    refsFulfillmentTrackerByRepo.set(repoId, created);
    return created;
  }

  /** 记录指定仓库当前选择代次已实际发起引用请求或实际接纳事务性引用树（P2-1 / P2-B） */
  function recordRefsFulfillment(
    repoId: string,
    generation: number,
    flags?: { inFlight?: boolean; accepted?: boolean },
  ): number {
    refsFulfillmentSeq += 1;
    const seq = refsFulfillmentSeq;
    const tracker = getOrCreateFulfillmentTracker(repoId, generation);
    tracker.latestFulfillmentSeq = seq;
    if (flags?.inFlight === true) {
      tracker.inFlightFulfillmentSeqs.add(seq);
    }
    if (flags?.accepted === true) {
      tracker.latestAcceptedSeq = Math.max(tracker.latestAcceptedSeq, seq);
    }
    return seq;
  }

  /** 在指定履行序号对应的引用请求成功接纳有效引用树后推进已接纳水位（P2-B） */
  function markRefsFulfillmentAccepted(
    repoId: string,
    generation: number,
    seq: number,
  ): void {
    const tracker = refsFulfillmentTrackerByRepo.get(repoId);
    if (tracker !== undefined && tracker.generation === generation) {
      tracker.latestAcceptedSeq = Math.max(tracker.latestAcceptedSeq, seq);
    }
  }

  /** 清理指定履行序号对应的引用请求在途标记（无论成功、取代、取消或失败均须释放，P2-B） */
  function finishInFlightRefsFulfillment(
    repoId: string,
    generation: number,
    seq: number,
  ): void {
    const tracker = refsFulfillmentTrackerByRepo.get(repoId);
    if (tracker !== undefined && tracker.generation === generation) {
      tracker.inFlightFulfillmentSeqs.delete(seq);
    }
  }

  /** 读取指定仓库会话最新一次真实引用请求发起或事务性接纳序号（跨代次自动归零） */
  function getRefsFulfillmentSeq(repoId: string, generation: number): number {
    const recorded = refsFulfillmentTrackerByRepo.get(repoId);
    if (recorded === undefined || recorded.generation !== generation) {
      return 0;
    }
    return recorded.latestFulfillmentSeq;
  }

  /** 读取指定仓库会话完整的引用树履行状态快照（跨代次自动归零，P2-B） */
  function getRefsFulfillmentState(
    repoId: string,
    generation: number,
  ): RefsFulfillmentState {
    const sameSession = deps.isSameActiveRepoSession(repoId, generation);
    const rawRefs = sameSession ? deps.getRepoRefs() : null;
    const currentRefs =
      rawRefs !== null && rawRefs.repoId === repoId ? rawRefs : null;
    const recorded = refsFulfillmentTrackerByRepo.get(repoId);
    if (recorded === undefined || recorded.generation !== generation) {
      return {
        latestFulfillmentSeq: 0,
        latestAcceptedSeq: 0,
        latestInFlightFulfillmentSeq: null,
        currentRefs,
      };
    }
    let latestInFlightFulfillmentSeq: number | null = null;
    for (const seq of recorded.inFlightFulfillmentSeqs) {
      if (
        latestInFlightFulfillmentSeq === null ||
        seq > latestInFlightFulfillmentSeq
      ) {
        latestInFlightFulfillmentSeq = seq;
      }
    }
    return {
      latestFulfillmentSeq: recorded.latestFulfillmentSeq,
      latestAcceptedSeq: recorded.latestAcceptedSeq,
      latestInFlightFulfillmentSeq,
      currentRefs,
    };
  }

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
      workingCopyRefsRecovery?: {
        readonly lockSeq: number;
        readonly refreshAttemptSeq: number;
        readonly expectedStateVersion: number;
        readonly expectedHeadOid: string | null;
      } | null;
    },
  ): Promise<RefsLoadResult> {
    if (!deps.isSameActiveRepoSession(targetRepoId, expectedGen)) {
      return { status: 'stale_session', refs: null };
    }

    // W3B-R1-P1-05：恢复确认资格严格限定为本次显式携带 `(lockSeq, refreshAttemptSeq, expectedStateVersion, expectedHeadOid)` 的手动刷新请求，
    // 绝不允许后续无关普通广播触发的引用树加载隐式继承旧批次的恢复确认资格。
    const effectiveRefsRecovery =
      options?.workingCopyRefsRecovery !== undefined &&
      options.workingCopyRefsRecovery !== null &&
      options.workingCopyRefsRecovery.lockSeq > 0 &&
      Number.isSafeInteger(
        options.workingCopyRefsRecovery.expectedStateVersion,
      ) &&
      options.workingCopyRefsRecovery.expectedStateVersion >= 0
        ? options.workingCopyRefsRecovery
        : null;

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
    const fulfillmentSeq = recordRefsFulfillment(targetRepoId, expectedGen, {
      inFlight: true,
    });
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
      markRefsFulfillmentAccepted(targetRepoId, expectedGen, fulfillmentSeq);

      // C-R1-P1-04 / R3-P1-04 / W3B-R1-P1-05：引用树接纳且与当前快照一致时解除分支恢复锁；
      // 仅当本次请求显式携带的工作副本恢复上下文与参考快照、引用树及当前 store 水位在 `(stateVersion, headOid)` 上严格匹配时，
      // 才原子确认该批次引用树恢复以参与解锁双阶段恢复锁。
      const refsConsistentWithSnap =
        referenceSnap === null ||
        isRefTreeConsistentWithSnapshot(referenceSnap, freshRefs);
      if (refsConsistentWithSnap) {
        if (deps.repoOperationState.isRepoNeedsRecovery(targetRepoId)) {
          deps.repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
            scope: 'branch',
          });
        }
        if (effectiveRefsRecovery !== null && referenceSnap !== null) {
          const activeStoreSnap =
            repoStore.snapshot?.repoId === targetRepoId
              ? repoStore.snapshot
              : null;
          const storeAdvancedBeyondExpected =
            activeStoreSnap !== null &&
            (activeStoreSnap.stateVersion >
              effectiveRefsRecovery.expectedStateVersion ||
              (activeStoreSnap.stateVersion ===
                effectiveRefsRecovery.expectedStateVersion &&
                activeStoreSnap.headOid !==
                  effectiveRefsRecovery.expectedHeadOid));
          const refsMatchRecoveryBatch =
            !storeAdvancedBeyondExpected &&
            referenceSnap.stateVersion ===
              effectiveRefsRecovery.expectedStateVersion &&
            referenceSnap.headOid === effectiveRefsRecovery.expectedHeadOid &&
            (freshRefs.stateVersion === 0 ||
              freshRefs.stateVersion ===
                effectiveRefsRecovery.expectedStateVersion) &&
            freshRefs.headOid === effectiveRefsRecovery.expectedHeadOid;
          if (refsMatchRecoveryBatch) {
            deps.repoOperationState.recordRepoRefsRecoveryAccepted(
              targetRepoId,
              expectedGen,
              {
                minLockSeq: effectiveRefsRecovery.lockSeq,
                confirmedRefreshAttemptSeq:
                  effectiveRefsRecovery.refreshAttemptSeq,
                expectedStateVersion:
                  effectiveRefsRecovery.expectedStateVersion,
                expectedHeadOid: effectiveRefsRecovery.expectedHeadOid,
              },
            );
          }
        }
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
    } finally {
      finishInFlightRefsFulfillment(targetRepoId, expectedGen, fulfillmentSeq);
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
      workingCopyRefsRecovery?: {
        readonly lockSeq: number;
        readonly refreshAttemptSeq: number;
        readonly expectedStateVersion: number;
        readonly expectedHeadOid: string | null;
      } | null;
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
      recordRefsFulfillment(refs.repoId, repoStore.selectionGeneration, {
        accepted: true,
      });
      const effectiveRefsVersion =
        refs.stateVersion > 0 ? refs.stateVersion : repoStore.stateVersion;
      deps.repoOperationState.recordNonFastForwardRefsRefreshed(refs.repoId, {
        selectionGeneration: repoStore.selectionGeneration,
        stateVersion: effectiveRefsVersion,
      });
    }
  }

  const bridge: RefsLoaderBridge = {
    loadRefsForActiveRepoWithStatus,
    getRefsFulfillmentSeq,
    getRefsFulfillmentState,
  };
  refsLoaderBridgeRegistry.set(loadRefsForActiveRepo, bridge);
  refsLoaderBridgeRegistry.set(loadRefsForActiveRepoWithStatus, bridge);

  return {
    loadRefsForActiveRepo,
    loadRefsForActiveRepoWithStatus,
    resetRefsForRepoSwitch,
    acceptTransactionalRefs,
  };
}
