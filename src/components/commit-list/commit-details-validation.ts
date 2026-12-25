
// 提交详情与文件 Diff 响应竞态校验纯逻辑
import type { DiffResponse } from '$lib/ipc';
import type { CommitDetailResponse } from '$lib/ipc_m11';
import { normalizeCommitOid } from './commit-list-refs';
import type {
  CommitDetailValidationResult,
  CommitDiffValidationResult,
  ExpectedCommitDetailContext,
  ExpectedCommitDiffContext,
} from './commit-details-types';

/** 规范化可选 OID（空或纯空白归为 null） */
export function normalizeOptionalOid(oid: string | null | undefined): string | null {
  if (typeof oid !== 'string') {
    return null;
  }
  const trimmed = oid.trim();
  return trimmed.length > 0 ? normalizeCommitOid(trimmed) : null;
}

/** 安全规范化非负整数版本号 */
export function normalizeVersion(value: number | undefined, fallback = 0): number {
  if (typeof value === 'number' && Number.isSafeInteger(value) && value >= 0) {
    return value;
  }
  return fallback;
}
/**
 * 严格校验 CommitDetailResponse 与在途上下文 `(repoId, commitOid, parentOid, requestId)` 绑定关系：
 * - 指定 `requestedParentOid` 时要求响应 `selectedParentOid` 精确一致；
 * - 未指定 `requestedParentOid` 时：根提交要求 `selectedParentOid === null`，非根提交要求其属于 `parentOids`。
 */
/** 严格校验 CommitDetailResponse 与在途上下文 (repoId, commitOid, parentOid, requestId) 绑定关系 */
export function validateCommitDetailResponse(
  response: CommitDetailResponse,
  expected: ExpectedCommitDetailContext | null,
): CommitDetailValidationResult {
  if (expected === null) {
    return { valid: false, reason: 'missing_context' };
  }
  if (response.repoId !== expected.repoId) {
    return { valid: false, reason: 'repo_mismatch' };
  }
  if (normalizeCommitOid(response.commitOid) !== normalizeCommitOid(expected.commitOid)) {
    return { valid: false, reason: 'commit_mismatch' };
  }
  if (
    typeof response.requestId !== 'string' ||
    response.requestId.length === 0 ||
    response.requestId !== expected.requestId
  ) {
    return { valid: false, reason: 'request_id_mismatch' };
  }

  const responseParent = normalizeOptionalOid(response.selectedParentOid);
  const expectedParent = normalizeOptionalOid(expected.requestedParentOid);

  if (expectedParent !== null) {
    if (responseParent !== expectedParent) {
      return { valid: false, reason: 'parent_mismatch' };
    }
  } else if (response.parentOids.length === 0) {
    if (responseParent !== null) {
      return { valid: false, reason: 'parent_mismatch' };
    }
  } else {
    const hasMatchingParent =
      responseParent !== null &&
      response.parentOids.some((oid) => normalizeCommitOid(oid) === responseParent);
    if (!hasMatchingParent) {
      return { valid: false, reason: 'parent_mismatch' };
    }
  }

  return { valid: true, reason: null };
}

/**
 * 严格校验提交文件 DiffResponse 与在途上下文 `(repoId, commitOid, parentOid, repoPath, requestId)` 绑定关系：
 * 确保迟到的不同提交、不同 Parent、不同文件或不同空白设置的 Diff 响应一律丢弃。
 */
/** 严格校验提交文件 DiffResponse 与在途上下文 (repoId, commitOid, parentOid, repoPath, requestId) 绑定关系 */
export function validateCommitDiffResponse(
  response: DiffResponse,
  expected: ExpectedCommitDiffContext | null,
): CommitDiffValidationResult {
  if (expected === null) {
    return { valid: false, reason: 'missing_context' };
  }
  if (response.repoId !== expected.repoId) {
    return { valid: false, reason: 'repo_mismatch' };
  }
  if (response.basis !== 'Commit') {
    return { valid: false, reason: 'basis_mismatch' };
  }
  if (response.repoPath !== expected.repoPath) {
    return { valid: false, reason: 'path_mismatch' };
  }
  if (response.ignoreWhitespace !== expected.ignoreWhitespace) {
    return { valid: false, reason: 'ignore_whitespace_mismatch' };
  }
  if (
    typeof response.requestId !== 'string' ||
    response.requestId.length === 0 ||
    response.requestId !== expected.requestId
  ) {
    return { valid: false, reason: 'request_id_mismatch' };
  }

  const responseCommit = normalizeOptionalOid(response.commitOid);
  if (responseCommit === null || responseCommit !== normalizeCommitOid(expected.commitOid)) {
    return { valid: false, reason: 'commit_mismatch' };
  }

  const responseParent = normalizeOptionalOid(response.parentOid);
  const expectedParent = normalizeOptionalOid(expected.parentOid);
  if (responseParent !== expectedParent) {
    return { valid: false, reason: 'parent_mismatch' };
  }

  if (
    typeof expected.expectedSourceFingerprint === 'string' &&
    expected.expectedSourceFingerprint.length > 0 &&
    response.sourceFingerprint !== expected.expectedSourceFingerprint
  ) {
    return { valid: false, reason: 'source_fingerprint_mismatch' };
  }

  const expectedChunkIndex = expected.chunkIndex ?? 0;
  if (response.chunkIndex !== expectedChunkIndex) {
    return { valid: false, reason: 'chunk_index_mismatch' };
  }

  if (
    expected.hunkIndex !== null &&
    expected.hunkIndex !== undefined &&
    response.chunks.length > 0 &&
    !response.chunks.every((slice) => slice.hunkIndex === expected.hunkIndex)
  ) {
    return { valid: false, reason: 'hunk_index_mismatch' };
  }

  return { valid: true, reason: null };
}
