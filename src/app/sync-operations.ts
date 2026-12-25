import {
  normalizeCommandError,
  repoFetch,
  repoPull,
  repoPush,
  type CommandError,
  type OperationIpcChannel,
  type PullStrategy,
  type RefTreeSnapshot,
  type SyncOperationResponse,
  type SyncStreamFrame,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import type { ActivityController } from './activity-types';
import { generateUniqueOperationId } from './operation-id';
import {
  classifySyncOperationOutcome,
  createIdleSyncActivityState,
  type SyncOperationKind,
} from './sync-outcome';
import {
  resolveSyncPreflight,
  type SyncOperationOptions,
} from './sync-preflight';
import { createSyncOperationChannel } from './sync-stream-channel';
import type { RepoOperationState } from './repo-operation-state.svelte';
import type {
  LoadRefsOptions,
  TransactionalApplyParams,
} from './branch-operation-support';

/** 同步操作控制器显式依赖 */
export interface SyncOperationDeps {
  activityController: ActivityController;
  sanitizeToolbarError: (error: CommandError) => CommandError;
  redactActivityText: (text: string) => string;
  isSameActiveRepoSession: (repoId: string, capturedGen: number) => boolean;
  isAnyOperationBusy: () => boolean;
  getActiveRepoRefs: () => RefTreeSnapshot | null;
  getActivePullStrategy: () => PullStrategy;
  repoOperationState: RepoOperationState;
  setNotice: (notice: string | null) => void;
  switchToWorkingCopyView: () => void;
  loadRefsForActiveRepo: (
    repoId: string,
    expectedGen: number,
    options?: LoadRefsOptions,
  ) => Promise<RefTreeSnapshot | null>;
  rescanRepoSnapshot: (repoId: string) => Promise<import('$lib/ipc').RepoSnapshot>;
  applyTransactionalRepoAndRefs: (
    params: TransactionalApplyParams,
  ) => { snapshotApplied: boolean; refsApplied: boolean };
  cancelActiveSyncOperation: (
    requestedOperationId?: string | null,
    explicitRepoId?: string | null,
  ) => Promise<boolean>;
}

function nextOperationId(prefix: string): string {
  return generateUniqueOperationId(prefix);
}

/** 创建远端同步统一执行控制器 */
export function createSyncOperations(deps: SyncOperationDeps) {
  const {
    activityController,
    sanitizeToolbarError,
    redactActivityText,
    isSameActiveRepoSession,
    switchToWorkingCopyView,
    loadRefsForActiveRepo,
    rescanRepoSnapshot,
    applyTransactionalRepoAndRefs,
    cancelActiveSyncOperation,
    repoOperationState,
  } = deps;

  /**
   * 生产远程同步统一执行入口（11B/11C R2 收口：P0-03 / P1-01 / P1-08 / P1-09 / P1-13 / P1-14 / P1-15 / P2-02 / P2-03 / P2-04）：
   * - 普通 Fetch 严格默认 `prune: false`（遵循用户 Git 配置）；
   * - 普通 Pull 保留 `remoteName: null, branchName: null` 无参上游解析，完整尊重异名跟踪分支；
   * - 普通 Push 未经用户明确选定远端时传 `remoteName: null`，与菜单 Push 完全一致；Detached HEAD 提前拦截并给出说明；
   * - Push/Publish 写前再次核验当前快照与 refs 一致性，不一致时禁止推导 `publish: true`；
   * - 忙碌状态按 `repoId` 隔离，每一次 `await` 恢复后重验仓库与代次，切仓迟到结果绝不污染新仓；
   * - 冲突接管严格先 `switchToWorkingCopyView()` 再设置 `activeShellNotice`，避免清空通知。
   */
  async function executeSyncOperation(
    kind: SyncOperationKind,
    options?: SyncOperationOptions,
  ): Promise<SyncOperationResponse | null> {
    const snap = repoStore.snapshot;
    if (!snap || repoOperationState.isRepoBusyNow(snap.repoId) || deps.isAnyOperationBusy()) {
      return null;
    }

    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const preflight = resolveSyncPreflight(
      kind,
      snap,
      options,
      deps,
      targetRepoId,
      capturedGen,
    );
    if (preflight === null) {
      return null;
    }
    const { shouldPublish, shouldSetUpstream, effectivePullStrategy } = preflight;

    const operationId = nextOperationId(`sync-${kind}`);

    const titleMap: Record<SyncOperationKind, string> = {
      fetch: 'Git Fetch',
      pull:
        effectivePullStrategy === 'rebase'
          ? 'Git Pull (Rebase)'
          : 'Git Pull (Merge)',
      push: shouldPublish ? 'Git Push (Publish)' : 'Git Push',
    };
    const initialPhaseMap: Record<SyncOperationKind, string> = {
      fetch: 'Fetching',
      pull: 'Pulling',
      push: 'Pushing',
    };

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: titleMap[kind],
      operationType: `sync_${kind}`,
      cancellable: true,
      backendCancellable: true,
      phase: initialPhaseMap[kind],
      onCancel: async () => {
        const accepted = await cancelActiveSyncOperation(operationId, targetRepoId);
        if (!accepted) {
          const latestErr = repoOperationState.getStoredSyncActivity(targetRepoId)?.lastError;
          if (latestErr !== null && latestErr !== undefined) {
            throw latestErr;
          }
          throw {
            code: 'Internal',
            message: '取消远端同步请求未能生效，请重试。',
            retryable: true,
            details: null,
          } satisfies CommandError;
        }
      },
      select: true,
    });

    // 启动新一轮同步时清理同仓残留的同步错误，避免旧错误干扰本次执行与状态展示
    repoStore.clearErrorForSource(targetRepoId, 'sync');
    repoOperationState.setSyncTaskBinding(targetRepoId, {
      operationId,
      taskId: task.taskId,
    });
    repoOperationState.updateRepoSyncActivity(targetRepoId, () => ({
      active: true,
      operationId,
      repoId: targetRepoId,
      kind,
      phase: initialPhaseMap[kind],
      percent: null,
      message: null,
      authWaiting: false,
      authPromptHint: null,
      cancelling: false,
      refreshFailed: false,
      refreshError: null,
      lastError: null,
      lastNotice: null,
    }));

    if (kind === 'push' || kind === 'pull') {
      repoOperationState.setRepoNonFastForwardState(targetRepoId, false);
    }

    let channel: OperationIpcChannel<SyncStreamFrame> | null = null;
    repoOperationState.setInFlightSyncOp(targetRepoId, operationId);
    try {
      // R2-P2-01：将事件通道初始化与清理绑定纳入同一 try/catch/finally，避免通道初始化抛错残留永久忙碌态
      channel = await createSyncOperationChannel(
        {
          activityController,
          repoOperationState,
          sanitizeToolbarError,
          redactActivityText,
        },
        {
          operationId,
          targetRepoId,
          taskId: task.taskId,
        },
      );
      repoOperationState.setSyncChannel(targetRepoId, { operationId, channel });
      const boundChannel = channel;
      activityController.bindTaskCleanup(task.taskId, () => {
        boundChannel.close();
      });

      let response: SyncOperationResponse;
      if (kind === 'fetch') {
        response = await repoFetch(
          {
            repoId: targetRepoId,
            remoteName: options?.remoteName ?? null,
            // R2-P0-01：普通 Fetch 严禁默认强制 prune: true，遵循用户 Git 配置
            prune: options?.prune === true,
            authMode: 'foregroundInteractive',
            operationId,
            expectedStateVersion: snap.stateVersion,
          },
          channel,
        );
      } else if (kind === 'pull') {
        response = await repoPull(
          {
            repoId: targetRepoId,
            // C-R1-P1-01：普通 Pull 保留无参上游解析，仅用户显式选定目标时才传远端与分支名
            remoteName: options?.remoteName ?? null,
            branchName: options?.branchName ?? null,
            strategy: effectivePullStrategy,
            authMode: 'foregroundInteractive',
            operationId,
            expectedStateVersion: snap.stateVersion,
          },
          channel,
        );
      } else {
        // C-R1-P0-03：普通 Push 未经用户显式选定远端时必须传 remoteName: null，交由后端按 pushRemote/pushDefault/remote 解析
        const effectivePushRemote =
          options?.explicitRemote === true ? (options.remoteName ?? null) : null;
        response = await repoPush(
          {
            repoId: targetRepoId,
            remoteName: effectivePushRemote,
            branchName: shouldPublish
              ? (options?.branchName ?? snap.headBranch)
              : (options?.branchName ?? null),
            setUpstream: shouldSetUpstream,
            publish: shouldPublish,
            authMode: 'foregroundInteractive',
            operationId,
            expectedStateVersion: snap.stateVersion,
          },
          channel,
        );
      }

      const safeDiagnostic = redactActivityText(response.diagnosticOutput ?? '').trim();
      if (safeDiagnostic.length > 0) {
        activityController.appendOutput(task.taskId, {
          stream: 'stdout',
          text: safeDiagnostic,
        });
      }

      const hasRefreshFailure = response.refreshFailed === true;
      const safeRefreshError =
        typeof response.refreshError === 'string' && response.refreshError.trim().length > 0
          ? redactActivityText(response.refreshError.trim())
          : null;

      // R2-P1-03 & C-R1-P1-15：先裁定业务终态（非快进拒推 / 本次同步冲突 / 成功），再叠加刷新失败告警
      const outcome = classifySyncOperationOutcome({
        kind,
        title: titleMap[kind],
        response,
        safeRefreshError,
      });

      // P2-03：Pull 成功时立即清除该仓的非快进拒推标记
      if (kind === 'pull' && outcome.businessOutcome === 'success') {
        repoOperationState.setRepoNonFastForwardState(targetRepoId, false);
      }

      // C-R1-P1-09：在 await 返回后实时重验当前活跃仓与代次，切仓后迟到结果绝不接管新仓视图或写通知
      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        // 同步正常返回终态（成功/冲突/非快进）后清理历史同步错误，防止底栏与横幅残留旧错
        repoStore.clearErrorForSource(targetRepoId, 'sync');
        // R2-P1-06 & C-R1-P1-14：快照与引用树作为同一事务结果消费，刷新失败占位树绝不覆盖有效引用
        applyTransactionalRepoAndRefs({
          targetRepoId,
          capturedGen,
          snapshot: response.snapshot,
          refs: response.refs,
          refreshFailed: hasRefreshFailure,
          invalidateHistory: true,
        });

        if (outcome.businessOutcome === 'rejected_non_fast_forward') {
          repoOperationState.setRepoNonFastForwardState(
            targetRepoId,
            true,
            safeDiagnostic.length > 0 ? safeDiagnostic : null,
            {
              branchName: response.snapshot.headBranch,
              headOid: response.snapshot.headOid,
            },
          );
          deps.setNotice(outcome.noticeText);
          activityController.appendOutput(task.taskId, {
            stream: 'stderr',
            text: outcome.noticeText,
          });
        } else if (outcome.shouldSwitchToWorkingCopy) {
          // C-R1-P1-15：Pull 产生冲突时必须先切回 Working Copy，再设置 activeShellNotice，避免切视图清空冲突通知
          switchToWorkingCopyView();
          deps.setNotice(outcome.noticeText);
          activityController.appendOutput(task.taskId, {
            stream: 'stderr',
            text: outcome.noticeText,
          });
        } else {
          deps.setNotice(outcome.noticeText);
        }

        if (hasRefreshFailure) {
          activityController.appendOutput(task.taskId, {
            stream: 'stderr',
            text:
              safeRefreshError !== null
                ? `写后状态刷新失败（${safeRefreshError}），正在尝试补偿刷新。`
                : '写后状态刷新失败，正在尝试补偿刷新。',
          });
          void rescanRepoSnapshot(targetRepoId).catch(() => {});
          void loadRefsForActiveRepo(targetRepoId, capturedGen, {
            invalidateHistoryOnRefChange: true,
          });
        }
      }

      if (outcome.markActivityAsFailed) {
        const failErr: CommandError = {
          code:
            outcome.businessOutcome === 'conflict'
              ? 'RepoConflict'
              : 'GitCliFailed',
          message: outcome.activityMessage,
          retryable: false,
          details: {
            reason: outcome.businessOutcome,
            refreshFailed: hasRefreshFailure,
          },
        };
        activityController.failTask(task.taskId, failErr);
      } else {
        activityController.completeTask(task.taskId, {
          message: outcome.activityMessage,
        });
      }

      repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
        prev.operationId === operationId || prev.operationId === null
          ? {
              ...createIdleSyncActivityState(),
              repoId: targetRepoId,
              kind,
              refreshFailed: hasRefreshFailure,
              refreshError: safeRefreshError,
              lastNotice: outcome.activityMessage,
            }
          : prev,
      );
      return response;
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));

      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 重扫失败不阻断已取消终态收口
          }
          // C-R1-P1-09：await rescanRepoSnapshot 恢复后再次校验仓库与代次，绝不向新仓写通知或触发加载
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            void loadRefsForActiveRepo(targetRepoId, capturedGen, {
              invalidateHistoryOnRefChange: true,
            });
            deps.setNotice(`${titleMap[kind]} 已取消。`);
          }
        }
        activityController.markCancelled(task.taskId, {
          message: `${titleMap[kind]} 已取消`,
          stateVersion: rescannedVersion,
        });
        repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
          prev.operationId === operationId || prev.operationId === null
            ? {
                ...createIdleSyncActivityState(),
                repoId: targetRepoId,
                kind,
                lastNotice: `${titleMap[kind]} 已取消`,
              }
            : prev,
        );
        return null;
      }

      // 识别 R1-P1-09 进程树退出未确认错误，绝不伪装成已取消或完成
      const isExitUnconfirmed =
        normalized.details !== null &&
        typeof normalized.details === 'object' &&
        Reflect.get(normalized.details, 'reason') === 'process_exit_unconfirmed';

      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.setError(normalized, {
          repoId: targetRepoId,
          source: 'sync',
        });
        deps.setNotice(
          isExitUnconfirmed
            ? `${titleMap[kind]} 进程树退出尚未确认 [${normalized.code}]：${normalized.message}`
            : `${titleMap[kind]} 失败 [${normalized.code}]：${normalized.message}`,
        );
      }
      activityController.failTask(task.taskId, normalized);
      repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
        prev.operationId === operationId || prev.operationId === null
          ? {
              ...createIdleSyncActivityState(),
              repoId: targetRepoId,
              kind,
              lastError: normalized,
            }
          : prev,
      );
      throw normalized;
    } finally {
      channel?.close();
      repoOperationState.deleteSyncChannel(targetRepoId, operationId);
      repoOperationState.deleteSyncTaskBinding(targetRepoId, operationId);
      repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
        prev.operationId === operationId
          ? {
              ...prev,
              active: false,
              operationId: null,
              cancelling: false,
              authWaiting: false,
              authPromptHint: null,
            }
          : prev,
      );
      repoOperationState.clearInFlightSyncOp(targetRepoId, operationId);
    }
  }

  /** 执行远端 Fetch（供工具栏 Sync 控件、原生菜单与快捷键同源调用；默认 prune: false，修复 R2-P0-01） */
  async function runSyncFetch(options?: {
    remoteName?: string | null;
    prune?: boolean;
  }): Promise<SyncOperationResponse | null> {
    return await executeSyncOperation('fetch', {
      remoteName: options?.remoteName ?? null,
      prune: options?.prune === true,
    });
  }

  /** 执行远端 Pull（供工具栏 Sync 控件、原生菜单与快捷键同源调用，默认保留无参上游解析并沿用当前仓库所选策略） */
  async function runSyncPull(options?: {
    remoteName?: string | null;
    branchName?: string | null;
    strategy?: PullStrategy;
  }): Promise<SyncOperationResponse | null> {
    return await executeSyncOperation('pull', {
      remoteName: options?.remoteName ?? null,
      branchName: options?.branchName ?? null,
      strategy: options?.strategy ?? deps.getActivePullStrategy(),
    });
  }

  /** 执行远端 Push / 显式 Publish（普通调用传 remoteName: null 且绝不自动升级为 Publish，修复 C-R1-P0-03 & P1-13） */
  async function runSyncPush(options?: {
    remoteName?: string | null;
    explicitRemote?: boolean;
    branchName?: string | null;
    setUpstream?: boolean;
    publish?: boolean;
  }): Promise<SyncOperationResponse | null> {
    return await executeSyncOperation('push', {
      remoteName: options?.explicitRemote === true ? (options.remoteName ?? null) : null,
      explicitRemote: options?.explicitRemote === true,
      branchName: options?.branchName ?? null,
      setUpstream: options?.setUpstream,
      publish: options?.publish === true,
    });
  }

  /** 切换当前仓库的 Pull 整合策略（按 repoId 独立持久化在内存中，切仓互不干扰） */
  function handlePullStrategyChange(strategy: PullStrategy): void {
    const repoId = repoStore.activeRepoId;
    if (repoId === null) {
      return;
    }
    repoOperationState.setPullStrategy(repoId, strategy);
  }

  /** 关闭当前仓库的同步错误或非快进拒推横幅（同步清理 repoStore 中归属 sync 的错误与 syncActivity.lastError） */
  function handleDismissSyncError(): void {
    const repoId = repoStore.activeRepoId;
    if (repoId !== null) {
      repoStore.clearErrorForSource(repoId, 'sync');
      repoOperationState.setRepoNonFastForwardState(repoId, false);
      repoOperationState.updateRepoSyncActivity(repoId, (prev) => ({
        ...prev,
        lastError: null,
      }));
    }
  }

  /** 非快进拒推提示内点击「先 Pull 整合」的快捷入口 */
  async function handleRequestPullAfterNff(): Promise<void> {
    const repoId = repoStore.activeRepoId;
    if (repoId !== null) {
      repoOperationState.setRepoNonFastForwardState(repoId, false);
    }
    await runSyncPull({ strategy: deps.getActivePullStrategy() }).catch(() => {});
  }


  return {
    executeSyncOperation,
    runSyncFetch,
    runSyncPull,
    runSyncPush,
    handlePullStrategyChange,
    handleDismissSyncError,
    handleRequestPullAfterNff,
  };
}
