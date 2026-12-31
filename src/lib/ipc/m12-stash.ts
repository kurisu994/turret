// M1.2（Wave 3A）Stash 只读列表、详情预览与串行写操作的 DTO 与对称前置校验

import type { DiffTruncatedReason } from './diff';
import type { CommandError } from './errors';
import type { FileChangeStatus, RepoSnapshot } from './models';
import type { M11ValidationResult } from './validation';
import {
  hasBomChar,
  hasControlChar,
  hasLeadingOrTrailingUnicodeWhitespaceOrBom,
  hasWhitespaceOrControlChar,
  isBlankUnicodeOrBom,
  isPlainObject,
  validateAllowedKeys,
  validateExpectedStateVersionField,
} from './validation';
import type { M12ValidationOptions } from './m12-workspace';
import {
  detectHostPathPlatform,
  validateRepoPathField,
} from './m12-workspace';

const MAX_STASH_MESSAGE_BYTES = 4096;
const UTF8_ENCODER = new TextEncoder();

/** Stash 文件变更内容来源枚举常量（区分同路径工作树、独有暂存与未跟踪文件） */
export const STASH_FILE_SOURCES = [
  'Worktree',
  'IndexOnly',
  'Untracked',
] as const;

/** Stash 文件变更内容来源类型 */
export type StashFileSource = (typeof STASH_FILE_SOURCES)[number];

/** 判定未知值是否为合法 StashFileSource */
export function isStashFileSource(value: unknown): value is StashFileSource {
  return (
    value === 'Worktree' || value === 'IndexOnly' || value === 'Untracked'
  );
}

/** Stash 删除阶段状态枚举常量 */
export const STASH_DROP_STATUSES = [
  'NotRequested',
  'Dropped',
  'Preserved',
  'Uncertain',
] as const;

/** Stash 删除阶段状态类型 */
export type StashDropStatus = (typeof STASH_DROP_STATUSES)[number];

/** 判定未知值是否为合法 StashDropStatus */
export function isStashDropStatus(value: unknown): value is StashDropStatus {
  return (
    value === 'NotRequested' ||
    value === 'Dropped' ||
    value === 'Preserved' ||
    value === 'Uncertain'
  );
}

/** Stash 列表只读查询请求 DTO */
export interface StashListRequest {
  repoId: string;
}

/** 单条 Stash 稳定身份与摘要元数据 DTO */
export interface StashEntry {
  stashOid: string;
  index: number;
  refName: string;
  branchName: string | null;
  message: string;
  timestampMs: number;
  baseCommitOid: string;
  hasUntracked: boolean;
  hasIndexChanges: boolean;
  fileCount: number;
}

/** Stash 列表只读查询响应 DTO */
export interface StashListResponse {
  repoId: string;
  stateVersion: number;
  stashes: StashEntry[];
}

/** Stash 详情与单文件 Diff 预览只读查询请求 DTO */
export interface StashDetailRequest {
  repoId: string;
  expectedStashOid: string;
  previewPath?: string | null;
  previewSource?: StashFileSource | null;
}

/** Stash 详情中的单文件变更记录 DTO */
export interface StashFileEntry {
  repoPath: string;
  displayPath: string;
  oldPath?: string | null;
  status: FileChangeStatus;
  source?: StashFileSource;
  isUntracked: boolean;
  isIndexOnly: boolean;
  additions?: number | null;
  deletions?: number | null;
}

/** Stash 单文件只读 Diff 预览载荷 DTO */
export interface StashFileDiffPreview {
  repoPath: string;
  displayPath: string;
  source?: StashFileSource;
  isUntracked: boolean;
  isIndexOnly: boolean;
  isBinary: boolean;
  truncated: boolean;
  truncatedReasons?: DiffTruncatedReason[];
  diffText: string;
  totalLines: number;
}

/** Stash 详情与 Diff 预览只读查询响应 DTO */
export interface StashDetailResponse {
  repoId: string;
  stateVersion: number;
  entry: StashEntry;
  files: StashFileEntry[];
  preview?: StashFileDiffPreview | null;
}

/** 创建 Stash 请求 DTO（与 Rust `#[serde(default)]` 对称：`includeUntracked` / `keepIndex` 可省略，缺省为 `false`） */
export interface StashSaveRequest {
  repoId: string;
  message?: string | null;
  includeUntracked?: boolean;
  keepIndex?: boolean;
  operationId: string;
  expectedStateVersion: number;
  expectedIndexVersion: number;
}

