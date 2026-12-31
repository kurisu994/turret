// M1.1 冻结数值边界、基础类型守卫与跨业务共享的字段校验工具

import { isCommandError } from './errors';
import type { CommandError } from './errors';
import type { CloneTerminalKind } from './m11-clone';

// 0. 跨边界冻结数值边界常量（与 Rust `ipc_m11.rs` 严格同源）
// ============================================================================

/** JavaScript IEEE-754 安全整数绝对值上界（2^53 - 1，与 Rust `MAX_JS_SAFE_INT` 严格一致） */
export const MAX_JS_SAFE_INT = 9_007_199_254_740_991;

/** 无符号 32 位整数上界（与 Rust `u32::MAX` 严格一致） */
export const MAX_U32 = 4_294_967_295;

/** 提交历史分页单次查询条数硬上限（与 Rust `MAX_HISTORY_PAGE_LIMIT` 严格一致） */
export const MAX_HISTORY_PAGE_LIMIT = 1000;

/** 写操作期望状态版本号最小合法值（与 Rust `MIN_EXPECTED_STATE_VERSION` 严格一致） */
export const MIN_EXPECTED_STATE_VERSION = 1;
/** 匹配任意 Unicode 控制字符（General Category Cc：C0 0x00..=0x1F、DEL 0x7F 及 C1 U+0080..=U+009F，与 Rust `char::is_control()` 严格等价） */
const UNICODE_CONTROL_CHAR_PATTERN = /\p{Cc}/u;

/** 匹配任意 Unicode 空白字符或零宽不换行空格/BOM（与 Rust `char::is_whitespace() || ch == '\u{FEFF}'` 严格逐码点等价，R2-P2-01 / W3A-R2-P1-11） */
const UNICODE_WHITESPACE_PATTERN = /[\p{White_Space}\uFEFF]/u;

/** 匹配全由 Unicode 空白字符或 BOM 构成的串（或空串） */
const ONLY_UNICODE_WHITESPACE_OR_BOM_PATTERN = /^[\p{White_Space}\uFEFF]*$/u;

/** 匹配存在前导或尾随 Unicode 空白字符或 BOM 的串 */
const EDGE_UNICODE_WHITESPACE_OR_BOM_PATTERN =
  /^[\p{White_Space}\uFEFF]|[\p{White_Space}\uFEFF]$/u;

/** 匹配零宽不换行空格/BOM（U+FEFF） */
const UNICODE_BOM_PATTERN = /\uFEFF/u;

/** 检查字符串是否包含零宽 BOM（U+FEFF） */
export function hasBomChar(value: string): boolean {
  return UNICODE_BOM_PATTERN.test(value);
}

/** 检查字符串是否为空或全由 Unicode 空白字符/BOM 组成（与 Rust `trim_matches(is_unicode_whitespace_or_bom).is_empty()` 严格等价） */
export function isBlankUnicodeOrBom(value: string): boolean {
  return ONLY_UNICODE_WHITESPACE_OR_BOM_PATTERN.test(value);
}

/** 检查字符串是否包含前导或尾随 Unicode 空白字符/BOM（与 Rust `raw != raw.trim_matches(is_unicode_whitespace_or_bom)` 严格等价） */
export function hasLeadingOrTrailingUnicodeWhitespaceOrBom(
  value: string,
): boolean {
  return EDGE_UNICODE_WHITESPACE_OR_BOM_PATTERN.test(value);
}

/** 检查单操作通道标识是否包含 Unicode 控制字符（含 C0/DEL/C1） */
export function hasOperationIdControlChar(value: string): boolean {
  return UNICODE_CONTROL_CHAR_PATTERN.test(value);
}

/** 判断未知值是否为普通非数组对象 */
export function isPlainObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

/** 检查字符串是否包含 NUL、换行符或其他 Unicode 控制字符（与 Rust `char::is_control()` 严格一致，R2-P2-01） */
export function hasControlChar(value: string): boolean {
  return UNICODE_CONTROL_CHAR_PATTERN.test(value);
}

/** 检查字符串是否包含任意 Unicode 空白字符或 Unicode 控制字符（与 Rust `char::is_control() || char::is_whitespace()` 严格一致，R2-P2-01） */
export function hasWhitespaceOrControlChar(value: string): boolean {
  return (
    UNICODE_CONTROL_CHAR_PATTERN.test(value) ||
    UNICODE_WHITESPACE_PATTERN.test(value)
  );
}

/** 校验非空且不含控制字符的字符串 */
export function isNonEmptyCleanString(value: unknown): value is string {
  return (
    typeof value === 'string' &&
    value.trim().length > 0 &&
    !hasControlChar(value)
  );
}

/** 判定给定帧 kind 是否属于流式终态（completed / failed / cancelled） */
export function isTerminalFrameKind(value: unknown): value is CloneTerminalKind {
  return value === 'completed' || value === 'failed' || value === 'cancelled';
}

/** 判定给定值是否为合法的 JS 有符号安全整数（|n| <= MAX_JS_SAFE_INT） */
export function isSafeJsInt(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isSafeInteger(value) &&
    Math.abs(value) <= MAX_JS_SAFE_INT
  );
}

/** 判定给定值是否为合法的非负 JS 安全整数（0..=MAX_JS_SAFE_INT） */
export function isSafeNonNegativeInt(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isSafeInteger(value) &&
    value >= 0 &&
    value <= MAX_JS_SAFE_INT
  );
}

/** 判定给定值是否为合法的无符号 32 位安全整数（0..=MAX_U32） */
export function isValidU32(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isSafeInteger(value) &&
    value >= 0 &&
    value <= MAX_U32
  );
}

