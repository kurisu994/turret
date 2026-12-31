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

/** 同一次已接纳刷新产生的不可拆分原子确认记录（绑定会话代次、锁代次、快照接纳序号与对应尝试代次，R10-P1-01） */
export interface AcceptedRepoRefreshBinding {
  readonly generation: number;
  readonly lockSeq: number;
  readonly refreshSeq: number;
  readonly refreshAttemptSeq: number;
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
  /** 工作副本级恢复阻断（按仓+会话代次+锁代次+Diff 确认需求+快照确认水位+原子已接纳刷新三元组跟踪，严禁凭普通快照接纳计数或跨批次拼接解锁，R4-P1-01 / R4-P1-02 / R5-P1-01 / R5-P1-03 / R10-P1-01） */
  let workingCopyRecoveryByRepo = $state<
    Record<
      string,
      {
        readonly reason: string;
        readonly generation: number | null;
        readonly lockSeq: number;
        readonly requiresDiffConfirmation: boolean;
        readonly snapshotRefreshConfirmedForLockSeq: number;
        readonly acceptedRefreshBinding: {
          readonly lockSeq: number;
          readonly refreshSeq: number;
          readonly refreshAttemptSeq: number;
        } | null;
      }
    >
  >({});
  let workingCopyRecoveryLockSeq = 0;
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
    readonly requiresDiffConfirmation: boolean;
    readonly snapshotRefreshConfirmedForLockSeq: number;
    readonly acceptedRefreshBinding: {
      readonly lockSeq: number;
      readonly refreshSeq: number;
      readonly refreshAttemptSeq: number;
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

  /** 判断指定仓库是否存在写后刷新失败导致的恢复阻断（合并分支恢复锁与工作副本恢复锁） */
  function isRepoNeedsRecovery(
    repoId: string | null,
    generation?: number,
  ): boolean {
    if (repoId === null) {
      return false;
    }
    return (
      repoId in branchRecoveryRequiredByRepo ||
      getActiveWorkingCopyRecoveryEntry(repoId, generation) !== null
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
    const prev = refreshAttemptSeqByRepo[repoId];
    const nextSeq =
      prev !== undefined && prev.generation === generation ? prev.seq + 1 : 1;
    refreshAttemptSeqByRepo = {
      ...refreshAttemptSeqByRepo,
      [repoId]: { generation, seq: nextSeq },
    };
    // R10-P1-01：新手动刷新尝试发起瞬间立即作废当前工作副本恢复锁上此前批次的快照/Diff 确认资格，保留恢复锁不解除
    const existingWc = workingCopyRecoveryByRepo[repoId];
    if (
      existingWc !== undefined &&
      (existingWc.generation === null || existingWc.generation === generation) &&
      (existingWc.snapshotRefreshConfirmedForLockSeq !== 0 ||
        existingWc.acceptedRefreshBinding !== null)
    ) {
      workingCopyRecoveryByRepo = {
        ...workingCopyRecoveryByRepo,
        [repoId]: {
          ...existingWc,
          snapshotRefreshConfirmedForLockSeq: 0,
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
    },
  ): number {
    const existingWc = workingCopyRecoveryByRepo[repoId];
    const wcMatchesSession =
      existingWc !== undefined &&
      (existingWc.generation === null || existingWc.generation === generation);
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
    const atomicBinding: AcceptedRepoRefreshBinding = {
      generation,
      lockSeq: boundLockSeq,
      refreshSeq: nextSeq,
      refreshAttemptSeq: acceptedAttemptSeq,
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
      if (!existingWc.requiresDiffConfirmation) {
        const nextWc = { ...workingCopyRecoveryByRepo };
        delete nextWc[repoId];
        workingCopyRecoveryByRepo = nextWc;
      } else {
        workingCopyRecoveryByRepo = {
          ...workingCopyRecoveryByRepo,
          [repoId]: {
            ...existingWc,
            snapshotRefreshConfirmedForLockSeq: existingWc.lockSeq,
            acceptedRefreshBinding: {
              lockSeq: existingWc.lockSeq,
              refreshSeq: nextSeq,
              refreshAttemptSeq: acceptedAttemptSeq,
            },
          },
        };
      }
    }
    return nextSeq;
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

  /** 按仓库登记写后状态刷新失败的恢复阻断（支持 branch 分支锁与 working_copy 工作副本锁，返回工作副本锁专属 lockSeq 令牌，R4-P1-01 / R4-P1-02 / R5-P1-03） */
  function markRepoNeedsRecovery(
    repoId: string,
    reason: string,
    options?: {
      readonly scope?: 'branch' | 'working_copy';
      readonly generation?: number | null;
      /** 是否需要等待 Diff 视图确认新批次 Diff 落定后才能解除本锁（R4-P1-01） */
      readonly requiresDiffConfirmation?: boolean;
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
      const sameSessionExisting =
        existing !== undefined &&
        (existing.generation === null ||
          boundGeneration === null ||
          existing.generation === boundGeneration)
          ? existing
          : null;
      const mergedGeneration =
        boundGeneration ?? sameSessionExisting?.generation ?? null;
      // R5-P1-03：同仓同会话已有未满足的工作副本恢复锁时，必须合并保留既有的 requiresDiffConfirmation，绝不因后发普通 Stage 失败覆盖丢失
      const mergedRequiresDiffConfirmation =
        sameSessionExisting?.requiresDiffConfirmation === true ||
        options.requiresDiffConfirmation === true;
      workingCopyRecoveryLockSeq += 1;
      const lockSeq = workingCopyRecoveryLockSeq;
      workingCopyRecoveryByRepo = {
        ...workingCopyRecoveryByRepo,
        [repoId]: {
          reason,
          generation: mergedGeneration,
          lockSeq,
          requiresDiffConfirmation: mergedRequiresDiffConfirmation,
          snapshotRefreshConfirmedForLockSeq: 0,
          acceptedRefreshBinding: null,
        },
      };
      return lockSeq;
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
    releaseWorkingCopyDiffConfirmationWait,
    clearRepoNeedsRecovery,
    beginRepoRefreshAttempt,
    getRepoRefreshAttemptSeq,
    getRepoAcceptedRefreshBinding,
    getRepoAcceptedRefreshAttemptSeq,
    recordRepoRefreshAccepted,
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
    closeAllSyncChannels,
  };
}

/** 按仓库隔离的操作状态控制器类型 */
export type RepoOperationState = ReturnType<typeof createRepoOperationState>;
