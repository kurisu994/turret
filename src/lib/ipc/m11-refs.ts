// 引用树、分支 DTO 与分支写操作请求校验

import type { RepoSnapshot } from './models';
import type { M11ValidationResult } from './validation';
import {
  isPlainObject,
  validateExpectedStateVersionField,
  validateOptionalGitArgField,
  validateRequiredGitArgField,
  validateRequiredNonEmptyField,
} from './validation';

/** Git 引用类别常量 */
export const REF_KINDS = ['LocalBranch', 'RemoteBranch', 'Tag'] as const;

/** Git 引用类别类型 */
export type RefKind = (typeof REF_KINDS)[number];

/** 引用选中意图常量（区分仅浏览历史与真实检出） */
export const REF_SELECTION_INTENTS = ['BrowseHistory', 'Checkout'] as const;

/** 引用选中意图类型 */
export type RefSelectionIntent = (typeof REF_SELECTION_INTENTS)[number];

/** 分支相对上游的领先/落后统计 */
export interface RefAheadBehind {
  ahead: number;
  behind: number;
  diverged: boolean;
}

/** 单个引用条目 */
export interface RefEntry {
  fullName: string;
  shortName: string;
  kind: RefKind;
  targetOid: string;
  isHead: boolean;
  upstreamFullName: string | null;
  aheadBehind: RefAheadBehind | null;
  remoteName: string | null;
}

/** 查询仓库引用树请求 */
export interface ListRefsRequest {
  repoId: string;
}

/** 仓库引用树快照 */
export interface RefTreeSnapshot {
  repoId: string;
  stateVersion: number;
  headRef: string | null;
  headOid: string | null;
  dirty: boolean;
  lastFetchTimestampMs: number | null;
  localBranches: RefEntry[];
  remoteBranches: RefEntry[];
  tags: RefEntry[];
}

/** 创建分支请求 */
export interface BranchCreateRequest {
  repoId: string;
  name: string;
  startPoint: string | null;
  checkoutAfterCreate: boolean;
  operationId: string;
  expectedStateVersion: number;
}

/** 重命名分支请求 */
export interface BranchRenameRequest {
  repoId: string;
  oldName: string;
  newName: string;
  operationId: string;
  expectedStateVersion: number;
}

/** 删除分支请求 */
export interface BranchDeleteRequest {
  repoId: string;
  name: string;
  force: boolean;
  operationId: string;
  expectedStateVersion: number;
  /** 可选的确认目标提交 OID（40/64 位十六进制）；提供时后端在写锁内以原子比较更新保护该引用 */
  expectedOid?: string | null;
}

/** 检出引用请求 */
export interface CheckoutRefRequest {
  repoId: string;
  targetRef: string;
  intent: RefSelectionIntent;
  operationId: string;
  expectedStateVersion: number;
}

/** 合并分支请求 */
export interface MergeBranchRequest {
  repoId: string;
  sourceRef: string;
  noFastForward: boolean;
  operationId: string;
  expectedStateVersion: number;
}

/** 变基分支请求 */
export interface RebaseBranchRequest {
  repoId: string;
  ontoRef: string;
  operationId: string;
  expectedStateVersion: number;
}

/** 分支写操作统一响应 */
export interface BranchOperationResponse {
  operationId: string;
  snapshot: RepoSnapshot;
  refs: RefTreeSnapshot;
}

const REF_KIND_SET: ReadonlySet<string> = new Set(REF_KINDS);
const REF_SELECTION_INTENT_SET: ReadonlySet<string> = new Set(
  REF_SELECTION_INTENTS,
);

/** 判定给定值是否为合法的 RefKind */
export function isRefKind(value: unknown): value is RefKind {
  return typeof value === 'string' && REF_KIND_SET.has(value);
}

/** 判定给定值是否为合法的 RefSelectionIntent */
export function isRefSelectionIntent(
  value: unknown,
): value is RefSelectionIntent {
  return typeof value === 'string' && REF_SELECTION_INTENT_SET.has(value);
}

/**
 * 校验检出引用请求参数（P2-10 & P1-09）：
 * - 仅允许 `intent === 'Checkout'`，严格拒绝 `BrowseHistory` 进入写命令；
 * - 校验必填字段与 `expectedStateVersion` 安全边界。
 */
export function validateCheckoutRefRequest(
  request: CheckoutRefRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['CheckoutRefRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.targetRef, 'targetRef', errors);
  if (!isRefSelectionIntent(request.intent)) {
    errors.push(`intent 必须为 ${REF_SELECTION_INTENTS.join(' / ')} 之一。`);
  } else if (request.intent !== 'Checkout') {
    errors.push(
      'CheckoutRefRequest 仅允许 intent 为 "Checkout"，禁止将只读意图 "BrowseHistory" 传入检出写命令。',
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

/** 校验创建分支请求参数 */
export function validateBranchCreateRequest(
  request: BranchCreateRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['BranchCreateRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.name, 'name', errors);
  validateOptionalGitArgField(request.startPoint, 'startPoint', errors);
  if (typeof request.checkoutAfterCreate !== 'boolean') {
    errors.push('checkoutAfterCreate 必须为布尔值。');
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/** 校验重命名分支请求参数 */
export function validateBranchRenameRequest(
  request: BranchRenameRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['BranchRenameRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.oldName, 'oldName', errors);
  validateRequiredGitArgField(request.newName, 'newName', errors);
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/** 校验删除分支请求参数 */
export function validateBranchDeleteRequest(
  request: BranchDeleteRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['BranchDeleteRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.name, 'name', errors);
  if (typeof request.force !== 'boolean') {
    errors.push('force 必须为布尔值。');
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  if (request.expectedOid !== undefined && request.expectedOid !== null) {
    if (
      typeof request.expectedOid !== 'string' ||
      !/^[0-9a-fA-F]{40}([0-9a-fA-F]{24})?$/.test(request.expectedOid)
    ) {
      errors.push('expectedOid 必须为 40 位或 64 位十六进制完整提交 OID。');
    }
  }

  return { ok: errors.length === 0, errors };
}

/** 校验合并分支请求参数 */
export function validateMergeBranchRequest(
  request: MergeBranchRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['MergeBranchRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.sourceRef, 'sourceRef', errors);
  if (typeof request.noFastForward !== 'boolean') {
    errors.push('noFastForward 必须为布尔值。');
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/** 校验变基分支请求参数 */
export function validateRebaseBranchRequest(
  request: RebaseBranchRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['RebaseBranchRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.ontoRef, 'ontoRef', errors);
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}
