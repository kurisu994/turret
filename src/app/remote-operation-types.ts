// Remotes 写操作与 Prune 流式同步公共类型、回滚/不确定态审计与脱敏错误格式化（12D.3）
import type {
  CommandError,
  RemoteEntry,
  RemoteMutationResponse,
  RemotePruneResponse,
  RepoSnapshot,
  SyncAuthMode,
} from '$lib/ipc';
import {
  redactActivityText,
  redactCommandError,
} from '../components/toolbar/Activity.redact';
import type { ActivityController } from './activity-types';
import type { ShellNoticeInput } from './branch-operation-feedback';
import type {
  LoadRefsOptions,
  TransactionalApplyParams,
} from './branch-operation-support';
import { inspectWave3ErrorRecovery } from './m12-wave3-recovery';
import type { RepoOperationState } from './repo-operation-state.svelte';
import type { createSyncOperationChannel } from './sync-stream-channel';

/** 新增远端入参 */
export interface AddRemoteInput {
  readonly repoId?: string;
  readonly name: string;
  readonly fetchUrl: string;
  readonly pushUrl?: string | null;
}

/** 编辑远端 URL / 恢复 Push URL 继承入参 */
export interface SetRemoteUrlInput {
  readonly repoId?: string;
  readonly name: string;
  readonly expectedConfigFingerprint: string;
  readonly fetchUrl?: string | null;
  readonly pushUrl?: string | null;
  readonly resetPushUrlToInherited?: boolean;
  readonly targetFetchUrlEntryId?: string | null;
  readonly targetPushUrlEntryId?: string | null;
  readonly expectedFetchUrl?: string | null;
  readonly expectedPushUrl?: string | null;
}

/** 重命名远端入参 */
export interface RenameRemoteInput {
  readonly repoId?: string;
  readonly oldName: string;
  readonly newName: string;
  readonly expectedConfigFingerprint: string;
}

/** 删除本地远端配置入参（前端二次确认门禁要求 confirmDelete === true） */
export interface DeleteRemoteInput {
  readonly repoId?: string;
  readonly name: string;
  readonly expectedConfigFingerprint: string;
  readonly confirmDelete: boolean;
}

/** 清理指定远端失效远端追踪分支入参 */
export interface PruneRemoteInput {
  readonly repoId?: string;
  readonly name: string;
  readonly expectedConfigFingerprint: string;
  readonly authMode?: SyncAuthMode;
}

/** 远端本地写入已确认成功但写后重扫失败时后端返回的已知结果摘要（W4B-R1-P1-06） */
export interface RemoteKnownOutcome {
  readonly affectedRemoteName: string | null;
  readonly previousRemoteName: string | null;
  readonly removedTrackingBranches: readonly string[];
  readonly affectedUpstreamBranches: readonly string[];
  readonly metadataRefreshFailed: boolean;
}

/** 远端多步写错误的结构化回滚与不确定性审计结果 */
export interface RemoteErrorInspection {
  readonly rollbackAttempted: boolean;
  readonly rollbackSucceeded: boolean | null;
  readonly rollbackError: string | null;
  readonly rollbackSkippedReason: string | null;
  readonly partialWrite: boolean;
  readonly exitUnconfirmed: boolean;
  readonly writeOutcomeUncertain: boolean;
  readonly needsRecovery: boolean;
  readonly writeSucceeded: boolean;
  readonly refreshFailed: boolean;
  readonly autoRetryAllowed: boolean | null;
  readonly completedAction: string | null;
  readonly knownOutcome: RemoteKnownOutcome | null;
  readonly postProbeError: string | null;
  /** 是否属于「主写入已确认成功，但写后重扫/刷新失败」语义（W4B-R1-P1-06） */
  readonly writeSucceededButRefreshFailed: boolean;
  readonly actualRemoteState: readonly RemoteEntry[] | null;
}

/** 远端本地配置变更执行结论 */
export interface RemoteMutationExecutionResult {
  readonly kind: 'add' | 'set_url' | 'rename' | 'delete';
  readonly response: RemoteMutationResponse;
  readonly snapshotApplied: boolean;
  readonly refreshFailed: boolean;
  readonly refreshError: string | null;
  readonly diagnosticOutput: string | null;
}

