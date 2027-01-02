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
  /** 发起手动刷新前的本地快照版本水位（用于同批次广播先于 IPC 返回时的统一接纳核验，W3B-R1-P1-05） */
  prevStateVersion?: number | null;
  prevIndexVersion?: number | null;
  /** 本次手动刷新是否在途期间已被更新的手动刷新或事务写入取代 */
  superseded?: boolean;
  /** 本次手动刷新在途期间经同仓广播抢先落库的快照版本集合（stateVersion:indexVersion，W3B-R1-P1-05） */
  broadcastAcceptedVersions?: ReadonlySet<string>;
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
  options?: { skipRefsReload?: boolean; autoCompensating?: boolean },
) => Promise<RepoSnapshot>;

type RescanSnapshotWithStatusFn = (
  repoId: string,
  options?: {
    skipRefsReload?: boolean;
    skipMetadataReload?: boolean;
    initiatedRefreshAttemptSeq?: number;
    autoCompensating?: boolean;
    /** 标记为用户显式发起的恢复/手动刷新（与工具栏 handleRefreshRepo 共享刷新尝试取代语义，W3B-R1-P1-05） */
    explicitManualRefresh?: boolean;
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
  /** 发起本次核验刷新事务时同步推进的刷新尝试代次（用于强推不确定态下 Fetch 核验双确认原子解锁，W3B-R1-P1-05） */
  initiatedRefreshAttemptSeq?: number;
  /** 本次核验 Fetch 实际请求的远端别名（仅用于与强推恢复锁绑定的原强推目标远端比对，W3B-R1-P1-05） */
  verifiedRemoteName?: string | null;
  /** 可选：调用方已自行同步远端/标签元数据时跳过重复拉取（W4B-R1-P1-04） */
  skipRemotesReload?: boolean;
  skipTagsReload?: boolean;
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
    options?: {
      skipRefsReload?: boolean;
      skipRemotesReload?: boolean;
      skipTagsReload?: boolean;
      skipMetadataReload?: boolean;
      refreshFailed?: boolean;
    },
  ) => void;
  loadRemotesForActiveRepo?: (
    repoId: string,
    expectedGen: number,
    options?: { readonly silentFallbackOnUnsupported?: boolean },
  ) => Promise<{
    readonly status: string;
    readonly stateVersion: number | null;
  }>;
  loadTagsForActiveRepo?: (
    repoId: string,
    expectedGen: number,
  ) => Promise<unknown>;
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
      workingCopyRefsRecovery?: {
        readonly lockSeq: number;
        readonly refreshAttemptSeq: number;
        readonly expectedStateVersion: number;
        readonly expectedHeadOid: string | null;
      } | null;
    },
  ) => Promise<RefTreeSnapshot | null>;
  /** 写后恢复解锁完成后按仓库与会话代次补发一次撤销栈摘要同步（W1B-R1-P1-01） */
  refreshUndoStateForSession?: (repoId: string, capturedGen: number) => void;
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

/** 正在途中的手动刷新跟踪项：用于协调广播或过期旧事务抢先落库时的统一接纳与唯一引用树加载，生命周期从发起持续到 handleIncomingSnapshot() 完成接纳或明确退出（P2-1 / W3B-R1-P1-05） */
interface InFlightManualRefreshEntry {
  repoId: string;
  generation: number;
  prevStateVersion: number | null;
  prevIndexVersion: number | null;
  superseded: boolean;
  broadcastAcceptedVersions: Set<string>;
  /** IPC 已返回、正在等待 handleIncomingSnapshot() 正式消费的快照对象；尚未返回前为 null（W3B-R1-P1-05） */
  awaitingIncomingSnapshot: RepoSnapshot | null;
  /** 是否已为 awaitingIncomingSnapshot 同步发起绑定恢复确认上下文的正式引用树加载（W3B-R1-P1-05） */
  refsLoadStarted: boolean;
  /** 交接防泄漏兜底清理器的取消函数；正常由 handleIncomingSnapshot() 同步取消 */
  cancelOrphanCleanup: (() => void) | null;
}

/** 绑定到工具栏刷新返回快照的内部元数据：直连活跃手动刷新跟踪项以在交接窗口内实时同步版本登记与取代状态（W3B-R1-P1-05） */
interface BoundManualRefreshMeta extends PendingManualRefresh {
  readonly manualEntry: InFlightManualRefreshEntry;
}

/** 仓库会话级被延后的广播引用树刷新待履行记录：责任移交绑定到真实发起或接纳的引用请求（P2-1 / W3B-R1-P1-05） */
interface DeferredBroadcastRefsRecord {
  repoId: string;
  generation: number;
  minStateVersion: number;
  baselineRefsSeq: number;
  invalidateHistoryOnRefChange: boolean;
  /** 由未取代的 skipRefsReload 重扫返回 applied: true 时同步认领的移交令牌，防止交接微任务窗口内被过期旧请求误判为孤儿补发（W3B-R1-P1-05） */
  claimedByHandoffToken: number | null;
}

function buildSnapshotVersionKey(
  stateVersion: number,
  indexVersion: number,
): string {
  return `${stateVersion}:${indexVersion}`;
}

/** 核对目标快照与当前 repoStore.snapshot 是否属于同一目标仓库且版本与 HEAD 身份完全一致（P2-03 / W3B-R1-P1-05） */
function matchesCurrentRepoSnapshotIdentity(
  currentSnap: RepoSnapshot | null,
  expectedSnap: RepoSnapshot,
  expectedRepoId: string,
): boolean {
  return (
    currentSnap !== null &&
    expectedSnap.repoId === expectedRepoId &&
    currentSnap.repoId === expectedRepoId &&
    currentSnap.worktreePath === expectedSnap.worktreePath &&
    currentSnap.gitDirPath === expectedSnap.gitDirPath &&
    currentSnap.stateVersion === expectedSnap.stateVersion &&
    currentSnap.indexVersion === expectedSnap.indexVersion &&
    currentSnap.headKind === expectedSnap.headKind &&
    currentSnap.headBranch === expectedSnap.headBranch &&
    currentSnap.headOid === expectedSnap.headOid
  );
}

