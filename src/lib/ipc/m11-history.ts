// 提交历史游标、提交详情、Amend 基准 DTO 与查询请求校验

import type { DiffBasis, DiffRequest } from './diff';
import type { FileChangeStatus } from './models';
import type { M11ValidationResult } from './validation';
import {
  MAX_HISTORY_PAGE_LIMIT,
  MAX_JS_SAFE_INT,
  isPlainObject,
  isSafeJsInt,
  isSafeNonNegativeInt,
  isValidHistoryLimit,
  validateOptionalGitArgField,
  validateRequiredGitArgField,
  validateRequiredNonEmptyField,
  validateU32Field,
} from './validation';

/** 提交历史分页游标 */
export interface CommitHistoryCursor {
  lastOid: string;
  lastCommitterTimestampSec: number;
  offset: number;
}

/** 查询提交历史请求 */
export interface CommitHistoryRequest {
  repoId: string;
  refName: string | null;
  cursor: CommitHistoryCursor | null;
  limit: number;
  requestId: string;
}

/** 提交历史列表摘要条目 */
export interface CommitSummaryEntry {
  oid: string;
  shortOid: string;
  subject: string;
  authorName: string;
  authorEmail: string;
  authorTimestampSec: number;
  committerTimestampSec: number;
  parentOids: string[];
  refBadges: string[];
  isHead: boolean;
  isMerge: boolean;
  isRoot: boolean;
}

/** 提交历史分页响应 */
export interface CommitHistoryPage {
  repoId: string;
  refName: string | null;
  requestId: string;
  stateVersion: number;
  entries: CommitSummaryEntry[];
  nextCursor: CommitHistoryCursor | null;
  hasMore: boolean;
}

/** 提交父节点摘要 */
export interface CommitParentSummary {
  oid: string;
  shortOid: string;
  subject: string;
}

/** 提交变更文件条目 */
export interface CommitFileEntry {
  repoPath: string;
  displayPath: string;
  oldPath: string | null;
  status: FileChangeStatus;
  additions: number | null;
  deletions: number | null;
}

/** 查询提交详情请求 */
export interface CommitDetailRequest {
  repoId: string;
  commitOid: string;
  parentOid: string | null;
  requestId: string;
}

/** 查询提交详情响应 */
export interface CommitDetailResponse {
  repoId: string;
  requestId: string;
  commitOid: string;
  selectedParentOid: string | null;
  parentOids: string[];
  parents: CommitParentSummary[];
  subject: string;
  body: string;
  authorName: string;
  authorEmail: string;
  authorTimestampSec: number;
  committerName: string;
  committerEmail: string;
  committerTimestampSec: number;
  refBadges: string[];
  files: CommitFileEntry[];
}

/** 查询 Amend 基准信息请求 */
export interface AmendBaselineRequest {
  repoId: string;
}

/** Amend 基准信息响应 */
export interface AmendBaselineResponse {
  repoId: string;
  stateVersion: number;
  indexVersion: number;
  headOid: string;
  parentOids: string[];
  subject: string;
  body: string;
  isRootCommit: boolean;
  isMergeCommit: boolean;
  isPushedToUpstream: boolean;
  upstreamRef: string | null;
  canAmendMessageOnly: boolean;
}

const DIFF_BASIS_SET: ReadonlySet<DiffBasis> = new Set<DiffBasis>([
  'Unstaged',
  'Staged',
  'Commit',
]);

/**
 * 校验提交 Diff 请求契约（P1-06）：
 * - 当 `basis === 'Commit'` 时必须提供非空合法 `commitOid`；
 * - `parentOid` 允许 `null` / `undefined`（根提交相对空树语义）或非空合法 OID 字符串，拒绝空/纯空白字符串；
 * - 校验 `stateVersion` / `indexVersion` 安全整数范围及可选 `hunkIndex` / `chunkIndex` 的 `u32` 边界。
 */
