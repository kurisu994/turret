// 仓库快照接收、手动刷新、重扫、事务性快照/引用落库与广播载荷解析（5.3 节 / R2-P1-06 / C-R1-P1-14）。
import {
  invokeCommand,
  normalizeCommandError,
  type RefTreeSnapshot,
  type RepoSnapshot,
} from '$lib/ipc';
import { draftStore } from '$stores/draft.svelte';
import { repoStore } from '$stores/repo.svelte';
import type { ActivityController } from './activity-types';
import { IPC_COMMANDS } from '$lib/ipc';
import {
  resolveRefsLoaderBridge,
  type RefsFulfillmentState,
  type RefsLoadResult,
} from './refs-loader';
import type { RepoOperationState } from './repo-operation-state.svelte';
import {
  isEmptyPlaceholderRefTree,
  isRefTreeConsistentWithSnapshot,
  shouldAcceptTransactionalRefs,
} from './ref-tree';
import type { ExternalOpenWindowRegistry } from './window-registry';

/** 手动刷新一次性 reloadToken 绑定 */
export interface PendingManualRefresh {
  repoId: string;
  generation: number;
  reloadToken: string;
  /** 发起手动刷新时观测到的工作副本恢复锁代次（防止建锁前迟到响应解锁建锁后新建的恢复锁，R3-P1-04） */
  initiatedLockSeq?: number;
  /** 发起手动刷新时同步分配的仓库刷新尝试代次（瞬间作废旧自动补偿确认资格并绑定本次快照接纳校验，R6-P1-03 路径 A） */
  initiatedRefreshAttemptSeq?: number;
}

/** 复用广播引用树加载结果消费前的履行状态裁决（P2-B） */
export type ReusedRefsLoadResolution =
  | 'original'
  | 'superseded_by_newer'
  | 'recovered_by_newer';

/** 同版本广播发起的可复用引用树加载句柄：绑定 Promise、发起序号与消费前履行状态核验（P2-2 / P2-B） */
export interface ReusedBroadcastRefsLoad {
  /** 同版本广播发起的引用树加载 Promise（永不 reject） */
  promise: Promise<RefsLoadResult>;
  /** 发起该次广播引用树加载时锁定的单调履行序号 */
  fulfillmentSeq: number;
  /** 读取该次复用 Promise 若已结束时的真实结果，未结束时返回 null */
  getSettledResult: () => RefsLoadResult | null;
  /** 等待前核验：在原请求尚未成功接纳的前提下，是否已有更新的引用请求成功恢复与当前快照一致的引用树 */
  isAlreadyRecoveredByNewer: (expectedSnapshot: RepoSnapshot) => boolean;
  /** 消费结果前区分原请求完成、更新请求接管与更新请求已成功恢复三种情况，并核对当前引用树与快照一致性 */
  inspectResolution: (
    expectedSnapshot: RepoSnapshot,
    refsResult: RefsLoadResult,
  ) => ReusedRefsLoadResolution;
}

/** 仓库快照重扫的结构化返回结果：显式标明本次快照是否真正被 repoStore.applySnapshot() 接纳（P2-01 / P2-1 / P2-2 / P2-B） */
export interface RepoSnapshotRescanResult {
  snapshot: RepoSnapshot;
  applied: boolean;
  staleSession: boolean;
  /** 若同版本广播已直接承担本次引用树刷新（如 HEAD 变化场景），返回绑定请求序号与履行状态核验的复用句柄（P2-2 / P2-B） */
  reusedRefsLoad?: ReusedBroadcastRefsLoad | null;
  /** 兼容仅读取 Promise 的调用方：与 reusedRefsLoad.promise 保持一致（P2-2） */
  reusedRefsLoadPromise?: Promise<RefsLoadResult> | null;
  /** 补偿任务提前退出且未实际发起或接纳引用请求时调用，按需补发同仓同代次被延后的广播引用树刷新（P2-1） */
  flushDeferredBroadcastRefs?: () => void;
}

type RescanSnapshotFn = (
  repoId: string,
  options?: { skipRefsReload?: boolean },
) => Promise<RepoSnapshot>;

type RescanSnapshotWithStatusFn = (
  repoId: string,
  options?: {
    skipRefsReload?: boolean;
    initiatedRefreshAttemptSeq?: number;
  },
) => Promise<RepoSnapshotRescanResult>;

const rescanWithStatusRegistry = new WeakMap<
  RescanSnapshotFn,
  RescanSnapshotWithStatusFn
>();

/** 解析真实控制器导出的 rescanRepoSnapshot 对应的结构化接纳状态入口（P2-01） */
export function resolveRescanRepoSnapshotWithStatus(
  rescanFn: RescanSnapshotFn,
): RescanSnapshotWithStatusFn | undefined {
  return rescanWithStatusRegistry.get(rescanFn);
}

/** 事务性快照与引用落库入参 */
export interface TransactionalRepoApplyParams {
  targetRepoId: string;
  capturedGen: number;
  snapshot: RepoSnapshot;
  refs: RefTreeSnapshot;
  refreshFailed?: boolean;
  invalidateHistory?: boolean;
  /** 发起本次事务操作前捕获的工作副本恢复锁代次（防止建锁前发起的迟到事务解除后建恢复锁，R4-P1-02 路径 C） */
  initiatedLockSeq?: number;
}

