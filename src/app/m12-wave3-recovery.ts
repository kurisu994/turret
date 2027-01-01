// Wave 3B 写操作恢复锁识别与错误脱敏公共工具（与 Wave 2B 恢复锁原子配对严格对齐）
import type { CommandError } from '$lib/ipc';
import { extractRecoveryDetailsFromError } from './sync-outcome';

/** Wave 3B 写操作错误恢复判定结果 */
export interface Wave3ErrorRecoveryInspection {
  readonly needsRecovery: boolean;
  readonly writeOutcomeUncertain: boolean;
  readonly writeSucceeded: boolean;
  readonly refreshFailed: boolean;
  readonly processSpawned: boolean;
  readonly remoteWritePossible: boolean;
  readonly partialWrite: boolean;
  readonly porcelainIncomplete: boolean;
  readonly autoRetryAllowed: boolean | null;
  readonly remoteOutcomeUncertain: boolean;
  readonly clientProcessState: string | null;
  readonly observedRemoteState: string | null;
  readonly observedRemoteOid: string | null;
  readonly rescanError: string | null;
  readonly reason: string | null;
}

const UNCERTAIN_OR_RECOVERY_REASONS: ReadonlySet<string> = new Set([
  'process_exit_unconfirmed',
  'session_closed_after_write_completed',
  'revert_abort_did_not_rewind_head',
  'revert_abort_incomplete_cleanup',
  'stash_pop_post_probe_failed',
  'post_write_rescan_failed',
  'partial_force_push_outcome',
  'porcelain_stream_incomplete',
  'unexpected_force_push_porcelain',
]);

const FORCE_PUSH_UNCERTAIN_REASONS: ReadonlySet<string> = new Set([
  'partial_force_push_outcome',
  'porcelain_stream_incomplete',
  'unexpected_force_push_porcelain',
]);

function readDetailString(
  details: Record<string, unknown> | null,
  key: string,
): string | null {
  if (details === null) {
    return null;
  }
  const raw: unknown = Reflect.get(details, key);
  if (typeof raw === 'string' && raw.trim().length > 0) {
    return raw.trim();
  }
  return null;
}

function readDetailBool(
  details: Record<string, unknown> | null,
  key: string,
): boolean {
  if (details === null) {
    return false;
  }
  return Reflect.get(details, key) === true;
}

function readDetailOptionalBool(
  details: Record<string, unknown> | null,
  key: string,
): boolean | null {
  if (details === null) {
    return null;
  }
  const raw: unknown = Reflect.get(details, key);
  return typeof raw === 'boolean' ? raw : null;
}

function readDetailPositiveNumber(
  details: Record<string, unknown> | null,
  key: string,
): boolean {
  if (details === null) {
    return false;
  }
  const raw: unknown = Reflect.get(details, key);
  return typeof raw === 'number' && Number.isFinite(raw) && raw > 0;
}

/**
 * 统一从 Wave 3A/3B 命令错误中提取写后恢复锁与结果不确定性信号：
 * - 覆盖 `needsRecovery`、`refreshFailed`、`writeOutcomeUncertain`、`uncertainOutcome`、
 *   `needsManualRecovery`、`rollbackFailed`、`processSpawned` 异常/在途取消、
 *   `remoteWritePossible`、`partialWrite`、`porcelainIncomplete`、`stdoutStreamIncomplete`、
 *   `stdoutTruncated`、协议畸形/截断信号、`autoRetryAllowed === false` 伴随不确定原因、
 *   `clientProcessState === 'exit_unconfirmed'` 与 `remoteOutcome` 不确定态；
 * - 启动前取消（`clientProcessState === 'not_started'` 或 `processSpawned === false` 且无其他不确定标记）不误判为不确定态。
 */
