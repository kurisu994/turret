// 布局快照归属字段（repoId / windowKind）严格校验

import type { LayoutSnapshot, WindowKind } from '$lib/ipc';
import { isValidWindowKind, normalizeRepoId } from './primitives';
import type { LayoutOwnershipValidationResult } from './types';

/**
 * 校验加载得到的布局快照归属字段（repoId / windowKind）是否与请求键严格一致（P1-02）：
 * 不匹配时返回 valid=false，调用方必须拒绝采用并回退默认布局，绝不静默改写归属。
 */
export function validateLayoutOwnership(
  candidate: Partial<LayoutSnapshot> | null | undefined,
  expectedRepoId: string | null,
  expectedWindowKind: WindowKind,
): LayoutOwnershipValidationResult {
  const normalizedExpectedRepo = normalizeRepoId(expectedRepoId);
  if (candidate === null || candidate === undefined || typeof candidate !== 'object') {
    return {
      valid: false,
      reason: '布局快照缺失或非对象，无法验证归属字段',
    };
  }

  if (!isValidWindowKind(candidate.windowKind) || candidate.windowKind !== expectedWindowKind) {
    return {
      valid: false,
      reason: `布局快照 windowKind (${String(candidate.windowKind)}) 与请求键 (${expectedWindowKind}) 不匹配`,
    };
  }

  if (candidate.repoId === undefined) {
    return {
      valid: false,
      reason: '布局快照缺少 repoId 归属字段',
    };
  }

  if (candidate.repoId !== null && typeof candidate.repoId !== 'string') {
    return {
      valid: false,
      reason: `布局快照 repoId 类型非法 (${typeof candidate.repoId})`,
    };
  }

  const normalizedCandidateRepo = normalizeRepoId(candidate.repoId);
  if (normalizedCandidateRepo !== normalizedExpectedRepo) {
    return {
      valid: false,
      reason: `布局快照 repoId (${String(normalizedCandidateRepo)}) 与请求键 (${String(normalizedExpectedRepo)}) 不匹配`,
    };
  }

  return { valid: true, reason: null };
}
