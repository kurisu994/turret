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
import type { SyncFeedbackDismissContext } from '../components/toolbar/Sync.types';
import type { ActivityController } from './activity-types';
import { generateUniqueOperationId } from './operation-id';
import {
  classifySyncOperationOutcome,
  createIdleSyncActivityState,
  isSnapshotWithUnresolvedConflicts,
  tagSyncErrorIdentity,
  type SyncOperationKind,
} from './sync-outcome';
import {
  resolveSyncPreflight,
  type SyncOperationOptions,
} from './sync-preflight';
import { createSyncOperationChannel } from './sync-stream-channel';
import type { RepoOperationState } from './repo-operation-state.svelte';
import type { ShellNoticeInput } from './branch-operation-feedback';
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
  setNotice: (notice: ShellNoticeInput) => void;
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
    options?: {
      expectedGeneration?: number | null;
    },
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
      selectionGeneration: capturedGen,
      title: titleMap[kind],
      operationType: `sync_${kind}`,
      cancellable: true,
      backendCancellable: true,
      phase: initialPhaseMap[kind],
      onCancel: async () => {
        // 严格校验当前活跃仓库与发起时的选择代次，禁止跨仓或 A→B→A 回切后通过 Activity 取消旧代次同步任务
        if (!isSameActiveRepoSession(targetRepoId, capturedGen)) {
          throw {
            code: 'StaleState',
            message: '当前仓库会话或选择代次已变更，已阻止取消旧代次同步操作。',
            retryable: false,
            details: {
              reason: 'stale_selection_generation',
              repoId: targetRepoId,
              operationId,
            },
          } satisfies CommandError;
        }
        const accepted = await cancelActiveSyncOperation(operationId, targetRepoId, {
          expectedGeneration: capturedGen,
        });
        if (!accepted) {
          if (!isSameActiveRepoSession(targetRepoId, capturedGen)) {
            throw {
              code: 'StaleState',
              message: '当前仓库会话或选择代次已变更，已阻止取消旧代次同步操作。',
              retryable: false,
              details: {
                reason: 'stale_selection_generation',
                repoId: targetRepoId,
                operationId,
              },
            } satisfies CommandError;
          }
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
      lastOperationId: operationId,
      repoId: targetRepoId,
      selectionGeneration: capturedGen,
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
      lastErrorToken: null,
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

      // R2-P1-03 & C-R1-P1-15 & R4-P2-01/02：先裁定业务终态（非快进拒推 / 本次同步冲突 / 成功），再叠加刷新失败告警
      const outcome = classifySyncOperationOutcome({
        kind,
        title: titleMap[kind],
        response,
        safeRefreshError,
      });

      const sameSessionAfterResponse = isSameActiveRepoSession(
        targetRepoId,
        capturedGen,
      );

      // R3-P2-06：在应用快照与处理终态前检查响应快照版本是否已严格落后于当前已确认版本水位
      // （例如仓库先收到 v12 干净快照、后收到旧 Pull 的 v10 Merging 冲突响应），过期结果绝不重新激活冲突、发冲突通知或切视图。
      const currentStoreSnap =
        repoStore.snapshot !== null && repoStore.snapshot.repoId === targetRepoId
          ? repoStore.snapshot
          : null;
      const isOlderThanStore =
        currentStoreSnap !== null &&
        (response.snapshot.stateVersion < currentStoreSnap.stateVersion ||
          (response.snapshot.stateVersion === currentStoreSnap.stateVersion &&
            response.snapshot.indexVersion < currentStoreSnap.indexVersion));
      const isOlderThanActivity =
        activityController.isRepoSnapshotStale?.(response.snapshot) === true;
      const isStaleResponseSnapshot = isOlderThanStore || isOlderThanActivity;

      const resolvedConflictOpKind =
        response.snapshot.operationKind !== 'None'
          ? response.snapshot.operationKind
          : kind === 'pull'
            ? effectivePullStrategy === 'rebase'
              ? 'Rebasing'
              : 'Merging'
            : null;

      // P2-03：仅当非过期响应且 Pull 成功时清除该仓的非快进拒推标记
      if (
        !isStaleResponseSnapshot &&
        kind === 'pull' &&
        outcome.businessOutcome === 'success'
      ) {
        repoOperationState.setRepoNonFastForwardState(targetRepoId, false);
      }

      const displayRefreshError =
        outcome.safeRefreshErrorDisplay ?? safeRefreshError;

      // C-R1-P1-09 & R3-P2-06：在 await 返回后实时重验当前活跃仓、代次与快照单调版本，
      // 切仓或过期旧响应绝不接管新仓视图、改写通知或重新激活冲突；
      let confirmedConflictSnapshotAfterRescan:
        | import('$lib/ipc').RepoSnapshot
        | null = null;
      let rescanConfirmedFailed = false;

      if (sameSessionAfterResponse) {
        // R2-P1-06 & C-R1-P1-14：快照与引用树作为同一事务结果消费，刷新失败占位树绝不覆盖有效引用
        const applied = applyTransactionalRepoAndRefs({
          targetRepoId,
          capturedGen,
          snapshot: response.snapshot,
          refs: response.refs,
          refreshFailed: hasRefreshFailure,
          invalidateHistory: true,
        });
        if (applied.snapshotApplied) {
          activityController.syncRepoSnapshot?.(response.snapshot, {
            setActive: true,
          });
        }

        if (!isStaleResponseSnapshot) {
          // 同步正常返回非过期终态后清理历史同步错误，防止底栏与横幅残留旧错
          repoStore.clearErrorForSource(targetRepoId, 'sync');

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
            deps.setNotice(outcome.notice);
            activityController.appendOutput(task.taskId, {
              stream: 'stderr',
              text: outcome.noticeText,
            });
          } else if (outcome.shouldSwitchToWorkingCopy) {
            // C-R1-P1-15 & R3-P2-01：先切回 Working Copy，再透传结构化通知对象，避免主壳由自然语言误判冲突
            switchToWorkingCopyView();
            deps.setNotice(outcome.notice);
            activityController.appendOutput(task.taskId, {
              stream: 'stderr',
              text: outcome.noticeText,
            });
          } else {
            deps.setNotice(outcome.notice);
          }

          if (hasRefreshFailure) {
            activityController.appendOutput(task.taskId, {
              stream: 'stderr',
              text:
                displayRefreshError !== null
                  ? `写后状态刷新失败（${displayRefreshError}），正在尝试补偿刷新。`
                  : '写后状态刷新失败，正在尝试补偿刷新。',
            });
            if (outcome.needsPostWriteRescanConfirmation === true) {
              // R4-P2-02：整合未完成且写后重扫失败导致状态未知时，等待补偿重扫结果再决定终态，严禁直接落入 completeTask(exitCode: 0)
              try {
                const rescanned = await rescanRepoSnapshot(targetRepoId);
                activityController.syncRepoSnapshot?.(rescanned, {
                  setActive: isSameActiveRepoSession(targetRepoId, capturedGen),
                });
                if (isSnapshotWithUnresolvedConflicts(rescanned)) {
                  confirmedConflictSnapshotAfterRescan = rescanned;
                }
              } catch {
                rescanConfirmedFailed = true;
                activityController.appendOutput(task.taskId, {
                  stream: 'stderr',
                  text: '补偿扫描仓库状态再次失败，无法确认整合状态，请手动刷新核对。',
                });
              }
              if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
                void loadRefsForActiveRepo(targetRepoId, capturedGen, {
                  invalidateHistoryOnRefChange: true,
                });
              }
            } else {
              void rescanRepoSnapshot(targetRepoId).catch(() => {});
              void loadRefsForActiveRepo(targetRepoId, capturedGen, {
                invalidateHistoryOnRefChange: true,
              });
            }
          }
        }
      } else {
        activityController.syncRepoSnapshot?.(response.snapshot, {
          setActive: false,
        });
      }

      if (confirmedConflictSnapshotAfterRescan !== null) {
        const rescanConflictCount = Math.max(
          confirmedConflictSnapshotAfterRescan.conflictCount,
          confirmedConflictSnapshotAfterRescan.conflictedPaths.length,
        );
        const conflictMsg =
          rescanConflictCount > 0
            ? `${titleMap[kind]} 补偿扫描确认存在 ${rescanConflictCount} 处未解决冲突，已交由状态横幅接管。`
            : `${titleMap[kind]} 补偿扫描确认存在未解决冲突，已交由状态横幅接管。`;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          switchToWorkingCopyView();
          deps.setNotice({
            level: 'warning',
            category: 'conflict',
            title: null,
            message: conflictMsg,
            nextStep: null,
            errorCode: 'RepoConflict',
          });
        }
        const conflictErr: CommandError = {
          code: 'RepoConflict',
          message: conflictMsg,
          retryable: false,
          details: {
            reason:
              confirmedConflictSnapshotAfterRescan.operationKind === 'Rebasing'
                ? 'rebase_conflict'
                : 'merge_conflict',
            refreshFailed: hasRefreshFailure,
            operationKind: confirmedConflictSnapshotAfterRescan.operationKind,
            conflictCount: rescanConflictCount,
            conflictedPaths: confirmedConflictSnapshotAfterRescan.conflictedPaths,
          },
        };
        activityController.markConflict(task.taskId, conflictErr, {
          snapshotStateVersion: confirmedConflictSnapshotAfterRescan.stateVersion,
          snapshotIndexVersion: confirmedConflictSnapshotAfterRescan.indexVersion,
          operationKind:
            confirmedConflictSnapshotAfterRescan.operationKind !== 'None'
              ? confirmedConflictSnapshotAfterRescan.operationKind
              : resolvedConflictOpKind,
          stale: false,
        });
      } else if (outcome.businessOutcome === 'conflict') {
        const conflictErr: CommandError = {
          code: 'RepoConflict',
          message: outcome.activityMessage,
          retryable: false,
          details: {
            reason:
              resolvedConflictOpKind === 'Rebasing'
                ? 'rebase_conflict'
                : 'merge_conflict',
            refreshFailed: hasRefreshFailure,
            operationKind: response.snapshot.operationKind,
            conflictCount: Math.max(
              response.snapshot.conflictCount,
              response.snapshot.conflictedPaths.length,
            ),
            conflictedPaths: response.snapshot.conflictedPaths,
          },
        };
        activityController.markConflict(task.taskId, conflictErr, {
          snapshotStateVersion: response.snapshot.stateVersion,
          snapshotIndexVersion: response.snapshot.indexVersion,
          operationKind: resolvedConflictOpKind,
          stale: isStaleResponseSnapshot,
        });
      } else if (
        outcome.markActivityAsFailed ||
        outcome.needsPostWriteRescanConfirmation === true ||
        rescanConfirmedFailed
      ) {
        const failMessage = rescanConfirmedFailed
          ? `${titleMap[kind]} 整合未完成且补偿状态扫描再次失败，请手动刷新确认仓库状态`
          : outcome.activityMessage;
        const failErr: CommandError = {
          code: 'GitCliFailed',
          message: failMessage,
          retryable: rescanConfirmedFailed,
          details: {
            reason: rescanConfirmedFailed
              ? 'post_write_rescan_failed'
              : outcome.businessOutcome,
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
        prev.operationId === operationId
          ? {
              ...createIdleSyncActivityState(),
              lastOperationId: operationId,
              repoId: targetRepoId,
              selectionGeneration: capturedGen,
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
            deps.setNotice({
              level: 'warning',
              category: 'cancelled',
              title: null,
              message: `${titleMap[kind]} 已取消。`,
              nextStep: null,
              errorCode: 'Cancelled',
            });
          }
        }
        activityController.markCancelled(task.taskId, {
          message: `${titleMap[kind]} 已取消`,
          stateVersion: rescannedVersion,
        });
        repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
          prev.operationId === operationId
            ? {
                ...createIdleSyncActivityState(),
                lastOperationId: operationId,
                repoId: targetRepoId,
                selectionGeneration: capturedGen,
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

      // 为本次失败生成独立前端错误实例令牌并登记 WeakMap，确保同 code+message 且无后端 operationId 时可精确区分身份
      const errorToken = nextOperationId(`sync-err-${kind}`);
      tagSyncErrorIdentity(normalized, {
        repoId: targetRepoId,
        selectionGeneration: capturedGen,
        operationId,
        errorToken,
        kind,
      });

      const sameSessionOnError = isSameActiveRepoSession(targetRepoId, capturedGen);
      if (sameSessionOnError) {
        repoStore.setError(normalized, {
          repoId: targetRepoId,
          source: 'sync',
          operationId,
          errorToken,
        });
        deps.setNotice({
          level: 'error',
          category: 'error',
          title: null,
          message: isExitUnconfirmed
            ? `${titleMap[kind]} 进程树退出尚未确认 [${normalized.code}]：${normalized.message}`
            : `${titleMap[kind]} 失败 [${normalized.code}]：${normalized.message}`,
          nextStep: null,
          errorCode: normalized.code,
        });
      }
      activityController.failTask(task.taskId, normalized);
      // 仅当仍处于发起时的同一仓库与同一选择代次时才写入当前会话可见的 syncActivity.lastError；
      // 跨仓或 A→B→A 换代次后只收口旧在途态，绝不把旧代次错误写入新代次底栏或外置反馈区。
      repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
        prev.operationId === operationId
          ? sameSessionOnError
            ? {
                ...createIdleSyncActivityState(),
                lastOperationId: operationId,
                repoId: targetRepoId,
                selectionGeneration: capturedGen,
                kind,
                lastError: normalized,
                lastErrorToken: errorToken,
              }
            : {
                ...createIdleSyncActivityState(),
                lastOperationId: operationId,
                repoId: targetRepoId,
                selectionGeneration: capturedGen,
                kind,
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

  /** 读取非空字符串标识，空串与空白统一归一为 null */
  function normalizeIdentityToken(value: string | null | undefined): string | null {
    if (typeof value !== 'string') {
      return null;
    }
    const trimmed = value.trim();
    return trimmed.length > 0 ? trimmed : null;
  }

  /**
   * 严格判定两个 CommandError 是否属于同一错误实例（绝不依赖相同 code+message 且均无 operationId 推定同一操作）：
   * - 首选前端错误实例令牌 errorToken 精确匹配；
   * - 次选前端或后端明确携带的非空 operationId 精确匹配；
   * - 无任何令牌与操作 ID 时，仅接受严格对象引用一致（actual === expected），无法确认归属一律返回 false。
   */
  function matchesDismissTargetError(params: {
    actual: CommandError | null | undefined;
    actualRaw?: CommandError | null;
    actualErrorToken?: string | null;
    actualOperationId?: string | null;
    expected: CommandError | null | undefined;
    expectedErrorToken?: string | null;
    expectedOperationId?: string | null;
  }): boolean {
    const { actual, actualRaw = null, expected } = params;
    if (actual === null || actual === undefined) {
      return false;
    }

    const actualErrToken = normalizeIdentityToken(params.actualErrorToken);
    const expectedErrToken = normalizeIdentityToken(params.expectedErrorToken);
    if (actualErrToken !== null || expectedErrToken !== null) {
      return actualErrToken !== null && actualErrToken === expectedErrToken;
    }

    const actualOpId =
      normalizeIdentityToken(params.actualOperationId) ??
      normalizeIdentityToken(actual.operationId);
    const expectedOpId =
      normalizeIdentityToken(params.expectedOperationId) ??
      normalizeIdentityToken(expected?.operationId);
    if (actualOpId !== null || expectedOpId !== null) {
      if (actualOpId === null || actualOpId !== expectedOpId) {
        return false;
      }
      if (expected === null || expected === undefined) {
        return true;
      }
      if (actual === expected || (actualRaw !== null && actualRaw === expected)) {
        return true;
      }
      const safeActual = sanitizeToolbarError(actual);
      const safeExpected = sanitizeToolbarError(expected);
      return (
        safeActual.code === safeExpected.code &&
        safeActual.message === safeExpected.message
      );
    }

    // 双方均缺少前端错误令牌与非空操作 ID 时，只认严格对象引用一致，严禁凭相同 code+message 猜测归属
    return (
      expected !== null &&
      expected !== undefined &&
      (actual === expected || (actualRaw !== null && actualRaw === expected))
    );
  }

  /**
   * 关闭当前仓库的同步错误或非快进拒推横幅（R2-P1-01 / r2c）：
   * - 传入归属上下文时严格核对 repoId、selectionGeneration、通道（sync / push / push_nff）、
   *   前端错误实例令牌 errorToken 与操作 ID，拒绝任何旧仓库、旧选择代次、旧操作或归属不明的清理请求，
   *   绝不误清当前活跃仓库自身的 repoStore.lastError。
   */
  function handleDismissSyncError(context?: SyncFeedbackDismissContext): void {
    const activeRepoId = repoStore.activeRepoId;
    if (activeRepoId === null) {
      return;
    }
    const activeGen = repoStore.selectionGeneration;
    if (context !== undefined) {
      if (
        context.repoId === null ||
        context.repoId !== activeRepoId ||
        context.selectionGeneration !== activeGen
      ) {
        return;
      }
      if (context.channel === 'push_nff') {
        repoOperationState.setRepoNonFastForwardState(activeRepoId, false);
        return;
      }

      const storedSync = repoOperationState.getStoredSyncActivity(activeRepoId);
      const storedGen = storedSync?.selectionGeneration;
      const storedGenerationMatches =
        storedGen === undefined || storedGen === null || storedGen === activeGen;
      const channelMatchesStoredKind =
        storedSync !== undefined &&
        storedGenerationMatches &&
        (context.channel === 'push'
          ? storedSync.kind === 'push' || storedSync.kind === null
          : storedSync.kind === 'fetch' ||
            storedSync.kind === 'pull' ||
            storedSync.kind === null);

      const storedOpId =
        storedSync?.operationId ?? storedSync?.lastOperationId ?? null;
      const storedRawError = repoOperationState.getRawSyncLastError(activeRepoId);
      const matchesStoredError =
        channelMatchesStoredKind &&
        storedSync.lastError !== null &&
        matchesDismissTargetError({
          actual: storedSync.lastError,
          actualRaw: storedRawError,
          actualErrorToken: storedSync.lastErrorToken ?? null,
          actualOperationId: storedOpId,
          expected: context.error,
          expectedErrorToken: context.errorToken ?? null,
          expectedOperationId: context.operationId ?? null,
        });

      if (matchesStoredError) {
        repoOperationState.updateRepoSyncActivity(activeRepoId, (prev) =>
          prev.lastError !== null &&
          matchesDismissTargetError({
            actual: prev.lastError,
            actualRaw: storedRawError,
            actualErrorToken: prev.lastErrorToken ?? null,
            actualOperationId: prev.operationId ?? prev.lastOperationId ?? null,
            expected: context.error,
            expectedErrorToken: context.errorToken ?? null,
            expectedOperationId: context.operationId ?? null,
          })
            ? { ...prev, lastError: null, lastErrorToken: null }
            : prev,
        );
      }

      const currentRepoError = repoStore.lastError;
      const attr = repoStore.lastErrorAttribution;
      const repoErrorBelongsToCurrentSync =
        currentRepoError !== null &&
        attr !== null &&
        attr.repoId === activeRepoId &&
        attr.source === 'sync';
      const matchesRepoError =
        channelMatchesStoredKind &&
        repoErrorBelongsToCurrentSync &&
        matchesDismissTargetError({
          actual: currentRepoError,
          actualRaw: attr.rawError ?? null,
          actualErrorToken: attr.errorToken ?? null,
          actualOperationId: attr.operationId ?? null,
          expected: context.error,
          expectedErrorToken: context.errorToken ?? null,
          expectedOperationId: context.operationId ?? null,
        });

      if (matchesRepoError) {
        repoStore.clearErrorForSource(activeRepoId, 'sync');
      }
      return;
    }

    // 兼容无上下文的既有调用路径：仅清理当前活跃仓库归属 sync 的错误与非快进状态
    repoStore.clearErrorForSource(activeRepoId, 'sync');
    repoOperationState.setRepoNonFastForwardState(activeRepoId, false);
    repoOperationState.updateRepoSyncActivity(activeRepoId, (prev) => ({
      ...prev,
      lastError: null,
      lastErrorToken: null,
    }));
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
