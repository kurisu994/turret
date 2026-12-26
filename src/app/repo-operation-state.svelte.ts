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

/** 分支拒推后绑定的非快进提示记录 */
export interface RepoNonFastForwardNotice {
  repoId: string;
  branchName: string | null;
  headOid: string | null;
  rejected: boolean;
  detail: string | null;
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

  /** 判断指定仓库是否存在写后刷新失败导致的分支恢复阻断 */
  function isRepoNeedsRecovery(repoId: string | null): boolean {
    return repoId !== null && repoId in branchRecoveryRequiredByRepo;
  }

  /** 读取指定仓库的分支恢复阻断原因 */
  function getRecoveryReason(repoId: string | null): string | null {
    return repoId !== null ? (branchRecoveryRequiredByRepo[repoId] ?? null) : null;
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

  /** 按仓库登记写后状态刷新失败的恢复阻断，恢复前阻止重复分支写入 */
  function markRepoNeedsRecovery(repoId: string, reason: string): void {
    branchRecoveryRequiredByRepo = {
      ...branchRecoveryRequiredByRepo,
      [repoId]: reason,
    };
  }

  /** 清除指定仓库的分支恢复阻断标记 */
  function clearRepoNeedsRecovery(repoId: string): void {
    if (!(repoId in branchRecoveryRequiredByRepo)) {
      return;
    }
    const next = { ...branchRecoveryRequiredByRepo };
    delete next[repoId];
    branchRecoveryRequiredByRepo = next;
  }

  function getPullStrategy(repoId: string | null): PullStrategy {
    return repoId !== null ? (pullStrategyByRepoId[repoId] ?? 'merge') : 'merge';
  }

  function setPullStrategy(repoId: string, strategy: PullStrategy): void {
    pullStrategyByRepoId = { ...pullStrategyByRepoId, [repoId]: strategy };
  }

  /** 按 (repoId, branchName, headOid) 设置或清除非快进拒推状态 */
  function setRepoNonFastForwardState(
    repoId: string,
    rejected: boolean,
    detail: string | null = null,
    sourceContext?: { branchName?: string | null; headOid?: string | null },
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
    nffNoticeByRepoId = {
      ...nffNoticeByRepoId,
      [repoId]: {
        repoId,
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
      },
    };
  }

  /** 读取当前快照绑定的有效非快进拒推提示（Pull 成功、切分支或切仓时自动失效） */
  function getActiveNffEntry(snapshot?: RepoSnapshot | null): RepoNonFastForwardNotice | null {
    const snap = snapshot === undefined ? repoStore.snapshot : snapshot;
    if (snap === null) {
      return null;
    }
    const entry = nffNoticeByRepoId[snap.repoId];
    if (!entry || !entry.rejected) {
      return null;
    }
    if (entry.branchName !== (snap.headBranch ?? null)) {
      return null;
    }
    if (entry.headOid !== null && snap.headOid !== null && entry.headOid !== snap.headOid) {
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
    isRepoNeedsRecovery,
    getRecoveryReason,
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
    clearRepoNeedsRecovery,
    getPullStrategy,
    setPullStrategy,
    setRepoNonFastForwardState,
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