/** 创建仓库快照与事务落库控制器 */
export function createRepoSnapshotController(deps: RepoSnapshotControllerDeps) {
  const activeInFlightRescans = new Set<InFlightRescanEntry>();
  const activeInFlightManualRefreshes = new Set<InFlightManualRefreshEntry>();
  /** 将每次手动刷新返回的快照引用与该次刷新自身的发起锁代次/令牌精确绑定，防止并发手动刷新互相覆盖 initiatedLockSeq（R4-P1-02 路径 A / W3B-R1-P1-05） */
  const manualRefreshMetaBySnapshot = new WeakMap<
    RepoSnapshot,
    BoundManualRefreshMeta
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
  let deferredRefsHandoffSeq = 0;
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

  /** 幂等注销活跃手动刷新跟踪项并取消其交接防泄漏兜底清理器（W3B-R1-P1-05） */
  function unregisterActiveManualRefresh(
    entry: InFlightManualRefreshEntry,
  ): void {
    if (entry.cancelOrphanCleanup !== null) {
      const cancel = entry.cancelOrphanCleanup;
      entry.cancelOrphanCleanup = null;
      cancel();
    }
    activeInFlightManualRefreshes.delete(entry);
  }

  /** 判断指定仓库当前代次是否仍有尚未发起引用树加载的未取代刷新责任方（活跃手动刷新或未取代的在途重扫，W3B-R1-P1-05） */
  function hasPendingRefreshOwnerAwaitingRefsLoad(
    repoId: string,
    generation: number,
  ): boolean {
    for (const manual of activeInFlightManualRefreshes) {
      if (
        manual.repoId === repoId &&
        manual.generation === generation &&
        !manual.superseded &&
        !manual.refsLoadStarted
      ) {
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

  /** 判断指定仓库当前代次是否存在交接中的未取代手动刷新已为同身份目标快照启动了正式引用树加载（W3B-R1-P1-05） */
  function hasHandingOffManualRefreshCoveringSnapshot(
    repoId: string,
    generation: number,
    snapshot: RepoSnapshot,
  ): boolean {
    for (const manual of activeInFlightManualRefreshes) {
      if (
        manual.repoId === repoId &&
        manual.generation === generation &&
        !manual.superseded &&
        manual.refsLoadStarted &&
        manual.awaitingIncomingSnapshot !== null &&
        matchesCurrentRepoSnapshotIdentity(
          snapshot,
          manual.awaitingIncomingSnapshot,
          repoId,
        )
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
      existing.claimedByHandoffToken = null;
      return;
    }
    deferredBroadcastRefsByRepo.set(repoId, {
      repoId,
      generation,
      minStateVersion: stateVersion,
      baselineRefsSeq: currentSeq,
      invalidateHistoryOnRefChange,
      claimedByHandoffToken: null,
    });
  }

  /** 同步认领同仓同代次未履行的延后广播引用树记录，保持快照接纳到外层发起正式引用加载之间的责任连续（W3B-R1-P1-05） */
  function claimDeferredBroadcastRefsForHandoff(
    repoId: string,
    generation: number,
  ): number | null {
    const record = deferredBroadcastRefsByRepo.get(repoId);
    if (record === undefined || record.generation !== generation) {
      return null;
    }
    const currentSeq = getCurrentRefsFulfillmentSeq(repoId, generation);
    if (currentSeq > record.baselineRefsSeq) {
      deferredBroadcastRefsByRepo.delete(repoId);
      return null;
    }
    deferredRefsHandoffSeq += 1;
    record.claimedByHandoffToken = deferredRefsHandoffSeq;
    return deferredRefsHandoffSeq;
  }

  /** 仅释放当前调用方持有的延后广播引用树认领令牌（若已被更新刷新接管或已销账则无操作，W3B-R1-P1-05） */
  function releaseDeferredBroadcastRefsClaim(
    repoId: string,
    generation: number,
    token: number,
  ): void {
    const record = deferredBroadcastRefsByRepo.get(repoId);
    if (
      record !== undefined &&
      record.generation === generation &&
      record.claimedByHandoffToken === token
    ) {
      record.claimedByHandoffToken = null;
    }
  }

  /** 在更新的有效刷新或事务接管仓库时清除旧交接窗口的认领令牌，避免新刷新提前失败时受旧未唤醒微任务阻塞（W3B-R1-P1-05） */
  function clearDeferredBroadcastRefsClaimForRepo(repoId: string): void {
    const record = deferredBroadcastRefsByRepo.get(repoId);
    if (record !== undefined) {
      record.claimedByHandoffToken = null;
    }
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
    if (
      record.claimedByHandoffToken !== null ||
      hasPendingRefreshOwnerAwaitingRefsLoad(repoId, generation)
    ) {
      return;
    }
    deferredBroadcastRefsByRepo.delete(repoId);
    if (refsLoaderBridge === undefined) {
      recordLocalRefsFulfillment(repoId, generation);
    }
    void deps.loadRefsForActiveRepo(repoId, generation, {
      invalidateHistoryOnRefChange: record.invalidateHistoryOnRefChange,
    });
    void deps.loadRemotesForActiveRepo?.(repoId, generation);
    void deps.loadTagsForActiveRepo?.(repoId, generation);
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
    clearDeferredBroadcastRefsClaimForRepo(repoId);
    for (const entry of activeInFlightRescans) {
      if (entry.repoId === repoId) {
        entry.superseded = true;
      }
    }
  }

  /** 标记指定仓库当前所有在途手动刷新已被更新的手动刷新或事务写入取代（W3B-R1-P1-05） */
  function markInFlightManualRefreshesSuperseded(repoId: string): void {
    for (const entry of Array.from(activeInFlightManualRefreshes)) {
      if (entry.repoId === repoId) {
        entry.superseded = true;
        if (entry.awaitingIncomingSnapshot !== null) {
          unregisterActiveManualRefresh(entry);
        }
      }
    }
  }

  /** 为同仓同代次所有仍在途且未被取代的刷新/重扫登记等待期间已落库的快照版本，确保并发旧读推进版本后最新有效尝试仍可统一接纳（W3B-R1-P1-05） */
  function recordAcceptedVersionForActiveRefreshes(
    repoId: string,
    generation: number,
    versionKey: string,
  ): void {
    for (const manualEntry of activeInFlightManualRefreshes) {
      if (
        manualEntry.repoId === repoId &&
        manualEntry.generation === generation &&
        !manualEntry.superseded
      ) {
        manualEntry.broadcastAcceptedVersions.add(versionKey);
      }
    }
    for (const rescanEntry of activeInFlightRescans) {
      if (
        rescanEntry.repoId === repoId &&
        rescanEntry.generation === generation &&
        !rescanEntry.superseded
      ) {
        rescanEntry.broadcastAcceptedVersions.add(versionKey);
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

    let hasPendingManualRefreshWithoutRefsLoad = false;
    let hasMatchingHandingOffManualRefreshWithRefsLoad = false;
    for (const manualEntry of activeInFlightManualRefreshes) {
      if (
        manualEntry.repoId !== nextSnap.repoId ||
        manualEntry.generation !== currentGen ||
        manualEntry.superseded
      ) {
        continue;
      }
      if (manualEntry.awaitingIncomingSnapshot === null) {
        manualEntry.broadcastAcceptedVersions.add(versionKey);
        hasPendingManualRefreshWithoutRefsLoad = true;
      } else if (
        matchesCurrentRepoSnapshotIdentity(
          nextSnap,
          manualEntry.awaitingIncomingSnapshot,
          nextSnap.repoId,
        )
      ) {
        manualEntry.broadcastAcceptedVersions.add(versionKey);
        if (manualEntry.refsLoadStarted) {
          hasMatchingHandingOffManualRefreshWithRefsLoad = true;
        } else {
          hasPendingManualRefreshWithoutRefsLoad = true;
        }
      }
    }

    // W3B-R1-P1-05 路径 A：若当前存在未取代的在途手动刷新，或存在正处于快照交接窗口且已为同身份快照启动正式恢复引用树加载的手动刷新：
    // - 抑制广播侧普通引用树加载，绝不淘汰已发出的正式恢复引用树；
    // - 仅当手动刷新尚未启动引用树加载时登记待履行债务，避免交接期间同批次广播制造虚假延后债务。
    if (
      hasPendingManualRefreshWithoutRefsLoad ||
      hasMatchingHandingOffManualRefreshWithRefsLoad
    ) {
      if (
        hasPendingManualRefreshWithoutRefsLoad &&
        (headChanged || advancedStateVersion)
      ) {
        recordDeferredBroadcastRefsReload(
          nextSnap.repoId,
          currentGen,
          nextSnap.stateVersion,
          !headChanged,
        );
      }
      // W4B-R1-P1-04 / P1-05：当控制器自身在手动刷新阶段负责独立元数据加载时，抑制交接窗口内广播抢发避免淘汰恢复核验请求；
      // 未注入独立元数据加载器时保留常规元数据刷新。
      deps.syncStoresAfterSnapshotApplied(nextSnap, false, {
        skipRefsReload: true,
        skipRemotesReload: deps.loadRemotesForActiveRepo !== undefined,
        skipTagsReload: deps.loadTagsForActiveRepo !== undefined,
      });
      return true;
    }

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

    const latestRefreshAttemptSeq =
      deps.repoOperationState.getRepoRefreshAttemptSeq(
        targetRepoId,
        capturedGen,
      );
    // W3B-R1-P1-05：带显式刷新尝试代次的旧核验事务（如强推恢复锁下先发的 Fetch）若已被更新的显式刷新尝试取代，
    // 绝不可签发同版本 reloadToken 覆盖最新刷新的令牌，也绝不可反杀仍在途的最新刷新或提前解除恢复锁。
    const isSupersededTransactionalAttempt =
      params.initiatedRefreshAttemptSeq !== undefined &&
      params.initiatedRefreshAttemptSeq < latestRefreshAttemptSeq;

    const reloadToken =
      !hasRefreshFailure &&
      canClearWorkingCopyLock &&
      !isSupersededTransactionalAttempt &&
      snapshot.stateVersion === repoStore.stateVersion &&
      snapshot.indexVersion === repoStore.indexVersion
        ? repoStore.issueReloadToken(targetRepoId)
        : undefined;

    const prevStoreSnap =
      repoStore.snapshot?.repoId === targetRepoId ? repoStore.snapshot : null;
    const snapshotApplied = repoStore.applySnapshot(snapshot, {
      generation: capturedGen,
      reloadToken,
    });
    if (!snapshotApplied) {
      return { snapshotApplied: false, refsApplied: false };
    }
    if (isSupersededTransactionalAttempt) {
      // W3B-R1-P1-05：已被更新刷新尝试取代的旧核验事务若返回单调升版快照并落库，保留真实升版状态，
      // 但向未取代的在途刷新登记该落库版本，确保最新刷新随后返回同批次快照时仍可统一接纳并原子解锁。
      recordAcceptedVersionForActiveRefreshes(
        targetRepoId,
        capturedGen,
        buildSnapshotVersionKey(snapshot.stateVersion, snapshot.indexVersion),
      );
    } else {
      markInFlightRescansSuperseded(targetRepoId);
      markInFlightManualRefreshesSuperseded(targetRepoId);
    }

    const refsAcceptable = shouldAcceptTransactionalRefs({
      snapshotApplied,
      expectedRepoId: targetRepoId,
      incomingSnapshot: snapshot,
      incomingRefs: refs,
      currentRefs: deps.getRepoRefs(),
      refreshFailed: hasRefreshFailure,
    });

    const hasPendingRefreshOwner = hasPendingRefreshOwnerAwaitingRefsLoad(
      targetRepoId,
      capturedGen,
    );
    const coveredByHandingOffManualRefresh =
      hasHandingOffManualRefreshCoveringSnapshot(
        targetRepoId,
        capturedGen,
        snapshot,
      );
    const deferRefsReloadToActiveRefresh =
      isSupersededTransactionalAttempt &&
      !refsAcceptable &&
      !hasRefreshFailure &&
      (hasPendingRefreshOwner || coveredByHandingOffManualRefresh);
    if (deferRefsReloadToActiveRefresh && hasPendingRefreshOwner) {
      const sameHeadAsBefore =
        prevStoreSnap !== null &&
        prevStoreSnap.headKind === snapshot.headKind &&
        prevStoreSnap.headBranch === snapshot.headBranch &&
        prevStoreSnap.headOid === snapshot.headOid;
      const headChanged = prevStoreSnap === null || !sameHeadAsBefore;
      const advancedStateVersion =
        prevStoreSnap !== null &&
        snapshot.stateVersion > prevStoreSnap.stateVersion;
      if (headChanged || advancedStateVersion) {
        recordDeferredBroadcastRefsReload(
          targetRepoId,
          capturedGen,
          snapshot.stateVersion,
          !headChanged,
        );
      }
    }

    // 若本次未接收降级占位 refs 且调用方已触发刷新失败补偿链路（或由更新的在途刷新接管），则跳过重复并发重载；
    // W4B-R1-P1-04：独立元数据（Remotes / Tags）刷新与引用树复用解耦，事务接纳成功后除非调用方显式接管，一律安排刷新
    deps.syncStoresAfterSnapshotApplied(snapshot, false, {
      skipRefsReload:
        refsAcceptable || hasRefreshFailure || deferRefsReloadToActiveRefresh,
      skipRemotesReload:
        params.skipRemotesReload === true ||
        hasRefreshFailure ||
        (deferRefsReloadToActiveRefresh &&
          deps.loadRemotesForActiveRepo !== undefined),
      skipTagsReload:
        params.skipTagsReload === true ||
        hasRefreshFailure ||
        (deferRefsReloadToActiveRefresh &&
          deps.loadTagsForActiveRepo !== undefined),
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
      if (
        !isSupersededTransactionalAttempt &&
        params.initiatedRefreshAttemptSeq !== undefined
      ) {
        const lockedVerificationRemote =
          deps.repoOperationState.getRecoveryVerificationRemoteName(
            targetRepoId,
            capturedGen,
          );
        const verificationRemoteMatches =
          params.verifiedRemoteName === undefined ||
          lockedVerificationRemote === null ||
          params.verifiedRemoteName === lockedVerificationRemote;
        if (verificationRemoteMatches) {
          // W3B-R1-P1-05：带显式刷新尝试代次且远端严格对齐的事务结果（如强推不确定态下的目标远端 Fetch 核验）同时原子确认本地快照与引用树恢复
          deps.repoOperationState.recordRepoRefreshAccepted(
            targetRepoId,
            capturedGen,
            {
              minLockSeq: effectiveInitiatedLockSeq,
              minRefreshAttemptSeq: params.initiatedRefreshAttemptSeq,
              verifiedRemoteName: params.verifiedRemoteName,
              acceptedStateVersion: snapshot.stateVersion,
              acceptedHeadOid: snapshot.headOid,
            },
          );
          const refsMatchSnapshotIdentity =
            (refs.stateVersion === 0 ||
              refs.stateVersion === snapshot.stateVersion) &&
            refs.headOid === snapshot.headOid;
          if (refsMatchSnapshotIdentity) {
            deps.repoOperationState.recordRepoRefsRecoveryAccepted(
              targetRepoId,
              capturedGen,
              {
                minLockSeq: effectiveInitiatedLockSeq,
                confirmedRefreshAttemptSeq: params.initiatedRefreshAttemptSeq,
                verifiedRemoteName: params.verifiedRemoteName,
                expectedStateVersion: snapshot.stateVersion,
                expectedHeadOid: snapshot.headOid,
              },
            );
          }
          deps.repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
            scope: 'branch',
          });
        }
      } else if (!isSupersededTransactionalAttempt) {
        const lockedVerificationRemote =
          deps.repoOperationState.getRecoveryVerificationRemoteName(
            targetRepoId,
            capturedGen,
          );
        const mismatchedVerificationRemote =
          params.verifiedRemoteName !== undefined &&
          lockedVerificationRemote !== null &&
          params.verifiedRemoteName !== lockedVerificationRemote;
        if (!mismatchedVerificationRemote) {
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
            {
              minLockSeq: effectiveInitiatedLockSeq,
              verifiedRemoteName: params.verifiedRemoteName,
              acceptedStateVersion: snapshot.stateVersion,
              acceptedHeadOid: snapshot.headOid,
            },
          );
        }
      }
    } else if (!hasRefreshFailure && !isSupersededTransactionalAttempt) {
      deps.repoOperationState.recordRepoRefreshAccepted(
        targetRepoId,
        capturedGen,
        {
          minLockSeq: effectiveInitiatedLockSeq,
          minRefreshAttemptSeq: params.initiatedRefreshAttemptSeq,
          verifiedRemoteName: params.verifiedRemoteName,
          acceptedStateVersion: snapshot.stateVersion,
          acceptedHeadOid: snapshot.headOid,
        },
      );
      // 非刷新失败事务若未接纳有效引用树且跨 Store 同步未发起引用加载，按需幂等补发被延后的广播引用树刷新
      flushDeferredBroadcastRefsIfOrphaned(targetRepoId, capturedGen);
    } else if (!hasRefreshFailure && !deferRefsReloadToActiveRefresh) {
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
    const boundManualMeta = manualRefreshMetaBySnapshot.get(nextSnap);
    if (boundManualMeta !== undefined) {
      manualRefreshMetaBySnapshot.delete(nextSnap);
    }

    try {
      const currentRepoId = repoStore.activeRepoId;
      if (currentRepoId !== nextSnap.repoId) {
        if (boundManualMeta !== undefined) {
          unregisterActiveManualRefresh(boundManualMeta.manualEntry);
        }
        // 5.3 节第二层兜底：若该仓库已明确登记归属其他窗口，绝不切换当前窗口的仓库状态
        if (options?.verifiedCurrentWindowOwner !== true) {
          const knownOwner =
            deps.getExternalOpenWindowRegistry().windowsByRepoId[
              nextSnap.repoId
            ];
          if (
            typeof knownOwner === 'string' &&
            knownOwner.trim().length > 0 &&
            knownOwner.trim() !== deps.getWindowLabel()
          ) {
            deps.setNotice(
              `仓库已归属窗口 ${knownOwner}，已保持当前窗口仓库状态不变。`,
            );
            return;
          }
        }
        deps.setPendingManualRefresh(null);
        const gen = repoStore.selectRepo(nextSnap.repoId);
        // W4B-R1-P1-05：切入曾遗留未核实远端状态的仓库时，为新会话建立新的双确认恢复锁
        deps.repoOperationState.rehydratePersistentRecoveryForSession?.(
          nextSnap.repoId,
          gen,
        );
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
      const pending = deps.getPendingManualRefresh();
      // R5-P1-02：手动刷新令牌（reloadToken / initiatedLockSeq）只允许由精确绑定到该响应快照的 WeakMap 元数据消费，
      // 彻底禁止无元数据快照（如旧普通重扫或 Composer 回传）回落借用公共 pendingManualRefresh。
      const matchedManualMeta =
        boundManualMeta !== undefined &&
        boundManualMeta.repoId === nextSnap.repoId &&
        boundManualMeta.generation === gen
          ? boundManualMeta
          : null;

      // W3B-R1-P1-05：在交接窗口终点读取活跃刷新项实时累积的取代态与落库版本集合，并注销该活跃项
      const liveManualSuperseded =
        matchedManualMeta !== null &&
        (matchedManualMeta.superseded === true ||
          matchedManualMeta.manualEntry.superseded);
      const liveBroadcastAcceptedVersions =
        matchedManualMeta?.manualEntry.broadcastAcceptedVersions;
      if (boundManualMeta !== undefined) {
        unregisterActiveManualRefresh(boundManualMeta.manualEntry);
      }

      const effectiveInitiatedLockSeq =
        options?.initiatedLockSeq ?? matchedManualMeta?.initiatedLockSeq ?? 0;
      const effectiveInitiatedRefreshAttemptSeq =
        options?.initiatedRefreshAttemptSeq ??
        matchedManualMeta?.initiatedRefreshAttemptSeq;

      const latestRefreshAttemptSeq =
        deps.repoOperationState.getRepoRefreshAttemptSeq(nextSnap.repoId, gen);
      const isSupersededManualRefresh =
        matchedManualMeta !== null &&
        (liveManualSuperseded ||
          (effectiveInitiatedRefreshAttemptSeq !== undefined &&
            effectiveInitiatedRefreshAttemptSeq < latestRefreshAttemptSeq));

      if (matchedManualMeta !== null) {
        // 仅未被取代且建锁之后发起的手动刷新允许凭一次性 reloadToken 接纳同版本快照解锁，阻断建锁前迟到旧刷新或已过期尝试提前解锁（R3-P1-04 / R4-P1-02 / W3B-R1-P1-05）
        if (
          !isSupersededManualRefresh &&
          effectiveInitiatedLockSeq >= currentLockSeq
        ) {
          reloadToken = matchedManualMeta.reloadToken;
        }
        if (
          pending !== null &&
          pending.reloadToken === matchedManualMeta.reloadToken
        ) {
          deps.setPendingManualRefresh(null);
        }
      }
      const prevStoreSnap =
        repoStore.snapshot?.repoId === nextSnap.repoId
          ? repoStore.snapshot
          : null;
      if (repoStore.applySnapshot(nextSnap, { generation: gen, reloadToken })) {
        if (isSupersededManualRefresh) {
          // W3B-R1-P1-05：已被更新刷新尝试取代的旧工具栏请求若返回单调升版快照并落库，
          // 绝不可反杀仍在途的最新恢复刷新（禁止 markInFlightRescansSuperseded），也绝不授予旧尝试确认资格；
          // 而是向未取代的活跃刷新登记该落库版本并由其统一接纳与发起唯一引用树加载。
          const versionKey = buildSnapshotVersionKey(
            nextSnap.stateVersion,
            nextSnap.indexVersion,
          );
          recordAcceptedVersionForActiveRefreshes(
            nextSnap.repoId,
            gen,
            versionKey,
          );
          const sameHeadAsBefore =
            prevStoreSnap !== null &&
            prevStoreSnap.headKind === nextSnap.headKind &&
            prevStoreSnap.headBranch === nextSnap.headBranch &&
            prevStoreSnap.headOid === nextSnap.headOid;
          const headChanged = prevStoreSnap === null || !sameHeadAsBefore;
          const advancedStateVersion =
            prevStoreSnap !== null &&
            nextSnap.stateVersion > prevStoreSnap.stateVersion;
          const hasPendingRefreshOwner =
            hasPendingRefreshOwnerAwaitingRefsLoad(nextSnap.repoId, gen);
          const coveredByHandingOffManualRefresh =
            hasHandingOffManualRefreshCoveringSnapshot(
              nextSnap.repoId,
              gen,
              nextSnap,
            );
          if (hasPendingRefreshOwner || coveredByHandingOffManualRefresh) {
            if (hasPendingRefreshOwner && (headChanged || advancedStateVersion)) {
              recordDeferredBroadcastRefsReload(
                nextSnap.repoId,
                gen,
                nextSnap.stateVersion,
                !headChanged,
              );
            }
            deps.syncStoresAfterSnapshotApplied(nextSnap, false, {
              skipRefsReload: true,
            });
          } else {
            deps.syncStoresAfterSnapshotApplied(nextSnap, false);
            flushDeferredBroadcastRefsIfOrphaned(nextSnap.repoId, gen);
          }
          return;
        }
        const wasRecovering = deps.repoOperationState.isRepoNeedsRecovery(
          nextSnap.repoId,
          gen,
        );
        markInFlightRescansSuperseded(nextSnap.repoId);
        deps.repoOperationState.recordRepoRefreshAccepted(nextSnap.repoId, gen, {
          minLockSeq: effectiveInitiatedLockSeq,
          minRefreshAttemptSeq: effectiveInitiatedRefreshAttemptSeq,
          acceptedStateVersion: nextSnap.stateVersion,
          acceptedHeadOid: nextSnap.headOid,
        });
        // W3B-R1-P1-05 & W4B-R1-P1-04：工具栏 handleRefreshRepo 返回的手动刷新快照已由其自身发起绑定恢复确认上下文的引用树与元数据加载，
        // 若控制器已注入元数据加载器则跳过此处重复发起，避免并发淘汰恢复确认中的远端/标签加载；否则交由 syncStoresAfterSnapshotApplied 补发。
        deps.syncStoresAfterSnapshotApplied(nextSnap, false, {
          skipRefsReload: matchedManualMeta !== null,
          skipRemotesReload:
            matchedManualMeta !== null &&
            deps.loadRemotesForActiveRepo !== undefined,
          skipTagsReload:
            matchedManualMeta !== null &&
            deps.loadTagsForActiveRepo !== undefined,
        });
        if (
          matchedManualMeta !== null &&
          wasRecovering &&
          !deps.repoOperationState.isRepoNeedsRecovery(nextSnap.repoId, gen)
        ) {
          repoStore.setError(null);
          deps.setNotice(
            `仓库状态与引用树已刷新恢复 (state v${nextSnap.stateVersion})，可继续执行分支操作。`,
          );
        }
        flushDeferredBroadcastRefsIfOrphaned(nextSnap.repoId, gen);
        return;
      }

      // W3B-R1-P1-05 路径 A：后端在手动刷新 IPC 返回前或快照交接窗口内先广播/由过期旧事务落库了同批次快照并作废一次性 reloadToken 时，
      // 仅当本次手动刷新未被取代、发起前水位严格推进、该版本正是等待或交接期间落库、
      // 发起锁代次不落后于当前恢复锁、且当前 repoStore.snapshot 身份与本次返回快照完全一致时，
      // 统一认定本次手动刷新快照已接纳并登记 `(stateVersion, headOid)` 恢复确认。
      if (matchedManualMeta !== null) {
        const versionKey = buildSnapshotVersionKey(
          nextSnap.stateVersion,
          nextSnap.indexVersion,
        );
        const advancedSinceStart =
          matchedManualMeta.prevStateVersion !== null &&
          matchedManualMeta.prevStateVersion !== undefined &&
          matchedManualMeta.prevIndexVersion !== null &&
          matchedManualMeta.prevIndexVersion !== undefined &&
          nextSnap.stateVersion > matchedManualMeta.prevStateVersion &&
          nextSnap.indexVersion >= matchedManualMeta.prevIndexVersion;
        const unifiedWithBroadcast =
          !isSupersededManualRefresh &&
          effectiveInitiatedLockSeq >= currentLockSeq &&
          advancedSinceStart &&
          liveBroadcastAcceptedVersions?.has(versionKey) === true &&
          matchesCurrentRepoSnapshotIdentity(
            repoStore.snapshot,
            nextSnap,
            nextSnap.repoId,
          );
        if (unifiedWithBroadcast) {
          const wasRecovering = deps.repoOperationState.isRepoNeedsRecovery(
            nextSnap.repoId,
            gen,
          );
          markInFlightRescansSuperseded(nextSnap.repoId);
          deps.repoOperationState.recordRepoRefreshAccepted(
            nextSnap.repoId,
            gen,
            {
              minLockSeq: effectiveInitiatedLockSeq,
              minRefreshAttemptSeq: effectiveInitiatedRefreshAttemptSeq,
              acceptedStateVersion: nextSnap.stateVersion,
              acceptedHeadOid: nextSnap.headOid,
            },
          );
          // W4B-R1-P1-04：广播交接统一接纳路径下，若 handleRefreshRepo 未直接管理元数据加载，补发一次元数据刷新
          if (
            deps.loadRemotesForActiveRepo === undefined ||
            deps.loadTagsForActiveRepo === undefined
          ) {
            deps.syncStoresAfterSnapshotApplied(nextSnap, false, {
              skipRefsReload: true,
              skipRemotesReload: deps.loadRemotesForActiveRepo !== undefined,
              skipTagsReload: deps.loadTagsForActiveRepo !== undefined,
            });
          }
          if (
            wasRecovering &&
            !deps.repoOperationState.isRepoNeedsRecovery(nextSnap.repoId, gen)
          ) {
            repoStore.setError(null);
            deps.refreshUndoStateForSession?.(nextSnap.repoId, gen);
            deps.setNotice(
              `仓库状态与引用树已刷新恢复 (state v${nextSnap.stateVersion})，可继续执行分支操作。`,
            );
          }
          return;
        }
        flushDeferredBroadcastRefsIfOrphaned(nextSnap.repoId, gen);
      }
    } finally {
      if (boundManualMeta !== undefined) {
        unregisterActiveManualRefresh(boundManualMeta.manualEntry);
      }
    }
  }

  /** 手动刷新当前仓库快照（经 Activity 记录任务、通过 reloadToken 与刷新尝试序号保护并定向刷新历史与引用树） */
  async function handleRefreshRepo(repoId: string): Promise<RepoSnapshot | undefined> {
    const gen = repoStore.selectionGeneration;
    const prevSnap =
      repoStore.snapshot?.repoId === repoId ? repoStore.snapshot : null;
    const prevStateVersion = prevSnap?.stateVersion ?? null;
    const prevIndexVersion = prevSnap?.indexVersion ?? null;
    markInFlightRescansSuperseded(repoId);
    markInFlightManualRefreshesSuperseded(repoId);
    const manualEntry: InFlightManualRefreshEntry = {
      repoId,
      generation: gen,
      prevStateVersion,
      prevIndexVersion,
      superseded: false,
      broadcastAcceptedVersions: new Set<string>(),
      awaitingIncomingSnapshot: null,
      refsLoadStarted: false,
      cancelOrphanCleanup: null,
    };
    activeInFlightManualRefreshes.add(manualEntry);
    const reloadToken = repoStore.issueReloadToken(repoId);
    // W4B-R1-P1-05：先确保按仓库持久保留的未核实状态已实例化为当前会话锁，再采样 initiatedLockSeq
    deps.repoOperationState.rehydratePersistentRecoveryForSession?.(
      repoId,
      gen,
    );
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
      prevStateVersion,
      prevIndexVersion,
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
    const manualRefreshBusyToken =
      deps.repoOperationState.beginInFlightManualRefresh(repoId, gen);
    let busyTokenTransferredToRefs = false;
    let manualEntryTransferredToIncoming = false;

    try {
      const refreshed = await deps.invokeRefreshRepoSnapshot(repoId);
      const latestRefreshAttemptSeq =
        deps.repoOperationState.getRepoRefreshAttemptSeq(repoId, gen);
      const supersededByNewerAttempt =
        manualEntry.superseded ||
        initiatedRefreshAttemptSeq < latestRefreshAttemptSeq;
      if (supersededByNewerAttempt) {
        manualEntry.superseded = true;
      }
      deps.activityController.completeTask(task.taskId, {
        message: `刷新完成 (state v${refreshed.stateVersion})`,
      });
      const currentSnap =
        repoStore.snapshot?.repoId === repoId ? repoStore.snapshot : null;
      const supersededByNewerStoreSnapshot =
        currentSnap !== null &&
        (currentSnap.stateVersion > refreshed.stateVersion ||
          (currentSnap.stateVersion === refreshed.stateVersion &&
            currentSnap.indexVersion > refreshed.indexVersion) ||
          (currentSnap.stateVersion === refreshed.stateVersion &&
            currentSnap.indexVersion === refreshed.indexVersion &&
            !matchesCurrentRepoSnapshotIdentity(currentSnap, refreshed, repoId)));
      const shouldHandoffToIncoming =
        !supersededByNewerAttempt &&
        !supersededByNewerStoreSnapshot &&
        deps.isSameActiveRepoSession(repoId, gen);

      if (shouldHandoffToIncoming) {
        // W3B-R1-P1-05：有效工具栏刷新保持在活跃集合中直至 handleIncomingSnapshot() 完成接纳或退出，
        // 确保交接窗口内旧 Fetch 升版落库与同批次广播持续写入同一版本集合且绝不触发多余普通引用树加载。
        manualEntry.awaitingIncomingSnapshot = refreshed;
      } else {
        unregisterActiveManualRefresh(manualEntry);
      }

      manualRefreshMetaBySnapshot.set(refreshed, {
        repoId,
        generation: gen,
        reloadToken,
        initiatedLockSeq,
        initiatedRefreshAttemptSeq,
        prevStateVersion,
        prevIndexVersion,
        superseded: supersededByNewerAttempt,
        broadcastAcceptedVersions: manualEntry.broadcastAcceptedVersions,
        manualEntry,
      });

      if (shouldHandoffToIncoming) {
        deps.bumpHistoryRefreshSeq();
        const wasRecovering = deps.repoOperationState.isRepoNeedsRecovery(
          repoId,
          gen,
        );
        const needsRemotesConfirm =
          deps.repoOperationState.isWorkingCopyRemotesConfirmationRequired(
            repoId,
            gen,
          );
        clearDeferredBroadcastRefsIfSameScope(repoId, gen);
        if (refsLoaderBridge === undefined) {
          recordLocalRefsFulfillment(repoId, gen);
        }
        manualEntry.refsLoadStarted = true;
        busyTokenTransferredToRefs = true;

        const refsPromise = Promise.resolve(
          deps.loadRefsForActiveRepo(repoId, gen, {
            invalidateHistoryOnRefChange: false,
            snapshotOverride: refreshed,
            refreshAttemptSeq,
            workingCopyRefsRecovery:
              initiatedLockSeq > 0
                ? {
                    lockSeq: initiatedLockSeq,
                    refreshAttemptSeq: initiatedRefreshAttemptSeq,
                    expectedStateVersion: refreshed.stateVersion,
                    expectedHeadOid: refreshed.headOid,
                  }
                : null,
          }),
        )
          .then((freshRefs) => {
            if (
              freshRefs !== null &&
              deps.isSameActiveRepoSession(repoId, gen) &&
              (freshRefs.stateVersion === 0 ||
                freshRefs.stateVersion === refreshed.stateVersion) &&
              freshRefs.headOid === refreshed.headOid &&
              isRefTreeConsistentWithSnapshot(refreshed, freshRefs)
            ) {
              // W3B-R1-P1-05：同批次引用树加载成功且与已刷新快照 `(stateVersion, headOid)` 严格一致后，原子确认引用树恢复
              deps.repoOperationState.recordRepoRefsRecoveryAccepted(
                repoId,
                gen,
                {
                  minLockSeq: initiatedLockSeq,
                  confirmedRefreshAttemptSeq: initiatedRefreshAttemptSeq,
                  expectedStateVersion: refreshed.stateVersion,
                  expectedHeadOid: refreshed.headOid,
                },
              );
              return true;
            }
            return false;
          })
          .catch(() => false);

        // W4B-R1-P1-04 / P1-05：手动刷新同步刷新 Remotes 与 Tags；若恢复锁要求远端配置核验，等待对应版本成功接纳后再确认解锁
        const remotesPromise =
          deps.loadRemotesForActiveRepo !== undefined
            ? Promise.resolve(
                deps.loadRemotesForActiveRepo(repoId, gen, {
                  silentFallbackOnUnsupported: !needsRemotesConfirm,
                }),
              )
                .then((remotesResult) => {
                  const activeStoreSnap =
                    repoStore.snapshot?.repoId === repoId
                      ? repoStore.snapshot
                      : null;
                  const storeAdvancedBeyondExpected =
                    activeStoreSnap !== null &&
                    (activeStoreSnap.stateVersion > refreshed.stateVersion ||
                      (activeStoreSnap.stateVersion ===
                        refreshed.stateVersion &&
                        activeStoreSnap.headOid !== refreshed.headOid));
                  if (
                    remotesResult.status === 'accepted' &&
                    remotesResult.stateVersion === refreshed.stateVersion &&
                    !storeAdvancedBeyondExpected &&
                    deps.isSameActiveRepoSession(repoId, gen)
                  ) {
                    deps.repoOperationState.recordRepoRemotesRecoveryAccepted(
                      repoId,
                      gen,
                      {
                        minLockSeq: initiatedLockSeq,
                        confirmedRefreshAttemptSeq: initiatedRefreshAttemptSeq,
                        expectedStateVersion: refreshed.stateVersion,
                        expectedHeadOid: refreshed.headOid,
                      },
                    );
                    return true;
                  }
                  return false;
                })
                .catch(() => false)
            : Promise.resolve(false);

        void deps.loadTagsForActiveRepo?.(repoId, gen);

        void Promise.all([refsPromise, remotesPromise])
          .then(([refsOk, remotesOk]) => {
            if (!deps.isSameActiveRepoSession(repoId, gen)) {
              return;
            }
            if (
              wasRecovering &&
              !deps.repoOperationState.isRepoNeedsRecovery(repoId, gen)
            ) {
              repoStore.setError(null);
              deps.refreshUndoStateForSession?.(repoId, gen);
              deps.setNotice(
                `仓库状态、引用树与远端配置已刷新恢复 (state v${refreshed.stateVersion})，可继续执行仓库与远端操作。`,
              );
            } else if (
              wasRecovering &&
              deps.repoOperationState.isRepoNeedsRecovery(repoId, gen) &&
              ((needsRemotesConfirm && !remotesOk) || !refsOk)
            ) {
              deps.setNotice(
                !remotesOk && needsRemotesConfirm
                  ? '本地仓库快照已刷新，但远端配置列表核验失败或版本未对齐，恢复锁继续生效，请再次刷新核实。'
                  : '本地仓库快照已刷新，但引用树核验失败或未能与最新快照对齐，恢复锁继续生效，请再次刷新核实。',
              );
            }
          })
          .finally(() => {
            deps.repoOperationState.endInFlightManualRefresh(
              repoId,
              manualRefreshBusyToken,
            );
          });
        manualEntryTransferredToIncoming = true;
        // 交接防泄漏兜底：正常路径会在当前微任务队列内由 handleIncomingSnapshot() 消费并取消定时器；
        // 仅当调用方因卸载、代次过滤或未绑定 onSnapshotUpdated 放弃消费时，在下一宏任务回收并检查补发。
        const orphanTimer = globalThis.setTimeout(() => {
          manualEntry.cancelOrphanCleanup = null;
          if (activeInFlightManualRefreshes.delete(manualEntry)) {
            flushDeferredBroadcastRefsIfOrphaned(repoId, gen);
          }
        }, 0);
        manualEntry.cancelOrphanCleanup = () => {
          globalThis.clearTimeout(orphanTimer);
        };
      } else {
        flushDeferredBroadcastRefsIfOrphaned(repoId, gen);
      }
      return refreshed;
    } catch (err) {
      unregisterActiveManualRefresh(manualEntry);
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
      if (!manualEntryTransferredToIncoming) {
        unregisterActiveManualRefresh(manualEntry);
      }
      if (!busyTokenTransferredToRefs) {
        deps.repoOperationState.endInFlightManualRefresh(
          repoId,
          manualRefreshBusyToken,
        );
      }
    }
  }

  /** 为补偿刷新提供显式返回 repoStore.applySnapshot() 真实接纳结果的快照重扫内部实现（P2-01 / P2-03 / P2-1 / P2-2 / P2-3 / W3B-R1-P1-05） */
  async function runRescanRepoSnapshotWithStatus(
    repoId: string,
    options:
      | {
          skipRefsReload?: boolean;
          skipMetadataReload?: boolean;
          initiatedRefreshAttemptSeq?: number;
          /** 标记为写后自动补偿重扫（严禁具备推进或解除恢复锁的资格，W3B-R1-P1-05） */
          autoCompensating?: boolean;
          /** 标记为用户显式发起的恢复/手动刷新（与工具栏 handleRefreshRepo 共享刷新尝试取代语义，W3B-R1-P1-05） */
          explicitManualRefresh?: boolean;
        }
      | undefined,
    canHandoffDeferredRefs: boolean,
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
    const isAutoCompensating = options?.autoCompensating === true;
    const prevSnap =
      repoStore.snapshot?.repoId === repoId ? repoStore.snapshot : null;
    const prevStateVersion = prevSnap?.stateVersion ?? null;
    const prevIndexVersion = prevSnap?.indexVersion ?? null;

    markInFlightRescansSuperseded(repoId);
    if (options?.explicitManualRefresh === true) {
      // W3B-R1-P1-05：恢复横幅与工具栏手动刷新共享同仓刷新尝试管理；
      // 显式恢复刷新发起瞬间同步取代旧在途工具栏刷新，确保先到广播登记给最新恢复尝试且旧工具栏刷新返回后不再抢发引用树。
      markInFlightManualRefreshesSuperseded(repoId);
      const pending = deps.getPendingManualRefresh();
      if (pending !== null && pending.repoId === repoId) {
        deps.setPendingManualRefresh(null);
      }
    }
    const entry: InFlightRescanEntry = {
      repoId,
      generation: capturedGen,
      skipRefsReload: options?.skipRefsReload === true,
      superseded: false,
      broadcastAcceptedVersions: new Set<string>(),
      broadcastRefsLoads: new Map<string, ReusedBroadcastRefsLoad>(),
    };
    activeInFlightRescans.add(entry);

    let claimedHandoffToken: number | null = null;
    const flushDeferredBroadcastRefs = (): void => {
      if (claimedHandoffToken !== null) {
        releaseDeferredBroadcastRefsClaim(
          repoId,
          capturedGen,
          claimedHandoffToken,
        );
        claimedHandoffToken = null;
      }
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
    const latestRefreshAttemptSeq =
      deps.repoOperationState.getRepoRefreshAttemptSeq(repoId, capturedGen);
    const isSupersededRescan =
      entry.superseded ||
      (options?.explicitManualRefresh === true &&
        initiatedRefreshAttemptSeq < latestRefreshAttemptSeq);
    const effectiveReloadToken =
      !isSupersededRescan && initiatedLockSeq >= currentLockSeq
        ? reloadToken
        : undefined;
    const storeSnapBeforeApply =
      repoStore.snapshot?.repoId === repoId ? repoStore.snapshot : null;
    const applied = repoStore.applySnapshot(refreshed, {
      generation: capturedGen,
      reloadToken: effectiveReloadToken,
    });
    if (applied) {
      if (isSupersededRescan) {
        // W3B-R1-P1-05 / R9-P1-01：已被更新手动刷新取代的旧重扫若返回单调升版快照，保留真实升版快照于 store，
        // 但绝不授予该过期重扫恢复确认资格，也绝不返回 applied: true 触发重复引用树加载淘汰最新有效请求；
        // 同时向未取代的活跃刷新登记该落库版本，确保最新刷新返回同版本时仍可统一接纳并原子解锁。
        const versionKey = buildSnapshotVersionKey(
          refreshed.stateVersion,
          refreshed.indexVersion,
        );
        recordAcceptedVersionForActiveRefreshes(repoId, capturedGen, versionKey);
        const sameHeadAsBefore =
          storeSnapBeforeApply !== null &&
          storeSnapBeforeApply.headKind === refreshed.headKind &&
          storeSnapBeforeApply.headBranch === refreshed.headBranch &&
          storeSnapBeforeApply.headOid === refreshed.headOid;
        const headChanged = storeSnapBeforeApply === null || !sameHeadAsBefore;
        const advancedStateVersion =
          storeSnapBeforeApply !== null &&
          refreshed.stateVersion > storeSnapBeforeApply.stateVersion;
        const hasPendingRefreshOwner =
          hasPendingRefreshOwnerAwaitingRefsLoad(repoId, capturedGen);
        const coveredByHandingOffManualRefresh =
          hasHandingOffManualRefreshCoveringSnapshot(
            repoId,
            capturedGen,
            refreshed,
          );
        if (hasPendingRefreshOwner || coveredByHandingOffManualRefresh) {
          if (hasPendingRefreshOwner && (headChanged || advancedStateVersion)) {
            recordDeferredBroadcastRefsReload(
              repoId,
              capturedGen,
              refreshed.stateVersion,
              !headChanged,
            );
          }
          deps.syncStoresAfterSnapshotApplied(refreshed, false, {
            skipRefsReload: true,
          });
        } else {
          deps.syncStoresAfterSnapshotApplied(refreshed, false, {
            skipRefsReload: options?.skipRefsReload,
          });
          if (options?.skipRefsReload !== true) {
            flushDeferredBroadcastRefs();
          }
        }
        return {
          snapshot: refreshed,
          applied: false,
          staleSession: false,
          reusedRefsLoad: null,
          reusedRefsLoadPromise: null,
          flushDeferredBroadcastRefs,
        };
      }
      deps.repoOperationState.recordRepoRefreshAccepted(repoId, capturedGen, {
        minLockSeq: initiatedLockSeq,
        minRefreshAttemptSeq: initiatedRefreshAttemptSeq,
        autoCompensating: isAutoCompensating,
        acceptedStateVersion: refreshed.stateVersion,
        acceptedHeadOid: refreshed.headOid,
      });
      deps.syncStoresAfterSnapshotApplied(refreshed, false, {
        skipRefsReload: options?.skipRefsReload,
        skipMetadataReload: options?.skipMetadataReload,
      });
      if (options?.skipRefsReload !== true) {
        // P2-A：普通重扫（如 Working Copy 状态横幅错误重试）接管后，若 snapshotSync 因同版本未发起引用加载，
        // 必须在此执行幂等补发检查；若已真实发起引用加载，履行水位已推进则自动销账绝不重复刷新
        flushDeferredBroadcastRefs();
      } else if (canHandoffDeferredRefs && !isAutoCompensating) {
        // W3B-R1-P1-05：调用方接管正式引用树加载前同步认领延后广播引用记录，
        // 防止在返回至外层启动 loadRefs 的微任务间隙内被紧邻返回的旧请求误判为孤儿补发。
        claimedHandoffToken = claimDeferredBroadcastRefsForHandoff(
          repoId,
          capturedGen,
        );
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
    const matchesCurrentStoreSnapshot = matchesCurrentRepoSnapshotIdentity(
      currentSnap,
      refreshed,
      repoId,
    );

    if (
      !isSupersededRescan &&
      advancedSinceStart &&
      entry.broadcastAcceptedVersions.has(versionKey) &&
      matchesCurrentStoreSnapshot
    ) {
      deps.repoOperationState.recordRepoRefreshAccepted(repoId, capturedGen, {
        minLockSeq: initiatedLockSeq,
        minRefreshAttemptSeq: initiatedRefreshAttemptSeq,
        autoCompensating: isAutoCompensating,
        acceptedStateVersion: refreshed.stateVersion,
        acceptedHeadOid: refreshed.headOid,
      });
      const reusedRefsLoad = entry.broadcastRefsLoads.get(versionKey) ?? null;
      if (options?.skipRefsReload !== true && reusedRefsLoad === null) {
        // P2-A：普通重扫命中同版本广播兜底且无复用引用请求时，同样执行幂等补发检查避免漏刷
        flushDeferredBroadcastRefs();
      } else if (
        canHandoffDeferredRefs &&
        options?.skipRefsReload === true &&
        reusedRefsLoad === null &&
        !isAutoCompensating
      ) {
        // W3B-R1-P1-05：同版本广播兜底接纳后，同步认领延后广播引用记录，
        // 保持引用加载责任连续，直至调用方登记正式引用加载或显式调用 flushDeferredBroadcastRefs 释放。
        claimedHandoffToken = claimDeferredBroadcastRefsForHandoff(
          repoId,
          capturedGen,
        );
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

  /** 为补偿刷新提供显式返回 repoStore.applySnapshot() 真实接纳结果的快照重扫入口（P2-01 / P2-03 / P2-1 / P2-2 / P2-3） */
  async function rescanRepoSnapshotWithStatus(
    repoId: string,
    options?: {
      skipRefsReload?: boolean;
      skipMetadataReload?: boolean;
      initiatedRefreshAttemptSeq?: number;
      /** 标记为写后自动补偿重扫（严禁具备推进或解除恢复锁的资格，W3B-R1-P1-05） */
      autoCompensating?: boolean;
      /** 标记为用户显式发起的恢复/手动刷新（与工具栏 handleRefreshRepo 共享刷新尝试取代语义，W3B-R1-P1-05） */
      explicitManualRefresh?: boolean;
    },
  ): Promise<RepoSnapshotRescanResult> {
    return await runRescanRepoSnapshotWithStatus(repoId, options, true);
  }

  /** 为 Composer、取消后重扫与通用刷新提供带跨仓代数与挂载态保护的最新快照拉取 */
  async function rescanRepoSnapshot(
    repoId: string,
    options?: { skipRefsReload?: boolean; autoCompensating?: boolean },
  ): Promise<RepoSnapshot> {
    const result = await runRescanRepoSnapshotWithStatus(repoId, options, false);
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