/** 创建 Stash 响应 DTO */
export interface StashSaveResponse {
  operationId: string;
  snapshot: RepoSnapshot;
  createdStashOid?: string | null;
  identityUncertain: boolean;
  createdEntry?: StashEntry | null;
  diagnosticOutput?: string | null;
}

/** 应用 Stash 请求 DTO（按稳定 OID 核验身份，成功后保留原条目） */
export interface StashApplyRequest {
  repoId: string;
  expectedStashOid: string;
  restoreIndex?: boolean;
  operationId: string;
  expectedStateVersion: number;
  expectedIndexVersion: number;
}

/** 弹出 Stash 请求 DTO（按稳定 OID 核验身份，仅干净无冲突成功后原子删除该精确条目） */
export interface StashPopRequest {
  repoId: string;
  expectedStashOid: string;
  restoreIndex?: boolean;
  operationId: string;
  expectedStateVersion: number;
  expectedIndexVersion: number;
}

/** 删除 Stash 请求 DTO（写锁内持锁按稳定 OID 唯一匹配并原子删除） */
export interface StashDropRequest {
  repoId: string;
  expectedStashOid: string;
  operationId: string;
  expectedStateVersion: number;
  expectedIndexVersion: number;
}

/** Stash Apply / Pop / Drop 统一写操作响应 DTO */
export interface StashMutationResponse {
  operationId: string;
  snapshot: RepoSnapshot;
  targetStashOid: string;
  hasConflicts: boolean;
  stashPreserved: boolean;
  stashDropped: boolean;
  dropStatus: StashDropStatus;
  preservationUncertain: boolean;
  dropError?: CommandError | null;
  diagnosticOutput?: string | null;
}

const STASH_LIST_ALLOWED_KEYS = new Set(['repoId']);

const STASH_DETAIL_ALLOWED_KEYS = new Set([
  'repoId',
  'expectedStashOid',
  'previewPath',
  'previewSource',
]);

const STASH_SAVE_ALLOWED_KEYS = new Set([
  'repoId',
  'message',
  'includeUntracked',
  'keepIndex',
  'operationId',
  'expectedStateVersion',
  'expectedIndexVersion',
]);

const STASH_APPLY_OR_POP_ALLOWED_KEYS = new Set([
  'repoId',
  'expectedStashOid',
  'restoreIndex',
  'operationId',
  'expectedStateVersion',
  'expectedIndexVersion',
]);

const STASH_DROP_ALLOWED_KEYS = new Set([
  'repoId',
  'expectedStashOid',
  'operationId',
  'expectedStateVersion',
  'expectedIndexVersion',
]);

/** 校验必填标识令牌非空、无首尾 Unicode 空白/BOM 且不含控制字符或 U+FEFF（与 Rust `validate_required_token` 严格逐码点对称，W3A-R2-P1-11） */
export function validateStrictTokenField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (typeof value !== 'string' || isBlankUnicodeOrBom(value)) {
    errors.push(`${fieldName} 不能为空。`);
    return;
  }
  if (hasLeadingOrTrailingUnicodeWhitespaceOrBom(value)) {
    errors.push(`${fieldName} 不得包含前导或尾随空白字符或 BOM。`);
  }
  if (hasControlChar(value) || hasBomChar(value)) {
    errors.push(`${fieldName} 不得包含控制字符、NUL 字节或零宽 BOM。`);
  }
}

/** 校验必填 40 位（SHA-1）或 64 位（SHA-256）非全零十六进制完整提交 OID */
export function validateRequiredCommitOidField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (typeof value !== 'string' || value.length === 0) {
    errors.push(`${fieldName} 为必填完整提交 OID，不能为空。`);
    return;
  }
  if (hasWhitespaceOrControlChar(value)) {
    errors.push(`${fieldName} 不得包含空白或控制字符。`);
    return;
  }
  if (!/^(?:[0-9a-fA-F]{40}|[0-9a-fA-F]{64})$/.test(value)) {
    errors.push(`${fieldName} 必须为 40 位或 64 位十六进制完整提交 OID。`);
    return;
  }
  if (/^0+$/.test(value)) {
    errors.push(`${fieldName} 不得为全零空 OID。`);
  }
}

/** 校验 Stash 列表查询请求参数 */
export function validateStashListRequest(request: unknown): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['StashListRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    STASH_LIST_ALLOWED_KEYS,
    'StashListRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  return { ok: errors.length === 0, errors };
}

