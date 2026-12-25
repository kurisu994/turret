import type { CommandError, RepoSnapshot, SyncOperationResponse } from '$lib/ipc';

// 远端同步活动状态、认证等待识别、冲突语义与同步终态裁决纯逻辑（11B/11C）。

  /** 生产同步操作类型（11B.4 / R1-P1-03） */
  export type SyncOperationKind = 'fetch' | 'pull' | 'push';

  /** 主壳实时同步活动状态（含进行中操作 ID、阶段、进度、前台认证提示、取消态与写后刷新失败标记） */
  export interface SyncActivityState {
    active: boolean;
    operationId: string | null;
    repoId: string | null;
    kind: SyncOperationKind | null;
    phase: string | null;
    percent: number | null;
    message: string | null;
    authWaiting: boolean;
    authPromptHint: string | null;
    cancelling: boolean;
    refreshFailed: boolean;
    refreshError: string | null;
    lastError: CommandError | null;
    lastNotice: string | null;
  }

  /** 创建初始空闲同步活动状态 */
  export function createIdleSyncActivityState(): SyncActivityState {
    return {
      active: false,
      operationId: null,
      repoId: null,
      kind: null,
      phase: null,
      percent: null,
      message: null,
      authWaiting: false,
      authPromptHint: null,
      cancelling: false,
      refreshFailed: false,
      refreshError: null,
      lastError: null,
      lastNotice: null,
    };
  }

  /** 同步业务终态分类（修复 R2-P1-03：先裁定业务终态，再叠加刷新失败告警） */
  export type SyncBusinessOutcomeKind =
    | 'rejected_non_fast_forward'
    | 'conflict'
    | 'success';

  /** 同步终态裁决结果 */
  export interface SyncOutcomeResolution {
    businessOutcome: SyncBusinessOutcomeKind;
    hasRefreshFailure: boolean;
    shouldSwitchToWorkingCopy: boolean;
    noticeText: string;
    activityMessage: string;
    markActivityAsFailed: boolean;
  }

  /** 判断同步阶段名是否表示前台认证等待（兼容 AuthWaiting / authWaiting / auth_waiting） */
  export function isSyncAuthWaitingPhaseName(
    phase: string | null | undefined,
  ): boolean {
    if (typeof phase !== 'string') {
      return false;
    }
    const normalized = phase.trim().toLowerCase().replace(/[\s_-]+/g, '');
    return normalized === 'authwaiting';
  }

  /** 判断快照是否处于进行中操作或冲突态（同时兼容标准 operationKind/conflictCount 与防御性 operationState） */
  export function isSnapshotInConflictOrOperation(snapshot: RepoSnapshot): boolean {
    if (
      snapshot.operationKind !== 'None' ||
      snapshot.conflictCount > 0 ||
      snapshot.conflictedPaths.length > 0
    ) {
      return true;
    }
    const rawOpState: unknown = Reflect.get(snapshot, 'operationState');
    return (
      typeof rawOpState === 'string' &&
      rawOpState.trim().length > 0 &&
      rawOpState !== 'Normal' &&
      rawOpState !== 'None'
    );
  }

  /** 判断分支写操作错误是否表示冲突或脏工作区冲突（兼容后端标准 RepoConflict 与模拟 Conflict 码） */
  export function isBranchConflictError(
    rawError: unknown,
    normalized: CommandError,
  ): boolean {
    if (normalized.code === 'RepoConflict') {
      return true;
    }
    if (rawError !== null && typeof rawError === 'object') {
      const rawCode: unknown = Reflect.get(rawError, 'code');
      if (rawCode === 'RepoConflict' || rawCode === 'Conflict') {
        return true;
      }
    }
    return false;
  }

  /** 判断冲突错误是否为「本地未提交改动将被覆盖」（原字节已保留，未进入 Merge/Rebase 冲突现场） */
  export function isLocalChangesOverwrittenConflict(error: CommandError): boolean {
    if (error.details === null || typeof error.details !== 'object') {
      return false;
    }
    return Reflect.get(error.details, 'reason') === 'local_changes_would_be_overwritten';
  }

  export function classifySyncOperationOutcome(params: {
    kind: SyncOperationKind;
    title: string;
    response: SyncOperationResponse;
    safeRefreshError: string | null;
  }): SyncOutcomeResolution {
    const { kind, title, response, safeRefreshError } = params;
    const hasRefreshFailure = response.refreshFailed === true;
    const refreshSuffix = hasRefreshFailure
      ? safeRefreshError !== null
        ? `（同时写后状态刷新失败：${safeRefreshError}，正在尝试补偿刷新。）`
        : '（同时写后状态刷新失败，正在尝试补偿刷新。）'
      : '';

    if (response.rejectedNonFastForward) {
      const baseNotice =
        '推送被远端拒绝（非快进，远端包含本地尚未同步的新提交）。已按安全策略中止且绝不自动强推，请先执行 Pull 整合后再推送。';
      return {
        businessOutcome: 'rejected_non_fast_forward',
        hasRefreshFailure,
        shouldSwitchToWorkingCopy: false,
        noticeText: `${baseNotice}${refreshSuffix}`,
        activityMessage: hasRefreshFailure
          ? `${title} 被远端非快进拒绝（且写后状态刷新失败，已触发补偿刷新）`
          : `${title} 被远端非快进拒绝`,
        markActivityAsFailed: true,
      };
    }

    // C-R1-P1-15：Fetch / Push 不会制造工作区冲突，绝不将仓库既有 Merging/Rebasing 状态混算为本次同步冲突；
    // 仅以 response.hasConflicts（以及 Pull 写前已排除既有冲突态后的快照冲突兜底）判定本次同步冲突。
    const causedConflict =
      kind === 'pull'
        ? response.hasConflicts === true ||
          isSnapshotInConflictOrOperation(response.snapshot)
        : response.hasConflicts === true;

    if (causedConflict) {
      const conflictCount = Math.max(
        response.snapshot.conflictCount,
        response.snapshot.conflictedPaths.length,
      );
      const baseNotice =
        conflictCount > 0
          ? `${title} 检测到 ${conflictCount} 处冲突，已切回 Working Copy 并交由状态横幅接管，请解决冲突后继续或中止操作。`
          : `${title} 进入 ${response.snapshot.operationKind} 状态，已切回 Working Copy 并交由状态横幅接管。`;
      return {
        businessOutcome: 'conflict',
        hasRefreshFailure,
        shouldSwitchToWorkingCopy: true,
        noticeText: `${baseNotice}${refreshSuffix}`,
        activityMessage: hasRefreshFailure
          ? `${title} 触发合并/变基冲突（且写后状态刷新失败，已触发补偿刷新）`
          : `${title} 触发合并/变基冲突，已交由状态横幅接管`,
        markActivityAsFailed: true,
      };
    }

    if (hasRefreshFailure) {
      const refreshNotice =
        safeRefreshError !== null
          ? `${title} 写入已成功，但状态刷新失败（${safeRefreshError}），正在尝试补偿刷新。`
          : `${title} 写入已成功，但状态刷新失败，正在尝试补偿刷新。`;
      return {
        businessOutcome: 'success',
        hasRefreshFailure: true,
        shouldSwitchToWorkingCopy: false,
        noticeText: refreshNotice,
        activityMessage: `${title} 已写入成功（写后刷新失败，已触发补偿刷新）`,
        markActivityAsFailed: false,
      };
    }

    return {
      businessOutcome: 'success',
      hasRefreshFailure: false,
      shouldSwitchToWorkingCopy: false,
      noticeText: `${title} 完成 (state v${response.snapshot.stateVersion})。`,
      activityMessage: `${title} 完成 (state v${response.snapshot.stateVersion})`,
      markActivityAsFailed: false,
    };
  }
