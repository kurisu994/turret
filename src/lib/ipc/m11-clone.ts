// Init/Clone 请求、阶段流式帧 DTO 与帧序列/请求校验

import type { CommandError } from './errors';
import type { RepoSnapshot } from './models';
import type { M11ValidationResult } from './validation';
import {
  MAX_JS_SAFE_INT,
  MIN_EXPECTED_STATE_VERSION,
  isNonEmptyCleanString,
  isPlainObject,
  isSafeNonNegativeInt,
  isTerminalFrameKind,
  isValidCommandErrorValue,
  isValidExpectedStateVersion,
  isValidPercent,
  validateOptionalGitArgField,
  validateRequiredNonEmptyField,
} from './validation';
import type { SyncAuthMode } from './m11-sync';
import { SYNC_AUTH_MODES, isSyncAuthMode } from './m11-sync';

/** 初始化新仓库请求 */
export interface InitRepoRequest {
  targetPath: string;
  defaultBranch: string | null;
  operationId: string;
}

/** 初始化新仓库响应 */
export interface InitRepoResponse {
  repoId: string;
  worktreePath: string;
  gitDirPath: string;
  defaultBranch: string;
  snapshot: RepoSnapshot;
}

/** Clone 执行阶段枚举常量 */
export const CLONE_PHASES = [
  'Preparing',
  'Enumerating',
  'Counting',
  'Compressing',
  'Receiving',
  'Resolving',
  'CheckingOut',
  'Verifying',
  'Delivering',
  'CleaningUp',
] as const;

/** Clone 执行阶段类型 */
export type ClonePhase = (typeof CLONE_PHASES)[number];

/** Clone 失败或取消后的临时目录清理状态常量 */
export const CLONE_CLEANUP_STATUSES = [
  'NotNeeded',
  'Cleaned',
  'RetainedUncertain',
  'CleanupFailed',
] as const;

/** Clone 失败或取消后的临时目录清理状态类型 */
export type CloneCleanupStatus = (typeof CLONE_CLEANUP_STATUSES)[number];

/** Clone 终态类别 */
export type CloneTerminalKind = 'completed' | 'failed' | 'cancelled';

/** 克隆远程仓库请求 */
export interface CloneRepoRequest {
  remoteUrl: string;
  targetPath: string;
  branch: string | null;
  authMode: SyncAuthMode;
  operationId: string;
}

/** Clone 流式通道帧（按 kind 判别联合，终态严格互斥） */
export type CloneStreamFrame =
  | {
      kind: 'progress';
      operationId: string;
      seq: number;
      phase: ClonePhase;
      percent: number | null;
      received: number | null;
      total: number | null;
      message: string | null;
    }
  | {
      kind: 'completed';
      operationId: string;
      seq: number;
      repoId: string;
      worktreePath: string;
      canonicalGitDirPath: string;
      stateVersion: number;
    }
  | {
      kind: 'failed';
      operationId: string;
      seq: number;
      error: CommandError;
      cleanupStatus: CloneCleanupStatus;
      retainedTempPath: string | null;
    }
  | {
      kind: 'cancelled';
      operationId: string;
      seq: number;
      cleanupStatus: CloneCleanupStatus;
      retainedTempPath: string | null;
    };

/** Clone 终态帧联合类型 */
export type CloneTerminalFrame = Extract<
  CloneStreamFrame,
  { kind: 'completed' | 'failed' | 'cancelled' }
>;

/** 克隆远程仓库终态响应 */
export interface CloneRepoResponse {
  operationId: string;
  terminalKind: CloneTerminalKind;
  repoId: string | null;
  worktreePath: string | null;
  cleanupStatus: CloneCleanupStatus;
  retainedTempPath: string | null;
}

/** 取消克隆操作请求 */
export interface CloneCancelRequest {
  operationId: string;
}

/** 取消克隆操作响应 */
export interface CloneCancelResponse {
  operationId: string;
  accepted: boolean;
  alreadyTerminal: boolean;
  cleanupStatus: CloneCleanupStatus;
  retainedTempPath: string | null;
}

const CLONE_PHASE_SET: ReadonlySet<string> = new Set(CLONE_PHASES);
const CLONE_CLEANUP_STATUS_SET: ReadonlySet<string> = new Set(
  CLONE_CLEANUP_STATUSES,
);

/** 判定给定值是否为合法的 ClonePhase */
export function isClonePhase(value: unknown): value is ClonePhase {
  return typeof value === 'string' && CLONE_PHASE_SET.has(value);
}