/** 远端 Prune 流式操作结论类型 */
export type RemotePruneOutcomeKind =
  | 'succeeded'
  | 'partial_refresh_failed'
  | 'cancelled_before_start'
  | 'cancelled_uncertain'
  | 'failed';

/** 远端 Prune 结构化执行结论 */
export interface RemotePruneExecutionResult {
  readonly outcome: RemotePruneOutcomeKind;
  readonly operationId: string;
  readonly remoteName: string;
  readonly message: string;
  readonly nextStep: string | null;
  readonly prunedTrackingBranches: readonly string[];
  readonly prunedTrackingBranchesUnknown: boolean;
  readonly refreshFailed: boolean;
  readonly refreshError: string | null;
  readonly needsRecovery: boolean;
  readonly response?: RemotePruneResponse;
  readonly error?: CommandError;
}

/** 远端操作控制器显式依赖 */
export interface RemoteOperationsDeps {
  readonly activityController: ActivityController;
  readonly repoOperationState: RepoOperationState;
  readonly invokeCancelBackendOperation: (
    operationId: string,
    repoId: string | null,
  ) => Promise<void>;
  readonly cancelActiveSyncOperation?: (
    requestedOperationId?: string | null,
    explicitRepoId?: string | null,
    options?: { expectedGeneration?: number | null },
  ) => Promise<boolean>;
  readonly createSyncChannel?: typeof createSyncOperationChannel;
  readonly isSameActiveRepoSession: (
    repoId: string,
    capturedGen: number,
  ) => boolean;
  readonly isAnyOperationBusy: () => boolean;
  readonly rescanRepoSnapshot: (
    repoId: string,
    options?: { skipRefsReload?: boolean; autoCompensating?: boolean },
  ) => Promise<RepoSnapshot>;
  readonly loadRefsForActiveRepo: (
    repoId: string,
    expectedGen: number,
    options?: LoadRefsOptions,
  ) => Promise<unknown>;
  readonly loadRemotesForActiveRepo: (
    repoId: string,
    expectedGen: number,
  ) => Promise<unknown>;
  readonly acceptTransactionalRemotes?: (
    repoId: string,
    capturedGen: number,
    remotes: readonly RemoteEntry[],
    stateVersion: number,
  ) => boolean;
  readonly syncStoresAfterSnapshotApplied: (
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
  readonly applyTransactionalRepoAndRefs: (
    params: TransactionalApplyParams,
  ) => { snapshotApplied: boolean; refsApplied: boolean };
  readonly getHistoryRefName?: () => string | null;
  readonly setHistoryRefName?: (ref: string | null) => void;
  readonly bumpHistoryRefreshSeq: () => void;
  readonly setNotice: (notice: ShellNoticeInput) => void;
  readonly sanitizeToolbarError?: (error: CommandError) => CommandError;
  readonly redactActivityText?: (text: string) => string;
  readonly nextOperationId?: (prefix: string) => string;
}

function readDetailsRecord(
  error: CommandError,
): Record<string, unknown> | null {
  if (
    error.details !== null &&
    typeof error.details === 'object' &&
    !Array.isArray(error.details)
  ) {
    return error.details as Record<string, unknown>;
  }
  return null;
}

function extractActualRemoteState(
  details: Record<string, unknown> | null,
): readonly RemoteEntry[] | null {
  if (details === null) {
    return null;
  }
  const raw: unknown = Reflect.get(details, 'actualRemoteState');
  if (!Array.isArray(raw)) {
    return null;
  }
  const valid: RemoteEntry[] = [];
  for (const item of raw) {
    if (
      item !== null &&
      typeof item === 'object' &&
      typeof Reflect.get(item, 'name') === 'string' &&
      Array.isArray(Reflect.get(item, 'fetchUrls'))
    ) {
      valid.push(item as RemoteEntry);
    }
  }
  return valid;
}

function readRemoteKnownOutcome(
  details: Record<string, unknown> | null,
): RemoteKnownOutcome | null {
  if (details === null) {
    return null;
  }
  const raw: unknown = Reflect.get(details, 'knownOutcome');
  if (raw === null || typeof raw !== 'object' || Array.isArray(raw)) {
    return null;
  }
  const readStr = (key: string): string | null => {
    const val: unknown = Reflect.get(raw, key);
    return typeof val === 'string' && val.trim().length > 0 ? val.trim() : null;
  };
  const readStrArray = (key: string): readonly string[] => {
    const val: unknown = Reflect.get(raw, key);
    if (!Array.isArray(val)) {
      return [];
    }
    return val.filter((item): item is string => typeof item === 'string');
  };
  return {
    affectedRemoteName: readStr('affectedRemoteName'),
    previousRemoteName: readStr('previousRemoteName'),
    removedTrackingBranches: readStrArray('removedTrackingBranches'),
    affectedUpstreamBranches: readStrArray('affectedUpstreamBranches'),
    metadataRefreshFailed: Reflect.get(raw, 'metadataRefreshFailed') === true,
  };
}

/** 判定错误是否明确属于命令超时或流排空超时（用于区分超时与信号中断提示标题） */
export function isRemotePruneTimeoutFailure(error: CommandError): boolean {
  const details = readDetailsRecord(error);
  if (details !== null) {
    if (
      Reflect.get(details, 'timedOut') === true ||
      Reflect.get(details, 'streamDrainTimedOut') === true
    ) {
      return true;
    }
    const reason = Reflect.get(details, 'reason');
    if (
      reason === 'command_timed_out' ||
      reason === 'stream_drain_timed_out'
    ) {
      return true;
    }
  }
  const stderrText =
    details !== null && typeof Reflect.get(details, 'stderr') === 'string'
      ? String(Reflect.get(details, 'stderr'))
      : '';
  const combined = `${error.message}\n${stderrText}`;
  return (
    /\b(?:command\s+stream\s+drain\s+timed\s+out|stream\s+drain\s+timed\s+out|command\s+timed\s+out|timed\s+out)\b/i.test(
      combined,
    ) || /超时/.test(combined)
  );
}

/**
 * 判定错误是否明确属于后端子进程启动前失败（Rust `sync_exec.rs` / `process_runner.rs` 返回的
 * `IoError` + `Failed to spawn process '<program>': ...`，且无已启动/超时/退出未确认结构化标记），
 * 此时目标 Git 进程尚未启动，确定未产生本地追踪分支写入（W4B-R2-P1-01）。
 */
export function isRemotePruneProcessSpawnFailure(error: CommandError): boolean {
  if (error.code !== 'IoError') {
    return false;
  }
  const details = readDetailsRecord(error);
  if (details !== null) {
    if (
      Reflect.get(details, 'processSpawned') === true ||
      Reflect.get(details, 'timedOut') === true ||
      Reflect.get(details, 'streamDrainTimedOut') === true ||
      Reflect.get(details, 'exitUnconfirmed') === true
    ) {
      return false;
    }
    const reason = Reflect.get(details, 'reason');
    if (
      reason === 'command_timed_out' ||
      reason === 'stream_drain_timed_out' ||
      reason === 'process_exit_unconfirmed'
    ) {
      return false;
    }
    const clientState = Reflect.get(details, 'clientProcessState');
    if (typeof clientState === 'string' && clientState !== 'not_started') {
      return false;
    }
    const rawSignal = Reflect.get(details, 'signal');
    if (
      (typeof rawSignal === 'string' && rawSignal.trim().length > 0) ||
      (typeof rawSignal === 'number' && Number.isFinite(rawSignal))
    ) {
      return false;
    }
  }
  return /^Failed to spawn process '[^'\r\n]+':/i.test(error.message.trim());
}

