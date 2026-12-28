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
import type { RepoOperationState } from './repo-operation-state.svelte';
import { shouldAcceptTransactionalRefs } from './ref-tree';
import type { ExternalOpenWindowRegistry } from './window-registry';

/** 手动刷新一次性 reloadToken 绑定 */
export interface PendingManualRefresh {
  repoId: string;
  generation: number;
  reloadToken: string;
}

/** 仓库快照重扫的结构化返回结果：显式标明本次快照是否真正被 repoStore.applySnapshot() 接纳（P2-01） */
export interface RepoSnapshotRescanResult {
  snapshot: RepoSnapshot;
  applied: boolean;
  staleSession: boolean;
}

type RescanSnapshotFn = (
  repoId: string,
  options?: { skipRefsReload?: boolean },
) => Promise<RepoSnapshot>;

type RescanSnapshotWithStatusFn = (
  repoId: string,
  options?: { skipRefsReload?: boolean },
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

/** 创建仓库快照与事务落库控制器 */
export function createRepoSnapshotController(deps: RepoSnapshotControllerDeps) {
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

    const reloadToken =
      !hasRefreshFailure &&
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
      deps.acceptTransactionalRefs(refs);
      void draftStore.syncRepoRefs(refs).catch(() => {});
      if (deps.repoOperationState.isRepoNeedsRecovery(targetRepoId)) {
        deps.repoOperationState.clearRepoNeedsRecovery(targetRepoId);
      }
    }

    if (params.invalidateHistory !== false) {
      deps.bumpHistoryRefreshSeq();
    }

    return { snapshotApplied: true, refsApplied: refsAcceptable };
  }

  /** 应用经 Toolbar 或外部刷新返回的仓库快照（5.3 节防跨窗错配兜底 + 跨仓切换递增代数 + 同仓 reloadToken 保护） */
  function handleIncomingSnapshot(
    nextSnap: RepoSnapshot,
    options?: { verifiedCurrentWindowOwner?: boolean },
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
    const pending = deps.getPendingManualRefresh();
    if (
      pending !== null &&
      pending.repoId === nextSnap.repoId &&
      pending.generation === gen
    ) {
      reloadToken = pending.reloadToken;
      deps.setPendingManualRefresh(null);
    }
    if (repoStore.applySnapshot(nextSnap, { generation: gen, reloadToken })) {
      deps.syncStoresAfterSnapshotApplied(nextSnap, false);
    }
  }

  /** 手动刷新当前仓库快照（经 Activity 记录任务、通过 reloadToken 与刷新尝试序号保护并定向刷新历史与引用树） */
  async function handleRefreshRepo(repoId: string): Promise<RepoSnapshot | undefined> {
    const gen = repoStore.selectionGeneration;
    const reloadToken = repoStore.issueReloadToken(repoId);
    deps.setPendingManualRefresh({ repoId, generation: gen, reloadToken });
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
      deps.activityController.completeTask(task.taskId, {
        message: `刷新完成 (state v${refreshed.stateVersion})`,
      });
      if (deps.isSameActiveRepoSession(repoId, gen)) {
        deps.bumpHistoryRefreshSeq();
        const wasRecovering = deps.repoOperationState.isRepoNeedsRecovery(repoId);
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
      throw normalized;
    }
  }

  /** 为补偿刷新提供显式返回 repoStore.applySnapshot() 真实接纳结果的快照重扫入口（P2-01） */
  async function rescanRepoSnapshotWithStatus(
    repoId: string,
    options?: { skipRefsReload?: boolean },
  ): Promise<RepoSnapshotRescanResult> {
    const capturedGen = repoStore.selectionGeneration;
    const reloadToken = repoStore.issueReloadToken(repoId);
    const refreshed = await deps.invokeRefreshRepoSnapshot(repoId);
    if (!deps.isSameActiveRepoSession(repoId, capturedGen)) {
      return {
        snapshot: refreshed,
        applied: false,
        staleSession: true,
      };
    }
    const applied = repoStore.applySnapshot(refreshed, {
      generation: capturedGen,
      reloadToken,
    });
    if (applied) {
      deps.syncStoresAfterSnapshotApplied(refreshed, false, {
        skipRefsReload: options?.skipRefsReload,
      });
    }
    return {
      snapshot: refreshed,
      applied,
      staleSession: false,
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
    handleIncomingSnapshot,
    handleRefreshRepo,
    rescanRepoSnapshot,
    rescanRepoSnapshotWithStatus,
    recoverSnapshotForRepo,
  };
}
