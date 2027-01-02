// Milestone 2 Wave 1A（20P / 20A.2 / 20B.1）仓库级本地撤销栈 IPC DTO、常量与对称前置校验

import type { RepoSnapshot } from './models';
import type { M11ValidationResult } from './validation';
import {
  isPlainObject,
  validateAllowedKeys,
  validateExpectedStateVersionField,
} from './validation';
import { validateStrictTokenField } from './m12-stash';

/** 撤销预览签发与执行强校验的重验令牌前缀 */
export const UNDO_REVALIDATION_TOKEN_PREFIX = 'undo-reval-' as const;

/** 支持仓库级本地撤销的操作类型常量（覆盖全部 d04 场景，并预留 Wave 3A LineDiscard） */
export const UNDO_ACTION_KINDS = [
  'Commit',
  'Amend',
  'Merge',
  'ResetSoft',
  'ResetMixed',
  'ResetHard',
  'CheckoutBranch',
  'DeleteBranch',
  'DropStash',
  'FileDiscard',
  'HunkDiscard',
  'LineDiscard',
] as const;

/** 支持仓库级本地撤销的操作类型 */
export type UndoActionKind = (typeof UNDO_ACTION_KINDS)[number];

/** 撤销预览范围项类别常量 */
export const UNDO_SCOPE_ITEM_KINDS = [
  'Head',
  'BranchRef',
  'BranchConfig',
  'Index',
  'WorktreeFile',
  'Stash',
] as const;

/** 撤销预览范围项类别 */
export type UndoScopeItemKind = (typeof UNDO_SCOPE_ITEM_KINDS)[number];

/** 撤销预览或重验检出的外部二次修改类别常量 */
export const UNDO_EXTERNAL_CHANGE_KINDS = [
  'HeadMoved',
  'BranchRefMoved',
  'IndexModified',
  'WorktreeFileModified',
  'WorktreeFileCreated',
  'WorktreeFileDeleted',
  'StashChanged',
  'RepoOperationActive',
] as const;

/** 撤销预览或重验检出的外部二次修改类别 */
export type UndoExternalChangeKind = (typeof UNDO_EXTERNAL_CHANGE_KINDS)[number];

/** 撤销栈条目公开摘要 DTO */
export interface UndoEntrySummary {
  entryId: string;
  repoId: string;
  actionKind: UndoActionKind;
  summary: string;
  createdAtMs: number;
  affectedPaths: string[];
  affectedRefs: string[];
}

/** 查询仓库撤销栈状态请求 DTO */
export interface UndoStateRequest {
  repoId: string;
}

/** 查询仓库撤销栈状态响应 DTO */
export interface UndoStateResponse {
  repoId: string;
  canUndo: boolean;
  stackDepth: number;
  maxStackDepth: number;
  topEntry?: UndoEntrySummary | null;
  lastSkippedReason?: string | null;
}

/** 预览仓库撤销操作请求 DTO（纯只读，绝不消耗备份） */
export interface UndoPreviewRequest {
  repoId: string;
  expectedEntryId?: string | null;
}

/** 撤销预览单条受影响范围与新旧值对比项 */
export interface UndoPreviewScopeItem {
  kind: UndoScopeItemKind;
  target: string;
  restoreTargetValue?: string | null;
  currentValue?: string | null;
  description: string;
}

/** 撤销预览检出的单条外部二次修改项 */
export interface UndoExternalChangeItem {
  kind: UndoExternalChangeKind;
  target: string;
  expectedPostWriteValue?: string | null;
  actualCurrentValue?: string | null;
  description: string;
}

/** 预览仓库撤销操作响应 DTO */
export interface UndoPreviewResponse {
  repoId: string;
  entryId: string;
  actionKind: UndoActionKind;
  summary: string;
  createdAtMs: number;
  scopeItems: UndoPreviewScopeItem[];
  hasExternalChanges: boolean;
  externalChanges: UndoExternalChangeItem[];
  /** 当前预览状态下是否允许执行撤销（命中强制阻断时为 false，即使确认覆盖也不可执行） */
  canExecute: boolean;
  /** 当 canExecute 为 false 时的可读中文阻断原因 */
  blockingReason?: string | null;
  /** 仅当 canExecute 且 hasExternalChanges 均为 true 时需要用户确认覆盖 */
  requiresOverwriteConfirmation: boolean;
  revalidationToken: string;
  observedStateVersion: number;
  observedIndexVersion: number;
}

/** 执行仓库撤销操作请求 DTO */
export interface ExecuteUndoRequest {
  repoId: string;
  entryId: string;
  revalidationToken: string;
  allowOverwriteExternalChanges?: boolean;
  operationId: string;
  expectedStateVersion: number;
  expectedIndexVersion?: number | null;
}