export function inspectWave3ErrorRecovery(
  error: CommandError,
): Wave3ErrorRecoveryInspection {
  const base = extractRecoveryDetailsFromError(error);
  const details =
    error.details !== null &&
    typeof error.details === 'object' &&
    !Array.isArray(error.details)
      ? (error.details as Record<string, unknown>)
      : null;

  const reason = readDetailString(details, 'reason');
  const refreshFailed = readDetailBool(details, 'refreshFailed');
  const processSpawned = readDetailBool(details, 'processSpawned');
  const remoteWritePossible = readDetailBool(details, 'remoteWritePossible');
  const partialWrite = readDetailBool(details, 'partialWrite');
  const porcelainIncomplete =
    readDetailBool(details, 'porcelainIncomplete') ||
    readDetailBool(details, 'stdoutStreamIncomplete') ||
    readDetailBool(details, 'stdoutTruncated') ||
    readDetailBool(details, 'oversizedLineTruncated') ||
    readDetailBool(details, 'nonUtf8Detected') ||
    readDetailBool(details, 'nulByteDetected') ||
    readDetailBool(details, 'unterminatedTrailingLine') ||
    readDetailPositiveNumber(details, 'malformedTabLineCount');
  const autoRetryAllowed = readDetailOptionalBool(details, 'autoRetryAllowed');
  const clientProcessState = readDetailString(details, 'clientProcessState');
  const observedRemoteState = readDetailString(details, 'observedRemoteState');
  const observedRemoteOid = readDetailString(details, 'observedRemoteOid');
  const remoteOutcome = readDetailString(details, 'remoteOutcome');
  const completionStatus = readDetailString(details, 'completionStatus');

  const isForcePushUncertainReason =
    reason !== null && FORCE_PUSH_UNCERTAIN_REASONS.has(reason);
  const remoteOutcomeUncertain =
    remoteWritePossible ||
    partialWrite ||
    porcelainIncomplete ||
    isForcePushUncertainReason ||
    (remoteOutcome !== null && remoteOutcome.startsWith('uncertain_')) ||
    clientProcessState === 'exit_unconfirmed';

  const explicitUncertain =
    readDetailBool(details, 'writeOutcomeUncertain') ||
    readDetailBool(details, 'uncertainOutcome') ||
    readDetailBool(details, 'needsManualRecovery') ||
    readDetailBool(details, 'rollbackFailed') ||
    readDetailBool(details, 'preservationUncertain') ||
    completionStatus === 'OutcomeUnknown' ||
    remoteOutcomeUncertain ||
    (error.code === 'Cancelled' && processSpawned);

  const reasonRequiresRecovery =
    reason !== null && UNCERTAIN_OR_RECOVERY_REASONS.has(reason);

  const writeOutcomeUncertain = explicitUncertain || reasonRequiresRecovery;
  const needsRecovery =
    base.needsRecovery ||
    base.rescanError !== null ||
    refreshFailed ||
    writeOutcomeUncertain;

  return {
    needsRecovery,
    writeOutcomeUncertain,
    writeSucceeded:
      base.writeSucceeded || readDetailBool(details, 'writeCompleted'),
    refreshFailed,
    processSpawned,
    remoteWritePossible,
    partialWrite,
    porcelainIncomplete,
    autoRetryAllowed,
    remoteOutcomeUncertain,
    clientProcessState,
    observedRemoteState,
    observedRemoteOid,
    rescanError: base.rescanError,
    reason,
  };
}

/** 构造被恢复锁阻断的标准 StaleState 错误 */
export function createRecoveryBlockedError(reason: string | null): CommandError {
  return {
    code: 'StaleState',
    message:
      reason ??
      '当前仓库处于写后待恢复状态，请先手动刷新核对仓库状态后再执行写操作。',
    retryable: true,
    details: {
      needsRecovery: true,
      blockedByRecoveryLock: true,
    },
  };
}

/** 构造被并发模态或忙碌态阻断的错误 */
export function createBusyOrModalBlockedError(message: string): CommandError {
  return {
    code: 'InvalidInput',
    message,
    retryable: false,
    details: {
      blockedByUiGuard: true,
    },
  };
}