/** 判定给定值是否为合法的 CloneCleanupStatus */
export function isCloneCleanupStatus(
  value: unknown,
): value is CloneCleanupStatus {
  return typeof value === 'string' && CLONE_CLEANUP_STATUS_SET.has(value);
}

/**
 * 严格判定未知值是否为完整的 CloneStreamFrame（P2-03 / P1-09 / P2-02）：
 * - 逐变体校验全部必填字段、类型与整数安全边界，拒绝 `{ kind: 'completed' }` 等残缺帧；
 * - 进度帧要求 `percent` 为 `null` 或 `0..=100` 整数；`total` 非 `null` 时必须 `> 0` 且 `received <= total`；
 * - 若 `total` 为 `null` 或 `0`，则 `percent` 必须为 `null`。
 */
export function isCloneStreamFrame(frame: unknown): frame is CloneStreamFrame {
  if (!isPlainObject(frame)) {
    return false;
  }

  const kind: unknown = Reflect.get(frame, 'kind');
  const operationId: unknown = Reflect.get(frame, 'operationId');
  const seq: unknown = Reflect.get(frame, 'seq');

  if (!isNonEmptyCleanString(operationId)) {
    return false;
  }
  if (!isSafeNonNegativeInt(seq) || seq < 1) {
    return false;
  }

  switch (kind) {
    case 'progress': {
      const phase: unknown = Reflect.get(frame, 'phase');
      const percent: unknown = Reflect.get(frame, 'percent');
      const received: unknown = Reflect.get(frame, 'received');
      const total: unknown = Reflect.get(frame, 'total');
      const message: unknown = Reflect.get(frame, 'message');

      if (!isClonePhase(phase)) {
        return false;
      }
      if (percent !== null && !isValidPercent(percent)) {
        return false;
      }
      if (received !== null && !isSafeNonNegativeInt(received)) {
        return false;
      }
      if (total !== null && (!isSafeNonNegativeInt(total) || total <= 0)) {
        return false;
      }
      if (total === null && percent !== null) {
        return false;
      }
      if (total !== null && received !== null && received > total) {
        return false;
      }
      if (message !== null && typeof message !== 'string') {
        return false;
      }
      return true;
    }
    case 'completed': {
      const repoId: unknown = Reflect.get(frame, 'repoId');
      const worktreePath: unknown = Reflect.get(frame, 'worktreePath');
      const canonicalGitDirPath: unknown = Reflect.get(
        frame,
        'canonicalGitDirPath',
      );
      const stateVersion: unknown = Reflect.get(frame, 'stateVersion');

      return (
        isNonEmptyCleanString(repoId) &&
        isNonEmptyCleanString(worktreePath) &&
        isNonEmptyCleanString(canonicalGitDirPath) &&
        isValidExpectedStateVersion(stateVersion)
      );
    }
    case 'failed': {
      const error: unknown = Reflect.get(frame, 'error');
      const cleanupStatus: unknown = Reflect.get(frame, 'cleanupStatus');
      const retainedTempPath: unknown = Reflect.get(frame, 'retainedTempPath');

      return (
        isValidCommandErrorValue(error) &&
        isCloneCleanupStatus(cleanupStatus) &&
        (retainedTempPath === null || isNonEmptyCleanString(retainedTempPath))
      );
    }
    case 'cancelled': {
      const cleanupStatus: unknown = Reflect.get(frame, 'cleanupStatus');
      const retainedTempPath: unknown = Reflect.get(frame, 'retainedTempPath');

      return (
        isCloneCleanupStatus(cleanupStatus) &&
        (retainedTempPath === null || isNonEmptyCleanString(retainedTempPath))
      );
    }
    default:
      return false;
  }
}

/** 严格判定未知值是否为完整的 Clone 终态帧（completed / failed / cancelled） */
export function isCloneTerminalFrame(
  frame: unknown,
): frame is CloneTerminalFrame {
  if (!isCloneStreamFrame(frame)) {
    return false;
  }
  return (
    frame.kind === 'completed' ||
    frame.kind === 'failed' ||
    frame.kind === 'cancelled'
  );
}

/**
 * 校验 Clone 流式帧序列契约：
 * - 按 operationId 独立分组校验 seq 为 `1..=MAX_JS_SAFE_INT` 的安全整数且严格递增；
 * - 每个 operationId 最多出现 1 个终态帧且终态必须位于该流末尾（拒绝重复终态与终态后追帧）；
 * - 逐变体严格校验必填字段、整数范围与进度不变量（`total > 0`、`received <= total`、`total` 为 `null`/`0` 时 `percent` 必须为 `null`、`percent` 为 `0..=100` 整数）。
 */