/** 仓库快照控制器显式依赖 */
export interface RepoSnapshotControllerDeps {
  activityController: ActivityController;
  repoOperationState: RepoOperationState;
  isSameActiveRepoSession: (repoId: string, capturedGen: number) => boolean;
  getRepoRefs: () => RefTreeSnapshot | null;
  acceptTransactionalRefs: (refs: RefTreeSnapshot) => void;
  syncStoresAfterSnapshotApplied: (
    nextSnap: RepoSnapshot,
    switchedRepo: boolean,
    options?: { skipRefsReload?: boolean; refreshFailed?: boolean },
  ) => void;
  bumpHistoryRefreshSeq: () => void;
  getExternalOpenWindowRegistry: () => ExternalOpenWindowRegistry;
  getWindowLabel: () => string;
  setNotice: (notice: string | null) => void;
  getPendingManualRefresh: () => PendingManualRefresh | null;
  setPendingManualRefresh: (next: PendingManualRefresh | null) => void;
  loadRefsForActiveRepo: (
    repoId: string,
    expectedGen: number,
    options?: {
      invalidateHistoryOnRefChange?: boolean;
      snapshotOverride?: RepoSnapshot;
      refreshAttemptSeq?: number | null;
    },
  ) => Promise<RefTreeSnapshot | null>;
  nextOperationId: (prefix: string) => string;
  invokeRefreshRepoSnapshot: (repoId: string) => Promise<RepoSnapshot>;
}

/** 解析后端仓库快照广播事件载荷（同时兼容直接推送与 IpcEventEnvelope 封装） */
export function extractBroadcastSnapshot(raw: unknown): RepoSnapshot | null {
  if (raw === null || typeof raw !== 'object') {
    return null;
  }
  const directSnapshot = Reflect.get(raw, 'snapshot');
  if (
    directSnapshot !== null &&
    typeof directSnapshot === 'object' &&
    typeof Reflect.get(directSnapshot, 'repoId') === 'string'
  ) {
    return directSnapshot as RepoSnapshot;
  }
  const nestedPayload = Reflect.get(raw, 'payload');
  if (nestedPayload !== null && typeof nestedPayload === 'object') {
    const innerSnapshot = Reflect.get(nestedPayload, 'snapshot');
    if (
      innerSnapshot !== null &&
      typeof innerSnapshot === 'object' &&
      typeof Reflect.get(innerSnapshot, 'repoId') === 'string'
    ) {
      return innerSnapshot as RepoSnapshot;
    }
  }
  return null;
}

/** 在途快照重扫跟踪项：用于区分「本次重扫自身触发的同版本后端广播先于 IPC 返回」与「真正被并发刷新取代」（P2-03 / P2-2） */
interface InFlightRescanEntry {
  repoId: string;
  generation: number;
  skipRefsReload: boolean;
  superseded: boolean;
  broadcastAcceptedVersions: Set<string>;
  /** 同版本广播已直接发起的引用树刷新请求句柄（按 stateVersion:indexVersion 索引），供补偿任务复用（P2-2 / P2-B） */
  broadcastRefsLoads: Map<string, ReusedBroadcastRefsLoad>;
}

/** 正在途中的手动刷新跟踪项：用于避免 S1 退出时抢在活跃手动刷新 S2 之前重复补发，同时在 S2 失败时可靠补发（P2-1） */
interface InFlightManualRefreshEntry {
  repoId: string;
  generation: number;
}

/** 仓库会话级被延后的广播引用树刷新待履行记录：责任移交绑定到真实发起或接纳的引用请求（P2-1） */
interface DeferredBroadcastRefsRecord {
  repoId: string;
  generation: number;
  minStateVersion: number;
  baselineRefsSeq: number;
  invalidateHistoryOnRefChange: boolean;
}

function buildSnapshotVersionKey(
  stateVersion: number,
  indexVersion: number,
): string {
  return `${stateVersion}:${indexVersion}`;
}

