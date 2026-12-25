// 远程同步认证/策略 DTO、流式帧序列与 Fetch/Pull/Push 请求校验

import type { CommandError } from './errors';
import type { RepoSnapshot } from './models';
import type { RefTreeSnapshot } from './m11-refs';
import type { CloneTerminalKind } from './m11-clone';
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
  validateExpectedStateVersionField,
  validateOptionalGitArgField,
  validateRequiredGitArgField,
  validateRequiredNonEmptyField,
} from './validation';

/** 远程同步认证模式常量 */
export const SYNC_AUTH_MODES = [
  'foregroundInteractive',
  'nonInteractive',
] as const;

/** 远程同步认证模式类型 */
export type SyncAuthMode = (typeof SYNC_AUTH_MODES)[number];

/** Pull 拉取策略常量 */
export const PULL_STRATEGIES = ['merge', 'rebase'] as const;

/** Pull 拉取策略类型 */
export type PullStrategy = (typeof PULL_STRATEGIES)[number];

/** 远程 Fetch 请求 */
export interface FetchRequest {
  repoId: string;
  remoteName: string | null;
  prune: boolean;
  authMode: SyncAuthMode;
  operationId: string;
  expectedStateVersion: number;
}

/** 远程 Pull 请求 */
export interface PullRequest {
  repoId: string;
  remoteName: string | null;
  branchName: string | null;
  strategy: PullStrategy;
  authMode: SyncAuthMode;
  operationId: string;
  expectedStateVersion: number;
}

/** 远程 Push 请求 */
export interface PushRequest {
  repoId: string;
  remoteName: string | null;
  branchName: string | null;
  setUpstream: boolean;
  publish: boolean;
  authMode: SyncAuthMode;
  operationId: string;
  expectedStateVersion: number;
}

/** 远程同步流式通道帧（按 kind 判别联合） */
export type SyncStreamFrame =
  | {
      kind: 'progress';
      operationId: string;
      seq: number;
      phase: string;
      percent: number | null;
      message: string | null;
    }
  | {
      kind: 'authWaiting';
      operationId: string;
      seq: number;
      promptHint: string | null;
    }
  | {
      kind: 'completed';
      operationId: string;
      seq: number;
      stateVersion: number;
    }
  | {
      kind: 'failed';
      operationId: string;
      seq: number;
      error: CommandError;
    }
  | {
      kind: 'cancelled';
      operationId: string;
      seq: number;
    };

/** 远程同步终态帧联合类型 */
export type SyncTerminalFrame = Extract<
  SyncStreamFrame,
  { kind: 'completed' | 'failed' | 'cancelled' }
>;

/** 远程同步终态响应 */
export interface SyncOperationResponse {
  operationId: string;
  snapshot: RepoSnapshot;
  refs: RefTreeSnapshot;
  rejectedNonFastForward: boolean;
  hasConflicts: boolean;
  diagnosticOutput: string;
  /** 写入已成功但写后快照/引用刷新失败时的标记（后端为 false 时序列化省略） */
  refreshFailed?: boolean;
  /** 写入成功后的刷新失败原因摘要（后端为 None 时序列化省略） */
  refreshError?: string | null;
}

const SYNC_AUTH_MODE_SET: ReadonlySet<string> = new Set(SYNC_AUTH_MODES);
const PULL_STRATEGY_SET: ReadonlySet<string> = new Set(PULL_STRATEGIES);

/** 判定给定值是否为合法的 SyncAuthMode */
export function isSyncAuthMode(value: unknown): value is SyncAuthMode {
  return typeof value === 'string' && SYNC_AUTH_MODE_SET.has(value);
}

/** 判定给定值是否为合法的 PullStrategy */
export function isPullStrategy(value: unknown): value is PullStrategy {
  return typeof value === 'string' && PULL_STRATEGY_SET.has(value);
}

/**
 * 严格判定未知值是否为完整的 SyncStreamFrame（P2-03 / P1-09）：
 * - 逐变体校验全部必填字段、类型与整数安全边界，拒绝 `{ kind: 'completed' }` 等残缺帧；
 * - 进度帧要求 `phase` 非空且无控制字符、`percent` 为 `null` 或 `0..=100` 整数；
 * - `completed` 要求 `stateVersion` 在 `MIN_EXPECTED_STATE_VERSION..=MAX_JS_SAFE_INT` 内。
 */