export function validateCloneStreamSequence(
  frames: readonly CloneStreamFrame[],
): M11ValidationResult {
  const errors: string[] = [];
  if (!Array.isArray(frames)) {
    return { ok: false, errors: ['frames 必须为数组。'] };
  }

  const stateByOp = new Map<
    string,
    { lastSeq: number | null; terminalKind: CloneTerminalKind | null }
  >();

  for (let index = 0; index < frames.length; index += 1) {
    const rawFrame: unknown = frames[index];
    if (!isPlainObject(rawFrame)) {
      errors.push(`frames[${index}]: 帧必须为普通对象。`);
      continue;
    }

    const opId: unknown = Reflect.get(rawFrame, 'operationId');
    const opLabel = isNonEmptyCleanString(opId) ? opId : '<invalid-operationId>';
    if (!isNonEmptyCleanString(opId)) {
      errors.push(
        `frames[${index}]: operationId 必须为非空且不含控制字符的字符串。`,
      );
    }

    let opState: {
      lastSeq: number | null;
      terminalKind: CloneTerminalKind | null;
    } | null = null;
    if (isNonEmptyCleanString(opId)) {
      opState = stateByOp.get(opId) ?? null;
      if (opState === null) {
        opState = { lastSeq: null, terminalKind: null };
        stateByOp.set(opId, opState);
      }
    }

    const seq: unknown = Reflect.get(rawFrame, 'seq');
    if (!isSafeNonNegativeInt(seq) || seq < 1) {
      errors.push(
        `frames[${index}] (${opLabel}): seq 必须为 1..=${MAX_JS_SAFE_INT} 范围内的安全整数。`,
      );
    } else if (opState !== null) {
      if (opState.lastSeq !== null && seq <= opState.lastSeq) {
        errors.push(
          `frames[${index}] (${opLabel}): seq ${seq} 必须在 ${opState.lastSeq} 之后严格递增。`,
        );
      } else {
        opState.lastSeq = seq;
      }
    }

    const kind: unknown = Reflect.get(rawFrame, 'kind');
    if (opState !== null) {
      if (opState.terminalKind !== null) {
        if (isTerminalFrameKind(kind)) {
          errors.push(
            `frames[${index}] (${opLabel}): 禁止重复终态帧 (duplicate terminal "${kind}" after "${opState.terminalKind}")。`,
          );
        } else {
          errors.push(
            `frames[${index}] (${opLabel}): 终态后追帧 (frame "${String(kind)}" received after terminal "${opState.terminalKind}")。`,
          );
        }
      } else if (isTerminalFrameKind(kind)) {
        opState.terminalKind = kind;
      }
    }

    if (kind === 'progress') {
      const phase: unknown = Reflect.get(rawFrame, 'phase');
      const received: unknown = Reflect.get(rawFrame, 'received');
      const total: unknown = Reflect.get(rawFrame, 'total');
      const percent: unknown = Reflect.get(rawFrame, 'percent');
      const message: unknown = Reflect.get(rawFrame, 'message');

      if (!isClonePhase(phase)) {
        errors.push(
          `frames[${index}] (${opLabel}): 非法 ClonePhase "${String(phase)}"。`,
        );
      }
      if (received !== null && !isSafeNonNegativeInt(received)) {
        errors.push(
          `frames[${index}] (${opLabel}): received 必须为 null 或 0..=${MAX_JS_SAFE_INT} 安全整数。`,
        );
      }
      if (total !== null && (!isSafeNonNegativeInt(total) || total <= 0)) {
        errors.push(
          `frames[${index}] (${opLabel}): total 若非 null 必须为 > 0 且 <= ${MAX_JS_SAFE_INT} 的安全整数。`,
        );
      }
      if ((total === null || total === 0) && percent !== null) {
        errors.push(
          `frames[${index}] (${opLabel}): 未知总量（total === null 或 total === 0）时 percent 必须为 null。`,
        );
      }
      if (percent !== null && !isValidPercent(percent)) {
        errors.push(
          `frames[${index}] (${opLabel}): percent 必须为 null 或 0..=100 整数。`,
        );
      }
      if (
        isSafeNonNegativeInt(total) &&
        total > 0 &&
        isSafeNonNegativeInt(received) &&
        received > total
      ) {
        errors.push(
          `frames[${index}] (${opLabel}): received (${received}) 不得大于 total (${total})。`,
        );
      }
      if (message !== null && typeof message !== 'string') {
        errors.push(
          `frames[${index}] (${opLabel}): message 必须为 null 或字符串。`,
        );
      }
    } else if (kind === 'completed') {
      const repoId: unknown = Reflect.get(rawFrame, 'repoId');
      const worktreePath: unknown = Reflect.get(rawFrame, 'worktreePath');
      const canonicalGitDirPath: unknown = Reflect.get(
        rawFrame,
        'canonicalGitDirPath',
      );
      const stateVersion: unknown = Reflect.get(rawFrame, 'stateVersion');

      if (!isNonEmptyCleanString(repoId)) {
        errors.push(
          `frames[${index}] (${opLabel}): completed 帧缺少合法 repoId。`,
        );
      }
      if (!isNonEmptyCleanString(worktreePath)) {
        errors.push(
          `frames[${index}] (${opLabel}): completed 帧缺少合法 worktreePath。`,
        );
      }
      if (!isNonEmptyCleanString(canonicalGitDirPath)) {
        errors.push(
          `frames[${index}] (${opLabel}): completed 帧缺少合法 canonicalGitDirPath。`,
        );
      }
      if (!isValidExpectedStateVersion(stateVersion)) {
        errors.push(
          `frames[${index}] (${opLabel}): completed 帧 stateVersion 必须为 ${MIN_EXPECTED_STATE_VERSION}..=${MAX_JS_SAFE_INT} 安全整数。`,
        );
      }
    } else if (kind === 'failed') {
      const error: unknown = Reflect.get(rawFrame, 'error');
      const cleanupStatus: unknown = Reflect.get(rawFrame, 'cleanupStatus');
      const retainedTempPath: unknown = Reflect.get(rawFrame, 'retainedTempPath');

      if (!isValidCommandErrorValue(error)) {
        errors.push(
          `frames[${index}] (${opLabel}): failed 帧缺少合法 CommandError。`,
        );
      }
      if (!isCloneCleanupStatus(cleanupStatus)) {
        errors.push(
          `frames[${index}] (${opLabel}): 非法 cleanupStatus "${String(cleanupStatus)}"。`,
        );
      }
      if (retainedTempPath !== null && !isNonEmptyCleanString(retainedTempPath)) {
        errors.push(
          `frames[${index}] (${opLabel}): retainedTempPath 必须为 null 或非空无控制字符字符串。`,
        );
      }
    } else if (kind === 'cancelled') {
      const cleanupStatus: unknown = Reflect.get(rawFrame, 'cleanupStatus');
      const retainedTempPath: unknown = Reflect.get(rawFrame, 'retainedTempPath');

      if (!isCloneCleanupStatus(cleanupStatus)) {
        errors.push(
          `frames[${index}] (${opLabel}): 非法 cleanupStatus "${String(cleanupStatus)}"。`,
        );
      }
      if (retainedTempPath !== null && !isNonEmptyCleanString(retainedTempPath)) {
        errors.push(
          `frames[${index}] (${opLabel}): retainedTempPath 必须为 null 或非空无控制字符字符串。`,
        );
      }
    } else {
      errors.push(
        `frames[${index}] (${opLabel}): 未知 CloneStreamFrame kind "${String(kind)}"。`,
      );
    }
  }

  return { ok: errors.length === 0, errors };
}