export function validateCommitDiffRequest(
  request: DiffRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['DiffRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredNonEmptyField(request.repoPath, 'repoPath', errors);

  const basis: unknown = Reflect.get(request, 'basis');
  if (typeof basis !== 'string' || !DIFF_BASIS_SET.has(basis as DiffBasis)) {
    errors.push('basis 必须为 "Unstaged"、"Staged" 或 "Commit"。');
  }

  if (typeof request.ignoreWhitespace !== 'boolean') {
    errors.push('ignoreWhitespace 必须为布尔值。');
  }
  if (!isSafeNonNegativeInt(request.stateVersion)) {
    errors.push(
      `stateVersion 必须为 0..=${MAX_JS_SAFE_INT} 范围内的安全整数。`,
    );
  }
  if (!isSafeNonNegativeInt(request.indexVersion)) {
    errors.push(
      `indexVersion 必须为 0..=${MAX_JS_SAFE_INT} 范围内的安全整数。`,
    );
  }
  if (request.requestId !== undefined && request.requestId !== null) {
    validateRequiredNonEmptyField(request.requestId, 'requestId', errors);
  }
  if (request.hunkIndex !== undefined && request.hunkIndex !== null) {
    validateU32Field(request.hunkIndex, 'hunkIndex', errors, 0);
  }
  if (request.chunkIndex !== undefined && request.chunkIndex !== null) {
    validateU32Field(request.chunkIndex, 'chunkIndex', errors, 0);
  }

  if (basis === 'Commit') {
    if (request.commitOid === undefined || request.commitOid === null) {
      errors.push('basis 为 "Commit" 时必须提供非空 commitOid。');
    } else {
      validateRequiredGitArgField(request.commitOid, 'commitOid', errors);
    }
    validateOptionalGitArgField(request.parentOid, 'parentOid', errors, true);
  } else {
    validateOptionalGitArgField(request.commitOid, 'commitOid', errors, true);
    validateOptionalGitArgField(request.parentOid, 'parentOid', errors, true);
  }

  return { ok: errors.length === 0, errors };
}

/**
 * 校验提交历史分页查询请求（P1-09）：
 * - 校验 `limit` 在 `1..=MAX_HISTORY_PAGE_LIMIT`（1000）安全整数范围内；
 * - 校验可选 `refName` 与游标 `cursor` 的 OID、时间戳与非负安全偏移。
 */
export function validateHistoryRequest(
  request: CommitHistoryRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['CommitHistoryRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredNonEmptyField(request.requestId, 'requestId', errors);
  validateOptionalGitArgField(request.refName, 'refName', errors);

  if (!isValidHistoryLimit(request.limit)) {
    errors.push(
      `limit 必须为 1..=${MAX_HISTORY_PAGE_LIMIT} 范围内的安全整数。`,
    );
  }

  if (request.cursor !== null) {
    if (!isPlainObject(request.cursor)) {
      errors.push('cursor 必须为 null 或游标对象。');
    } else {
      validateRequiredGitArgField(
        request.cursor.lastOid,
        'cursor.lastOid',
        errors,
      );
      if (!isSafeJsInt(request.cursor.lastCommitterTimestampSec)) {
        errors.push(
          `cursor.lastCommitterTimestampSec 必须为 |n| <= ${MAX_JS_SAFE_INT} 的安全整数。`,
        );
      }
      if (!isSafeNonNegativeInt(request.cursor.offset)) {
        errors.push(
          `cursor.offset 必须为 0..=${MAX_JS_SAFE_INT} 范围内的安全整数。`,
        );
      }
    }
  }

  return { ok: errors.length === 0, errors };
}

/** 校验提交历史分页查询请求（与 `validateHistoryRequest` 等价导出别名） */
export function validateCommitHistoryRequest(
  request: CommitHistoryRequest,
): M11ValidationResult {
  return validateHistoryRequest(request);
}

/** 校验提交详情查询请求参数 */
export function validateCommitDetailRequest(
  request: CommitDetailRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['CommitDetailRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.commitOid, 'commitOid', errors);
  validateOptionalGitArgField(request.parentOid, 'parentOid', errors);
  validateRequiredNonEmptyField(request.requestId, 'requestId', errors);

  return { ok: errors.length === 0, errors };
}