export function isSyncStreamFrame(frame: unknown): frame is SyncStreamFrame {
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
      const message: unknown = Reflect.get(frame, 'message');

      if (!isNonEmptyCleanString(phase)) {
        return false;
      }
      if (percent !== null && !isValidPercent(percent)) {
        return false;
      }
      if (message !== null && typeof message !== 'string') {
        return false;
      }
      return true;
    }
    case 'authWaiting': {
      const promptHint: unknown = Reflect.get(frame, 'promptHint');
      return promptHint === null || typeof promptHint === 'string';
    }
    case 'completed': {
      const stateVersion: unknown = Reflect.get(frame, 'stateVersion');
      return isValidExpectedStateVersion(stateVersion);
    }
    case 'failed': {
      const error: unknown = Reflect.get(frame, 'error');
      return isValidCommandErrorValue(error);
    }
    case 'cancelled':
      return true;
    default:
      return false;
  }
}

/** 严格判定未知值是否为完整的远程同步终态帧（completed / failed / cancelled） */
export function isSyncTerminalFrame(
  frame: unknown,
): frame is SyncTerminalFrame {
  if (!isSyncStreamFrame(frame)) {
    return false;
  }
  return (
    frame.kind === 'completed' ||
    frame.kind === 'failed' ||
    frame.kind === 'cancelled'
  );
}

/**
 * 校验远程同步流式帧序列契约（Fetch / Pull / Push）：
 * - 按 operationId 独立分组校验 seq 为 `1..=MAX_JS_SAFE_INT` 的安全整数且严格递增；
 * - 每个 operationId 最多出现 1 个终态帧且位于末尾；
 * - 逐变体校验全部必填字段与整数安全上界。
 */
export function validateSyncStreamSequence(
  frames: readonly SyncStreamFrame[],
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
      const percent: unknown = Reflect.get(rawFrame, 'percent');
      const message: unknown = Reflect.get(rawFrame, 'message');

      if (!isNonEmptyCleanString(phase)) {
        errors.push(
          `frames[${index}] (${opLabel}): progress 帧 phase 必须为非空无控制字符字符串。`,
        );
      }
      if (percent !== null && !isValidPercent(percent)) {
        errors.push(
          `frames[${index}] (${opLabel}): percent 必须为 null 或 0..=100 整数。`,
        );
      }
      if (message !== null && typeof message !== 'string') {
        errors.push(
          `frames[${index}] (${opLabel}): message 必须为 null 或字符串。`,
        );
      }
    } else if (kind === 'authWaiting') {
      const promptHint: unknown = Reflect.get(rawFrame, 'promptHint');
      if (promptHint !== null && typeof promptHint !== 'string') {
        errors.push(
          `frames[${index}] (${opLabel}): promptHint 必须为 null 或字符串。`,
        );
      }
    } else if (kind === 'completed') {
      const stateVersion: unknown = Reflect.get(rawFrame, 'stateVersion');
      if (!isValidExpectedStateVersion(stateVersion)) {
        errors.push(
          `frames[${index}] (${opLabel}): completed 帧 stateVersion 必须为 ${MIN_EXPECTED_STATE_VERSION}..=${MAX_JS_SAFE_INT} 安全整数。`,
        );
      }
    } else if (kind === 'failed') {
      const error: unknown = Reflect.get(rawFrame, 'error');
      if (!isValidCommandErrorValue(error)) {
        errors.push(
          `frames[${index}] (${opLabel}): failed 帧缺少合法 CommandError。`,
        );
      }
    } else if (kind !== 'cancelled') {
      errors.push(
        `frames[${index}] (${opLabel}): 未知 SyncStreamFrame kind "${String(kind)}"。`,
      );
    }
  }

  return { ok: errors.length === 0, errors };
}

