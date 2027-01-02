// 按仓库隔离的在途操作、同步活动、冲突/非快进提示、恢复阻断与同步通道状态控制器（11B/11C/11D）。
import {
  type OperationIpcChannel,
  type PullStrategy,
  type RepoSnapshot,
  type SyncStreamFrame,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import {
  createIdleSyncActivityState,
  type SyncActivityState,
} from './sync-outcome';

/** 非快进拒推伴随写后刷新失败时的补偿刷新生命周期状态（P2-06） */
export type NonFastForwardRefreshStatus = 'idle' | 'retrying' | 'failed';

/** 分支拒推后绑定的非快进提示记录 */
export interface RepoNonFastForwardNotice {
  repoId: string;
  /** 发起拒推操作时锁定的规范工作区路径（P1-01） */
  worktreePath?: string | null;
  /** 发起拒推操作时锁定的规范 gitdir 路径（P1-01） */
  gitDirPath?: string | null;
  /** 发起拒推操作时的 HEAD 类型（Normal / Detached / Unborn，P1-01） */
  headKind?: RepoSnapshot['headKind'] | null;
  branchName: string | null;
  headOid: string | null;
  rejected: boolean;
  detail: string | null;
  /** 产生本条非快进拒推记录的同步操作 ID（供补偿刷新回调按操作身份过滤，P2-06） */
  operationId?: string | null;
  /** 产生本条非快进拒推记录时的仓库选择代次（P2-02 / P2-06） */
  selectionGeneration?: number | null;
  /** 本次非快进拒推同时伴随写后状态刷新失败时为 true（P2-08） */
  refreshFailed?: boolean;
  /** 写后状态刷新失败的脱敏原因说明（P2-08） */
  refreshError?: string | null;
  /** 补偿刷新当前状态：idle（无告警或已恢复）/ retrying（正在尝试）/ failed（补偿刷新失败，需手动刷新） */
  refreshStatus?: NonFastForwardRefreshStatus;
  /** 伴随刷新失败后，同仓同代次已实际接纳的最新快照刷新版本号（须与引用树双确认才清除告警，P2-01） */
  confirmedSnapshotStateVersion?: number | null;
  /** 伴随刷新失败后，同仓同代次已实际接纳的最新引用树刷新版本号（须与快照双确认才清除告警，P2-01） */
  confirmedRefsStateVersion?: number | null;
  /** 当前拒推记录下最新一次有效刷新尝试序号（补偿刷新与手动刷新共享单调递增序号，P2-01） */
  refreshAttemptSeq?: number;
  /** 刷新告警一经同仓同代次双确认恢复后置为 true，阻断任何迟到补偿失败重新激活告警（P2-01） */
  refreshRecovered?: boolean;
}

/** 活跃同步通道绑定 */
export interface SyncChannelBinding {
  operationId: string;
  channel: OperationIpcChannel<SyncStreamFrame>;
}

/** 同步任务绑定 */
export interface SyncTaskBinding {
  operationId: string;
  taskId: string;
}

/** 正在通过外部编辑器打开冲突文件的按仓会话记录（绑定 repoId 与 selectionGeneration，供 StatusBanner 与 FileList 共享防重入） */
export interface InFlightEditorLaunch {
  repoId: string;
  generation: number;
  path: string;
  token: number;
}

/** 同一次已接纳刷新产生的不可拆分原子确认记录（绑定会话代次、锁代次、快照接纳序号、尝试代次及快照身份，R10-P1-01 / W3B-R1-P1-05） */
export interface AcceptedRepoRefreshBinding {
  readonly generation: number;
  readonly lockSeq: number;
  readonly refreshSeq: number;
  readonly refreshAttemptSeq: number;
  /** 本批次已接纳快照的版本号与 HEAD OID（用于与引用树严格同批次配对，防止跨版本广播错误解锁） */
  readonly stateVersion?: number | null;
  readonly headOid?: string | null;
}

/** 恢复确认绑定的快照身份（用于阻止不同刷新批次的快照与引用树跨版本拼接解锁，W3B-R1-P1-05） */
interface RecoverySnapshotIdentity {
  readonly hasIdentity: boolean;
  readonly stateVersion: number | null;
  readonly headOid: string | null;
}

const UNBOUND_RECOVERY_SNAPSHOT_IDENTITY: RecoverySnapshotIdentity = {
  hasIdentity: false,
  stateVersion: null,
  headOid: null,
};

/** 构造恢复确认绑定的快照身份；仅当显式传入 stateVersion 时启用严格 `(stateVersion, headOid)` 配对 */
function buildRecoverySnapshotIdentity(
  stateVersion?: number | null,
  headOid?: string | null,
): RecoverySnapshotIdentity {
  if (stateVersion === undefined) {
    return UNBOUND_RECOVERY_SNAPSHOT_IDENTITY;
  }
  return {
    hasIdentity: true,
    stateVersion: stateVersion ?? null,
    headOid: headOid ?? null,
  };
}

/** 校验两阶段恢复确认是否绑定到同一 `(stateVersion, headOid)` 批次（任一方携带快照身份时双方均须严格一致，W3B-R1-P1-05） */
function matchesRecoverySnapshotIdentity(
  left: RecoverySnapshotIdentity,
  right: RecoverySnapshotIdentity,
): boolean {
  if (!left.hasIdentity && !right.hasIdentity) {
    return true;
  }
  if (!left.hasIdentity || !right.hasIdentity) {
    return false;
  }
  return (
    left.stateVersion === right.stateVersion &&
    left.headOid === right.headOid
  );
}

/** 跨切仓持久保留的按仓库归属远端未核实状态（切仓作废旧会话确认资格，回切新会话重建恢复锁，W4B-R1-P1-05） */
interface PersistentUnverifiedRemoteState {
  readonly reason: string;
  readonly requiresRefsConfirmation: boolean;
  readonly requiresRemotesConfirmation: boolean;
  readonly allowRemoteFetchVerification: boolean;
  readonly verificationRemoteName: string | null;
}

/** 仓库操作状态控制器选项 */
export interface RepoOperationStateOptions {
  /** 同步焦点 Store 的忙碌态（由应用壳注入 appFocusStore.setBusy） */
  setFocusBusy?: (busy: boolean) => void;
}

/** 创建按仓库隔离的操作状态控制器 */
export function createRepoOperationState(options?: RepoOperationStateOptions) {
  let syncActivityByRepo = $state<Record<string, SyncActivityState>>({});
  let inFlightSyncOpByRepo = $state<Record<string, string>>({});
  let inFlightBranchOpByRepo = $state<Record<string, string>>({});
  let inFlightWriteOpByRepo = $state<Record<string, string>>({});
  let branchRecoveryRequiredByRepo = $state<Record<string, string>>({});
  /** 工作副本级恢复阻断（按仓+会话代次+锁代次+Diff/引用树确认需求+快照/引用确认水位+原子已接纳刷新三元组跟踪，严禁凭普通快照接纳计数或跨批次拼接解锁，R4-P1-01 / R4-P1-02 / R5-P1-01 / R5-P1-03 / R10-P1-01 / W3B-R1-P1-05） */
  let workingCopyRecoveryByRepo = $state<
    Record<
      string,
      {
        readonly reason: string;
        readonly generation: number | null;
        readonly lockSeq: number;
        /** 建锁瞬间的手动刷新尝试代次；要求手动刷新确认时必须严格大于该水位，彻底阻断自动补偿重扫解锁 */
        readonly createdAtRefreshAttemptSeq: number;
        readonly requiresDiffConfirmation: boolean;
        /** 是否要求引用树也在同批次手动刷新/Fetch 核验中成功恢复后才允许解锁（如 Force-Push / Prune / 标签写后不确定态） */
        readonly requiresRefsConfirmation: boolean;
        /** 是否要求远端配置列表也在同批次手动刷新中成功接纳对应版本后才允许解锁（如远端回滚失败 / Prune 不确定态，W4B-R1-P1-05） */
        readonly requiresRemotesConfirmation: boolean;
        /** 仅在远端不确定态（如 Force-Push）下允许只读 Fetch 核验远端实际状态，绝不开放 Pull/Push/本地写入 */
        readonly allowRemoteFetchVerification: boolean;
        /** 建议核验的目标远端别名 */
        readonly verificationRemoteName: string | null;
        readonly snapshotRefreshConfirmedForLockSeq: number;
        readonly refsRefreshConfirmedForLockSeq: number;
        readonly refsConfirmedAttemptSeq: number;
        readonly refsConfirmedSnapshotIdentity: RecoverySnapshotIdentity | null;
        readonly remotesRefreshConfirmedForLockSeq: number;
        readonly remotesConfirmedAttemptSeq: number;
        readonly remotesConfirmedSnapshotIdentity: RecoverySnapshotIdentity | null;
        readonly acceptedRefreshBinding: {
          readonly lockSeq: number;
          readonly refreshSeq: number;
          readonly refreshAttemptSeq: number;
          readonly snapshotIdentity: RecoverySnapshotIdentity;
        } | null;
      }
    >
  >({});
  let workingCopyRecoveryLockSeq = 0;
  /** 按仓库归属的持久未核实远端状态：切仓时清理旧会话锁但保留此处，回切时为新会话重建双确认恢复锁（W4B-R1-P1-05） */
  let persistentUnverifiedRemoteStateByRepo = $state<
    Record<string, PersistentUnverifiedRemoteState>
  >({});
  /** 按仓、同会话已接纳的显式刷新成功代次（用于同版本刷新解除恢复锁，R2-P1-06） */
  let refreshSuccessSeqByRepo = $state<
    Record<string, { readonly generation: number; readonly seq: number }>
  >({});
  /** 按仓、同会话最近一次已接纳刷新的不可拆分原子绑定（同步记录 lockSeq / refreshSeq / refreshAttemptSeq，R10-P1-01） */
  let acceptedRefreshBindingByRepo = $state<
    Record<string, AcceptedRepoRefreshBinding>
  >({});
  /** 按仓、同会话显式发起的手动刷新尝试单调代次（发起瞬间即推进，用于作废早于本次尝试的旧自动补偿 Diff 确认资格，与 refreshSuccessSeq 彻底分离，R6-P1-03 路径 A） */
  let refreshAttemptSeqByRepo = $state<
    Record<string, { readonly generation: number; readonly seq: number }>
  >({});
  let pullStrategyByRepoId = $state<Record<string, PullStrategy>>({});
  let nffNoticeByRepoId = $state<Record<string, RepoNonFastForwardNotice>>({});
  let inFlightEditorByRepo = $state<Record<string, InFlightEditorLaunch>>({});
  let nextEditorLaunchToken = 0;
  /** 按仓与会话代次跟踪显式手动刷新/恢复刷新的在途令牌（独立于写/同步忙碌态 isRepoBusyNow，供恢复横幅同步呈现忙碌，W3B-R1-P1-05） */
  let inFlightManualRefreshByRepo = $state<
    Record<
      string,
      ReadonlyArray<{ readonly generation: number; readonly token: number }>
    >
  >({});
  let nextManualRefreshToken = 0;

  const activeSyncChannelByRepo = new Map<string, SyncChannelBinding>();
  const activeSyncTaskIdByRepo = new Map<string, SyncTaskBinding>();
  const rawSyncLastErrorByRepo = new Map<string, import('$lib/ipc').CommandError | null>();

  /** 判断指定仓库当前是否有任意在途写/同步操作（按仓隔离，绝不跨仓互斥） */
  function isRepoBusyNow(repoId: string): boolean {
    return (
      repoId in inFlightSyncOpByRepo ||
      repoId in inFlightBranchOpByRepo ||
      repoId in inFlightWriteOpByRepo
    );
  }

  /** 判断当前活跃仓库是否有在途操作（切仓后不被旧仓阻塞） */
  function isActiveRepoInFlightBusy(activeRepoId: string | null): boolean {
    return activeRepoId !== null && isRepoBusyNow(activeRepoId);
  }

  /** 判断指定仓库是否存在除本次同步任务自身之外的其他在途写/分支/同步操作（R4-P1-03 二次核验专用） */
  function hasOtherInFlightOp(
    repoId: string,
    ownSyncOperationId: string,
  ): boolean {
    const activeSync = inFlightSyncOpByRepo[repoId];
    return (
      (activeSync !== undefined && activeSync !== ownSyncOperationId) ||
      repoId in inFlightBranchOpByRepo ||
      repoId in inFlightWriteOpByRepo
    );
  }

  /** 判断指定仓库当前的工作副本级恢复锁是否仍然有效（严格校验仓库与会话代次，严禁仅凭 acceptedSnapshotSeq 隐式失效，R4-P1-02） */
  function getActiveWorkingCopyRecoveryEntry(
    repoId: string | null,
    generation?: number,
  ): {
    readonly reason: string;
    readonly generation: number | null;
    readonly lockSeq: number;
    readonly createdAtRefreshAttemptSeq: number;
    readonly requiresDiffConfirmation: boolean;
    readonly requiresRefsConfirmation: boolean;
    readonly requiresRemotesConfirmation: boolean;
    readonly allowRemoteFetchVerification: boolean;
    readonly verificationRemoteName: string | null;
    readonly snapshotRefreshConfirmedForLockSeq: number;
    readonly refsRefreshConfirmedForLockSeq: number;
    readonly refsConfirmedAttemptSeq: number;
    readonly refsConfirmedSnapshotIdentity: RecoverySnapshotIdentity | null;
    readonly remotesRefreshConfirmedForLockSeq: number;
    readonly remotesConfirmedAttemptSeq: number;
    readonly remotesConfirmedSnapshotIdentity: RecoverySnapshotIdentity | null;
    readonly acceptedRefreshBinding: {
      readonly lockSeq: number;
      readonly refreshSeq: number;
      readonly refreshAttemptSeq: number;
      readonly snapshotIdentity: RecoverySnapshotIdentity;
    } | null;
  } | null {
    if (repoId === null) {
      return null;
    }
    const entry = workingCopyRecoveryByRepo[repoId];
    if (entry === undefined) {
      return null;
    }
    const effectiveGen =
      generation !== undefined
        ? generation
        : repoStore.activeRepoId === repoId
          ? repoStore.selectionGeneration
          : undefined;
    if (
      effectiveGen !== undefined &&
      entry.generation !== null &&
      entry.generation !== effectiveGen
    ) {
      return null;
    }
    return entry;
  }

  /** 读取指定仓库当前生效的工作副本恢复锁代次（无有效锁返回 0，供刷新发起前捕获以拦截建锁前迟到响应，R3-P1-04 / R5-P1-01 / R5-P1-03） */
  function getWorkingCopyRecoveryLockSeq(
    repoId: string | null,
    generation?: number,
  ): number {
    return getActiveWorkingCopyRecoveryEntry(repoId, generation)?.lockSeq ?? 0;
  }

  /** 判断指定仓库当前会话生效的工作副本恢复锁是否仍要求等待 Diff 视图确认新批次 Diff 落定（R5-P1-01 / R5-P1-03） */
  function isWorkingCopyDiffConfirmationRequired(
    repoId: string | null,
    generation?: number,
  ): boolean {
    return (
      getActiveWorkingCopyRecoveryEntry(repoId, generation)
        ?.requiresDiffConfirmation === true
    );
  }

  /** 只读查询按仓库持久保留的未核实远端状态（仅对未指定代次或当前活跃同仓会话生效，已离开旧会话不伪装持有活跃锁，W4B-R1-P1-05） */
  function getPersistentUnverifiedEntryForQuery(
    repoId: string | null,
    generation?: number,
  ): PersistentUnverifiedRemoteState | null {
    if (repoId === null) {
      return null;
    }
    const persisted = persistentUnverifiedRemoteStateByRepo[repoId];
    if (persisted === undefined) {
      return null;
    }
    if (
      generation !== undefined &&
      (repoStore.activeRepoId !== repoId ||
        repoStore.selectionGeneration !== generation)
    ) {
      return null;
    }
    return persisted;
  }

  /** 在同会话双确认核验成功后清除按仓库持久保留的未核实远端状态（绝不可由 sessionCleanup 调用，W4B-R1-P1-05） */
  function clearPersistentUnverifiedRemoteState(repoId: string): void {
    if (!(repoId in persistentUnverifiedRemoteStateByRepo)) {
      return;
    }
    const next = { ...persistentUnverifiedRemoteStateByRepo };
    delete next[repoId];
    persistentUnverifiedRemoteStateByRepo = next;
  }

  /** 仅当被解除的工作副本恢复锁已覆盖持久记录要求的全部确认维度时，才清除持久未核实远端状态，防止普通锁解除误清（W4B-R2-P1-01） */
  function clearPersistentUnverifiedRemoteStateIfSatisfied(
    repoId: string,
    clearedLock: {
      readonly requiresRefsConfirmation: boolean;
      readonly requiresRemotesConfirmation: boolean;
    },
  ): void {
    const persisted = persistentUnverifiedRemoteStateByRepo[repoId];
    if (persisted === undefined) {
      return;
    }
    if (
      (persisted.requiresRemotesConfirmation &&
        !clearedLock.requiresRemotesConfirmation) ||
      (persisted.requiresRefsConfirmation &&
        !clearedLock.requiresRefsConfirmation)
    ) {
      return;
    }
    clearPersistentUnverifiedRemoteState(repoId);
  }

  /**
   * 仅按仓库归属持久化登记远端/Prune 未核实状态（与当前活跃会话恢复锁和 UI 回写分离，W4B-R2-P1-01）：
   * - 供 A 仓在途 Prune 等远端写操作切仓至 B 仓后迟到返回信号终止/超时/退出未确认等不确定失败时，按原仓持久化未核实状态；
   * - 绝不修改其他活跃仓库状态，也不覆盖同仓新会话已有工作副本恢复锁（保留新会话代次保护）；
   * - 回切原仓或后续刷新恢复时经 `rehydratePersistentRecoveryForSession` 为新会话重建双确认恢复锁。
   */
  function recordPersistentUnverifiedRemoteState(
    repoId: string,
    reason: string,
    options?: {
      readonly requiresRefsConfirmation?: boolean;
      readonly requiresRemotesConfirmation?: boolean;
      readonly allowRemoteFetchVerification?: boolean;
      readonly verificationRemoteName?: string | null;
    },
  ): void {
    const existing = persistentUnverifiedRemoteStateByRepo[repoId];
    const requiresRefsConfirmation =
      existing?.requiresRefsConfirmation === true ||
      options?.requiresRefsConfirmation === true;
    const requiresRemotesConfirmation =
      existing?.requiresRemotesConfirmation === true ||
      options?.requiresRemotesConfirmation !== false;
    const allowRemoteFetchVerification =
      existing?.allowRemoteFetchVerification === true ||
      options?.allowRemoteFetchVerification === true;
    const verificationRemoteName =
      typeof options?.verificationRemoteName === 'string' &&
      options.verificationRemoteName.length > 0
        ? options.verificationRemoteName
        : (existing?.verificationRemoteName ?? null);
    persistentUnverifiedRemoteStateByRepo = {
      ...persistentUnverifiedRemoteStateByRepo,
      [repoId]: {
        reason,
        requiresRefsConfirmation,
        requiresRemotesConfirmation,
        allowRemoteFetchVerification,
        verificationRemoteName,
      },
    };
  }

  /** 回切存在未核实远端状态的仓库时，为新会话重建独立的双确认恢复锁并返回新 lockSeq（幂等，W4B-R1-P1-05） */
  function rehydratePersistentRecoveryForSession(
    repoId: string | null,
    generation?: number,
  ): number {
    if (repoId === null) {
      return 0;
    }
    const persisted = persistentUnverifiedRemoteStateByRepo[repoId];
    if (persisted === undefined) {
      return getWorkingCopyRecoveryLockSeq(repoId, generation);
    }
    const targetGen =
      generation !== undefined
        ? generation
        : repoStore.activeRepoId === repoId
          ? repoStore.selectionGeneration
          : null;
    if (targetGen === null) {
      return 0;
    }
    const existing = workingCopyRecoveryByRepo[repoId];
    if (
      existing !== undefined &&
      existing.generation === targetGen &&
      (!persisted.requiresRemotesConfirmation ||
        existing.requiresRemotesConfirmation) &&
      (!persisted.requiresRefsConfirmation ||
        existing.requiresRefsConfirmation)
    ) {
      return existing.lockSeq;
    }
    return markRepoNeedsRecovery(repoId, persisted.reason, {
      scope: 'working_copy',
      generation: targetGen,
      requiresRefsConfirmation: persisted.requiresRefsConfirmation,
      requiresRemotesConfirmation: persisted.requiresRemotesConfirmation,
      allowRemoteFetchVerification: persisted.allowRemoteFetchVerification,
      verificationRemoteName: persisted.verificationRemoteName,
    });
  }

  /** 判断指定仓库当前会话生效的工作副本恢复锁是否仍要求等待引用树同批次核验恢复（W3B-R1-P1-05） */
  function isWorkingCopyRefsConfirmationRequired(
    repoId: string | null,
    generation?: number,
  ): boolean {
    return (
      getActiveWorkingCopyRecoveryEntry(repoId, generation)
        ?.requiresRefsConfirmation === true ||
      getPersistentUnverifiedEntryForQuery(repoId, generation)
        ?.requiresRefsConfirmation === true
    );
  }

  /** 判断指定仓库当前会话生效的工作副本恢复锁是否仍要求等待远端配置列表同批次核验恢复（W4B-R1-P1-05） */
  function isWorkingCopyRemotesConfirmationRequired(
    repoId: string | null,
    generation?: number,
  ): boolean {
    return (
      getActiveWorkingCopyRecoveryEntry(repoId, generation)
        ?.requiresRemotesConfirmation === true ||
      getPersistentUnverifiedEntryForQuery(repoId, generation)
        ?.requiresRemotesConfirmation === true
    );
  }

  /** 判断指定仓库在当前恢复锁下是否允许执行目标远端只读 Fetch 核验（仅强推远端不确定态开放，绝不放行 Pull/Push/本地写入） */
  function canVerifyRemoteWithFetchDuringRecovery(
    repoId: string | null,
    generation?: number,
  ): boolean {
    if (repoId === null || repoId in branchRecoveryRequiredByRepo) {
      return false;
    }
    const active = getActiveWorkingCopyRecoveryEntry(repoId, generation);
    if (active !== null) {
      return active.allowRemoteFetchVerification === true;
    }
    return (
      getPersistentUnverifiedEntryForQuery(repoId, generation)
        ?.allowRemoteFetchVerification === true
    );
  }

  /** 读取当前远端不确定态恢复锁建议核验的目标远端名 */
  function getRecoveryVerificationRemoteName(
    repoId: string | null,
    generation?: number,
  ): string | null {
    const active = getActiveWorkingCopyRecoveryEntry(repoId, generation);
    if (active !== null) {
      return active.verificationRemoteName ?? null;
    }
    return (
      getPersistentUnverifiedEntryForQuery(repoId, generation)
        ?.verificationRemoteName ?? null
    );
  }

  /** 判断指定仓库是否存在写后刷新失败导致的恢复阻断（合并分支恢复锁、工作副本恢复锁与跨切仓持久未核实状态） */
  function isRepoNeedsRecovery(
    repoId: string | null,
    generation?: number,
  ): boolean {
    if (repoId === null) {
      return false;
    }
    return (
      repoId in branchRecoveryRequiredByRepo ||
      getActiveWorkingCopyRecoveryEntry(repoId, generation) !== null ||
      getPersistentUnverifiedEntryForQuery(repoId, generation) !== null
    );
  }

  /** 读取指定仓库的恢复阻断原因 */
  function getRecoveryReason(
    repoId: string | null,
    generation?: number,
  ): string | null {
    if (repoId === null) {
      return null;
    }
    return (
      branchRecoveryRequiredByRepo[repoId] ??
      getActiveWorkingCopyRecoveryEntry(repoId, generation)?.reason ??
      getPersistentUnverifiedEntryForQuery(repoId, generation)?.reason ??
      null
    );
  }

  /**
   * 记录指定仓库当前会话同步发起了一次新的显式手动刷新尝试（R6-P1-03 路径 A / R10-P1-01）：
   * - 在工具栏 Refresh 或恢复横幅刷新发起的同步时刻立即推进，瞬间作废所有早于此次尝试的旧自动补偿与旧批次快照/Diff 确认资格；
   * - 与 `refreshSuccessSeq` 彻底分离，绝不可被当作快照已接纳或恢复成功的证据；
   * - 若该次手动刷新最终失败或被拒收，`refreshSuccessSeq` 不推进，恢复锁继续保留。
   */
  function beginRepoRefreshAttempt(
    repoId: string,
    generation: number,
  ): number {
    // W4B-R1-P1-05：若存在尚未为当前会话实例化的持久未核实远端状态，在推进尝试序号前先行建锁，保证本次刷新尝试合法参与双确认解锁
    if (
      repoId in persistentUnverifiedRemoteStateByRepo &&
      getActiveWorkingCopyRecoveryEntry(repoId, generation) === null
    ) {
      rehydratePersistentRecoveryForSession(repoId, generation);
    }
    const prev = refreshAttemptSeqByRepo[repoId];
    const nextSeq =
      prev !== undefined && prev.generation === generation ? prev.seq + 1 : 1;
    refreshAttemptSeqByRepo = {
      ...refreshAttemptSeqByRepo,
      [repoId]: { generation, seq: nextSeq },
    };
    // R10-P1-01 / W3B-R1-P1-05 / W4B-R1-P1-05：新手动刷新尝试发起瞬间立即作废当前工作副本恢复锁上此前批次的快照/引用/远端/Diff 确认资格，保留恢复锁不解除
    const existingWc = workingCopyRecoveryByRepo[repoId];
    if (
      existingWc !== undefined &&
      (existingWc.generation === null || existingWc.generation === generation) &&
      (existingWc.snapshotRefreshConfirmedForLockSeq !== 0 ||
        existingWc.refsRefreshConfirmedForLockSeq !== 0 ||
        existingWc.refsConfirmedAttemptSeq !== 0 ||
        existingWc.refsConfirmedSnapshotIdentity !== null ||
        existingWc.remotesRefreshConfirmedForLockSeq !== 0 ||
        existingWc.remotesConfirmedAttemptSeq !== 0 ||
        existingWc.remotesConfirmedSnapshotIdentity !== null ||
        existingWc.acceptedRefreshBinding !== null)
    ) {
      workingCopyRecoveryByRepo = {
        ...workingCopyRecoveryByRepo,
        [repoId]: {
          ...existingWc,
          snapshotRefreshConfirmedForLockSeq: 0,
          refsRefreshConfirmedForLockSeq: 0,
          refsConfirmedAttemptSeq: 0,
          refsConfirmedSnapshotIdentity: null,
          remotesRefreshConfirmedForLockSeq: 0,
          remotesConfirmedAttemptSeq: 0,
          remotesConfirmedSnapshotIdentity: null,
          acceptedRefreshBinding: null,
        },
      };
    }
    return nextSeq;
  }

  /** 读取指定仓库当前会话最新的显式手动刷新尝试代次（切仓或新代次自动归零，R6-P1-03 路径 A） */
  function getRepoRefreshAttemptSeq(
    repoId: string | null,
    generation: number,
  ): number {
    if (repoId === null) {
      return 0;
    }
    const entry = refreshAttemptSeqByRepo[repoId];
    if (entry === undefined || entry.generation !== generation) {
      return 0;
    }
    return entry.seq;
  }

  /** 读取指定仓库当前会话最近一次已接纳刷新的不可拆分原子绑定（切仓或新代次返回 null，R10-P1-01） */
  function getRepoAcceptedRefreshBinding(
    repoId: string | null,
    generation: number,
  ): AcceptedRepoRefreshBinding | null {
    if (repoId === null) {
      return null;
    }
    const entry = acceptedRefreshBindingByRepo[repoId];
    if (entry === undefined || entry.generation !== generation) {
      return null;
    }
    return entry;
  }

  /** 读取指定仓库当前会话最近一次已接纳刷新所对应的尝试代次（无已接纳记录或切仓/新代次返回 0，R10-P1-01） */
  function getRepoAcceptedRefreshAttemptSeq(
    repoId: string | null,
    generation: number,
  ): number {
    return (
      getRepoAcceptedRefreshBinding(repoId, generation)?.refreshAttemptSeq ?? 0
    );
  }

  /**
   * 记录指定仓库当前会话已完成一次显式刷新并被主壳接纳（同版本亦推进代次，R2-P1-06 / R3-P1-04 / R4-P1-01 / R4-P1-02 / R6-P1-03 / R10-P1-01）：
   * - 若当前存在同会话生效的工作副本恢复锁且 `minLockSeq < existingWc.lockSeq`（建锁前发起的迟到响应），严禁解锁或推进刷新代次；
   * - 若当前存在同会话生效的工作副本恢复锁且 `minRefreshAttemptSeq !== latestAttemptSeq`（早于或错配于最新在途手动刷新尝试的旧快照），严禁推进刷新代次或提前解锁；
   * - 将该次接纳产生的 `{ generation, lockSeq, refreshSeq, refreshAttemptSeq }` 作为不可拆分的原子记录同时写入会话状态与工作副本恢复锁；
   * - 若当前工作副本恢复锁要求等待 Diff 视图确认新批次 Diff 落定（`requiresDiffConfirmation === true`），仅推进刷新代次并刷新锁上原子绑定触发 Diff 重拉，
   *   绝不提前清除恢复锁，须待 DiffViewer 确认 `accepted` 或 `selection_cleared` 后凭精确匹配三元组解锁。
   */
  function recordRepoRefreshAccepted(
    repoId: string,
    generation: number,
    options?: {
      readonly minLockSeq?: number;
      readonly minRefreshAttemptSeq?: number;
      /** 标记为自动补偿重扫（绝不可具备解除需要手动恢复确认的恢复锁资格，W3B-R1-P1-05） */
      readonly autoCompensating?: boolean;
      /** 若由 Fetch 核验触发，传入本次实际请求的远端别名以核对是否与恢复锁绑定的原强推远端一致（W3B-R1-P1-05） */
      readonly verifiedRemoteName?: string | null;
      /** 本批次已接纳快照的版本号与 HEAD OID，用于与引用树恢复确认做严格同批次配对（W3B-R1-P1-05） */
      readonly acceptedStateVersion?: number | null;
      readonly acceptedHeadOid?: string | null;
    },
  ): number {
    const existingWc = workingCopyRecoveryByRepo[repoId];
    const wcMatchesSession =
      existingWc !== undefined &&
      (existingWc.generation === null || existingWc.generation === generation);
    if (wcMatchesSession && options?.autoCompensating === true) {
      return getRepoRefreshSuccessSeq(repoId, generation);
    }
    if (
      wcMatchesSession &&
      options?.verifiedRemoteName !== undefined &&
      existingWc.verificationRemoteName !== null &&
      options.verifiedRemoteName !== existingWc.verificationRemoteName
    ) {
      return getRepoRefreshSuccessSeq(repoId, generation);
    }
    if (
      wcMatchesSession &&
      options?.minLockSeq !== undefined &&
      options.minLockSeq < existingWc.lockSeq
    ) {
      return getRepoRefreshSuccessSeq(repoId, generation);
    }
    const latestAttemptSeq = getRepoRefreshAttemptSeq(repoId, generation);
    if (wcMatchesSession) {
      if (options?.minRefreshAttemptSeq !== undefined) {
        if (
          !Number.isSafeInteger(options.minRefreshAttemptSeq) ||
          options.minRefreshAttemptSeq < 0 ||
          options.minRefreshAttemptSeq !== latestAttemptSeq
        ) {
          return getRepoRefreshSuccessSeq(repoId, generation);
        }
      } else if (latestAttemptSeq > 0) {
        return getRepoRefreshSuccessSeq(repoId, generation);
      }
      // W3B-R1-P1-05 / W4B-R1-P1-05：要求引用树或远端配置核验的恢复锁，必须由建锁之后新发起的手动刷新/核验尝试确认，绝不允许建锁前尝试水位或自动补偿重扫解锁
      if (
        (existingWc.requiresRefsConfirmation ||
          existingWc.requiresRemotesConfirmation) &&
        (options?.minRefreshAttemptSeq === undefined ||
          options.minRefreshAttemptSeq <= existingWc.createdAtRefreshAttemptSeq)
      ) {
        return getRepoRefreshSuccessSeq(repoId, generation);
      }
    }

    const prev = refreshSuccessSeqByRepo[repoId];
    const nextSeq =
      prev !== undefined && prev.generation === generation ? prev.seq + 1 : 1;
    const acceptedAttemptSeq =
      options?.minRefreshAttemptSeq !== undefined &&
      Number.isSafeInteger(options.minRefreshAttemptSeq) &&
      options.minRefreshAttemptSeq >= 0
        ? Math.min(options.minRefreshAttemptSeq, latestAttemptSeq)
        : latestAttemptSeq;
    const boundLockSeq = wcMatchesSession ? existingWc.lockSeq : 0;
    const snapshotIdentity = buildRecoverySnapshotIdentity(
      options?.acceptedStateVersion,
      options?.acceptedHeadOid,
    );
    const atomicBinding: AcceptedRepoRefreshBinding = {
      generation,
      lockSeq: boundLockSeq,
      refreshSeq: nextSeq,
      refreshAttemptSeq: acceptedAttemptSeq,
      ...(snapshotIdentity.hasIdentity
        ? {
            stateVersion: snapshotIdentity.stateVersion,
            headOid: snapshotIdentity.headOid,
          }
        : {}),
    };

    refreshSuccessSeqByRepo = {
      ...refreshSuccessSeqByRepo,
      [repoId]: { generation, seq: nextSeq },
    };
    acceptedRefreshBindingByRepo = {
      ...acceptedRefreshBindingByRepo,
      [repoId]: atomicBinding,
    };
    if (wcMatchesSession) {
      const refsAlreadyConfirmedForSameAttempt =
        !existingWc.requiresRefsConfirmation ||
        (existingWc.refsRefreshConfirmedForLockSeq === existingWc.lockSeq &&
          existingWc.refsConfirmedAttemptSeq === acceptedAttemptSeq &&
          acceptedAttemptSeq > existingWc.createdAtRefreshAttemptSeq &&
          matchesRecoverySnapshotIdentity(
            snapshotIdentity,
            existingWc.refsConfirmedSnapshotIdentity ??
              UNBOUND_RECOVERY_SNAPSHOT_IDENTITY,
          ));
      const remotesAlreadyConfirmedForSameAttempt =
        !existingWc.requiresRemotesConfirmation ||
        (existingWc.remotesRefreshConfirmedForLockSeq === existingWc.lockSeq &&
          existingWc.remotesConfirmedAttemptSeq === acceptedAttemptSeq &&
          acceptedAttemptSeq > existingWc.createdAtRefreshAttemptSeq &&
          matchesRecoverySnapshotIdentity(
            snapshotIdentity,
            existingWc.remotesConfirmedSnapshotIdentity ??
              UNBOUND_RECOVERY_SNAPSHOT_IDENTITY,
          ));
      if (
        !existingWc.requiresDiffConfirmation &&
        refsAlreadyConfirmedForSameAttempt &&
        remotesAlreadyConfirmedForSameAttempt
      ) {
        const nextWc = { ...workingCopyRecoveryByRepo };
        delete nextWc[repoId];
        workingCopyRecoveryByRepo = nextWc;
        clearPersistentUnverifiedRemoteStateIfSatisfied(repoId, existingWc);
      } else {
        const refsConfirmedMatchesCurrentSnapshot =
          existingWc.refsRefreshConfirmedForLockSeq === existingWc.lockSeq &&
          existingWc.refsConfirmedAttemptSeq === acceptedAttemptSeq &&
          matchesRecoverySnapshotIdentity(
            snapshotIdentity,
            existingWc.refsConfirmedSnapshotIdentity ??
              UNBOUND_RECOVERY_SNAPSHOT_IDENTITY,
          );
        const remotesConfirmedMatchesCurrentSnapshot =
          existingWc.remotesRefreshConfirmedForLockSeq === existingWc.lockSeq &&
          existingWc.remotesConfirmedAttemptSeq === acceptedAttemptSeq &&
          matchesRecoverySnapshotIdentity(
            snapshotIdentity,
            existingWc.remotesConfirmedSnapshotIdentity ??
              UNBOUND_RECOVERY_SNAPSHOT_IDENTITY,
          );
        workingCopyRecoveryByRepo = {
          ...workingCopyRecoveryByRepo,
          [repoId]: {
            ...existingWc,
            snapshotRefreshConfirmedForLockSeq: existingWc.lockSeq,
            // 若既有暂存的引用树/远端确认不属于当前快照身份，立即作废防止跨批次错配
            refsRefreshConfirmedForLockSeq: refsConfirmedMatchesCurrentSnapshot
              ? existingWc.refsRefreshConfirmedForLockSeq
              : 0,
            refsConfirmedAttemptSeq: refsConfirmedMatchesCurrentSnapshot
              ? existingWc.refsConfirmedAttemptSeq
              : 0,
            refsConfirmedSnapshotIdentity: refsConfirmedMatchesCurrentSnapshot
              ? existingWc.refsConfirmedSnapshotIdentity
              : null,
            remotesRefreshConfirmedForLockSeq:
              remotesConfirmedMatchesCurrentSnapshot
                ? existingWc.remotesRefreshConfirmedForLockSeq
                : 0,
            remotesConfirmedAttemptSeq: remotesConfirmedMatchesCurrentSnapshot
              ? existingWc.remotesConfirmedAttemptSeq
              : 0,
            remotesConfirmedSnapshotIdentity:
              remotesConfirmedMatchesCurrentSnapshot
                ? existingWc.remotesConfirmedSnapshotIdentity
                : null,
            acceptedRefreshBinding: {
              lockSeq: existingWc.lockSeq,
              refreshSeq: nextSeq,
              refreshAttemptSeq: acceptedAttemptSeq,
              snapshotIdentity,
            },
          },
        };
      }
    }
    return nextSeq;
  }

  /**
   * 原子确认指定仓库会话在当前锁代次与最新手动刷新/Fetch 核验尝试下的引用树已成功恢复（W3B-R1-P1-05）：
   * - 严格校验仓库、会话代次、锁代次与 `confirmedRefreshAttemptSeq === latestAttemptSeq > createdAtRefreshAttemptSeq`；
   * - 若同批次本地快照也已完成接纳确认（且无需等待 Diff 确认），当场原子解除恢复锁并返回 `true`；
   * - 若同批次本地快照尚未落盘，仅登记本批次引用树确认戳，待同批次快照接纳汇合后再原子解锁。
   */
  function recordRepoRefsRecoveryAccepted(
    repoId: string,
    generation: number,
    options?: {
      readonly lockSeq?: number;
      readonly minLockSeq?: number;
      readonly confirmedRefreshAttemptSeq?: number;
      /** 若由 Fetch 核验触发，传入本次实际 Fetch 的远端别名；必须与恢复锁记录的原强推远端严格一致才允许解锁（W3B-R1-P1-05） */
      readonly verifiedRemoteName?: string | null;
      /** 本次引用树恢复确认绑定的目标快照版本号与 HEAD OID，必须与已接纳本地快照严格一致（W3B-R1-P1-05） */
      readonly expectedStateVersion?: number | null;
      readonly expectedHeadOid?: string | null;
    },
  ): boolean {
    const existing = workingCopyRecoveryByRepo[repoId];
    if (existing === undefined) {
      return false;
    }
    if (existing.generation !== null && existing.generation !== generation) {
      return false;
    }
    if (options?.lockSeq !== undefined && existing.lockSeq !== options.lockSeq) {
      return false;
    }
    if (
      options?.minLockSeq !== undefined &&
      options.minLockSeq < existing.lockSeq
    ) {
      return false;
    }
    if (
      options?.verifiedRemoteName !== undefined &&
      existing.verificationRemoteName !== null &&
      options.verifiedRemoteName !== existing.verificationRemoteName
    ) {
      return false;
    }
    const latestAttemptSeq = getRepoRefreshAttemptSeq(repoId, generation);
    const attemptSeq = options?.confirmedRefreshAttemptSeq;
    if (
      typeof attemptSeq !== 'number' ||
      !Number.isSafeInteger(attemptSeq) ||
      attemptSeq <= existing.createdAtRefreshAttemptSeq ||
      attemptSeq !== latestAttemptSeq
    ) {
      return false;
    }

    const refsSnapshotIdentity = buildRecoverySnapshotIdentity(
      options?.expectedStateVersion,
      options?.expectedHeadOid,
    );
    const sessionAccepted = getRepoAcceptedRefreshBinding(repoId, generation);
    const lockAccepted = existing.acceptedRefreshBinding;
    const snapshotConfirmedForSameAttempt =
      existing.snapshotRefreshConfirmedForLockSeq === existing.lockSeq &&
      lockAccepted !== null &&
      sessionAccepted !== null &&
      lockAccepted.lockSeq === existing.lockSeq &&
      sessionAccepted.lockSeq === existing.lockSeq &&
      lockAccepted.refreshSeq === sessionAccepted.refreshSeq &&
      lockAccepted.refreshAttemptSeq === attemptSeq &&
      sessionAccepted.refreshAttemptSeq === attemptSeq;

    // W3B-R1-P1-05：同尝试代次的本地快照已经落盘时，引用树恢复确认的 `(stateVersion, headOid)` 必须与之严格一致，
    // 绝不允许后续无关版本广播（如 v63）冒用旧批次（v62）的确认序号解锁或覆盖引用树确认戳。
    if (snapshotConfirmedForSameAttempt) {
      if (
        !matchesRecoverySnapshotIdentity(
          lockAccepted.snapshotIdentity,
          refsSnapshotIdentity,
        )
      ) {
        return false;
      }
      const remotesAlreadyConfirmedForSameAttempt =
        !existing.requiresRemotesConfirmation ||
        (existing.remotesRefreshConfirmedForLockSeq === existing.lockSeq &&
          existing.remotesConfirmedAttemptSeq === attemptSeq &&
          matchesRecoverySnapshotIdentity(
            lockAccepted.snapshotIdentity,
            existing.remotesConfirmedSnapshotIdentity ??
              UNBOUND_RECOVERY_SNAPSHOT_IDENTITY,
          ));
      if (
        !existing.requiresDiffConfirmation &&
        remotesAlreadyConfirmedForSameAttempt
      ) {
        const nextWc = { ...workingCopyRecoveryByRepo };
        delete nextWc[repoId];
        workingCopyRecoveryByRepo = nextWc;
        clearPersistentUnverifiedRemoteStateIfSatisfied(repoId, existing);
        return true;
      }
    }

    workingCopyRecoveryByRepo = {
      ...workingCopyRecoveryByRepo,
      [repoId]: {
        ...existing,
        refsRefreshConfirmedForLockSeq: existing.lockSeq,
        refsConfirmedAttemptSeq: attemptSeq,
        refsConfirmedSnapshotIdentity: refsSnapshotIdentity,
      },
    };
    return false;
  }

  /**
   * 原子确认指定仓库会话在当前锁代次与最新手动刷新尝试下的远端配置列表已成功接纳（W4B-R1-P1-05）：
   * - 严格校验仓库、会话代次、锁代次、`confirmedRefreshAttemptSeq === latestAttemptSeq > createdAtRefreshAttemptSeq` 及快照身份；
   * - 若同批次本地快照与（所需的）引用树均已完成确认且无需等待 Diff 确认，当场原子解除恢复锁并返回 `true`；
   * - 否则仅登记本批次远端配置确认戳，待其余维度汇合后再原子解锁。
   */
  function recordRepoRemotesRecoveryAccepted(
    repoId: string,
    generation: number,
    options?: {
      readonly lockSeq?: number;
      readonly minLockSeq?: number;
      readonly confirmedRefreshAttemptSeq?: number;
      readonly expectedStateVersion?: number | null;
      readonly expectedHeadOid?: string | null;
    },
  ): boolean {
    const existing = workingCopyRecoveryByRepo[repoId];
    if (existing === undefined) {
      return false;
    }
    if (existing.generation !== null && existing.generation !== generation) {
      return false;
    }
    if (options?.lockSeq !== undefined && existing.lockSeq !== options.lockSeq) {
      return false;
    }
    if (
      options?.minLockSeq !== undefined &&
      options.minLockSeq < existing.lockSeq
    ) {
      return false;
    }
    const latestAttemptSeq = getRepoRefreshAttemptSeq(repoId, generation);
    const attemptSeq = options?.confirmedRefreshAttemptSeq;
    if (
      typeof attemptSeq !== 'number' ||
      !Number.isSafeInteger(attemptSeq) ||
      attemptSeq <= existing.createdAtRefreshAttemptSeq ||
      attemptSeq !== latestAttemptSeq
    ) {
      return false;
    }

    const remotesSnapshotIdentity = buildRecoverySnapshotIdentity(
      options?.expectedStateVersion,
      options?.expectedHeadOid,
    );
    const sessionAccepted = getRepoAcceptedRefreshBinding(repoId, generation);
    const lockAccepted = existing.acceptedRefreshBinding;
    const snapshotConfirmedForSameAttempt =
      existing.snapshotRefreshConfirmedForLockSeq === existing.lockSeq &&
      lockAccepted !== null &&
      sessionAccepted !== null &&
      lockAccepted.lockSeq === existing.lockSeq &&
      sessionAccepted.lockSeq === existing.lockSeq &&
      lockAccepted.refreshSeq === sessionAccepted.refreshSeq &&
      lockAccepted.refreshAttemptSeq === attemptSeq &&
      sessionAccepted.refreshAttemptSeq === attemptSeq;

    if (snapshotConfirmedForSameAttempt) {
      if (
        !matchesRecoverySnapshotIdentity(
          lockAccepted.snapshotIdentity,
          remotesSnapshotIdentity,
        )
      ) {
        return false;
      }
      const refsAlreadyConfirmedForSameAttempt =
        !existing.requiresRefsConfirmation ||
        (existing.refsRefreshConfirmedForLockSeq === existing.lockSeq &&
          existing.refsConfirmedAttemptSeq === attemptSeq &&
          matchesRecoverySnapshotIdentity(
            lockAccepted.snapshotIdentity,
            existing.refsConfirmedSnapshotIdentity ??
              UNBOUND_RECOVERY_SNAPSHOT_IDENTITY,
          ));
      if (
        !existing.requiresDiffConfirmation &&
        refsAlreadyConfirmedForSameAttempt
      ) {
        const nextWc = { ...workingCopyRecoveryByRepo };
        delete nextWc[repoId];
        workingCopyRecoveryByRepo = nextWc;
        clearPersistentUnverifiedRemoteStateIfSatisfied(repoId, existing);
        return true;
      }
    }

    workingCopyRecoveryByRepo = {
      ...workingCopyRecoveryByRepo,
      [repoId]: {
        ...existing,
        remotesRefreshConfirmedForLockSeq: existing.lockSeq,
        remotesConfirmedAttemptSeq: attemptSeq,
        remotesConfirmedSnapshotIdentity: remotesSnapshotIdentity,
      },
    };
    return false;
  }

  /** 读取指定仓库当前会话已接纳的显式刷新成功代次（切仓或新代次自动归零，R2-P1-06） */
  function getRepoRefreshSuccessSeq(
    repoId: string | null,
    generation: number,
  ): number {
    if (repoId === null) {
      return 0;
    }
    const entry = refreshSuccessSeqByRepo[repoId];
    if (entry === undefined || entry.generation !== generation) {
      return 0;
    }
    return entry.seq;
  }

  /** 将当前活跃仓库的按仓忙碌状态同步到 repoStore.isBusy 与焦点 Store，切仓与收口时立即释放旧仓阻塞 */
  function syncRepoStoreBusyForActiveRepo(): void {
    const activeId = repoStore.activeRepoId;
    if (activeId === null) {
      repoStore.setBusy(false);
      options?.setFocusBusy?.(false);
      return;
    }
    const busy = isRepoBusyNow(activeId);
    repoStore.setBusy(busy);
    options?.setFocusBusy?.(busy);
  }

  function setInFlightSyncOp(repoId: string, operationId: string): void {
    inFlightSyncOpByRepo = { ...inFlightSyncOpByRepo, [repoId]: operationId };
    syncRepoStoreBusyForActiveRepo();
  }

  function clearInFlightSyncOp(repoId: string, operationId: string): void {
    if (inFlightSyncOpByRepo[repoId] !== operationId) {
      return;
    }
    const next = { ...inFlightSyncOpByRepo };
    delete next[repoId];
    inFlightSyncOpByRepo = next;
    syncRepoStoreBusyForActiveRepo();
  }

  function setInFlightBranchOp(repoId: string, operationId: string): void {
    inFlightBranchOpByRepo = { ...inFlightBranchOpByRepo, [repoId]: operationId };
    syncRepoStoreBusyForActiveRepo();
  }

  function clearInFlightBranchOp(repoId: string, operationId: string): void {
    if (inFlightBranchOpByRepo[repoId] !== operationId) {
      return;
    }
    const next = { ...inFlightBranchOpByRepo };
    delete next[repoId];
    inFlightBranchOpByRepo = next;
    syncRepoStoreBusyForActiveRepo();
  }

  function setInFlightWriteOp(repoId: string, operationId: string): void {
    inFlightWriteOpByRepo = { ...inFlightWriteOpByRepo, [repoId]: operationId };
    syncRepoStoreBusyForActiveRepo();
  }

  function clearInFlightWriteOp(repoId: string, operationId: string): void {
    if (inFlightWriteOpByRepo[repoId] !== operationId) {
      return;
    }
    const next = { ...inFlightWriteOpByRepo };
    delete next[repoId];
    inFlightWriteOpByRepo = next;
    syncRepoStoreBusyForActiveRepo();
  }

  /** 按仓库原子更新同步活动状态，杜绝 A 仓帧或终态覆盖 B 仓进度与错误 */
  function updateRepoSyncActivity(
    repoId: string,
    updater: (current: SyncActivityState) => SyncActivityState,
  ): void {
    const current = syncActivityByRepo[repoId] ?? createIdleSyncActivityState();
    const updated = updater(current);
    rawSyncLastErrorByRepo.set(repoId, updated.lastError);
    syncActivityByRepo = { ...syncActivityByRepo, [repoId]: updated };
  }

  /** 读取未经 $state Proxy 包装的原始同步错误对象引用，用于无令牌场景的严格对象引用核验 */
  function getRawSyncLastError(
    repoId: string,
  ): import('$lib/ipc').CommandError | null {
    return rawSyncLastErrorByRepo.get(repoId) ?? null;
  }

  /** 读取指定仓库的同步活动状态（缺省返回空闲态） */
  function getSyncActivity(repoId: string | null): SyncActivityState {
    if (repoId === null) {
      return createIdleSyncActivityState();
    }
    return syncActivityByRepo[repoId] ?? createIdleSyncActivityState();
  }

  /** 读取指定仓库的原始同步活动状态（可能为 undefined） */
  function getStoredSyncActivity(repoId: string): SyncActivityState | undefined {
    return syncActivityByRepo[repoId];
  }

  /** 按仓库登记写后状态刷新失败的恢复阻断（支持 branch 分支锁与 working_copy 工作副本锁，防旧会话覆盖新会话有效锁，返回工作副本锁专属 lockSeq 令牌，R4-P1-01 / R4-P1-02 / R5-P1-03 / W3B-R1-P1-05 / W3B-R1-P1-08） */
  function markRepoNeedsRecovery(
    repoId: string,
    reason: string,
    options?: {
      readonly scope?: 'branch' | 'working_copy';
      readonly generation?: number | null;
      /** 是否需要等待 Diff 视图确认新批次 Diff 落定后才能解除本锁（R4-P1-01） */
      readonly requiresDiffConfirmation?: boolean;
      /** 是否需要等待引用树也在同批次手动刷新/Fetch 核验中恢复成功才允许解锁（W3B-R1-P1-05） */
      readonly requiresRefsConfirmation?: boolean;
      /** 是否需要等待远端配置列表也在同批次手动刷新中成功接纳对应版本才允许解锁（W4B-R1-P1-05） */
      readonly requiresRemotesConfirmation?: boolean;
      /** 是否允许在恢复锁生效期间执行只读 Fetch 核验远端实际状态（仅强推远端不确定态启用） */
      readonly allowRemoteFetchVerification?: boolean;
      /** 建议执行远端 Fetch 核验的目标远端名 */
      readonly verificationRemoteName?: string | null;
    },
  ): number {
    if (options?.scope === 'working_copy') {
      const boundGeneration =
        options.generation !== undefined
          ? options.generation
          : repoStore.activeRepoId === repoId
            ? repoStore.selectionGeneration
            : null;
      const existing = workingCopyRecoveryByRepo[repoId];
      // W3B-R1-P1-08：若显式携带旧会话代次，而当前活跃同仓已推进到新代次或已有更新代次锁，严禁覆盖新会话恢复锁
      if (boundGeneration !== null) {
        if (
          repoStore.activeRepoId === repoId &&
          repoStore.selectionGeneration !== boundGeneration
        ) {
          return 0;
        }
        if (
          existing !== undefined &&
          existing.generation !== null &&
          existing.generation > boundGeneration
        ) {
          return 0;
        }
      }
      const sameSessionExisting =
        existing !== undefined &&
        (existing.generation === null ||
          boundGeneration === null ||
          existing.generation === boundGeneration)
          ? existing
          : null;
      const mergedGeneration =
        boundGeneration ?? sameSessionExisting?.generation ?? null;
      const persisted = persistentUnverifiedRemoteStateByRepo[repoId];
      // R5-P1-03 / W3B-R1-P1-05 / W4B-R1-P1-05：同仓同会话已有未满足的工作副本恢复锁或跨切仓持久未核实远端状态时，合并保留全部确认要求，绝不降级冲掉
      const mergedRequiresDiffConfirmation =
        sameSessionExisting?.requiresDiffConfirmation === true ||
        options.requiresDiffConfirmation === true;
      const mergedRequiresRefsConfirmation =
        sameSessionExisting?.requiresRefsConfirmation === true ||
        persisted?.requiresRefsConfirmation === true ||
        options.requiresRefsConfirmation === true;
      const mergedRequiresRemotesConfirmation =
        sameSessionExisting?.requiresRemotesConfirmation === true ||
        persisted?.requiresRemotesConfirmation === true ||
        options.requiresRemotesConfirmation === true;
      const mergedAllowRemoteFetchVerification =
        options.allowRemoteFetchVerification === true ||
        sameSessionExisting?.allowRemoteFetchVerification === true ||
        persisted?.allowRemoteFetchVerification === true;
      const mergedVerificationRemoteName =
        typeof options.verificationRemoteName === 'string' &&
        options.verificationRemoteName.length > 0
          ? options.verificationRemoteName
          : (sameSessionExisting?.verificationRemoteName ??
            persisted?.verificationRemoteName ??
            null);
      const createdAtRefreshAttemptSeq =
        mergedGeneration !== null
          ? getRepoRefreshAttemptSeq(repoId, mergedGeneration)
          : 0;
      workingCopyRecoveryLockSeq += 1;
      const lockSeq = workingCopyRecoveryLockSeq;
      workingCopyRecoveryByRepo = {
        ...workingCopyRecoveryByRepo,
        [repoId]: {
          reason,
          generation: mergedGeneration,
          lockSeq,
          createdAtRefreshAttemptSeq,
          requiresDiffConfirmation: mergedRequiresDiffConfirmation,
          requiresRefsConfirmation: mergedRequiresRefsConfirmation,
          requiresRemotesConfirmation: mergedRequiresRemotesConfirmation,
          allowRemoteFetchVerification: mergedAllowRemoteFetchVerification,
          verificationRemoteName: mergedVerificationRemoteName,
          snapshotRefreshConfirmedForLockSeq: 0,
          refsRefreshConfirmedForLockSeq: 0,
          refsConfirmedAttemptSeq: 0,
          refsConfirmedSnapshotIdentity: null,
          remotesRefreshConfirmedForLockSeq: 0,
          remotesConfirmedAttemptSeq: 0,
          remotesConfirmedSnapshotIdentity: null,
          acceptedRefreshBinding: null,
        },
      };
      if (mergedRequiresRemotesConfirmation) {
        persistentUnverifiedRemoteStateByRepo = {
          ...persistentUnverifiedRemoteStateByRepo,
          [repoId]: {
            reason,
            requiresRefsConfirmation: mergedRequiresRefsConfirmation,
            requiresRemotesConfirmation: true,
            allowRemoteFetchVerification: mergedAllowRemoteFetchVerification,
            verificationRemoteName: mergedVerificationRemoteName,
          },
        };
      }
      return lockSeq;
    }
    if (
      options?.generation !== undefined &&
      options.generation !== null &&
      repoStore.activeRepoId === repoId &&
      repoStore.selectionGeneration !== options.generation
    ) {
      return 0;
    }
    branchRecoveryRequiredByRepo = {
      ...branchRecoveryRequiredByRepo,
      [repoId]: reason,
    };
    return 0;
  }

  /**
   * 仅解除指定工作副本恢复锁上的「等待 Diff 确认」标记（如 DiffViewer 卸载时调用），
   * 锁本身完整保留，避免组件销毁后出现无法通过手动刷新解除的死锁（R4-P1-01）。
   */
  function releaseWorkingCopyDiffConfirmationWait(
    repoId: string,
    options?: {
      readonly generation?: number;
      readonly lockSeq?: number;
    },
  ): void {
    const existing = workingCopyRecoveryByRepo[repoId];
    if (existing === undefined || !existing.requiresDiffConfirmation) {
      return;
    }
    if (
      options?.generation !== undefined &&
      existing.generation !== null &&
      existing.generation !== options.generation
    ) {
      return;
    }
    if (
      options?.lockSeq !== undefined &&
      existing.lockSeq !== options.lockSeq
    ) {
      return;
    }
    workingCopyRecoveryByRepo = {
      ...workingCopyRecoveryByRepo,
      [repoId]: {
        ...existing,
        requiresDiffConfirmation: false,
      },
    };
  }

  /**
   * 清除指定仓库的恢复阻断标记（缺省同时清除分支与工作副本恢复锁；R3-P1-04 / R4-P1-01 / R4-P1-02 / R5-P1-03 / R6-P1-03 / R9-P1-01 / R10-P1-01）：
   * - 清除工作副本恢复锁时，若显式指定 `generation`、`lockSeq`（精确令牌匹配）或 `minLockSeq` 且与当前锁不匹配，拒绝误清；
   * - 切仓或会话代次变更清理旧会话遗留锁须显式声明 `sessionCleanup: true`，且仅在目标会话确已非当前活跃会话时放行；
   * - 无论普通工作副本恢复锁（`requiresDiffConfirmation === false`）还是 Diff 确认锁（`requiresDiffConfirmation === true`），
   *   均统一校验 `confirmedRefreshAttemptSeq === latestRefreshAttemptSeq`（存在更新的在途手动刷新尝试或代次不匹配一律拒清）；
   * - Diff 确认锁、声明 `requireSnapshotRefreshConfirmed: true` 或携带锁令牌与刷新确认代次的清锁请求，
   *   必须额外校验当前仓库会话与工作副本锁均存在与 `latestRefreshAttemptSeq` 精确匹配的同一原子已接纳刷新三元组
   *   `{ lockSeq, refreshSeq, refreshAttemptSeq }`，彻底拒清任何跨批次混合代次（如 `(1, 2)`）。
   */
  function clearRepoNeedsRecovery(
    repoId: string,
    options?: {
      readonly scope?: 'branch' | 'working_copy' | 'all';
      readonly generation?: number;
      readonly minLockSeq?: number;
      readonly lockSeq?: number;
      readonly diffConfirmed?: boolean;
      readonly confirmedRefreshSeq?: number;
      readonly confirmedRefreshAttemptSeq?: number;
      readonly requireSnapshotRefreshConfirmed?: boolean;
      readonly sessionCleanup?: boolean;
    },
  ): boolean {
    const scope = options?.scope ?? 'all';
    let cleared = false;
    if (
      (scope === 'all' || scope === 'branch') &&
      repoId in branchRecoveryRequiredByRepo
    ) {
      const next = { ...branchRecoveryRequiredByRepo };
      delete next[repoId];
      branchRecoveryRequiredByRepo = next;
      cleared = true;
    }
    if (
      (scope === 'all' || scope === 'working_copy') &&
      repoId in workingCopyRecoveryByRepo
    ) {
      const existing = workingCopyRecoveryByRepo[repoId];
      if (
        options?.generation !== undefined &&
        existing.generation !== null &&
        existing.generation !== options.generation
      ) {
        return cleared;
      }
      if (
        options?.lockSeq !== undefined &&
        existing.lockSeq !== options.lockSeq
      ) {
        return cleared;
      }
      if (
        options?.minLockSeq !== undefined &&
        options.minLockSeq < existing.lockSeq
      ) {
        return cleared;
      }
      // R10-P1-01：仅允许切仓或会话代次变更清理已经离开的旧会话遗留锁，严禁清理当前活跃会话的工作副本锁
      if (options?.sessionCleanup === true) {
        const isAlreadyInactiveSession =
          repoStore.activeRepoId !== repoId ||
          (existing.generation !== null &&
            repoStore.selectionGeneration !== existing.generation) ||
          (options.generation !== undefined &&
            repoStore.selectionGeneration !== options.generation);
        if (!isAlreadyInactiveSession) {
          return cleared;
        }
        const nextWc = { ...workingCopyRecoveryByRepo };
        delete nextWc[repoId];
        workingCopyRecoveryByRepo = nextWc;
        cleared = true;
        return cleared;
      }
      const effectiveGen =
        options?.generation ??
        existing.generation ??
        (repoStore.activeRepoId === repoId
          ? repoStore.selectionGeneration
          : undefined);
      const latestRefreshAttemptSeq =
        effectiveGen !== undefined
          ? getRepoRefreshAttemptSeq(repoId, effectiveGen)
          : 0;
      if (options?.confirmedRefreshAttemptSeq !== undefined) {
        if (
          typeof options.confirmedRefreshAttemptSeq !== 'number' ||
          !Number.isSafeInteger(options.confirmedRefreshAttemptSeq) ||
          options.confirmedRefreshAttemptSeq < 0 ||
          options.confirmedRefreshAttemptSeq !== latestRefreshAttemptSeq
        ) {
          return cleared;
        }
      } else if (latestRefreshAttemptSeq > 0) {
        return cleared;
      }
      const effectiveConfirmedAttemptSeq =
        options?.confirmedRefreshAttemptSeq ?? 0;
      const latestRefreshSeq =
        effectiveGen !== undefined
          ? getRepoRefreshSuccessSeq(repoId, effectiveGen)
          : 0;
      if (options?.confirmedRefreshSeq !== undefined) {
        if (
          typeof options.confirmedRefreshSeq !== 'number' ||
          !Number.isSafeInteger(options.confirmedRefreshSeq) ||
          options.confirmedRefreshSeq < 0 ||
          options.confirmedRefreshSeq !== latestRefreshSeq
        ) {
          return cleared;
        }
      }
      if (existing.requiresDiffConfirmation) {
        if (
          options?.diffConfirmed !== true ||
          options?.confirmedRefreshSeq === undefined
        ) {
          return cleared;
        }
      }
      if (existing.requiresRefsConfirmation) {
        const lockAcceptedForRefs = existing.acceptedRefreshBinding;
        if (
          existing.refsRefreshConfirmedForLockSeq < existing.lockSeq ||
          existing.refsConfirmedAttemptSeq !== latestRefreshAttemptSeq ||
          existing.refsConfirmedAttemptSeq <= existing.createdAtRefreshAttemptSeq ||
          (lockAcceptedForRefs !== null &&
            !matchesRecoverySnapshotIdentity(
              lockAcceptedForRefs.snapshotIdentity,
              existing.refsConfirmedSnapshotIdentity ??
                UNBOUND_RECOVERY_SNAPSHOT_IDENTITY,
            ))
        ) {
          return cleared;
        }
      }
      if (existing.requiresRemotesConfirmation) {
        const lockAcceptedForRemotes = existing.acceptedRefreshBinding;
        if (
          existing.remotesRefreshConfirmedForLockSeq < existing.lockSeq ||
          existing.remotesConfirmedAttemptSeq !== latestRefreshAttemptSeq ||
          existing.remotesConfirmedAttemptSeq <=
            existing.createdAtRefreshAttemptSeq ||
          (lockAcceptedForRemotes !== null &&
            !matchesRecoverySnapshotIdentity(
              lockAcceptedForRemotes.snapshotIdentity,
              existing.remotesConfirmedSnapshotIdentity ??
                UNBOUND_RECOVERY_SNAPSHOT_IDENTITY,
            ))
        ) {
          return cleared;
        }
      }
      const requiresAtomicAcceptedMatch =
        existing.requiresDiffConfirmation ||
        options?.requireSnapshotRefreshConfirmed === true ||
        (options?.lockSeq !== undefined &&
          (options?.confirmedRefreshSeq !== undefined ||
            options?.confirmedRefreshAttemptSeq !== undefined));
      if (requiresAtomicAcceptedMatch) {
        if (
          existing.snapshotRefreshConfirmedForLockSeq < existing.lockSeq ||
          existing.acceptedRefreshBinding === null
        ) {
          return cleared;
        }
        const sessionAccepted =
          effectiveGen !== undefined
            ? getRepoAcceptedRefreshBinding(repoId, effectiveGen)
            : null;
        if (sessionAccepted === null) {
          return cleared;
        }
        const lockAccepted = existing.acceptedRefreshBinding;
        // R10-P1-01：严格校验工作副本锁、会话最新已接纳原子绑定与入参三元组完全一致且匹配最新尝试代次
        if (
          lockAccepted.lockSeq !== existing.lockSeq ||
          sessionAccepted.lockSeq !== existing.lockSeq ||
          lockAccepted.refreshSeq !== sessionAccepted.refreshSeq ||
          lockAccepted.refreshAttemptSeq !==
            sessionAccepted.refreshAttemptSeq ||
          sessionAccepted.refreshSeq !== latestRefreshSeq ||
          sessionAccepted.refreshAttemptSeq !== latestRefreshAttemptSeq ||
          effectiveConfirmedAttemptSeq !== sessionAccepted.refreshAttemptSeq
        ) {
          return cleared;
        }
        if (
          options?.confirmedRefreshSeq !== undefined &&
          options.confirmedRefreshSeq !== sessionAccepted.refreshSeq
        ) {
          return cleared;
        }
        if (
          options?.lockSeq !== undefined &&
          options.lockSeq !== sessionAccepted.lockSeq
        ) {
          return cleared;
        }
      }
      const nextWc = { ...workingCopyRecoveryByRepo };
      delete nextWc[repoId];
      workingCopyRecoveryByRepo = nextWc;
      clearPersistentUnverifiedRemoteStateIfSatisfied(repoId, existing);
      cleared = true;
    }
    return cleared;
  }

  function getPullStrategy(repoId: string | null): PullStrategy {
    return repoId !== null ? (pullStrategyByRepoId[repoId] ?? 'merge') : 'merge';
  }

  function setPullStrategy(repoId: string, strategy: PullStrategy): void {
    pullStrategyByRepoId = { ...pullStrategyByRepoId, [repoId]: strategy };
  }

  /** 按 (repoId, selectionGeneration, worktreePath, gitDirPath, headKind, branchName, headOid) 设置或清除非快进拒推状态 */
  function setRepoNonFastForwardState(
    repoId: string,
    rejected: boolean,
    detail: string | null = null,
    sourceContext?: {
      operationId?: string | null;
      selectionGeneration?: number | null;
      worktreePath?: string | null;
      gitDirPath?: string | null;
      headKind?: RepoSnapshot['headKind'] | null;
      branchName?: string | null;
      headOid?: string | null;
      refreshFailed?: boolean;
      refreshError?: string | null;
      refreshStatus?: NonFastForwardRefreshStatus;
    },
  ): void {
    if (!rejected) {
      if (!(repoId in nffNoticeByRepoId)) {
        return;
      }
      const next = { ...nffNoticeByRepoId };
      delete next[repoId];
      nffNoticeByRepoId = next;
      return;
    }
    const snap = repoStore.snapshot?.repoId === repoId ? repoStore.snapshot : null;
    const refreshFailed = sourceContext?.refreshFailed === true;
    const refreshError =
      refreshFailed &&
      typeof sourceContext?.refreshError === 'string' &&
      sourceContext.refreshError.trim().length > 0
        ? sourceContext.refreshError.trim()
        : null;
    const refreshStatus: NonFastForwardRefreshStatus = refreshFailed
      ? (sourceContext?.refreshStatus ?? 'retrying')
      : 'idle';
    const boundGeneration =
      sourceContext?.selectionGeneration !== undefined &&
      sourceContext.selectionGeneration !== null
        ? sourceContext.selectionGeneration
        : repoStore.selectionGeneration;
    nffNoticeByRepoId = {
      ...nffNoticeByRepoId,
      [repoId]: {
        repoId,
        operationId: sourceContext?.operationId ?? null,
        selectionGeneration: boundGeneration,
        worktreePath:
          sourceContext?.worktreePath !== undefined
            ? sourceContext.worktreePath
            : (snap?.worktreePath ?? null),
        gitDirPath:
          sourceContext?.gitDirPath !== undefined
            ? sourceContext.gitDirPath
            : (snap?.gitDirPath ?? null),
        headKind:
          sourceContext?.headKind !== undefined
            ? sourceContext.headKind
            : (snap?.headKind ?? null),
        branchName:
          sourceContext?.branchName !== undefined
            ? sourceContext.branchName
            : (snap?.headBranch ?? null),
        headOid:
          sourceContext?.headOid !== undefined
            ? sourceContext.headOid
            : (snap?.headOid ?? null),
        rejected: true,
        detail,
        refreshFailed,
        refreshError,
        refreshStatus,
        confirmedSnapshotStateVersion: null,
        confirmedRefsStateVersion: null,
        refreshAttemptSeq: 0,
        refreshRecovered: false,
      },
    };
  }

  /** 若当前同步活动状态与已恢复的非快进拒推记录属于同一操作与代次，同步清除其刷新失败标记 */
  function clearSyncActivityRefreshWarningIfMatching(
    repoId: string,
    entry: RepoNonFastForwardNotice,
  ): void {
    updateRepoSyncActivity(repoId, (prev) => {
      const sameGeneration =
        entry.selectionGeneration === undefined ||
        entry.selectionGeneration === null ||
        prev.selectionGeneration === entry.selectionGeneration;
      const sameOperation =
        entry.operationId === undefined ||
        entry.operationId === null ||
        prev.lastOperationId === entry.operationId;
      if (sameGeneration && sameOperation && prev.refreshFailed) {
        return { ...prev, refreshFailed: false, refreshError: null };
      }
      return prev;
    });
  }

  /** 校验当前活跃仓库、选择代次与拒推记录身份是否严格匹配（阻断跨仓或 A→B→A 回切后的旧代次改写，P2-02） */
  function getMatchingActiveNffEntry(
    repoId: string,
    filter: {
      expectedOperationId?: string | null;
      expectedSelectionGeneration?: number | null;
    },
  ): RepoNonFastForwardNotice | null {
    if (repoStore.activeRepoId !== repoId) {
      return null;
    }
    const currentGen = repoStore.selectionGeneration;
    if (
      filter.expectedSelectionGeneration !== undefined &&
      filter.expectedSelectionGeneration !== null &&
      filter.expectedSelectionGeneration !== currentGen
    ) {
      return null;
    }
    const existing = nffNoticeByRepoId[repoId];
    if (!existing || !existing.rejected) {
      return null;
    }
    if (
      existing.selectionGeneration !== undefined &&
      existing.selectionGeneration !== null &&
      existing.selectionGeneration !== currentGen
    ) {
      return null;
    }
    if (
      filter.expectedOperationId !== undefined &&
      filter.expectedOperationId !== null &&
      existing.operationId !== filter.expectedOperationId
    ) {
      return null;
    }
    if (
      filter.expectedSelectionGeneration !== undefined &&
      filter.expectedSelectionGeneration !== null &&
      existing.selectionGeneration !== filter.expectedSelectionGeneration
    ) {
      return null;
    }
    return existing;
  }

  /**
   * 为当前同仓同代次仍处于未恢复刷新告警状态的非快进拒推记录开启新一轮刷新尝试（P2-01）：
   * - 补偿刷新与手动刷新共享单调递增序号 `refreshAttemptSeq`，由最新一次有效尝试统一裁决告警状态；
   * - 开启新尝试时清空旧半边确认，要求新刷新自身完成快照与引用树双确认，杜绝旧未接纳扫描混入确认。
   */
  function beginNonFastForwardRefreshAttempt(
    repoId: string,
    filter: {
      selectionGeneration: number;
      expectedOperationId?: string | null;
    },
  ): number | null {
    const existing = getMatchingActiveNffEntry(repoId, {
      expectedSelectionGeneration: filter.selectionGeneration,
      expectedOperationId: filter.expectedOperationId,
    });
    if (
      !existing ||
      existing.refreshRecovered === true ||
      (existing.refreshFailed !== true &&
        (existing.refreshStatus ?? 'idle') === 'idle')
    ) {
      return null;
    }
    const nextSeq = (existing.refreshAttemptSeq ?? 0) + 1;
    nffNoticeByRepoId = {
      ...nffNoticeByRepoId,
      [repoId]: {
        ...existing,
        refreshAttemptSeq: nextSeq,
        confirmedSnapshotStateVersion: null,
        confirmedRefsStateVersion: null,
      },
    };
    return nextSeq;
  }

  /** 读取指定仓库当前选择代次上活跃非快进拒推记录的刷新尝试序号（无未恢复告警时返回 null，P2-01） */
  function getNonFastForwardRefreshAttemptSeq(
    repoId: string,
    selectionGeneration: number,
  ): number | null {
    const existing = getMatchingActiveNffEntry(repoId, {
      expectedSelectionGeneration: selectionGeneration,
    });
    if (
      !existing ||
      existing.refreshRecovered === true ||
      (existing.refreshFailed !== true &&
        (existing.refreshStatus ?? 'idle') === 'idle')
    ) {
      return null;
    }
    return existing.refreshAttemptSeq ?? 0;
  }

  /** 判断指定刷新尝试序号是否仍归属当前活跃且尚未恢复的非快进拒推刷新告警（P2-01） */
  function isCurrentNonFastForwardRefreshAttempt(
    repoId: string,
    filter: {
      selectionGeneration: number;
      expectedOperationId?: string | null;
      attemptSeq: number;
    },
  ): boolean {
    const existing = getMatchingActiveNffEntry(repoId, {
      expectedSelectionGeneration: filter.selectionGeneration,
      expectedOperationId: filter.expectedOperationId,
    });
    if (
      !existing ||
      existing.refreshRecovered === true ||
      (existing.refreshFailed !== true &&
        (existing.refreshStatus ?? 'idle') === 'idle')
    ) {
      return false;
    }
    return (existing.refreshAttemptSeq ?? 0) === filter.attemptSeq;
  }

  /**
   * 按当前活跃仓库、当前选择代次、操作 ID 与刷新序号精准更新非快进拒推记录上的补偿刷新状态（P2-01 / P2-02 / P2-06）：
   * - 不仅核对回调代次与旧记录代次，还必须核对当前 repoStore.activeRepoId 与 repoStore.selectionGeneration，
   *   彻底阻断 A→B→A 切回同名仓后旧代次回调回写；
   * - 已恢复清除的告警（`refreshRecovered === true` 或 `refreshFailed !== true`）或已被更新刷新序号取代的旧回调，
   *   严禁重新激活为 `refreshFailed: true` / `'failed'`；
   * - 补偿刷新成功时移除刷新告警（refreshFailed: false, refreshStatus: 'idle', refreshRecovered: true），保留真正的非快进拒推信息；
   * - 补偿刷新失败时切换为 refreshStatus: 'failed' 并给出手动刷新提示。
   */
  function updateRepoNonFastForwardRefreshState(
    repoId: string,
    filter: {
      expectedOperationId?: string | null;
      expectedSelectionGeneration?: number | null;
      expectedRefreshAttemptSeq?: number | null;
    },
    patch: {
      refreshFailed: boolean;
      refreshError: string | null;
      refreshStatus: NonFastForwardRefreshStatus;
    },
  ): boolean {
    const existing = getMatchingActiveNffEntry(repoId, filter);
    if (!existing) {
      return false;
    }
    if (
      filter.expectedRefreshAttemptSeq !== undefined &&
      filter.expectedRefreshAttemptSeq !== null &&
      (existing.refreshAttemptSeq ?? 0) !== filter.expectedRefreshAttemptSeq
    ) {
      return false;
    }
    const nextRefreshFailed = patch.refreshFailed === true;
    // P2-01：刷新告警一旦恢复清除或本来不存在告警，绝不允许迟到的补偿失败回调将其重新激活
    if (
      nextRefreshFailed &&
      (existing.refreshRecovered === true || existing.refreshFailed !== true)
    ) {
      return false;
    }
    const nextRefreshError =
      nextRefreshFailed &&
      typeof patch.refreshError === 'string' &&
      patch.refreshError.trim().length > 0
        ? patch.refreshError.trim()
        : null;
    const nextRefreshStatus: NonFastForwardRefreshStatus = nextRefreshFailed
      ? patch.refreshStatus === 'idle'
        ? 'failed'
        : patch.refreshStatus
      : 'idle';
    const updated: RepoNonFastForwardNotice = {
      ...existing,
      refreshFailed: nextRefreshFailed,
      refreshError: nextRefreshError,
      refreshStatus: nextRefreshStatus,
      refreshRecovered: !nextRefreshFailed ? true : existing.refreshRecovered,
      confirmedSnapshotStateVersion:
        nextRefreshFailed && nextRefreshStatus === 'failed'
          ? null
          : nextRefreshFailed
            ? (existing.confirmedSnapshotStateVersion ?? null)
            : null,
      confirmedRefsStateVersion: null,
    };
    nffNoticeByRepoId = {
      ...nffNoticeByRepoId,
      [repoId]: updated,
    };
    if (!nextRefreshFailed) {
      clearSyncActivityRefreshWarningIfMatching(repoId, updated);
    }
    return true;
  }

  /**
   * 记录同仓同代次已实际接纳一次有效快照刷新（覆盖同版本手动刷新与版本推进，P2-01）：
   * - 不会仅因 stateVersion 推进就提前清除刷新告警；
   * - 仅当引用树刷新也已确认且版本不落后于该快照版本时，双确认达成并清除刷新告警，同时保留真正的非快进拒推提示；
   * - 若本次快照版本高于之前确认的引用树版本，重置引用树确认戳以要求等待新版本引用树实际接纳；
   * - 若传入 `expectedRefreshAttemptSeq` 且落后于当前最新刷新尝试序号，拒绝写入。
   */
  function recordNonFastForwardSnapshotRefreshed(
    repoId: string,
    context: {
      selectionGeneration: number;
      stateVersion: number;
      expectedOperationId?: string | null;
      expectedRefreshAttemptSeq?: number | null;
    },
  ): boolean {
    const existing = getMatchingActiveNffEntry(repoId, {
      expectedSelectionGeneration: context.selectionGeneration,
      expectedOperationId: context.expectedOperationId,
    });
    if (
      !existing ||
      existing.refreshRecovered === true ||
      (existing.refreshFailed !== true &&
        (existing.refreshStatus ?? 'idle') === 'idle')
    ) {
      return false;
    }
    if (
      context.expectedRefreshAttemptSeq !== undefined &&
      context.expectedRefreshAttemptSeq !== null &&
      (existing.refreshAttemptSeq ?? 0) !== context.expectedRefreshAttemptSeq
    ) {
      return false;
    }
    const prevRefsVer = existing.confirmedRefsStateVersion ?? null;
    const bothConfirmed =
      prevRefsVer !== null && prevRefsVer >= context.stateVersion;
    const updated: RepoNonFastForwardNotice = bothConfirmed
      ? {
          ...existing,
          refreshFailed: false,
          refreshError: null,
          refreshStatus: 'idle',
          refreshRecovered: true,
          confirmedSnapshotStateVersion: context.stateVersion,
          confirmedRefsStateVersion: prevRefsVer,
        }
      : {
          ...existing,
          confirmedSnapshotStateVersion: context.stateVersion,
          confirmedRefsStateVersion: null,
        };
    nffNoticeByRepoId = {
      ...nffNoticeByRepoId,
      [repoId]: updated,
    };
    if (bothConfirmed) {
      clearSyncActivityRefreshWarningIfMatching(repoId, updated);
    }
    return bothConfirmed;
  }

  /**
   * 记录同仓同代次已实际接纳一次与快照一致的引用树刷新（P2-01）：
   * - 仅当快照刷新也已确认且本次引用树版本不落后于已确认快照版本时，双确认达成并清除刷新告警；
   * - 同版本手动刷新（快照与引用树均实际成功但 stateVersion 不变）可凭双确认正常清除告警；
   * - 若传入 `expectedRefreshAttemptSeq` 且落后于当前最新刷新尝试序号，拒绝写入。
   */
  function recordNonFastForwardRefsRefreshed(
    repoId: string,
    context: {
      selectionGeneration: number;
      stateVersion: number;
      expectedOperationId?: string | null;
      expectedRefreshAttemptSeq?: number | null;
    },
  ): boolean {
    const existing = getMatchingActiveNffEntry(repoId, {
      expectedSelectionGeneration: context.selectionGeneration,
      expectedOperationId: context.expectedOperationId,
    });
    if (
      !existing ||
      existing.refreshRecovered === true ||
      (existing.refreshFailed !== true &&
        (existing.refreshStatus ?? 'idle') === 'idle')
    ) {
      return false;
    }
    if (
      context.expectedRefreshAttemptSeq !== undefined &&
      context.expectedRefreshAttemptSeq !== null &&
      (existing.refreshAttemptSeq ?? 0) !== context.expectedRefreshAttemptSeq
    ) {
      return false;
    }
    const prevSnapVer = existing.confirmedSnapshotStateVersion ?? null;
    const bothConfirmed =
      prevSnapVer !== null && context.stateVersion >= prevSnapVer;
    const updated: RepoNonFastForwardNotice = bothConfirmed
      ? {
          ...existing,
          refreshFailed: false,
          refreshError: null,
          refreshStatus: 'idle',
          refreshRecovered: true,
          confirmedSnapshotStateVersion: prevSnapVer,
          confirmedRefsStateVersion: context.stateVersion,
        }
      : {
          ...existing,
          confirmedRefsStateVersion: context.stateVersion,
        };
    nffNoticeByRepoId = {
      ...nffNoticeByRepoId,
      [repoId]: updated,
    };
    if (bothConfirmed) {
      clearSyncActivityRefreshWarningIfMatching(repoId, updated);
    }
    return bothConfirmed;
  }

  /**
   * 记录同仓同代次最新引用树加载请求真实失败（排除被更新请求取代与过期会话，P2-01）：
   * - 清空引用树确认戳，确保告警不会被错误清除；
   * - 若当前刷新告警处于 retrying（例如原补偿请求被新请求取代而新请求失败），推进至 failed 提示用户手动刷新；
   * - 已恢复清除的告警或已被更新刷新序号取代的旧回调绝不重新激活告警。
   */
  function recordNonFastForwardRefsRefreshFailed(
    repoId: string,
    context: {
      selectionGeneration: number;
      refreshError?: string | null;
      expectedOperationId?: string | null;
      expectedRefreshAttemptSeq?: number | null;
    },
  ): boolean {
    const existing = getMatchingActiveNffEntry(repoId, {
      expectedSelectionGeneration: context.selectionGeneration,
      expectedOperationId: context.expectedOperationId,
    });
    if (
      !existing ||
      existing.refreshRecovered === true ||
      existing.refreshFailed !== true
    ) {
      return false;
    }
    if (
      context.expectedRefreshAttemptSeq !== undefined &&
      context.expectedRefreshAttemptSeq !== null &&
      (existing.refreshAttemptSeq ?? 0) !== context.expectedRefreshAttemptSeq
    ) {
      return false;
    }
    const nextError =
      typeof context.refreshError === 'string' &&
      context.refreshError.trim().length > 0
        ? context.refreshError.trim()
        : (existing.refreshError ?? null);
    nffNoticeByRepoId = {
      ...nffNoticeByRepoId,
      [repoId]: {
        ...existing,
        refreshFailed: true,
        refreshError: nextError,
        refreshStatus: 'failed',
        confirmedRefsStateVersion: null,
      },
    };
    return true;
  }

  /** 读取当前快照与当前选择代次绑定的有效非快进拒推提示（Pull 成功、切分支、换 HEAD 或跨仓切回换代次时自动失效，P1-01 / P2-02） */
  function getActiveNffEntry(
    snapshot?: RepoSnapshot | null,
    expectedSelectionGeneration?: number,
  ): RepoNonFastForwardNotice | null {
    const snap = snapshot === undefined ? repoStore.snapshot : snapshot;
    if (snap === null) {
      return null;
    }
    const activeGen =
      expectedSelectionGeneration !== undefined
        ? expectedSelectionGeneration
        : repoStore.selectionGeneration;
    const entry = nffNoticeByRepoId[snap.repoId];
    if (!entry || !entry.rejected) {
      return null;
    }
    if (
      entry.selectionGeneration !== undefined &&
      entry.selectionGeneration !== null &&
      entry.selectionGeneration !== activeGen
    ) {
      return null;
    }
    if (
      entry.worktreePath !== undefined &&
      entry.worktreePath !== null &&
      entry.worktreePath !== snap.worktreePath
    ) {
      return null;
    }
    if (
      entry.gitDirPath !== undefined &&
      entry.gitDirPath !== null &&
      entry.gitDirPath !== snap.gitDirPath
    ) {
      return null;
    }
    if (
      entry.headKind !== undefined &&
      entry.headKind !== null &&
      entry.headKind !== snap.headKind
    ) {
      return null;
    }
    if (entry.branchName !== (snap.headBranch ?? null)) {
      return null;
    }
    if (entry.headOid !== (snap.headOid ?? null)) {
      return null;
    }
    return entry;
  }

  function setSyncChannel(repoId: string, binding: SyncChannelBinding): void {
    activeSyncChannelByRepo.set(repoId, binding);
  }

  function deleteSyncChannel(repoId: string, operationId: string): void {
    const recordedChannel = activeSyncChannelByRepo.get(repoId);
    if (recordedChannel !== undefined && recordedChannel.operationId === operationId) {
      activeSyncChannelByRepo.delete(repoId);
    }
  }

  function setSyncTaskBinding(repoId: string, binding: SyncTaskBinding): void {
    activeSyncTaskIdByRepo.set(repoId, binding);
  }

  function getSyncTaskBinding(repoId: string): SyncTaskBinding | undefined {
    return activeSyncTaskIdByRepo.get(repoId);
  }

  function deleteSyncTaskBinding(repoId: string, operationId: string): void {
    const recordedTask = activeSyncTaskIdByRepo.get(repoId);
    if (recordedTask !== undefined && recordedTask.operationId === operationId) {
      activeSyncTaskIdByRepo.delete(repoId);
    }
  }

  /** 尝试为指定仓库会话登记在途外部编辑器打开请求（同仓同代次已有在途请求时返回 null 以阻止跨入口并发重入） */
  function tryBeginEditorLaunch(
    repoId: string,
    generation: number,
    path: string,
  ): number | null {
    const existing = inFlightEditorByRepo[repoId];
    if (existing !== undefined && existing.generation === generation) {
      return null;
    }
    const token = ++nextEditorLaunchToken;
    inFlightEditorByRepo = {
      ...inFlightEditorByRepo,
      [repoId]: {
        repoId,
        generation,
        path,
        token,
      },
    };
    return token;
  }

  /** 按请求令牌精准清理已结束的外部编辑器在途记录（绝不误清后续新会话的在途请求） */
  function finishEditorLaunch(repoId: string, token: number): void {
    const existing = inFlightEditorByRepo[repoId];
    if (existing === undefined || existing.token !== token) {
      return;
    }
    const next = { ...inFlightEditorByRepo };
    delete next[repoId];
    inFlightEditorByRepo = next;
  }

  /** 查询指定仓库会话当前正在打开外部编辑器的冲突文件路径（切仓或代次变更后立即归零） */
  function getPendingEditorPath(
    repoId: string | null,
    generation: number,
  ): string | null {
    if (repoId === null) {
      return null;
    }
    const entry = inFlightEditorByRepo[repoId];
    if (entry === undefined || entry.generation !== generation) {
      return null;
    }
    return entry.path;
  }

  /** 登记指定仓库会话的在途显式手动刷新/恢复刷新令牌（用于工具栏与恢复横幅共享在途忙碌态，按仓与代次隔离，W3B-R1-P1-05） */
  function beginInFlightManualRefresh(
    repoId: string,
    generation: number,
  ): number {
    const token = ++nextManualRefreshToken;
    const prev = (inFlightManualRefreshByRepo[repoId] ?? []).filter(
      (item) => item.generation === generation,
    );
    inFlightManualRefreshByRepo = {
      ...inFlightManualRefreshByRepo,
      [repoId]: [...prev, { generation, token }],
    };
    return token;
  }

  /** 按令牌精准释放已结束的在途手动刷新/恢复刷新记录（无论成功、失败或被取代均幂等清理，绝不误清其他在途尝试） */
  function endInFlightManualRefresh(repoId: string, token: number): void {
    const existing = inFlightManualRefreshByRepo[repoId];
    if (existing === undefined) {
      return;
    }
    const remaining = existing.filter((item) => item.token !== token);
    if (remaining.length === existing.length) {
      return;
    }
    if (remaining.length === 0) {
      const next = { ...inFlightManualRefreshByRepo };
      delete next[repoId];
      inFlightManualRefreshByRepo = next;
      return;
    }
    inFlightManualRefreshByRepo = {
      ...inFlightManualRefreshByRepo,
      [repoId]: remaining,
    };
  }

  /** 查询指定仓库当前会话是否存在在途显式手动刷新/恢复刷新（切仓或代次变更后立即归零，W3B-R1-P1-05） */
  function isManualRefreshInFlight(
    repoId: string | null,
    generation: number,
  ): boolean {
    if (repoId === null) {
      return false;
    }
    const list = inFlightManualRefreshByRepo[repoId];
    if (list === undefined || list.length === 0) {
      return false;
    }
    return list.some((item) => item.generation === generation);
  }

  /** 关闭并清空所有仓库的活跃同步通道（卸载清理） */
  function closeAllSyncChannels(): void {
    for (const entry of activeSyncChannelByRepo.values()) {
      entry.channel.close();
    }
    activeSyncChannelByRepo.clear();
    activeSyncTaskIdByRepo.clear();
  }

  return {
    isRepoBusyNow,
    isActiveRepoInFlightBusy,
    hasOtherInFlightOp,
    isRepoNeedsRecovery,
    getRecoveryReason,
    getWorkingCopyRecoveryLockSeq,
    isWorkingCopyDiffConfirmationRequired,
    isWorkingCopyRefsConfirmationRequired,
    isWorkingCopyRemotesConfirmationRequired,
    canVerifyRemoteWithFetchDuringRecovery,
    getRecoveryVerificationRemoteName,
    syncRepoStoreBusyForActiveRepo,
    setInFlightSyncOp,
    clearInFlightSyncOp,
    setInFlightBranchOp,
    clearInFlightBranchOp,
    setInFlightWriteOp,
    clearInFlightWriteOp,
    updateRepoSyncActivity,
    getSyncActivity,
    getStoredSyncActivity,
    getRawSyncLastError,
    markRepoNeedsRecovery,
    recordPersistentUnverifiedRemoteState,
    rehydratePersistentRecoveryForSession,
    releaseWorkingCopyDiffConfirmationWait,
    clearRepoNeedsRecovery,
    beginRepoRefreshAttempt,
    getRepoRefreshAttemptSeq,
    getRepoAcceptedRefreshBinding,
    getRepoAcceptedRefreshAttemptSeq,
    recordRepoRefreshAccepted,
    recordRepoRefsRecoveryAccepted,
    recordRepoRemotesRecoveryAccepted,
    getRepoRefreshSuccessSeq,
    getPullStrategy,
    setPullStrategy,
    setRepoNonFastForwardState,
    beginNonFastForwardRefreshAttempt,
    getNonFastForwardRefreshAttemptSeq,
    isCurrentNonFastForwardRefreshAttempt,
    updateRepoNonFastForwardRefreshState,
    recordNonFastForwardSnapshotRefreshed,
    recordNonFastForwardRefsRefreshed,
    recordNonFastForwardRefsRefreshFailed,
    getActiveNffEntry,
    setSyncChannel,
    deleteSyncChannel,
    setSyncTaskBinding,
    getSyncTaskBinding,
    deleteSyncTaskBinding,
    tryBeginEditorLaunch,
    finishEditorLaunch,
    getPendingEditorPath,
    beginInFlightManualRefresh,
    endInFlightManualRefresh,
    isManualRefreshInFlight,
    closeAllSyncChannels,
  };
}

/** 按仓库隔离的操作状态控制器类型 */
export type RepoOperationState = ReturnType<typeof createRepoOperationState>;
