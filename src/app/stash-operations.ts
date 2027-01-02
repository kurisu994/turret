// 主壳 Wave 3B Stash 串行写操作编排控制器（12B.4）：
// - 统一接管 Save / Apply / Pop / Drop 的按仓串行忙碌态、Activity 追踪、快照同步、Stash 列表刷新与冲突联动；
// - Pop 返回 dropError 或保留态不确定时明确发出中文告警，绝不误报完全成功；
// - 严格接入 Wave 2B 恢复锁原子配对：写后不确定或重扫失败时上锁直至合法手动刷新解锁。
import {
  normalizeCommandError,
  repoStashApply,
  repoStashDrop,
  repoStashPop,
  repoStashSave,
  type CommandError,
  type RepoSnapshot,
  type StashMutationResponse,
  type StashSaveResponse,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import {
  redactActivityText,
  redactCommandError,
} from '../components/toolbar/Activity.redact';
import type { ActivityController } from './activity-types';
import type { ShellNoticeInput } from './branch-operation-feedback';
import {
  createBusyOrModalBlockedError,
  createRecoveryBlockedError,
  inspectWave3ErrorRecovery,
} from './m12-wave3-recovery';
import { generateUniqueOperationId } from './operation-id';
import type { RepoOperationState } from './repo-operation-state.svelte';

/** Stash 保存写操作入参 */
export interface SaveStashInput {
  readonly repoId?: string;
  readonly message?: string | null;
  readonly includeUntracked?: boolean;
  readonly keepIndex?: boolean;
}

/** Stash Apply / Pop 写操作入参 */
export interface ApplyOrPopStashInput {
  readonly repoId?: string;
  readonly expectedStashOid: string;
  readonly refName?: string;
  readonly restoreIndex?: boolean;
}

/** Stash Drop 写操作入参（必须经显式二次确认弹窗后传入 confirmDrop: true） */
export interface DropStashInput {
  readonly repoId?: string;
  readonly expectedStashOid: string;
  readonly refName?: string;
  readonly confirmDrop: boolean;
}

/** Stash 写后原备份条目的明确三态语义（W3B-R1-P1-06） */
export type StashBackupStatus = 'preserved' | 'missing' | 'uncertain';

/** Stash Save 执行结果 */
export interface StashSaveExecutionResult {
  readonly response: StashSaveResponse;
  readonly snapshotApplied: boolean;
  readonly identityUncertain: boolean;
  /** 脱敏后的写后关键诊断警告（如 keepIndex 暂存区一致性核验失败或单条摘要缺失） */
  readonly diagnosticWarning: string | null;
  readonly hasDiagnosticWarning: boolean;
}

/** Stash Apply / Pop / Drop 统一执行结果 */
export interface StashMutationExecutionResult {
  readonly kind: 'apply' | 'pop' | 'drop';
  readonly response: StashMutationResponse;
  readonly snapshotApplied: boolean;
  readonly hasConflicts: boolean;
  /** 原 Stash 备份在写后的明确三态（已保留 / 已不存在 / 状态不确定） */
  readonly backupStatus: StashBackupStatus;
  /** 本次返回是否触发或要求恢复锁（覆盖顶层 preservationUncertain / dropStatus Uncertain / dropError 恢复信号） */
  readonly needsRecovery: boolean;
  /** Pop 自动删除失败/不确定或 Apply 备份缺失/不确定时为 true，绝不误报完全成功 */
  readonly hasDropWarning: boolean;
  readonly dropWarningMessage: string | null;
  /** 冲突提示正文（结合真实备份状态，绝不在不确定或缺失时谎称已安全保留） */
  readonly conflictMessage: string | null;
  /** 脱敏后的额外写后诊断提示（例如 Apply 未勾选 --index 时的第二父独有暂存提醒） */
  readonly diagnosticNotice: string | null;
}

/** Stash 写操作编排器显式依赖 */
export interface StashOperationsDeps {
  readonly activityController: ActivityController;
  readonly repoOperationState: RepoOperationState;
  readonly invokeCancelBackendOperation: (
    operationId: string,
    repoId: string | null,
  ) => Promise<void>;
  readonly isSameActiveRepoSession: (
    repoId: string,
    capturedGen: number,
  ) => boolean;
  readonly rescanRepoSnapshot: (repoId: string) => Promise<RepoSnapshot>;
  readonly syncStoresAfterSnapshotApplied: (
    nextSnap: RepoSnapshot,
    switchedRepo: boolean,
    options?: { skipRefsReload?: boolean },
  ) => void;
  /** 写操作完成后按原仓库与会话代次补发撤销摘要查询（防止先广播快照后入栈竞态，W1B-R1-P1-02） */
  readonly refreshUndoStateForSession?: (
    repoId: string,
    capturedGen: number,
  ) => void;
  readonly bumpStashRefreshSeq: () => void;
  readonly bumpHistoryRefreshSeq: () => void;
  readonly switchToWorkingCopyView: () => void;
  readonly setNotice: (notice: ShellNoticeInput) => void;
  readonly sanitizeToolbarError?: (error: CommandError) => CommandError;
  readonly nextOperationId?: (prefix: string) => string;
}

/** 脱敏并清洗 Stash 响应中的写后诊断文本 */
function sanitizeStashDiagnosticOutput(
  raw: string | null | undefined,
): string | null {
  if (typeof raw !== 'string') {
    return null;
  }
  const cleaned = redactActivityText(raw).trim();
  return cleaned.length > 0 ? cleaned : null;
}

/** 判断写后诊断是否提示存在仅保存在第二父中的 IndexOnly 独有暂存改动未恢复（W3B-R1-P1-07） */
function isIndexOnlyUnrestoredDiagnostic(text: string): boolean {
  return (
    text.includes('第二父') ||
    text.includes('IndexOnly') ||
    text.includes('独有暂存') ||
    text.includes('暂存区独有')
  );
}

/** 独立评估 Stash 写后备份三态（已保留 / 已不存在 / 状态不确定），绝不混同 Apply 与 Pop */
export function resolveStashBackupStatus(
  response: StashMutationResponse,
): StashBackupStatus {
  if (response.preservationUncertain || response.dropStatus === 'Uncertain') {
    return 'uncertain';
  }
  if (response.stashPreserved) {
    return 'preserved';
  }
  return 'missing';
}

/** 构造 Pop 自动删除失败或保留态不确定时的中文告警正文（仅用于 Pop） */
export function buildStashPopDropWarningMessage(
  response: StashMutationResponse,
  selectorLabel: string,
  sanitizeError: (error: CommandError) => CommandError,
): string | null {
  const backupStatus = resolveStashBackupStatus(response);
  const dropErr =
    response.dropError !== undefined && response.dropError !== null
      ? sanitizeError(response.dropError)
      : null;
  if (dropErr !== null) {
    const preservationHint =
      backupStatus === 'uncertain'
        ? '原 Stash 保留状态不确定，已锁定写入口，请先刷新恢复并核实 Stash 列表。'
        : backupStatus === 'preserved'
          ? `原 Stash（${selectorLabel}）仍保留在列表中，未被删除。`
          : `原 Stash（${selectorLabel}）当前已不在列表中，请刷新核实。`;
    return `Stash 已应用到工作区，但自动删除失败 [${dropErr.code}]：${dropErr.message}。${preservationHint}`;
  }
  if (backupStatus === 'uncertain') {
    return `Stash（${selectorLabel}）已应用到工作区，但自动删除结果不确定且原条目保留状态待核实，已锁定写入口，请先刷新恢复并核对 Stash 列表。`;
  }
  return null;
}

/** 构造 Apply 场景下的备份状态异常告警正文（绝不套用 Pop 的“自动删除未完成/手动删除”指引，W3B-R1-P1-06） */
export function buildStashApplyBackupWarningMessage(
  response: StashMutationResponse,
  selectorLabel: string,
): string | null {
  const backupStatus = resolveStashBackupStatus(response);
  if (backupStatus === 'uncertain') {
    return `Stash（${selectorLabel}）已应用到工作区，但原 Stash 备份保留状态不确定，已锁定写入口，请先刷新恢复并核实 Stash 列表。`;
  }
  if (backupStatus === 'missing') {
    return `Stash（${selectorLabel}）已应用到工作区，但写后检测到原 Stash 当前已不在列表中（可能已被外部并发修改），请刷新 Stash 列表核实。`;
  }
  return null;
}

/** 创建主壳 Stash 串行写操作编排控制器 */
export function createStashOperations(deps: StashOperationsDeps) {
  const {
    activityController,
    repoOperationState,
    invokeCancelBackendOperation,
    isSameActiveRepoSession,
    rescanRepoSnapshot,
    syncStoresAfterSnapshotApplied,
    bumpStashRefreshSeq,
    bumpHistoryRefreshSeq,
    switchToWorkingCopyView,
    setNotice,
  } = deps;
  const sanitizeError = deps.sanitizeToolbarError ?? redactCommandError;
  const nextOpId = deps.nextOperationId ?? generateUniqueOperationId;

  /** 校验当前仓库活跃态、无恢复锁、无并发在途写操作 */
  function resolveActiveSnapshotForWrite(explicitRepoId?: string): {
    readonly snapshot: RepoSnapshot;
    readonly capturedGen: number;
    readonly initiatedLockSeq: number;
  } {
    const snap = repoStore.snapshot;
    if (snap === null) {
      throw createBusyOrModalBlockedError('当前没有已打开的仓库，无法执行 Stash 操作。');
    }
    if (explicitRepoId !== undefined && explicitRepoId !== snap.repoId) {
      throw createBusyOrModalBlockedError('目标仓库已切换，已取消本次 Stash 写操作。');
    }
    const capturedGen = repoStore.selectionGeneration;
    if (repoOperationState.isRepoNeedsRecovery(snap.repoId, capturedGen)) {
      throw createRecoveryBlockedError(
        repoOperationState.getRecoveryReason(snap.repoId, capturedGen),
      );
    }
    if (repoOperationState.isRepoBusyNow(snap.repoId) || repoStore.isBusy) {
      throw createBusyOrModalBlockedError('当前仓库正在执行其他写操作或同步任务，请稍后再试。');
    }
    const initiatedLockSeq = repoOperationState.getWorkingCopyRecoveryLockSeq(
      snap.repoId,
      capturedGen,
    );
    return {
      snapshot: snap,
      capturedGen,
      initiatedLockSeq,
    };
  }

  /** 将 Stash 写后快照安全应用到同仓同会话 Store（旧会话迟到响应绝不写入 Activity 活跃冲突追踪，W3B-R1-P1-08） */
  function applySnapshotIfSameSession(
    targetRepoId: string,
    capturedGen: number,
    nextSnap: RepoSnapshot,
  ): boolean {
    const sameSession =
      isSameActiveRepoSession(targetRepoId, capturedGen) &&
      repoStore.applySnapshot(nextSnap, { generation: capturedGen });
    if (sameSession) {
      syncStoresAfterSnapshotApplied(nextSnap, false);
      bumpStashRefreshSeq();
      bumpHistoryRefreshSeq();
      activityController.syncRepoSnapshot?.(nextSnap, {
        setActive: true,
        selectionGeneration: capturedGen,
      });
    } else {
      deps.refreshUndoStateForSession?.(targetRepoId, capturedGen);
    }
    return sameSession;
  }

  /** 统一处理 Stash 写操作异常并严格配对恢复锁 */
  async function handleStashWriteError(params: {
    readonly err: unknown;
    readonly targetRepoId: string;
    readonly capturedGen: number;
    readonly taskId: string;
    readonly actionLabel: string;
  }): Promise<CommandError> {
    const normalized = sanitizeError(normalizeCommandError(params.err));
    const recovery = inspectWave3ErrorRecovery(normalized);

    if (recovery.needsRecovery) {
      const recoveryReason =
        recovery.rescanError !== null
          ? `${params.actionLabel}写后状态不确定或重扫失败：${recovery.rescanError}`
          : `${params.actionLabel}执行结果不确定或需恢复核对：${normalized.message}`;
      // W3B-R1-P1-08：仅当仍处于原仓库与原会话代次时施加恢复锁，防止旧会话迟到错误覆盖新会话有效锁
      if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
        repoOperationState.markRepoNeedsRecovery(
          params.targetRepoId,
          recoveryReason,
          {
            scope: 'working_copy',
            generation: params.capturedGen,
          },
        );
        setNotice({
          level: 'error',
          category: 'error',
          title: `${params.actionLabel}结果不确定（需刷新恢复）`,
          message: recoveryReason,
          nextStep: '已锁定仓库写入口，请点击顶部「刷新恢复」或工具栏「刷新」核对工作区与 Stash 列表后再继续。',
          errorCode: normalized.code,
        });
      }
      activityController.failTask(params.taskId, normalized);
      return normalized;
    }

    if (normalized.code === 'Cancelled') {
      let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
      if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
        try {
          const rescanned = await rescanRepoSnapshot(params.targetRepoId);
          rescannedVersion = rescanned.stateVersion;
          if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
            bumpStashRefreshSeq();
          }
        } catch {
          if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
            // 取消后补扫失败不阻断取消收口，但标记恢复锁以防工作区状态未知
            repoOperationState.markRepoNeedsRecovery(
              params.targetRepoId,
              `${params.actionLabel}已取消，但后续状态重扫失败，请手动刷新核对仓库状态。`,
              {
                scope: 'working_copy',
                generation: params.capturedGen,
              },
            );
          }
        }
        if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
          setNotice({
            level: 'warning',
            category: 'cancelled',
            title: `${params.actionLabel}已取消`,
            message: `${params.actionLabel}已取消，已同步最新仓库状态。`,
            nextStep: null,
            errorCode: 'Cancelled',
          });
        }
      }
      activityController.markCancelled(params.taskId, {
        stateVersion: rescannedVersion,
      });
      return normalized;
    }

    if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
      setNotice({
        level: 'error',
        category: 'error',
        title: `${params.actionLabel}失败`,
        message: `[${normalized.code}] ${normalized.message}`,
        nextStep:
          normalized.code === 'StaleState'
            ? '仓库状态已发生变化，请刷新后重试。'
            : null,
        errorCode: normalized.code,
      });
    }
    activityController.failTask(params.taskId, normalized);
    return normalized;
  }

  /** 创建 Stash（支持自定义备注、包含未跟踪文件与保留暂存区） */
  async function saveStash(
    input: SaveStashInput = {},
  ): Promise<StashSaveExecutionResult> {
    const { snapshot, capturedGen, initiatedLockSeq } =
      resolveActiveSnapshotForWrite(input.repoId);
    const targetRepoId = snapshot.repoId;
    const operationId = nextOpId('stash-save');
    const trimmedMessage =
      typeof input.message === 'string' && input.message.trim().length > 0
        ? input.message.trim()
        : null;

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      selectionGeneration: capturedGen,
      title: trimmedMessage ? `Save Stash (${trimmedMessage})` : 'Save Stash',
      operationType: 'stash_save',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      const response = await repoStashSave({
        repoId: targetRepoId,
        message: trimmedMessage,
        includeUntracked: input.includeUntracked === true,
        keepIndex: input.keepIndex === true,
        operationId,
        expectedStateVersion: snapshot.stateVersion,
        expectedIndexVersion: snapshot.indexVersion,
      });

      const snapshotApplied = applySnapshotIfSameSession(
        targetRepoId,
        capturedGen,
        response.snapshot,
      );

      // W3B-R1-P1-07：透传脱敏后的写后诊断至 Activity 与界面，严禁忽略 keepIndex 暂存区核验告警或盲猜 stash@{0}
      const safeDiagnostic = sanitizeStashDiagnosticOutput(
        response.diagnosticOutput,
      );
      if (safeDiagnostic !== null) {
        activityController.appendOutput(task.taskId, {
          stream: 'stdout',
          text: safeDiagnostic,
        });
      }

      const hasKeepIndexRisk =
        safeDiagnostic !== null &&
        (safeDiagnostic.includes('keepIndex') ||
          safeDiagnostic.includes('暂存区'));
      const hasDiagnosticWarning = safeDiagnostic !== null;

      if (snapshotApplied && !response.identityUncertain && !hasKeepIndexRisk) {
        repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
          scope: 'working_copy',
          generation: capturedGen,
          minLockSeq: initiatedLockSeq,
        });
      }

      const createdIdentityLabel =
        response.createdEntry?.refName &&
        response.createdEntry.refName.trim().length > 0
          ? response.createdEntry.refName.trim()
          : typeof response.createdStashOid === 'string' &&
              response.createdStashOid.trim().length > 0
            ? `OID ${response.createdStashOid.trim().slice(0, 12)}`
            : '新建 Stash';

      if (response.identityUncertain || hasDiagnosticWarning) {
        const title = hasKeepIndexRisk
          ? 'Stash 已保存（暂存区一致性待核实）'
          : response.identityUncertain
            ? 'Stash 已保存（条目身份待核实）'
            : 'Stash 已保存（存在写后核验提示）';
        const basePart = response.identityUncertain
          ? 'Stash 已执行保存，但写后未能唯一确认新建条目身份（可能存在并发 Stash 变动）。'
          : `已保存贮藏 ${createdIdentityLabel}（state v${response.snapshot.stateVersion}）。`;
        const warnMsg =
          safeDiagnostic !== null ? `${basePart} ${safeDiagnostic}` : basePart;
        const nextStep = hasKeepIndexRisk
          ? '请立即核对 Working Copy 暂存区内容并刷新 Stashes 列表确认改动未丢失。'
          : '请打开 Stashes 视图刷新核对最新条目。';
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          setNotice({
            level: 'warning',
            category: 'partial',
            title,
            message: warnMsg,
            nextStep,
          });
        }
        activityController.completeTask(task.taskId, {
          message: warnMsg,
        });
      } else {
        const successMsg = `已保存贮藏 ${createdIdentityLabel}（state v${response.snapshot.stateVersion}）。`;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          setNotice({
            level: 'success',
            category: 'success',
            title: 'Stash 保存成功',
            message: successMsg,
            nextStep: null,
          });
        }
        activityController.completeTask(task.taskId, {
          message: successMsg,
        });
      }

      return {
        response,
        snapshotApplied,
        identityUncertain: response.identityUncertain,
        diagnosticWarning: safeDiagnostic,
        hasDiagnosticWarning,
      };
    } catch (err) {
      throw await handleStashWriteError({
        err,
        targetRepoId,
        capturedGen,
        taskId: task.taskId,
        actionLabel: '保存 Stash',
      });
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  /** 应用或弹出 Stash（共用冲突联动、Pop dropError 显眼中文告警与恢复锁配对） */
  async function executeApplyOrPop(
    kind: 'apply' | 'pop',
    input: ApplyOrPopStashInput,
  ): Promise<StashMutationExecutionResult> {
    const { snapshot, capturedGen, initiatedLockSeq } =
      resolveActiveSnapshotForWrite(input.repoId);
    const targetRepoId = snapshot.repoId;
    const operationId = nextOpId(`stash-${kind}`);
    const selectorLabel = input.refName?.trim() || input.expectedStashOid.slice(0, 7);
    const actionLabel = kind === 'pop' ? '弹出 Stash' : '应用 Stash';

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      selectionGeneration: capturedGen,
      title: `${kind === 'pop' ? 'Pop' : 'Apply'} Stash (${selectorLabel})`,
      operationType: `stash_${kind}`,
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      const request = {
        repoId: targetRepoId,
        expectedStashOid: input.expectedStashOid,
        restoreIndex: input.restoreIndex === true,
        operationId,
        expectedStateVersion: snapshot.stateVersion,
        expectedIndexVersion: snapshot.indexVersion,
      };
      const response =
        kind === 'pop'
          ? await repoStashPop(request)
          : await repoStashApply(request);

      const snapshotApplied = applySnapshotIfSameSession(
        targetRepoId,
        capturedGen,
        response.snapshot,
      );
      const sameSession = isSameActiveRepoSession(targetRepoId, capturedGen);

      const safeDiagnostic = sanitizeStashDiagnosticOutput(
        response.diagnosticOutput,
      );
      if (safeDiagnostic !== null) {
        activityController.appendOutput(task.taskId, {
          stream: 'stdout',
          text: safeDiagnostic,
        });
      }

      // W3B-R1-P1-06：先独立计算冲突状态、备份三态与恢复锁要求，绝不被 hasConflicts 掩盖，且 Apply 严禁复用 Pop 自动删除指引
      const hasConflicts =
        response.hasConflicts ||
        response.snapshot.conflictCount > 0 ||
        response.snapshot.conflictedPaths.length > 0;
      const backupStatus = resolveStashBackupStatus(response);
      const sanitizedDropError =
        response.dropError !== undefined && response.dropError !== null
          ? sanitizeError(response.dropError)
          : null;
      const dropErrorRecovery =
        sanitizedDropError !== null
          ? inspectWave3ErrorRecovery(sanitizedDropError)
          : null;
      const needsRecovery =
        backupStatus === 'uncertain' ||
        response.preservationUncertain === true ||
        response.dropStatus === 'Uncertain' ||
        dropErrorRecovery?.needsRecovery === true;

      const dropWarningMessage =
        kind === 'pop'
          ? buildStashPopDropWarningMessage(
              response,
              selectorLabel,
              sanitizeError,
            )
          : buildStashApplyBackupWarningMessage(response, selectorLabel);
      const hasDropWarning = dropWarningMessage !== null;

      if (needsRecovery && sameSession) {
        const recoveryReason =
          dropWarningMessage ??
          `${actionLabel}（${selectorLabel}）后原 Stash 保留状态不确定或写后探针异常，请先手动刷新核对工作区与 Stash 列表。`;
        repoOperationState.markRepoNeedsRecovery(targetRepoId, recoveryReason, {
          scope: 'working_copy',
          generation: capturedGen,
        });
      }

      let conflictMessage: string | null = null;
      const hasIndexOnlyDiagnostic =
        safeDiagnostic !== null && isIndexOnlyUnrestoredDiagnostic(safeDiagnostic);
      const indexOnlyRecoveryHint =
        hasIndexOnlyDiagnostic && input.restoreIndex !== true
          ? '注意：写后诊断提示该 Stash 第二父中存在独有暂存改动未随工作区恢复，请核对诊断涉及的文件；如需恢复暂存区独有改动，请确认备份后勾选「恢复暂存区（--index）」处理。'
          : null;
      // W3B-R1-P1-08：旧会话迟到冲突回包必须显式标为 stale，仅保留历史任务终态，绝不污染当前重开会话的活跃冲突计数与追踪
      const isStaleConflictOutcome =
        !sameSession ||
        activityController.isRepoSnapshotStale?.(response.snapshot) === true;

      if (hasConflicts) {
        const conflictCount = Math.max(
          response.snapshot.conflictCount,
          response.snapshot.conflictedPaths.length,
        );
        const backupClause =
          backupStatus === 'preserved'
            ? '原 Stash 备份已保留。'
            : backupStatus === 'missing'
              ? '但写后检测到原 Stash 当前已不在列表中，请刷新 Stash 列表核实。'
              : '且原 Stash 备份保留状态不确定（已锁定写入口），请先刷新恢复并核实 Stash 列表。';
        const dropErrClause =
          sanitizedDropError !== null
            ? `（另伴随写后探针/删除异常 [${sanitizedDropError.code}]：${sanitizedDropError.message}）`
            : '';
        conflictMessage =
          conflictCount > 0
            ? `${actionLabel}（${selectorLabel}）产生 ${conflictCount} 个合并冲突，${backupClause}${dropErrClause}`
            : `${actionLabel}（${selectorLabel}）产生合并冲突，${backupClause}${dropErrClause}`;
        const conflictErr: CommandError = {
          code: 'RepoConflict',
          message: conflictMessage,
          retryable: false,
          details: {
            reason: 'stash_apply_conflict',
            conflictCount,
            conflictedPaths: response.snapshot.conflictedPaths,
            stashPreserved: response.stashPreserved,
            preservationUncertain: response.preservationUncertain,
            dropStatus: response.dropStatus,
            needsRecovery,
          },
        };
        activityController.markConflict(task.taskId, conflictErr, {
          snapshotStateVersion: response.snapshot.stateVersion,
          snapshotIndexVersion: response.snapshot.indexVersion,
          operationKind:
            response.snapshot.operationKind !== 'None'
              ? response.snapshot.operationKind
              : null,
          stale: isStaleConflictOutcome,
        });
        if (sameSession) {
          switchToWorkingCopyView();
          const conflictTitle = needsRecovery
            ? `${actionLabel}产生合并冲突（备份状态不确定，需刷新恢复）`
            : backupStatus === 'missing'
              ? `${actionLabel}产生合并冲突（原 Stash 状态待核实）`
              : `${actionLabel}产生合并冲突`;
          const baseConflictNextStep = needsRecovery
            ? '已锁定仓库写入口。请先点击顶部「刷新恢复」核对工作区与 Stash 列表，再解决冲突并暂存。'
            : backupStatus === 'missing'
              ? '请在 Working Copy 中谨慎处理冲突并刷新 Stash 列表核实原条目状态。'
              : '请在 Working Copy 中逐一解决冲突标记并暂存文件，原 Stash 仍安全保留。';
          // W3B-R1-P1-07：冲突与 IndexOnly 关键诊断并列呈现，绝不因冲突分支而隐藏未恢复暂存改动提示
          const combinedConflictMessage =
            safeDiagnostic !== null
              ? `${conflictMessage}；附加写后诊断：${safeDiagnostic}`
              : conflictMessage;
          const combinedConflictNextStep =
            indexOnlyRecoveryHint !== null
              ? `${baseConflictNextStep} ${indexOnlyRecoveryHint}`
              : baseConflictNextStep;
          setNotice({
            level: 'warning',
            category: 'conflict',
            title: conflictTitle,
            message: combinedConflictMessage,
            nextStep: combinedConflictNextStep,
            errorCode: 'RepoConflict',
          });
        }
      } else if (hasDropWarning && dropWarningMessage !== null) {
        // W3B-R1-P1-07：备份风险与 IndexOnly 独有暂存未恢复诊断并列呈现，绝不因主告警优先级覆盖诊断内容
        const combinedDropWarningMessage =
          safeDiagnostic !== null
            ? `${dropWarningMessage}；附加写后诊断：${safeDiagnostic}`
            : dropWarningMessage;
        const failErr: CommandError = sanitizedDropError ?? {
          code: 'GitCliFailed',
          message: combinedDropWarningMessage,
          retryable: true,
          details: {
            stashPreserved: response.stashPreserved,
            preservationUncertain: response.preservationUncertain,
            dropStatus: response.dropStatus,
            needsRecovery,
          },
        };
        if (kind === 'pop' || needsRecovery) {
          activityController.failTask(task.taskId, failErr);
        } else {
          activityController.completeTask(task.taskId, {
            message: combinedDropWarningMessage,
          });
        }
        if (sameSession) {
          const baseWarnTitle =
            kind === 'pop'
              ? needsRecovery
                ? 'Stash 已应用，但自动删除结果不确定（需刷新恢复）'
                : 'Stash 已应用，但自动删除未完成'
              : backupStatus === 'uncertain'
                ? '应用 Stash 完成（原条目保留状态不确定，需刷新恢复）'
                : '应用 Stash 完成（原条目已不在列表中）';
          const warnTitle = hasIndexOnlyDiagnostic
            ? `${baseWarnTitle}；另存在未恢复的暂存区独有内容`
            : baseWarnTitle;
          const baseWarnNextStep =
            kind === 'pop'
              ? needsRecovery
                ? '已锁定仓库写入口，请先点击顶部「刷新恢复」核对工作区与 Stash 列表后再决定是否手动删除。'
                : backupStatus === 'preserved'
                  ? '请核对工作区改动并刷新 Stash 列表，确认无误后再手动删除原 Stash。'
                  : '请刷新 Stash 列表核实原条目是否已被移除。'
              : needsRecovery
                ? '已锁定仓库写入口，请先点击顶部「刷新恢复」核对工作区与 Stash 列表。'
                : '请刷新 Stash 列表核实原条目状态。';
          const warnNextStep =
            indexOnlyRecoveryHint !== null
              ? `${baseWarnNextStep} ${indexOnlyRecoveryHint}`
              : baseWarnNextStep;
          setNotice({
            level: 'warning',
            category: 'partial',
            title: warnTitle,
            message: combinedDropWarningMessage,
            nextStep: warnNextStep,
            errorCode: needsRecovery || kind === 'pop' ? failErr.code : null,
          });
        }
      } else {
        if (snapshotApplied && !needsRecovery) {
          repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
            scope: 'working_copy',
            generation: capturedGen,
            minLockSeq: initiatedLockSeq,
          });
        }
        const baseDoneMsg =
          kind === 'pop'
            ? `已弹出并应用 Stash ${selectorLabel}，原条目已自动移除。`
            : `已应用 Stash ${selectorLabel}，原条目仍保留在列表中。`;
        const hasDiagNotice = safeDiagnostic !== null;
        const doneMsg = hasDiagNotice
          ? `${baseDoneMsg} ${safeDiagnostic}`
          : baseDoneMsg;
        if (sameSession) {
          setNotice({
            level: hasDiagNotice ? 'warning' : 'success',
            category: hasDiagNotice ? 'partial' : 'success',
            title: hasDiagNotice
              ? `${actionLabel}完成（存在附加提示）`
              : `${actionLabel}完成`,
            message: doneMsg,
            nextStep: indexOnlyRecoveryHint,
          });
        }
        activityController.completeTask(task.taskId, {
          message: doneMsg,
        });
      }

      return {
        kind,
        response,
        snapshotApplied,
        hasConflicts,
        backupStatus,
        needsRecovery,
        hasDropWarning,
        dropWarningMessage,
        conflictMessage,
        diagnosticNotice: safeDiagnostic,
      };
    } catch (err) {
      throw await handleStashWriteError({
        err,
        targetRepoId,
        capturedGen,
        taskId: task.taskId,
        actionLabel,
      });
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  /** 应用 Stash（成功后保留原条目） */
  async function applyStash(
    input: ApplyOrPopStashInput,
  ): Promise<StashMutationExecutionResult> {
    return await executeApplyOrPop('apply', input);
  }

  /** 弹出 Stash（仅干净无冲突成功后自动移除原条目；若 dropError 非空必须显眼中文告警） */
  async function popStash(
    input: ApplyOrPopStashInput,
  ): Promise<StashMutationExecutionResult> {
    return await executeApplyOrPop('pop', input);
  }

  /** 删除 Stash（必须经显式二次确认 `confirmDrop === true` 才允许调用后端） */
  async function dropStash(
    input: DropStashInput,
  ): Promise<StashMutationExecutionResult> {
    if (input.confirmDrop !== true) {
      const guardErr: CommandError = {
        code: 'InvalidInput',
        message: '删除 Stash 需要经过显式二次确认，已阻止未确认的删除请求。',
        retryable: false,
        details: { confirmDropRequired: true },
      };
      throw guardErr;
    }

    const { snapshot, capturedGen, initiatedLockSeq } =
      resolveActiveSnapshotForWrite(input.repoId);
    const targetRepoId = snapshot.repoId;
    const operationId = nextOpId('stash-drop');
    const selectorLabel = input.refName?.trim() || input.expectedStashOid.slice(0, 7);

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      selectionGeneration: capturedGen,
      title: `Drop Stash (${selectorLabel})`,
      operationType: 'stash_drop',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      const response = await repoStashDrop({
        repoId: targetRepoId,
        expectedStashOid: input.expectedStashOid,
        operationId,
        expectedStateVersion: snapshot.stateVersion,
        expectedIndexVersion: snapshot.indexVersion,
      });

      const snapshotApplied = applySnapshotIfSameSession(
        targetRepoId,
        capturedGen,
        response.snapshot,
      );
      if (snapshotApplied) {
        repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
          scope: 'working_copy',
          generation: capturedGen,
          minLockSeq: initiatedLockSeq,
        });
      }

      const safeDiagnostic = sanitizeStashDiagnosticOutput(
        response.diagnosticOutput,
      );
      if (safeDiagnostic !== null) {
        activityController.appendOutput(task.taskId, {
          stream: 'stdout',
          text: safeDiagnostic,
        });
      }

      const doneMsg = `已删除 Stash ${selectorLabel}。`;
      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        setNotice({
          level: 'success',
          category: 'success',
          title: 'Stash 已删除',
          message: doneMsg,
          nextStep: null,
        });
      }
      activityController.completeTask(task.taskId, {
        message: doneMsg,
      });

      return {
        kind: 'drop',
        response,
        snapshotApplied,
        hasConflicts: false,
        backupStatus: 'missing',
        needsRecovery: false,
        hasDropWarning: false,
        dropWarningMessage: null,
        conflictMessage: null,
        diagnosticNotice: safeDiagnostic,
      };
    } catch (err) {
      throw await handleStashWriteError({
        err,
        targetRepoId,
        capturedGen,
        taskId: task.taskId,
        actionLabel: '删除 Stash',
      });
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  return {
    saveStash,
    applyStash,
    popStash,
    dropStash,
  };
}

/** Stash 写操作编排控制器类型 */
export type StashOperationsController = ReturnType<typeof createStashOperations>;