/** 校验远程 Fetch 请求参数 */
export function validateFetchRequest(
  request: FetchRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['FetchRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateOptionalGitArgField(request.remoteName, 'remoteName', errors);
  if (typeof request.prune !== 'boolean') {
    errors.push('prune 必须为布尔值。');
  }
  if (!isSyncAuthMode(request.authMode)) {
    errors.push(`authMode 必须为 ${SYNC_AUTH_MODES.join(' / ')} 之一。`);
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/**
 * 校验同步请求中的单一来源/目标本地分支短名（与 Rust `ipc_m11.rs` 规则严格同源）：
 * - 拒绝 `:` refspec 映射、完整 `refs/` 前缀及 Git 非法分支名字符/结构；
 * - Pull 路径额外观测 `forbidLeadingPlus: true`，禁止 `+` 强推前缀；
 * - Push 路径允许合法本地分支短名（如 `+main`），由后端构造显式 `refs/heads/<src>:refs/heads/<dst>` 映射。
 */
function validateOptionalSyncBranchShortName(
  value: unknown,
  fieldName: string,
  options: { forbidLeadingPlus: boolean },
  errors: string[],
): void {
  if (value === null) {
    return;
  }
  validateRequiredGitArgField(value, fieldName, errors);
  if (typeof value !== 'string') {
    return;
  }
  const trimmed = value.trim();
  if (trimmed.length === 0) {
    return;
  }
  if (trimmed.includes(':')) {
    errors.push(`${fieldName} 不得包含 ':'（禁止携带 src:dst refspec 写入语义）。`);
  }
  if (options.forbidLeadingPlus && trimmed.startsWith('+')) {
    errors.push(`${fieldName} 不得以 '+' 开头（Pull 禁止强制更新前缀）。`);
  }
  if (trimmed.startsWith('refs/')) {
    errors.push(`${fieldName} 必须为分支短名，不得以 'refs/' 开头。`);
  }
  if (trimmed === 'HEAD' || trimmed === '@') {
    errors.push(`${fieldName} 不得为保留名 "${trimmed}"。`);
  }
  if (
    trimmed.includes('..') ||
    trimmed.includes('@{') ||
    trimmed.includes('//') ||
    /[~^?*[\\]/.test(trimmed) ||
    trimmed.startsWith('/') ||
    trimmed.endsWith('/') ||
    trimmed.endsWith('.')
  ) {
    errors.push(`${fieldName} 包含非法的 Git 分支名字符或格式。`);
    return;
  }
  const segments = trimmed.split('/');
  for (const segment of segments) {
    if (
      segment.length === 0 ||
      segment.startsWith('.') ||
      segment.endsWith('.lock')
    ) {
      errors.push(`${fieldName} 的分支路径段 "${segment}" 不符合 Git 引用命名规范。`);
      break;
    }
  }
}

/** 校验远程 Pull 请求参数（收紧 branchName，仅允许合法单一来源分支短名，拒绝 ':'、'+' 与非法分支名） */
export function validatePullRequest(request: PullRequest): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['PullRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateOptionalGitArgField(request.remoteName, 'remoteName', errors);
  validateOptionalSyncBranchShortName(
    request.branchName,
    'branchName',
    { forbidLeadingPlus: true },
    errors,
  );
  if (!isPullStrategy(request.strategy)) {
    errors.push(`strategy 必须为 ${PULL_STRATEGIES.join(' / ')} 之一。`);
  }
  if (!isSyncAuthMode(request.authMode)) {
    errors.push(`authMode 必须为 ${SYNC_AUTH_MODES.join(' / ')} 之一。`);
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/**
 * 校验远程 Push 请求参数（P1-08 & P1-09 & R1-P0-01）：
 * - 拒绝 `:` refspec、`refs/` 前缀及非法分支名字符，允许合法本地分支短名（如 `+main`）；
 * - 严格拒绝 `publish === true && authMode === 'nonInteractive'`（发布推送必须采用前台交互认证）；
 * - 校验 `expectedStateVersion` 位于 `MIN_EXPECTED_STATE_VERSION..=MAX_JS_SAFE_INT`。
 */
export function validatePushRequest(request: PushRequest): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['PushRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateOptionalGitArgField(request.remoteName, 'remoteName', errors);
  validateOptionalSyncBranchShortName(
    request.branchName,
    'branchName',
    { forbidLeadingPlus: false },
    errors,
  );
  if (typeof request.setUpstream !== 'boolean') {
    errors.push('setUpstream 必须为布尔值。');
  }
  if (typeof request.publish !== 'boolean') {
    errors.push('publish 必须为布尔值。');
  }
  if (!isSyncAuthMode(request.authMode)) {
    errors.push(`authMode 必须为 ${SYNC_AUTH_MODES.join(' / ')} 之一。`);
  }
  if (request.publish === true && request.authMode === 'nonInteractive') {
    errors.push(
      'publish 为 true 时禁止使用 nonInteractive 认证模式，必须使用 foregroundInteractive。',
    );
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}