/**
 * 判定远端 Prune 执行阶段错误是否属于超时、信号终止或无法证明未产生写入的不确定失败（W4B-R2-P1-01）：
 * - 覆盖 Rust `sync_error.rs` / `env_fix/cancel.rs` / `ipc.rs` 在已启动进程遭遇排流超时、命令超时、
 *   信号终止（含 `GitCliFailed` + `terminated by signal` + `details: null`、`exitCode: null`、
 *   POSIX 信号退出码 `129..192`）或退出未确认等无法证明未修改本地追踪分支的异常；
 * - 排除启动前参数校验、状态漂移、外部锁、认证失败、Git 进程启动失败（`Failed to spawn process`）、
 *   钩子拒绝及显式未启动进程错误，避免误锁明确未产生写入的前置或远端连接失败；
 * - 继续保留其余未知 IO/内部异常的保守保护。
 */
export function isRemotePruneTimeoutOrUncertainFailure(
  error: CommandError,
): boolean {
  if (
    error.code === 'InvalidInput' ||
    error.code === 'StaleState' ||
    error.code === 'ExternalLock' ||
    error.code === 'AuthFailed' ||
    error.code === 'RepoConflict' ||
    error.code === 'HookFailed' ||
    error.code === 'NotImplemented'
  ) {
    return false;
  }

  const details = readDetailsRecord(error);
  const stderrText =
    details !== null && typeof Reflect.get(details, 'stderr') === 'string'
      ? String(Reflect.get(details, 'stderr'))
      : '';
  const combined = `${error.message}\n${stderrText}`;

  if (details !== null) {
    if (
      Reflect.get(details, 'timedOut') === true ||
      Reflect.get(details, 'streamDrainTimedOut') === true
    ) {
      return true;
    }
    const reason = Reflect.get(details, 'reason');
    if (
      reason === 'command_timed_out' ||
      reason === 'stream_drain_timed_out' ||
      reason === 'process_exit_unconfirmed'
    ) {
      return true;
    }
    // 明确标注进程尚未启动且无超时/未确认信号时，确定未产生本地追踪分支写入
    const clientState = Reflect.get(details, 'clientProcessState');
    const processSpawned = Reflect.get(details, 'processSpawned');
    if (clientState === 'not_started' || processSpawned === false) {
      return false;
    }
    const rawSignal = Reflect.get(details, 'signal');
    if (
      (typeof rawSignal === 'string' && rawSignal.trim().length > 0) ||
      (typeof rawSignal === 'number' && Number.isFinite(rawSignal))
    ) {
      return true;
    }
    if (error.code === 'GitCliFailed') {
      const hasExitCodeProp = Object.prototype.hasOwnProperty.call(
        details,
        'exitCode',
      );
      const exitCode = Reflect.get(details, 'exitCode');
      // exitCode=0（排流超时）、exitCode=null（Unix 信号终止带 stderr）或 POSIX 信号退出码均无法证明未写入
      if (
        exitCode === 0 ||
        (hasExitCodeProp && exitCode === null) ||
        (typeof exitCode === 'number' &&
          Number.isFinite(exitCode) &&
          (exitCode < 0 || (exitCode >= 129 && exitCode <= 192)))
      ) {
        return true;
      }
    }
  } else if (error.code === 'GitCliFailed') {
    // Rust AppError::git_error 仅在 exit_code 与 stderr 均缺失时返回 details=null（典型如信号终止或命令超时），无法证明未写入
    return true;
  }

  // W4B-R2-P1-01：在通用 IoError 保守判定前，精准排除后端明确的进程启动失败错误（Git 尚未启动，确定未修改追踪分支）
  if (isRemotePruneProcessSpawnFailure(error)) {
    return false;
  }

  if (
    error.code === 'GitCliFailed' ||
    error.code === 'IoError' ||
    error.code === 'Internal'
  ) {
    if (isRemotePruneTimeoutFailure(error)) {
      return true;
    }
    // 信号终止、异常中断或已进入本地引用删改阶段后的报错均无法证明未写入
    if (
      /\b(?:terminated\s+by\s+signal|killed\s+by\s+signal|exited\s+due\s+to\s+signal|signaled|exit\s+code\s+none|sigkill|sigterm|sigint|sigabrt|sigsegv|broken\s+pipe)\b/i.test(
        combined,
      ) ||
      /信号终止|被信号/.test(combined) ||
      /\[pruned\]|\bcould\s+not\s+be\s+pruned\b|\bcannot\s+lock\s+ref\b|\bfailed\s+to\s+delete\b|\bunable\s+to\s+delete\b|\bpacked-refs\b/i.test(
        combined,
      )
    ) {
      return true;
    }
    if (error.code === 'IoError' || error.code === 'Internal') {
      return true;
    }
  }
  return false;
}