/** 判定给定值是否为合法的期望状态版本号（MIN_EXPECTED_STATE_VERSION..=MAX_JS_SAFE_INT） */
export function isValidExpectedStateVersion(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isSafeInteger(value) &&
    value >= MIN_EXPECTED_STATE_VERSION &&
    value <= MAX_JS_SAFE_INT
  );
}

/** 判定给定值是否为合法的历史分页 limit（1..=MAX_HISTORY_PAGE_LIMIT） */
export function isValidHistoryLimit(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isSafeInteger(value) &&
    value >= 1 &&
    value <= MAX_HISTORY_PAGE_LIMIT
  );
}

/** 判定给定值是否为合法的百分比整数（0..=100） */
export function isValidPercent(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isSafeInteger(value) &&
    value >= 0 &&
    value <= 100
  );
}

/** 判定给定值是否为结构与整数边界均合法的 CommandError */
export function isValidCommandErrorValue(value: unknown): value is CommandError {
  if (!isCommandError(value)) {
    return false;
  }
  if (
    value.latestStateVersion !== undefined &&
    !isSafeNonNegativeInt(value.latestStateVersion)
  ) {
    return false;
  }
  if (
    value.latestIndexVersion !== undefined &&
    !isSafeNonNegativeInt(value.latestIndexVersion)
  ) {
    return false;
  }
  return true;
}

/** 构造统一结构的 InvalidInput CommandError */
export function createInvalidInputError(
  message: string,
  details: unknown,
): CommandError {
  return {
    code: 'InvalidInput',
    message,
    retryable: false,
    details,
  };
}

/** 契约静态校验通用返回结构 */
export interface M11ValidationResult {
  ok: boolean;
  errors: string[];
}

/** 将契约校验失败结果统一转为 InvalidInput CommandError 抛出 */
export function assertM11Validation(
  result: M11ValidationResult,
  commandName: string,
): void {
  if (!result.ok) {
    throw createInvalidInputError(
      `${commandName} 参数校验失败：${result.errors.join('；')}`,
      {
        command: commandName,
        errors: result.errors,
      },
    );
  }
}

export function validateRequiredNonEmptyField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (typeof value !== 'string' || value.trim().length === 0) {
    errors.push(`${fieldName} 必须为非空字符串。`);
    return;
  }
  if (hasControlChar(value)) {
    errors.push(`${fieldName} 不得包含 NUL、换行符或控制字符。`);
  }
}

export function validateNullableNonEmptyField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (value === null) {
    return;
  }
  validateRequiredNonEmptyField(value, fieldName, errors);
}

export function validateRequiredGitArgField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (typeof value !== 'string' || value.trim().length === 0) {
    errors.push(`${fieldName} 必须为非空字符串。`);
    return;
  }
  if (hasWhitespaceOrControlChar(value)) {
    errors.push(`${fieldName} 不得包含空白或控制字符。`);
  }
  if (value.trim().startsWith('-')) {
    errors.push(`${fieldName} 不得以 '-' 开头（防止 Git CLI 选项注入）。`);
  }
}

export function validateOptionalGitArgField(
  value: unknown,
  fieldName: string,
  errors: string[],
  allowUndefined = false,
): void {
  if (value === null || (allowUndefined && value === undefined)) {
    return;
  }
  validateRequiredGitArgField(value, fieldName, errors);
}

export function validateExpectedStateVersionField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (!isValidExpectedStateVersion(value)) {
    errors.push(
      `${fieldName} 必须为 ${MIN_EXPECTED_STATE_VERSION}..=${MAX_JS_SAFE_INT} 范围内的安全整数。`,
    );
  }
}

export function validateU32Field(
  value: unknown,
  fieldName: string,
  errors: string[],
  min = 0,
): void {
  if (!isValidU32(value) || value < min) {
    errors.push(`${fieldName} 必须为 ${min}..=${MAX_U32} 范围内的安全整数。`);
  }
}

export function validateAllowedKeys(
  record: object,
  allowedKeys: ReadonlySet<string>,
  scopeLabel: string,
  errors: string[],
): void {
  for (const key of Object.keys(record)) {
    if (!allowedKeys.has(key)) {
      errors.push(`${scopeLabel} 包含白名单之外的未知字段 "${key}"。`);
    }
  }
}

/** 进行中仓库操作出口动作标识 */
export type RepoOperationExitActionKind = 'continue' | 'skip' | 'abort';

/** 校验并构造通过冻结 `action_dispatch` 触发仓库操作出口（continue / skip / abort）的载荷 */
export function buildRepoOperationExitDispatchArgs(params: {
  repoId: string;
  action: RepoOperationExitActionKind;
  operationId: string;
  expectedStateVersion?: number;
  expectedIndexVersion?: number;
}): { actionId: string; repoId: string } {
  const trimmedRepoId = params.repoId.trim();
  const trimmedOpId = params.operationId.trim();
  if (trimmedRepoId.length === 0 || trimmedOpId.length === 0) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: 'invokeRepoOperationExit requires non-empty repoId and operationId.',
      retryable: false,
      details: { action: params.action },
    };
    throw err;
  }

  const hasExpectedVersions =
    typeof params.expectedStateVersion === 'number' &&
    Number.isSafeInteger(params.expectedStateVersion) &&
    typeof params.expectedIndexVersion === 'number' &&
    Number.isSafeInteger(params.expectedIndexVersion);

  const actionId = hasExpectedVersions
    ? `operation.exit:${params.action}:${trimmedOpId}:${params.expectedStateVersion}:${params.expectedIndexVersion}`
    : `operation.exit:${params.action}:${trimmedOpId}`;

  return {
    actionId,
    repoId: trimmedRepoId,
  };
}