/** 创建仓库快照与事务落库控制器 */
export function createRepoSnapshotController(deps: RepoSnapshotControllerDeps) {
  const activeInFlightRescans = new Set<InFlightRescanEntry>();
  const activeInFlightManualRefreshes = new Set<InFlightManualRefreshEntry>();
  /** 将每次手动刷新返回的快照引用与该次刷新自身的发起锁代次/令牌精确绑定，防止并发手动刷新互相覆盖 initiatedLockSeq（R4-P1-02 路径 A） */
  const manualRefreshMetaBySnapshot = new WeakMap<
    RepoSnapshot,
    PendingManualRefresh
  >();
  const deferredBroadcastRefsByRepo = new Map<
    string,
    DeferredBroadcastRefsRecord
  >();
  interface LocalRefsFulfillmentTracker {
    generation: number;
    latestFulfillmentSeq: number;
    latestAcceptedSeq: number;
    inFlightFulfillmentSeqs: Set<number>;
  }

  let localRefsFulfillmentSeq = 0;
  const localRefsFulfillmentByRepo = new Map<
    string,
    LocalRefsFulfillmentTracker
  >();
  const refsLoaderBridge = resolveRefsLoaderBridge(deps.loadRefsForActiveRepo);

  /** 本地兜底获取或初始化仓库会话的引用履行跟踪器（仅用于未经 createRefsLoader 的自定义 mock） */
  function getOrCreateLocalRefsFulfillmentTracker(
    repoId: string,
    generation: number,
  ): LocalRefsFulfillmentTracker {
    const existing = localRefsFulfillmentByRepo.get(repoId);
    if (existing !== undefined && existing.generation === generation) {
      return existing;
    }
    const created: LocalRefsFulfillmentTracker = {
      generation,
      latestFulfillmentSeq: 0,
      latestAcceptedSeq: 0,
      inFlightFulfillmentSeqs: new Set<number>(),
    };
    localRefsFulfillmentByRepo.set(repoId, created);
    return created;
  }

  /** 本地兜底记录引用刷新已实际发起或接纳（仅在无真实 refsLoaderBridge 时启用） */
  function recordLocalRefsFulfillment(
    repoId: string,
    generation: number,
    flags?: { inFlight?: boolean; accepted?: boolean },
  ): number {
    localRefsFulfillmentSeq += 1;
    const seq = localRefsFulfillmentSeq;
    const tracker = getOrCreateLocalRefsFulfillmentTracker(repoId, generation);
    tracker.latestFulfillmentSeq = seq;
    if (flags?.inFlight === true) {
      tracker.inFlightFulfillmentSeqs.add(seq);
    }
    if (flags?.accepted === true) {
      tracker.latestAcceptedSeq = Math.max(tracker.latestAcceptedSeq, seq);
    }
    return seq;
  }

  /** 读取指定仓库会话当前的引用树履行状态（生产路径以真实 refsLoader 为唯一真值，自定义 mock 回退本地记录） */
  function getRefsFulfillmentState(
    repoId: string,
    generation: number,
  ): RefsFulfillmentState {
    if (refsLoaderBridge !== undefined) {
      return refsLoaderBridge.getRefsFulfillmentState(repoId, generation);
    }
    const sameSession = deps.isSameActiveRepoSession(repoId, generation);
    const rawRefs = sameSession ? deps.getRepoRefs() : null;
    const currentRefs =
      rawRefs !== null && rawRefs.repoId === repoId ? rawRefs : null;
    const localRecorded = localRefsFulfillmentByRepo.get(repoId);
    if (localRecorded === undefined || localRecorded.generation !== generation) {
      return {
        latestFulfillmentSeq: 0,
        latestAcceptedSeq: 0,
        latestInFlightFulfillmentSeq: null,
        currentRefs,
      };
    }
    let latestInFlightFulfillmentSeq: number | null = null;
    for (const seq of localRecorded.inFlightFulfillmentSeqs) {
      if (
        latestInFlightFulfillmentSeq === null ||
        seq > latestInFlightFulfillmentSeq
      ) {
        latestInFlightFulfillmentSeq = seq;
      }
    }
    return {
      latestFulfillmentSeq: localRecorded.latestFulfillmentSeq,
      latestAcceptedSeq: localRecorded.latestAcceptedSeq,
      latestInFlightFulfillmentSeq,
      currentRefs,
    };
  }

  /** 读取指定仓库会话当前的引用刷新单调履行水位 */
  function getCurrentRefsFulfillmentSeq(
    repoId: string,
    generation: number,
  ): number {
    return getRefsFulfillmentState(repoId, generation).latestFulfillmentSeq;
  }

  /** 判断指定仓库当前代次是否仍有未取代的刷新责任方正在途（活跃手动刷新或未取代的在途重扫） */
  function hasActiveRefreshOwner(repoId: string, generation: number): boolean {
    for (const manual of activeInFlightManualRefreshes) {
      if (manual.repoId === repoId && manual.generation === generation) {
        return true;
      }
    }
    for (const rescan of activeInFlightRescans) {
      if (
        rescan.repoId === repoId &&
        rescan.generation === generation &&
        !rescan.superseded
      ) {
        return true;
      }
    }
    return false;
  }

  /** 登记或推进同仓同代次因在途重扫而被抑制的广播引用树刷新待履行记录（P2-1） */
  function recordDeferredBroadcastRefsReload(
    repoId: string,
    generation: number,
    stateVersion: number,
    invalidateHistoryOnRefChange: boolean,
  ): void {
    const currentSeq = getCurrentRefsFulfillmentSeq(repoId, generation);
    const existing = deferredBroadcastRefsByRepo.get(repoId);
    if (
      existing !== undefined &&
      existing.generation === generation &&
      currentSeq === existing.baselineRefsSeq
    ) {
      existing.minStateVersion = Math.max(
        existing.minStateVersion,
        stateVersion,
      );
      existing.invalidateHistoryOnRefChange =
        existing.invalidateHistoryOnRefChange || invalidateHistoryOnRefChange;
      return;
    }
    deferredBroadcastRefsByRepo.set(repoId, {
      repoId,
      generation,
      minStateVersion: stateVersion,
      baselineRefsSeq: currentSeq,
      invalidateHistoryOnRefChange,
    });
  }

  /** 清理同仓同代次已被实际发起或接纳的引用请求履行的待履行记录 */
  function clearDeferredBroadcastRefsIfSameScope(
    repoId: string,
    generation: number,
  ): void {
    const existing = deferredBroadcastRefsByRepo.get(repoId);
    if (existing !== undefined && existing.generation === generation) {
      deferredBroadcastRefsByRepo.delete(repoId);
    }
  }

  /**
   * 幂等检查并补发同仓同代次「被延后且无人履行」的广播引用树刷新（P2-1）：
   * - 会话或代次已变更：清理过期记录且绝不向新仓发请求；
   * - 期间已有实际发起或接纳的引用请求（履行水位递增）：债务已履行，直接销账；
   * - 仍有未取代的手动刷新或重扫在途：等待其履行，绝不抢发破坏并发接管；
   * - 否则立即补发一次 loadRefsForActiveRepo 并销账，彻底杜绝「快照 v2、引用树停在 v1」。
   */
  function flushDeferredBroadcastRefsIfOrphaned(
    repoId: string,
    generation: number,
  ): void {
    const record = deferredBroadcastRefsByRepo.get(repoId);
    if (record === undefined) {
      return;
    }
    if (
      !deps.isSameActiveRepoSession(repoId, generation) ||
      record.generation !== generation
    ) {
      if (
        repoStore.activeRepoId !== repoId ||
        repoStore.selectionGeneration !== record.generation
      ) {
        deferredBroadcastRefsByRepo.delete(repoId);
      }
      return;
    }
    const currentSeq = getCurrentRefsFulfillmentSeq(repoId, generation);
    if (currentSeq > record.baselineRefsSeq) {
      deferredBroadcastRefsByRepo.delete(repoId);
      return;
    }
    if (hasActiveRefreshOwner(repoId, generation)) {
      return;
    }
    deferredBroadcastRefsByRepo.delete(repoId);
    if (refsLoaderBridge === undefined) {
      recordLocalRefsFulfillment(repoId, generation);
    }
    void deps.loadRefsForActiveRepo(repoId, generation, {
      invalidateHistoryOnRefChange: record.invalidateHistoryOnRefChange,
    });
  }

  /** 由广播侧直接发起可复用的引用树刷新请求，绑定请求履行序号与消费前履行状态核验句柄（P2-2 / P2-B） */
  function startBroadcastRefsLoad(
    nextSnap: RepoSnapshot,
    generation: number,
    invalidateHistoryOnRefChange: boolean,
  ): ReusedBroadcastRefsLoad {
    clearDeferredBroadcastRefsIfSameScope(nextSnap.repoId, generation);
    let rawPromise: Promise<RefsLoadResult>;
    let fulfillmentSeq: number;
    if (refsLoaderBridge !== undefined) {
      rawPromise = refsLoaderBridge.loadRefsForActiveRepoWithStatus(
        nextSnap.repoId,
        generation,
        {
          invalidateHistoryOnRefChange,
          snapshotOverride: nextSnap,
        },
      );
      fulfillmentSeq = refsLoaderBridge.getRefsFulfillmentSeq(
        nextSnap.repoId,
        generation,
      );
    } else {
      fulfillmentSeq = recordLocalRefsFulfillment(nextSnap.repoId, generation, {
        inFlight: true,
      });
      rawPromise = deps
        .loadRefsForActiveRepo(nextSnap.repoId, generation, {
          invalidateHistoryOnRefChange,
          snapshotOverride: nextSnap,
        })
        .then<RefsLoadResult>((loaded) => {
          if (!deps.isSameActiveRepoSession(nextSnap.repoId, generation)) {
            return { status: 'stale_session', refs: null };
          }
          if (loaded !== null) {
            const tracker = localRefsFulfillmentByRepo.get(nextSnap.repoId);
            if (tracker !== undefined && tracker.generation === generation) {
              tracker.latestAcceptedSeq = Math.max(
                tracker.latestAcceptedSeq,
                fulfillmentSeq,
              );
            }
            return { status: 'accepted', refs: loaded };
          }
          return { status: 'failed', refs: null };
        })
        .catch<RefsLoadResult>(() => {
          if (!deps.isSameActiveRepoSession(nextSnap.repoId, generation)) {
            return { status: 'stale_session', refs: null };
          }
          return { status: 'failed', refs: null };
        })
        .finally(() => {
          const tracker = localRefsFulfillmentByRepo.get(nextSnap.repoId);
          if (tracker !== undefined && tracker.generation === generation) {
            tracker.inFlightFulfillmentSeqs.delete(fulfillmentSeq);
          }
        });
    }

    let settledResult: RefsLoadResult | null = null;
    const promise = rawPromise.then((result) => {
      settledResult = result;
      return result;
    });

    /** 核对当前仓库会话是否已有晚于本请求的引用加载成功接纳，且当前引用树与最新快照严格一致（P2-B） */
    const hasNewerRecoveredConsistentRefs = (
      expectedSnapshot: RepoSnapshot,
      state: RefsFulfillmentState,
    ): boolean => {
      if (state.latestAcceptedSeq <= fulfillmentSeq) {
        return false;
      }
      if (
        state.currentRefs === null ||
        state.currentRefs.repoId !== nextSnap.repoId
      ) {
        return false;
      }
      const activeSnap =
        repoStore.snapshot !== null &&
        repoStore.snapshot.repoId === nextSnap.repoId
          ? repoStore.snapshot
          : expectedSnapshot;
      if (activeSnap.stateVersion < expectedSnapshot.stateVersion) {
        return false;
      }
      return (
        isRefTreeConsistentWithSnapshot(activeSnap, state.currentRefs) &&
        !isEmptyPlaceholderRefTree(state.currentRefs, activeSnap)
      );
    };

    const inspectResolution = (
      expectedSnapshot: RepoSnapshot,
      refsResult: RefsLoadResult,
    ): ReusedRefsLoadResolution => {
      if (refsResult.status === 'accepted') {
        return 'original';
      }
      const state = getRefsFulfillmentState(nextSnap.repoId, generation);
      if (hasNewerRecoveredConsistentRefs(expectedSnapshot, state)) {
        return 'recovered_by_newer';
      }
      if (
        state.latestInFlightFulfillmentSeq !== null &&
        state.latestInFlightFulfillmentSeq > fulfillmentSeq
      ) {
        return 'superseded_by_newer';
      }
      return 'original';
    };

    return {
      promise,
      fulfillmentSeq,
      getSettledResult: () => settledResult,
      isAlreadyRecoveredByNewer: (expectedSnapshot) => {
        if (settledResult !== null && settledResult.status === 'accepted') {
          return false;
        }
        const state = getRefsFulfillmentState(nextSnap.repoId, generation);
        return hasNewerRecoveredConsistentRefs(expectedSnapshot, state);
      },
      inspectResolution,
    };
  }

  /** 标记指定仓库当前所有在途快照重扫已被更新的刷新或写入结果取代 */
  function markInFlightRescansSuperseded(repoId: string): void {
    for (const entry of activeInFlightRescans) {
      if (entry.repoId === repoId) {
        entry.superseded = true;
      }
    }
  }

  /**
   * 消费后端 turret:repo-snapshot-updated 广播快照（P2-03 / P2-1 / P2-2）：
   * - 保持原有 repoId、代次与单调版本校验；
   * - 同 HEAD 升版且存在未取代的 skipRefsReload 补偿重扫时，抑制广播侧重复 loadRefs，
   *   并在仓库会话级登记待履行引用刷新记录，确保无论补偿或后续手动刷新如何提前退出都不会漏刷引用树（P2-1）；
   * - HEAD 变化且存在未取代的 skipRefsReload 补偿重扫（如快进 Pull 补偿恢复）时，
   *   由广播侧同步发起唯一一次引用树加载 R1 并登记 Promise 供补偿任务复用，避免竞发 R2 淘汰有效 R1（P2-2）。
   */
  function handleBroadcastSnapshot(nextSnap: RepoSnapshot): boolean {
    if (repoStore.activeRepoId !== nextSnap.repoId) {
      return false;
    }
    const currentGen = repoStore.selectionGeneration;
    const prevSnap =
      repoStore.snapshot?.repoId === nextSnap.repoId ? repoStore.snapshot : null;
    if (!repoStore.applySnapshot(nextSnap, { generation: currentGen })) {
      return false;
    }

    const versionKey = buildSnapshotVersionKey(
      nextSnap.stateVersion,
      nextSnap.indexVersion,
    );
    const sameHeadAsBefore =
      prevSnap !== null &&
      prevSnap.headKind === nextSnap.headKind &&
      prevSnap.headBranch === nextSnap.headBranch &&
      prevSnap.headOid === nextSnap.headOid;
    const headChanged = prevSnap === null || !sameHeadAsBefore;
    const advancedStateVersion =
      prevSnap !== null && nextSnap.stateVersion > prevSnap.stateVersion;

    const activeSkipRefsEntries: InFlightRescanEntry[] = [];
    for (const entry of activeInFlightRescans) {
      if (
        entry.repoId === nextSnap.repoId &&
        entry.generation === currentGen &&
        !entry.superseded
      ) {
        entry.broadcastAcceptedVersions.add(versionKey);
        if (entry.skipRefsReload) {
          activeSkipRefsEntries.push(entry);
        }
      }
    }

    if (
      activeSkipRefsEntries.length > 0 &&
      sameHeadAsBefore &&
      advancedStateVersion
    ) {
      recordDeferredBroadcastRefsReload(
        nextSnap.repoId,
        currentGen,
        nextSnap.stateVersion,
        true,
      );
      deps.syncStoresAfterSnapshotApplied(nextSnap, false, {
        skipRefsReload: true,
      });
      return true;
    }

    if (
      activeSkipRefsEntries.length > 0 &&
      (headChanged || advancedStateVersion)
    ) {
      deps.syncStoresAfterSnapshotApplied(nextSnap, false, {
        skipRefsReload: true,
      });
      const sharedRefsLoad = startBroadcastRefsLoad(
        nextSnap,
        currentGen,
        !headChanged,
      );
      for (const entry of activeSkipRefsEntries) {
        entry.broadcastRefsLoads.set(versionKey, sharedRefsLoad);
      }
      return true;
    }

    deps.syncStoresAfterSnapshotApplied(nextSnap, false);
    if (
      refsLoaderBridge === undefined &&
      (headChanged || advancedStateVersion)
    ) {
      clearDeferredBroadcastRefsIfSameScope(nextSnap.repoId, currentGen);
      recordLocalRefsFulfillment(nextSnap.repoId, currentGen);
    } else {
      // P2-A：只有真实发起引用加载使履行水位推进才销账；若因元信息同版本未触发加载且无其他活跃责任方，则幂等补发
      flushDeferredBroadcastRefsIfOrphaned(nextSnap.repoId, currentGen);
    }
    return true;
  }

  /**
   * 将同步或分支写操作返回的 `(snapshot, refs)` 作为同一事务结果消费（修复 R2-P1-06 & C-R1-P1-14）：
   * 校验挂载态、仓库 ID、会话代次与单调状态版本；当 `repoStore.applySnapshot()` 拒绝旧快照、
   * 响应标记 `refreshFailed === true` 或检测到降级占位树时，绝不覆盖已有有效 `repoRefs` 且绝不传空列表给 `draftStore.syncRepoRefs()`。
   */
  function applyTransactionalRepoAndRefs(params: TransactionalRepoApplyParams): {
    snapshotApplied: boolean;
    refsApplied: boolean;
  } {
    const { targetRepoId, capturedGen, snapshot, refs } = params;
    const hasRefreshFailure = params.refreshFailed === true;
    if (
      !deps.isSameActiveRepoSession(targetRepoId, capturedGen) ||
      snapshot.repoId !== targetRepoId
    ) {
      return { snapshotApplied: false, refsApplied: false };
    }

    const currentLockSeq =
      deps.repoOperationState.getWorkingCopyRecoveryLockSeq(
        targetRepoId,
        capturedGen,
      );
    // R4-P1-02 路径 C：仅当事务发起时捕获的锁代次不落后于当前工作副本恢复锁时，才允许签发同版本 reloadToken 或解除工作副本恢复锁
    const effectiveInitiatedLockSeq = params.initiatedLockSeq ?? 0;
    const canClearWorkingCopyLock = effectiveInitiatedLockSeq >= currentLockSeq;

    const reloadToken =
      !hasRefreshFailure &&
      canClearWorkingCopyLock &&
      snapshot.stateVersion === repoStore.stateVersion &&
      snapshot.indexVersion === repoStore.indexVersion
        ? repoStore.issueReloadToken(targetRepoId)
        : undefined;

    const snapshotApplied = repoStore.applySnapshot(snapshot, {
      generation: capturedGen,
      reloadToken,
    });
    if (!snapshotApplied) {
      return { snapshotApplied: false, refsApplied: false };
    }
    markInFlightRescansSuperseded(targetRepoId);

    const refsAcceptable = shouldAcceptTransactionalRefs({
      snapshotApplied,
      expectedRepoId: targetRepoId,
      incomingSnapshot: snapshot,
      incomingRefs: refs,
      currentRefs: deps.getRepoRefs(),
      refreshFailed: hasRefreshFailure,
    });

    // 若本次未接收降级占位 refs 且调用方已触发刷新失败补偿链路，则跳过重复并发重载
    deps.syncStoresAfterSnapshotApplied(snapshot, false, {
      skipRefsReload: refsAcceptable || hasRefreshFailure,
      refreshFailed: hasRefreshFailure,
    });

    if (refsAcceptable) {
      clearDeferredBroadcastRefsIfSameScope(targetRepoId, capturedGen);
      if (refsLoaderBridge === undefined) {
        recordLocalRefsFulfillment(targetRepoId, capturedGen, {
          accepted: true,
        });
      }
      deps.acceptTransactionalRefs(refs);
      void draftStore.syncRepoRefs(refs).catch(() => {});
      if (deps.repoOperationState.isRepoNeedsRecovery(targetRepoId)) {
        deps.repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
          scope: 'all',
          generation: capturedGen,
          minLockSeq: effectiveInitiatedLockSeq,
        });
      }
      deps.repoOperationState.recordRepoRefreshAccepted(
        targetRepoId,
        capturedGen,
        { minLockSeq: effectiveInitiatedLockSeq },
      );
    } else if (!hasRefreshFailure) {
      deps.repoOperationState.recordRepoRefreshAccepted(
        targetRepoId,
        capturedGen,
        { minLockSeq: effectiveInitiatedLockSeq },
      );
      // 非刷新失败事务若未接纳有效引用树且跨 Store 同步未发起引用加载，按需幂等补发被延后的广播引用树刷新
      flushDeferredBroadcastRefsIfOrphaned(targetRepoId, capturedGen);
    }

    if (params.invalidateHistory !== false) {
      deps.bumpHistoryRefreshSeq();
    }

    return { snapshotApplied: true, refsApplied: refsAcceptable };
  }

  /** 应用经 Toolbar 或外部刷新返回的仓库快照（5.3 节防跨窗错配兜底 + 跨仓切换递增代数 + 同仓 reloadToken 保护） */
  function handleIncomingSnapshot(
    nextSnap: RepoSnapshot,
    options?: {
      verifiedCurrentWindowOwner?: boolean;
      initiatedLockSeq?: number;
      initiatedRefreshAttemptSeq?: number;
    },
  ): void {
    const currentRepoId = repoStore.activeRepoId;
    if (currentRepoId !== nextSnap.repoId) {
      // 5.3 节第二层兜底：若该仓库已明确登记归属其他窗口，绝不切换当前窗口的仓库状态
      if (options?.verifiedCurrentWindowOwner !== true) {
        const knownOwner = deps.getExternalOpenWindowRegistry().windowsByRepoId[nextSnap.repoId];
        if (
          typeof knownOwner === 'string' &&
          knownOwner.trim().length > 0 &&
          knownOwner.trim() !== deps.getWindowLabel()
        ) {
          deps.setNotice(`仓库已归属窗口 ${knownOwner}，已保持当前窗口仓库状态不变。`);
          return;
        }
      }
      deps.setPendingManualRefresh(null);
      const gen = repoStore.selectRepo(nextSnap.repoId);
      if (repoStore.applySnapshot(nextSnap, { generation: gen })) {
        deps.syncStoresAfterSnapshotApplied(nextSnap, true);
      }
      return;
    }

    const gen = repoStore.selectionGeneration;
    let reloadToken: string | undefined = undefined;
    const currentLockSeq =
      deps.repoOperationState.getWorkingCopyRecoveryLockSeq(
        nextSnap.repoId,
        gen,
      );
    const boundManualMeta = manualRefreshMetaBySnapshot.get(nextSnap);
    if (boundManualMeta !== undefined) {
      manualRefreshMetaBySnapshot.delete(nextSnap);
    }
    const pending = deps.getPendingManualRefresh();
    // R5-P1-02：手动刷新令牌（reloadToken / initiatedLockSeq）只允许由精确绑定到该响应快照的 WeakMap 元数据消费，
    // 彻底禁止无元数据快照（如旧普通重扫或 Composer 回传）回落借用公共 pendingManualRefresh。
    const matchedManualMeta =
      boundManualMeta !== undefined &&
      boundManualMeta.repoId === nextSnap.repoId &&
      boundManualMeta.generation === gen
        ? boundManualMeta
        : null;

    const effectiveInitiatedLockSeq =
      options?.initiatedLockSeq ?? matchedManualMeta?.initiatedLockSeq ?? 0;
    const effectiveInitiatedRefreshAttemptSeq =
      options?.initiatedRefreshAttemptSeq ??
      matchedManualMeta?.initiatedRefreshAttemptSeq;

    if (matchedManualMeta !== null) {
      // 仅建锁之后发起的手动刷新允许凭一次性 reloadToken 接纳同版本快照解锁，阻断建锁前迟到旧刷新提前解锁（R3-P1-04 / R4-P1-02）
      if (effectiveInitiatedLockSeq >= currentLockSeq) {
        reloadToken = matchedManualMeta.reloadToken;
      }
      if (
        pending !== null &&
        pending.reloadToken === matchedManualMeta.reloadToken
      ) {
        deps.setPendingManualRefresh(null);
      }
    }
    if (repoStore.applySnapshot(nextSnap, { generation: gen, reloadToken })) {
      markInFlightRescansSuperseded(nextSnap.repoId);
      deps.repoOperationState.recordRepoRefreshAccepted(nextSnap.repoId, gen, {
        minLockSeq: effectiveInitiatedLockSeq,
        minRefreshAttemptSeq: effectiveInitiatedRefreshAttemptSeq,
      });
      deps.syncStoresAfterSnapshotApplied(nextSnap, false);
      flushDeferredBroadcastRefsIfOrphaned(nextSnap.repoId, gen);
    }
  }

  /** 手动刷新当前仓库快照（经 Activity 记录任务、通过 reloadToken 与刷新尝试序号保护并定向刷新历史与引用树） */
  async function handleRefreshRepo(repoId: string): Promise<RepoSnapshot | undefined> {
    const gen = repoStore.selectionGeneration;
    markInFlightRescansSuperseded(repoId);
    const manualEntry: InFlightManualRefreshEntry = {
      repoId,
      generation: gen,
    };
    activeInFlightManualRefreshes.add(manualEntry);
    const reloadToken = repoStore.issueReloadToken(repoId);
    const initiatedLockSeq =
      deps.repoOperationState.getWorkingCopyRecoveryLockSeq(repoId, gen);
    // R6-P1-03 路径 A：手动刷新发起的同步时刻立即推进刷新尝试代次，瞬间作废早于本次尝试的旧自动补偿 Diff 确认资格
    const initiatedRefreshAttemptSeq =
      deps.repoOperationState.beginRepoRefreshAttempt(repoId, gen);
    deps.setPendingManualRefresh({
      repoId,
      generation: gen,
      reloadToken,
      initiatedLockSeq,
      initiatedRefreshAttemptSeq,
    });
    const refreshAttemptSeq =
      deps.repoOperationState.beginNonFastForwardRefreshAttempt(repoId, {
        selectionGeneration: gen,
      });

    const opId = deps.nextOperationId('refresh');
    const task = deps.activityController.startTask({
      operationId: opId,
      repoId,
      title: `Refresh ${repoStore.snapshot?.worktreePath ?? repoId}`,
      operationType: 'refresh',
      cancellable: false,
      select: false,
    });

    try {
      const refreshed = await deps.invokeRefreshRepoSnapshot(repoId);
      manualRefreshMetaBySnapshot.set(refreshed, {
        repoId,
        generation: gen,
        reloadToken,
        initiatedLockSeq,
        initiatedRefreshAttemptSeq,
      });
      deps.activityController.completeTask(task.taskId, {
        message: `刷新完成 (state v${refreshed.stateVersion})`,
      });
      if (deps.isSameActiveRepoSession(repoId, gen)) {
        deps.bumpHistoryRefreshSeq();
        const wasRecovering = deps.repoOperationState.isRepoNeedsRecovery(repoId);
        clearDeferredBroadcastRefsIfSameScope(repoId, gen);
        if (refsLoaderBridge === undefined) {
          recordLocalRefsFulfillment(repoId, gen);
        }
        void deps
          .loadRefsForActiveRepo(repoId, gen, {
            invalidateHistoryOnRefChange: false,
            snapshotOverride: refreshed,
            refreshAttemptSeq,
          })
          .then((freshRefs) => {
            if (
              wasRecovering &&
              freshRefs !== null &&
              deps.isSameActiveRepoSession(repoId, gen) &&
              !deps.repoOperationState.isRepoNeedsRecovery(repoId)
            ) {
              repoStore.setError(null);
              deps.setNotice(
                `仓库状态与引用树已刷新恢复 (state v${refreshed.stateVersion})，可继续执行分支操作。`,
              );
            }
          });
      }
      return refreshed;
    } catch (err) {
      activeInFlightManualRefreshes.delete(manualEntry);
      const pending = deps.getPendingManualRefresh();
      if (
        pending?.repoId === repoId &&
        pending.reloadToken === reloadToken
      ) {
        deps.setPendingManualRefresh(null);
      }
      const normalized = normalizeCommandError(err);
      if (
        refreshAttemptSeq !== null &&
        deps.isSameActiveRepoSession(repoId, gen)
      ) {
        deps.repoOperationState.updateRepoNonFastForwardRefreshState(
          repoId,
          {
            expectedSelectionGeneration: gen,
            expectedRefreshAttemptSeq: refreshAttemptSeq,
          },
          {
            refreshFailed: true,
            refreshError: normalized.message,
            refreshStatus: 'failed',
          },
        );
      }
      deps.activityController.failTask(task.taskId, normalized);
      // P2-1 时序 B：手动刷新取代旧重扫后自身失败时，若同仓同代次仍有未履行的被延后广播引用刷新且无其他活跃刷新，立即补发
      flushDeferredBroadcastRefsIfOrphaned(repoId, gen);
      throw normalized;
    } finally {
      activeInFlightManualRefreshes.delete(manualEntry);
    }
  }

  /** 为补偿刷新提供显式返回 repoStore.applySnapshot() 真实接纳结果的快照重扫入口（P2-01 / P2-03 / P2-1 / P2-2 / P2-3） */
  async function rescanRepoSnapshotWithStatus(
    repoId: string,
    options?: {
      skipRefsReload?: boolean;
      initiatedRefreshAttemptSeq?: number;
    },
  ): Promise<RepoSnapshotRescanResult> {
    const capturedGen = repoStore.selectionGeneration;
    const initiatedLockSeq =
      deps.repoOperationState.getWorkingCopyRecoveryLockSeq(
        repoId,
        capturedGen,
      );
    const initiatedRefreshAttemptSeq =
      options?.initiatedRefreshAttemptSeq ??
      deps.repoOperationState.getRepoRefreshAttemptSeq(repoId, capturedGen);
    const prevSnap =
      repoStore.snapshot?.repoId === repoId ? repoStore.snapshot : null;
    const prevStateVersion = prevSnap?.stateVersion ?? null;
    const prevIndexVersion = prevSnap?.indexVersion ?? null;

    markInFlightRescansSuperseded(repoId);
    const entry: InFlightRescanEntry = {
      repoId,
      generation: capturedGen,
      skipRefsReload: options?.skipRefsReload === true,
      superseded: false,
      broadcastAcceptedVersions: new Set<string>(),
      broadcastRefsLoads: new Map<string, ReusedBroadcastRefsLoad>(),
    };
    activeInFlightRescans.add(entry);

    const flushDeferredBroadcastRefs = (): void => {
      flushDeferredBroadcastRefsIfOrphaned(repoId, capturedGen);
    };

    const reloadToken = repoStore.issueReloadToken(repoId);
    let refreshed: RepoSnapshot;
    try {
      refreshed = await deps.invokeRefreshRepoSnapshot(repoId);
    } catch (err) {
      activeInFlightRescans.delete(entry);
      // P2-1：重扫失败退出时，若同仓同代次仍有未履行的被延后广播引用刷新且无其他活跃刷新接棒，立即补发避免引用树滞后
      flushDeferredBroadcastRefs();
      throw err;
    }

    activeInFlightRescans.delete(entry);

    if (!deps.isSameActiveRepoSession(repoId, capturedGen)) {
      flushDeferredBroadcastRefs();
      return {
        snapshot: refreshed,
        applied: false,
        staleSession: true,
        reusedRefsLoad: null,
        reusedRefsLoadPromise: null,
        flushDeferredBroadcastRefs,
      };
    }

    const currentLockSeq =
      deps.repoOperationState.getWorkingCopyRecoveryLockSeq(
        repoId,
        capturedGen,
      );
    const effectiveReloadToken =
      initiatedLockSeq >= currentLockSeq ? reloadToken : undefined;
    const applied = repoStore.applySnapshot(refreshed, {
      generation: capturedGen,
      reloadToken: effectiveReloadToken,
    });
    if (applied) {
      deps.repoOperationState.recordRepoRefreshAccepted(repoId, capturedGen, {
        minLockSeq: initiatedLockSeq,
        minRefreshAttemptSeq: initiatedRefreshAttemptSeq,
      });
      deps.syncStoresAfterSnapshotApplied(refreshed, false, {
        skipRefsReload: options?.skipRefsReload,
      });
      if (options?.skipRefsReload !== true) {
        // P2-A：普通重扫（如 Working Copy 状态横幅错误重试）接管后，若 snapshotSync 因同版本未发起引用加载，
        // 必须在此执行幂等补发检查；若已真实发起引用加载，履行水位已推进则自动销账绝不重复刷新
        flushDeferredBroadcastRefs();
      }
      return {
        snapshot: refreshed,
        applied: true,
        staleSession: false,
        reusedRefsLoad: null,
        reusedRefsLoadPromise: null,
        flushDeferredBroadcastRefs,
      };
    }

    // P2-03 / P2-3：后端在 repo_get_snapshot 返回前同步发射 turret:repo-snapshot-updated 广播（如写后 git status 失败触发 recover_snapshot 升版）时，
    // 广播会抢先将同一推进后的快照写入 repoStore 并清空一次性 reloadToken；
    // 仅当本次重扫未被任何并发刷新/写入取代、版本严格高于发起前水位、该版本正是等待期间经广播落库、
    // 且回包与当前 repoStore.snapshot 均严格属于同一目标仓库（repoId、worktreePath、gitDirPath）且版本与 HEAD 身份完全一致时，
    // 才认定本次重扫结果已由当前状态接纳。
    const currentSnap = repoStore.snapshot;
    const versionKey = buildSnapshotVersionKey(
      refreshed.stateVersion,
      refreshed.indexVersion,
    );
    const advancedSinceStart =
      prevStateVersion !== null &&
      prevIndexVersion !== null &&
      refreshed.stateVersion > prevStateVersion &&
      refreshed.indexVersion >= prevIndexVersion;
    const matchesCurrentStoreSnapshot =
      currentSnap !== null &&
      refreshed.repoId === repoId &&
      currentSnap.repoId === repoId &&
      currentSnap.worktreePath === refreshed.worktreePath &&
      currentSnap.gitDirPath === refreshed.gitDirPath &&
      currentSnap.stateVersion === refreshed.stateVersion &&
      currentSnap.indexVersion === refreshed.indexVersion &&
      currentSnap.headKind === refreshed.headKind &&
      currentSnap.headBranch === refreshed.headBranch &&
      currentSnap.headOid === refreshed.headOid;

    if (
      !entry.superseded &&
      advancedSinceStart &&
      entry.broadcastAcceptedVersions.has(versionKey) &&
      matchesCurrentStoreSnapshot
    ) {
      deps.repoOperationState.recordRepoRefreshAccepted(repoId, capturedGen, {
        minLockSeq: initiatedLockSeq,
        minRefreshAttemptSeq: initiatedRefreshAttemptSeq,
      });
      const reusedRefsLoad = entry.broadcastRefsLoads.get(versionKey) ?? null;
      if (options?.skipRefsReload !== true && reusedRefsLoad === null) {
        // P2-A：普通重扫命中同版本广播兜底且无复用引用请求时，同样执行幂等补发检查避免漏刷
        flushDeferredBroadcastRefs();
      }
      return {
        snapshot: refreshed,
        applied: true,
        staleSession: false,
        reusedRefsLoad,
        reusedRefsLoadPromise: reusedRefsLoad?.promise ?? null,
        flushDeferredBroadcastRefs,
      };
    }

    // P2-1：本次重扫未被接纳时，若同仓同代次仍有未履行的被延后广播引用刷新且无其他活跃刷新接棒，立即补发
    flushDeferredBroadcastRefs();

    return {
      snapshot: refreshed,
      applied: false,
      staleSession: false,
      reusedRefsLoad: null,
      reusedRefsLoadPromise: null,
      flushDeferredBroadcastRefs,
    };
  }

  /** 为 Composer、取消后重扫与通用刷新提供带跨仓代数与挂载态保护的最新快照拉取 */
  async function rescanRepoSnapshot(
    repoId: string,
    options?: { skipRefsReload?: boolean },
  ): Promise<RepoSnapshot> {
    const result = await rescanRepoSnapshotWithStatus(repoId, options);
    return result.snapshot;
  }

  rescanWithStatusRegistry.set(rescanRepoSnapshot, rescanRepoSnapshotWithStatus);

  /** 读取并强制触发后端 recover_snapshot 的单仓恢复快照请求（仓库身份设置路径复用） */
  async function recoverSnapshotForRepo(targetRepoId: string): Promise<RepoSnapshot> {
    return await invokeCommand(IPC_COMMANDS.REPO_GET_SNAPSHOT, {
      repoId: targetRepoId,
    });
  }

  return {
    applyTransactionalRepoAndRefs,
    handleBroadcastSnapshot,
    handleIncomingSnapshot,
    handleRefreshRepo,
    rescanRepoSnapshot,
    rescanRepoSnapshotWithStatus,
    recoverSnapshotForRepo,
  };
}