/** 深度解析远端操作失败错误中的多步回滚、部分写入、写后重扫失败与进程退出未确认标记 */
export function inspectRemoteOperationError(
  error: CommandError,
): RemoteErrorInspection {
  const details = readDetailsRecord(error);
  const wave3 = inspectWave3ErrorRecovery(error);
  const rollbackAttempted =
    details !== null && Reflect.get(details, 'rollbackAttempted') === true;
  const rawRollbackSucceeded =
    details !== null ? Reflect.get(details, 'rollbackSucceeded') : undefined;
  const rollbackSucceeded =
    typeof rawRollbackSucceeded === 'boolean' ? rawRollbackSucceeded : null;
  const rawRollbackError =
    details !== null ? Reflect.get(details, 'rollbackError') : undefined;
  const rollbackError =
    typeof rawRollbackError === 'string' && rawRollbackError.trim().length > 0
      ? redactActivityText(rawRollbackError.trim())
      : null;
  const rawSkippedReason =
    details !== null ? Reflect.get(details, 'rollbackSkippedReason') : undefined;
  const rollbackSkippedReason =
    typeof rawSkippedReason === 'string' && rawSkippedReason.trim().length > 0
      ? rawSkippedReason.trim()
      : null;
  const rawCompletedAction =
    details !== null ? Reflect.get(details, 'completedAction') : undefined;
  const completedAction =
    typeof rawCompletedAction === 'string' &&
    rawCompletedAction.trim().length > 0
      ? rawCompletedAction.trim()
      : null;
  const rawPostProbeError =
    details !== null ? Reflect.get(details, 'postProbeError') : undefined;
  const postProbeError =
    typeof rawPostProbeError === 'string' && rawPostProbeError.trim().length > 0
      ? redactActivityText(rawPostProbeError.trim())
      : null;
  const knownOutcome = readRemoteKnownOutcome(details);
  const exitUnconfirmed =
    (details !== null && Reflect.get(details, 'exitUnconfirmed') === true) ||
    wave3.clientProcessState === 'exit_unconfirmed' ||
    rollbackSkippedReason === 'exit_unconfirmed';
  const refreshFailed =
    wave3.refreshFailed ||
    wave3.reason === 'post_write_rescan_failed' ||
    wave3.rescanError !== null;
  const writeSucceeded =
    wave3.writeSucceeded &&
    !exitUnconfirmed &&
    rollbackSucceeded !== false &&
    rollbackError === null &&
    !wave3.partialWrite;
  const writeSucceededButRefreshFailed =
    writeSucceeded && (refreshFailed || wave3.needsRecovery);
  const partialWrite =
    !writeSucceededButRefreshFailed &&
    (wave3.partialWrite ||
      rollbackSucceeded === false ||
      rollbackError !== null ||
      exitUnconfirmed);
  const writeOutcomeUncertain =
    !writeSucceededButRefreshFailed &&
    (wave3.writeOutcomeUncertain || exitUnconfirmed || partialWrite);
  const needsRecovery =
    wave3.needsRecovery ||
    writeSucceededButRefreshFailed ||
    exitUnconfirmed ||
    rollbackSucceeded === false ||
    rollbackError !== null;

  return {
    rollbackAttempted,
    rollbackSucceeded,
    rollbackError,
    rollbackSkippedReason,
    partialWrite,
    exitUnconfirmed,
    writeOutcomeUncertain,
    needsRecovery,
    writeSucceeded,
    refreshFailed,
    autoRetryAllowed: wave3.autoRetryAllowed,
    completedAction,
    knownOutcome,
    postProbeError,
    writeSucceededButRefreshFailed,
    actualRemoteState: extractActualRemoteState(details),
  };
}