/** 校验克隆仓库请求参数 */
export function validateCloneRequest(
  request: CloneRepoRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['CloneRepoRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.remoteUrl, 'remoteUrl', errors);
  if (
    typeof request.remoteUrl === 'string' &&
    request.remoteUrl.trim().startsWith('-')
  ) {
    errors.push("remoteUrl 不得以 '-' 开头（防止 Git CLI 选项注入）。");
  }
  validateRequiredNonEmptyField(request.targetPath, 'targetPath', errors);
  validateOptionalGitArgField(request.branch, 'branch', errors);
  if (!isSyncAuthMode(request.authMode)) {
    errors.push(`authMode 必须为 ${SYNC_AUTH_MODES.join(' / ')} 之一。`);
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);

  return { ok: errors.length === 0, errors };
}

/** 校验初始化新仓库请求参数 */
export function validateInitRepoRequest(
  request: InitRepoRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['InitRepoRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.targetPath, 'targetPath', errors);
  validateOptionalGitArgField(request.defaultBranch, 'defaultBranch', errors);
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);

  return { ok: errors.length === 0, errors };
}

/** 校验取消克隆请求参数 */
export function validateCloneCancelRequest(
  request: CloneCancelRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['CloneCancelRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  return { ok: errors.length === 0, errors };
}