/** 执行仓库撤销操作响应 DTO */
export interface ExecuteUndoResponse {
  operationId: string;
  undoneEntryId: string;
  actionKind: UndoActionKind;
  summary: string;
  overwroteExternalChanges: boolean;
  snapshot: RepoSnapshot;
  remainingUndoCount: number;
  nextUndoEntry?: UndoEntrySummary | null;
}

const UNDO_ACTION_KIND_SET = new Set<string>(UNDO_ACTION_KINDS);
const UNDO_SCOPE_ITEM_KIND_SET = new Set<string>(UNDO_SCOPE_ITEM_KINDS);
const UNDO_EXTERNAL_CHANGE_KIND_SET = new Set<string>(UNDO_EXTERNAL_CHANGE_KINDS);

/** 判定未知值是否为合法 UndoActionKind */
export function isUndoActionKind(value: unknown): value is UndoActionKind {
  return typeof value === 'string' && UNDO_ACTION_KIND_SET.has(value);
}

/** 判定未知值是否为合法 UndoScopeItemKind */
export function isUndoScopeItemKind(value: unknown): value is UndoScopeItemKind {
  return typeof value === 'string' && UNDO_SCOPE_ITEM_KIND_SET.has(value);
}

/** 判定未知值是否为合法 UndoExternalChangeKind */
export function isUndoExternalChangeKind(
  value: unknown,
): value is UndoExternalChangeKind {
  return typeof value === 'string' && UNDO_EXTERNAL_CHANGE_KIND_SET.has(value);
}

const UNDO_STATE_REQUEST_ALLOWED_KEYS = new Set(['repoId']);
const UNDO_PREVIEW_REQUEST_ALLOWED_KEYS = new Set(['repoId', 'expectedEntryId']);
const EXECUTE_UNDO_REQUEST_ALLOWED_KEYS = new Set([
  'repoId',
  'entryId',
  'revalidationToken',
  'allowOverwriteExternalChanges',
  'operationId',
  'expectedStateVersion',
  'expectedIndexVersion',
]);

/** 校验撤销预览签发的重验令牌格式（`undo-reval-<64位十六进制>`，与 Rust 严格对称） */
export function validateUndoRevalidationTokenField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  const beforeCount = errors.length;
  validateStrictTokenField(value, fieldName, errors);
  if (errors.length > beforeCount || typeof value !== 'string') {
    return;
  }
  if (!value.startsWith(UNDO_REVALIDATION_TOKEN_PREFIX)) {
    errors.push(
      `${fieldName} 格式非法，必须以 "${UNDO_REVALIDATION_TOKEN_PREFIX}" 开头。`,
    );
    return;
  }
  const hexPart = value.slice(UNDO_REVALIDATION_TOKEN_PREFIX.length);
  if (!/^[0-9a-fA-F]{64}$/.test(hexPart)) {
    errors.push(
      `${fieldName} 格式非法，必须为 "${UNDO_REVALIDATION_TOKEN_PREFIX}<64位十六进制指纹>"。`,
    );
  }
}

/** 校验查询仓库撤销栈状态请求参数 */
export function validateUndoStateRequest(request: unknown): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['UndoStateRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    UNDO_STATE_REQUEST_ALLOWED_KEYS,
    'UndoStateRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  return { ok: errors.length === 0, errors };
}

/** 校验预览仓库撤销操作请求参数 */
export function validateUndoPreviewRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['UndoPreviewRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    UNDO_PREVIEW_REQUEST_ALLOWED_KEYS,
    'UndoPreviewRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  if (
    request.expectedEntryId !== undefined &&
    request.expectedEntryId !== null
  ) {
    validateStrictTokenField(
      request.expectedEntryId,
      'expectedEntryId',
      errors,
    );
  }
  return { ok: errors.length === 0, errors };
}

/** 校验执行仓库撤销操作请求参数 */
export function validateExecuteUndoRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['ExecuteUndoRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    EXECUTE_UNDO_REQUEST_ALLOWED_KEYS,
    'ExecuteUndoRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateStrictTokenField(request.entryId, 'entryId', errors);
  validateUndoRevalidationTokenField(
    request.revalidationToken,
    'revalidationToken',
    errors,
  );
  if (
    request.allowOverwriteExternalChanges !== undefined &&
    typeof request.allowOverwriteExternalChanges !== 'boolean'
  ) {
    errors.push('allowOverwriteExternalChanges 必须为布尔值。');
  }
  validateStrictTokenField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  if (
    request.expectedIndexVersion !== undefined &&
    request.expectedIndexVersion !== null
  ) {
    validateExpectedStateVersionField(
      request.expectedIndexVersion,
      'expectedIndexVersion',
      errors,
    );
  }
  return { ok: errors.length === 0, errors };
}