/** 校验 Stash 详情与 Diff 预览查询请求参数 */
export function validateStashDetailRequest(
  request: unknown,
  options?: M12ValidationOptions,
): M11ValidationResult {
  const pathPlatform = options?.pathPlatform ?? detectHostPathPlatform();
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['StashDetailRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    STASH_DETAIL_ALLOWED_KEYS,
    'StashDetailRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateRequiredCommitOidField(
    request.expectedStashOid,
    'expectedStashOid',
    errors,
  );
  if (request.previewPath !== undefined && request.previewPath !== null) {
    validateRepoPathField(
      request.previewPath,
      'previewPath',
      errors,
      pathPlatform,
    );
  }
  if (request.previewSource !== undefined && request.previewSource !== null) {
    if (!isStashFileSource(request.previewSource)) {
      errors.push(
        `previewSource 必须为合法的 StashFileSource（${STASH_FILE_SOURCES.join(' / ')}）。`,
      );
    }
    if (request.previewPath === undefined || request.previewPath === null) {
      errors.push('指定 previewSource 时必须同时提供 previewPath。');
    }
  }
  return { ok: errors.length === 0, errors };
}

/** 校验创建 Stash 请求参数（`includeUntracked` 与 `keepIndex` 允许省略默认 `false`，传入时必须为布尔值） */
export function validateStashSaveRequest(request: unknown): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['StashSaveRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    STASH_SAVE_ALLOWED_KEYS,
    'StashSaveRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  if (request.message !== undefined && request.message !== null) {
    if (typeof request.message !== 'string') {
      errors.push('message 必须为字符串、null 或 undefined。');
    } else {
      if (UTF8_ENCODER.encode(request.message).length > MAX_STASH_MESSAGE_BYTES) {
        errors.push(`message 长度超出上限（最大 ${MAX_STASH_MESSAGE_BYTES} 字节）。`);
      }
      if (hasControlChar(request.message)) {
        errors.push('message 不得包含换行符、NUL 或其他控制字符。');
      }
    }
  }
  if (
    request.includeUntracked !== undefined &&
    typeof request.includeUntracked !== 'boolean'
  ) {
    errors.push('includeUntracked 必须为布尔值。');
  }
  if (
    request.keepIndex !== undefined &&
    typeof request.keepIndex !== 'boolean'
  ) {
    errors.push('keepIndex 必须为布尔值。');
  }
  validateStrictTokenField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  validateExpectedStateVersionField(
    request.expectedIndexVersion,
    'expectedIndexVersion',
    errors,
  );
  return { ok: errors.length === 0, errors };
}

/** 校验应用 Stash 请求参数 */
export function validateStashApplyRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['StashApplyRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    STASH_APPLY_OR_POP_ALLOWED_KEYS,
    'StashApplyRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateRequiredCommitOidField(
    request.expectedStashOid,
    'expectedStashOid',
    errors,
  );
  if (
    request.restoreIndex !== undefined &&
    typeof request.restoreIndex !== 'boolean'
  ) {
    errors.push('restoreIndex 必须为布尔值。');
  }
  validateStrictTokenField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  validateExpectedStateVersionField(
    request.expectedIndexVersion,
    'expectedIndexVersion',
    errors,
  );
  return { ok: errors.length === 0, errors };
}

/** 校验弹出 Stash 请求参数 */
export function validateStashPopRequest(request: unknown): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['StashPopRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    STASH_APPLY_OR_POP_ALLOWED_KEYS,
    'StashPopRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateRequiredCommitOidField(
    request.expectedStashOid,
    'expectedStashOid',
    errors,
  );
  if (
    request.restoreIndex !== undefined &&
    typeof request.restoreIndex !== 'boolean'
  ) {
    errors.push('restoreIndex 必须为布尔值。');
  }
  validateStrictTokenField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  validateExpectedStateVersionField(
    request.expectedIndexVersion,
    'expectedIndexVersion',
    errors,
  );
  return { ok: errors.length === 0, errors };
}

/** 校验删除 Stash 请求参数 */
export function validateStashDropRequest(request: unknown): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['StashDropRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    STASH_DROP_ALLOWED_KEYS,
    'StashDropRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateRequiredCommitOidField(
    request.expectedStashOid,
    'expectedStashOid',
    errors,
  );
  validateStrictTokenField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  validateExpectedStateVersionField(
    request.expectedIndexVersion,
    'expectedIndexVersion',
    errors,
  );
  return { ok: errors.length === 0, errors };
}