/** 将远端操作失败错误格式化为清晰、脱敏、区分已完成刷新失败/回滚/部分写入/不确定态的中文反馈 */
export function formatRemoteOperationFailure(
  actionLabel: string,
  error: CommandError,
): {
  readonly title: string;
  readonly message: string;
  readonly nextStep: string | null;
  readonly inspection: RemoteErrorInspection;
} {
  const safeErr = redactCommandError(error);
  const inspection = inspectRemoteOperationError(safeErr);

  if (inspection.exitUnconfirmed) {
    const rbSuffix =
      inspection.rollbackError !== null
        ? `；先前补偿异常：${inspection.rollbackError}`
        : '';
    return {
      title: `${actionLabel}结果不确定（子进程退出未确认）`,
      message: `${safeErr.message}${rbSuffix}。系统已立即停止后续配置补偿写入以防损坏 .git/config。`,
      nextStep:
        '已锁定仓库写入口，请先点击顶部「刷新恢复」核对最新远端配置与分支追踪状态后再手动处理。',
      inspection,
    };
  }

  if (inspection.writeSucceededButRefreshFailed) {
    const known = inspection.knownOutcome;
    const outcomeParts: string[] = [];
    if (known !== null) {
      if (known.previousRemoteName && known.affectedRemoteName) {
        outcomeParts.push(
          `远端已从 ${known.previousRemoteName} 重命名为 ${known.affectedRemoteName}`,
        );
      } else if (known.affectedRemoteName) {
        outcomeParts.push(`目标远端 ${known.affectedRemoteName}`);
      }
      if (known.removedTrackingBranches.length > 0) {
        outcomeParts.push(
          `已移除 ${known.removedTrackingBranches.length} 条本地追踪分支`,
        );
      }
      if (known.affectedUpstreamBranches.length > 0) {
        outcomeParts.push(
          `已影响 ${known.affectedUpstreamBranches.length} 条本地分支上游配置`,
        );
      }
    }
    const outcomeClause =
      outcomeParts.length > 0 ? `（${outcomeParts.join('，')}）` : '';
    const probeClause =
      inspection.postProbeError !== null
        ? `；元数据复读异常：${inspection.postProbeError}`
        : '';
    return {
      title: `${actionLabel}已完成，刷新失败`,
      message: `${actionLabel}已完成${outcomeClause}，但写后状态重扫失败：${safeErr.message}${probeClause}。`,
      nextStep:
        '请勿重复执行此操作；已锁定写入口，请点击顶部「刷新恢复」核实最新远端配置与仓库状态。',
      inspection,
    };
  }

  if (
    inspection.rollbackAttempted &&
    (inspection.rollbackSucceeded === false || inspection.rollbackError !== null)
  ) {
    const rbDetail =
      inspection.rollbackError !== null
        ? `回滚失败原因：${inspection.rollbackError}。`
        : '多步配置回滚未能完成。';
    return {
      title: `${actionLabel}部分失败且自动回滚未完成`,
      message: `${safeErr.message} ${rbDetail}仓库可能残留部分远端配置变更。`,
      nextStep:
        '禁止自动重试；已锁定写入口，请先点击「刷新恢复」核对远端 Fetch/Push URL 与配置文件状态。',
      inspection,
    };
  }

  if (inspection.rollbackAttempted && inspection.rollbackSucceeded === true) {
    return {
      title: `${actionLabel}失败（已自动回滚）`,
      message: `${safeErr.message}（中间改动已自动回滚，原远端配置保持完整。）`,
      nextStep: '请核对错误信息并修正参数后重试。',
      inspection,
    };
  }

  if (safeErr.code === 'StaleState') {
    return {
      title: `${actionLabel}已中止（远端配置或状态已漂移）`,
      message: safeErr.message,
      nextStep: '远端配置在外部发生了变化，已触发刷新，请核对最新配置后再试。',
      inspection,
    };
  }

  if (safeErr.code === 'ExternalLock') {
    return {
      title: `${actionLabel}被外部 Git 锁阻塞`,
      message: safeErr.message,
      nextStep: '请等待外部 Git 进程结束后重试（客户端不会删除外部锁文件）。',
      inspection,
    };
  }

  if (safeErr.code === 'AuthFailed') {
    return {
      title: `${actionLabel}身份认证失败`,
      message: safeErr.message,
      nextStep: '请检查系统凭据助手、SSH 密钥或远端访问权限后重试。',
      inspection,
    };
  }

  return {
    title: `${actionLabel}失败`,
    message: `[${safeErr.code}] ${safeErr.message}`,
    nextStep: inspection.needsRecovery
      ? '写后状态需恢复核对，请点击顶部「刷新恢复」后再继续。'
      : '请核对输入参数与错误详情后重试。',
    inspection,
  };
}
