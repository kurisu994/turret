// M1.2（Wave 4A：12D.2 / 12E.1）Tags 只读元数据、本地创建/删除与远端推送/删除 DTO 与对称前置校验

import type { RepoSnapshot } from './models';
import type { RefTreeSnapshot } from './m11-refs';
import type { SyncAuthMode } from './m11-sync';
import { SYNC_AUTH_MODES, isSyncAuthMode } from './m11-sync';
import type { M11ValidationResult } from './validation';
import {
  hasWhitespaceOrControlChar,
  isBlankUnicodeOrBom,
  isPlainObject,
  validateAllowedKeys,
  validateExpectedStateVersionField,
} from './validation';
import {
  validateRequiredCommitOidField,
  validateStrictTokenField,
} from './m12-stash';
import { validateRequiredPushUrlField } from './m12-history';
import { validateRemoteNameField } from './m12-remotes';

const MAX_TAG_NAME_BYTES = 512;
const MAX_TAG_MESSAGE_BYTES = 65_536;
const UTF8_ENCODER = new TextEncoder();

/** 标签类型常量 */
export const TAG_KINDS = ['Lightweight', 'Annotated'] as const;

/** 标签类型 */
export type TagKind = (typeof TAG_KINDS)[number];

/** 判定未知值是否为合法 TagKind */
export function isTagKind(value: unknown): value is TagKind {
  return value === 'Lightweight' || value === 'Annotated';
}

/** 标签签名状态常量 */
export const TAG_SIGNATURE_STATUSES = [
  'Unsigned',
  'SignedValid',
  'SignedInvalid',
  'SignedUntrusted',
  'SignedUnknownKey',
  'Unverified',
] as const;

/** 标签签名状态类型 */
export type TagSignatureStatus = (typeof TAG_SIGNATURE_STATUSES)[number];

/** 判定未知值是否为合法 TagSignatureStatus */
export function isTagSignatureStatus(
  value: unknown,
): value is TagSignatureStatus {
  return (
    value === 'Unsigned' ||
    value === 'SignedValid' ||
    value === 'SignedInvalid' ||
    value === 'SignedUntrusted' ||
    value === 'SignedUnknownKey' ||
    value === 'Unverified'
  );
}

/** 远端标签同步逐 ref 状态常量 */
export const TAG_PUSH_REF_STATUSES = [
  'Created',
  'Updated',
  'Deleted',
  'UpToDate',
  'Rejected',
  'Failed',
  'Unknown',
] as const;

/** 远端标签同步逐 ref 状态类型 */
export type TagPushRefStatus = (typeof TAG_PUSH_REF_STATUSES)[number];

/** 判定未知值是否为合法 TagPushRefStatus */
export function isTagPushRefStatus(value: unknown): value is TagPushRefStatus {
  return (
    value === 'Created' ||
    value === 'Updated' ||
    value === 'Deleted' ||
    value === 'UpToDate' ||
    value === 'Rejected' ||
    value === 'Failed' ||
    value === 'Unknown'
  );
}

/** 标签列表只读查询请求 DTO（12D.2） */
export interface TagListRequest {
  repoId: string;
  verifySignatures?: boolean;
}

/** 单条标签完整元数据 DTO（12D.2） */
export interface TagEntry {
  name: string;
  fullName: string;
  kind: TagKind;
  objectOid: string;
  targetOid: string;
  targetType: string;
  taggerName?: string | null;
  taggerEmail?: string | null;
  taggerTimestampMs?: number | null;
  subject?: string | null;
  message?: string | null;
  signatureStatus: TagSignatureStatus;
  signatureDetail?: string | null;
}

/** 标签列表只读查询响应 DTO（12D.2） */
export interface TagListResponse {
  repoId: string;
  stateVersion: number;
  tags: TagEntry[];
}

/** 创建本地标签请求 DTO（12E.1：强绑定 expectedTargetOid） */
export interface TagCreateRequest {
  repoId: string;
  name: string;
  targetRef: string;
  expectedTargetOid: string;
  kind: TagKind;
  message?: string | null;
  sign?: boolean;
  signingKey?: string | null;
  operationId: string;
  expectedStateVersion: number;
}

/** 创建本地标签响应 DTO（12E.1） */
export interface TagCreateResponse {
  operationId: string;
  snapshot: RepoSnapshot;
  createdTagName: string;
  createdTag?: TagEntry | null;
  refreshFailed?: boolean;
  refreshError?: string | null;
}

/** 删除本地标签请求 DTO（12E.1：强绑定 expectedObjectOid） */
export interface TagDeleteLocalRequest {
  repoId: string;
  name: string;
  expectedObjectOid: string;
  operationId: string;
  expectedStateVersion: number;
}

/** 删除本地标签响应 DTO（12E.1） */
export interface TagDeleteLocalResponse {
  operationId: string;
  snapshot: RepoSnapshot;
  deletedTagName: string;
  deletedObjectOid: string;
}

/** 推送标签时逐项绑定的预期标签对象快照 DTO（W4A-R1-P1-08） */
export interface TagPushExpectedRef {
  tagName: string;
  objectOid: string;
}

/** 标签推送模式判别联合（Single / All） */
export type TagPushMode =
  | { kind: 'single'; tagName: string }
  | { kind: 'all' };

/** 推送标签到指定远端请求 DTO（12E.1：绑定唯一推送端点与完整标签对象快照集合） */
export interface TagPushRequest {
  repoId: string;
  remoteName: string;
  expectedPushUrl: string;
  mode: TagPushMode;
  expectedTags: TagPushExpectedRef[];
  authMode: SyncAuthMode;
  operationId: string;
  expectedStateVersion: number;
}

/** 单条远端标签同步的逐 ref 结果 DTO（12E.1） */
export interface TagPushRefResult {
  tagName: string;
  remoteRef: string;
  status: TagPushRefStatus;
  reason?: string | null;
}

/** 推送标签响应 DTO（12E.1） */
export interface TagPushResponse {
  operationId: string;
  remoteName: string;
  snapshot: RepoSnapshot;
  refs: RefTreeSnapshot;
  refResults: TagPushRefResult[];
  allSucceeded: boolean;
  hasRejected: boolean;
  hasUnknown?: boolean;
  diagnosticOutput: string;
  refreshFailed?: boolean;
  refreshError?: string | null;
}

/** 准备删除指定远端标签的只读探针请求 DTO（12E.1 / W4A-R2-P1-05） */
export interface PrepareTagDeleteRemoteRequest {
  repoId: string;
  remoteName: string;
  tagName: string;
  operationId: string;
  authMode?: SyncAuthMode;
}

/** 准备删除指定远端标签的只读探针响应 DTO（12E.1 / W4A-R2-P1-05） */
export interface PrepareTagDeleteRemoteResponse {
  repoId: string;
  operationId: string;
  remoteName: string;
  tagName: string;
  remoteRef: string;
  pushUrl: string;
  displayPushUrl: string;
  existsOnRemote: boolean;
  remoteObjectOid: string | null;
  peeledTargetOid: string | null;
  targetType: string | null;
  configFingerprint: string;
  stateVersion: number;
}

/** 删除指定远端标签请求 DTO（12E.1：绑定唯一推送端点与已确认远端标签对象 OID） */
export interface TagDeleteRemoteRequest {
  repoId: string;
  remoteName: string;
  expectedPushUrl: string;
  tagName: string;
  expectedRemoteObjectOid: string;
  authMode: SyncAuthMode;
  operationId: string;
  expectedStateVersion: number;
}

/** 删除远端标签响应 DTO（12E.1） */
export interface TagDeleteRemoteResponse {
  operationId: string;
  remoteName: string;
  tagName: string;
  remoteRef: string;
  deleted: boolean;
  refResult: TagPushRefResult;
  snapshot: RepoSnapshot;
  refs: RefTreeSnapshot;
  diagnosticOutput: string;
  refreshFailed?: boolean;
  refreshError?: string | null;
}

const TAG_LIST_ALLOWED_KEYS = new Set(['repoId', 'verifySignatures']);

const TAG_CREATE_ALLOWED_KEYS = new Set([
  'repoId',
  'name',
  'targetRef',
  'expectedTargetOid',
  'kind',
  'message',
  'sign',
  'signingKey',
  'operationId',
  'expectedStateVersion',
]);

const TAG_DELETE_LOCAL_ALLOWED_KEYS = new Set([
  'repoId',
  'name',
  'expectedObjectOid',
  'operationId',
  'expectedStateVersion',
]);

const TAG_PUSH_ALLOWED_KEYS = new Set([
  'repoId',
  'remoteName',
  'expectedPushUrl',
  'mode',
  'expectedTags',
  'authMode',
  'operationId',
  'expectedStateVersion',
]);

const TAG_PUSH_EXPECTED_REF_ALLOWED_KEYS = new Set(['tagName', 'objectOid']);
const TAG_PUSH_MODE_SINGLE_ALLOWED_KEYS = new Set(['kind', 'tagName']);
const TAG_PUSH_MODE_ALL_ALLOWED_KEYS = new Set(['kind']);

const PREPARE_TAG_DELETE_REMOTE_ALLOWED_KEYS = new Set([
  'repoId',
  'remoteName',
  'tagName',
  'operationId',
  'authMode',
]);

const TAG_DELETE_REMOTE_ALLOWED_KEYS = new Set([
  'repoId',
  'remoteName',
  'expectedPushUrl',
  'tagName',
  'expectedRemoteObjectOid',
  'authMode',
  'operationId',
  'expectedStateVersion',
]);

/** 检查字符串是否包含除 `\n`、`\r`、`\t` 之外的控制字符或 NUL 字节 */
function hasDisallowedTagMessageControlChar(value: string): boolean {
  for (const ch of value) {
    if (ch === '\0') {
      return true;
    }
    if (ch === '\n' || ch === '\r' || ch === '\t') {
      continue;
    }
    if (/\p{Cc}/u.test(ch)) {
      return true;
    }
  }
  return false;
}

/** 校验 Git 标签短名（与 Rust `validate_tag_name` 严格逐码点对称） */
export function validateTagNameField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (typeof value !== 'string' || isBlankUnicodeOrBom(value)) {
    errors.push(`${fieldName} 不能为空。`);
    return;
  }
  if (UTF8_ENCODER.encode(value).length > MAX_TAG_NAME_BYTES) {
    errors.push(
      `${fieldName} 长度超出上限（最大 ${MAX_TAG_NAME_BYTES} 字节）。`,
    );
    return;
  }
  if (hasWhitespaceOrControlChar(value)) {
    errors.push(`${fieldName} 不得包含空白、控制字符或零宽 BOM。`);
    return;
  }
  if (value.startsWith('-') || value.startsWith('+')) {
    errors.push(`${fieldName} 不得以 '-' 或 '+' 开头。`);
    return;
  }
  if (value.startsWith('refs/')) {
    errors.push(`${fieldName} 必须为标签短名，禁止传入完整 'refs/...' 引用路径。`);
    return;
  }
  if (value === 'HEAD' || value === '@') {
    errors.push(`${fieldName} 不得使用 Git 保留引用名 "${value}"。`);
    return;
  }
  if (
    value.startsWith('/') ||
    value.endsWith('/') ||
    value.endsWith('.') ||
    value.includes('//') ||
    value.includes('..') ||
    value.includes('@{')
  ) {
    errors.push(`${fieldName} 包含非法的 Git 标签命名格式。`);
    return;
  }
  if (/[:~^?*[\\\x7f]/.test(value)) {
    errors.push(`${fieldName} 包含 Git 标签名禁止字符。`);
    return;
  }
  for (const segment of value.split('/')) {
    if (
      segment.length === 0 ||
      segment === '.' ||
      segment === '..' ||
      segment.startsWith('.') ||
      segment.endsWith('.lock')
    ) {
      errors.push(`${fieldName} 包含非法标签路径段 "${segment}"。`);
      return;
    }
  }
}

/** 校验创建标签的目标引用（与 Rust `validate_tag_target_ref` 严格对称） */
function validateTagTargetRefField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (typeof value !== 'string' || isBlankUnicodeOrBom(value)) {
    errors.push(`${fieldName} 不能为空。`);
    return;
  }
  if (hasWhitespaceOrControlChar(value)) {
    errors.push(`${fieldName} 不得包含空白、控制字符或零宽 BOM。`);
    return;
  }
  if (value.startsWith('-')) {
    errors.push(`${fieldName} 不得以 '-' 开头（防止 Git 参数注入）。`);
    return;
  }
  if (value.includes('..') || value.includes(':')) {
    errors.push(
      `${fieldName} 必须指向单个对象或引用，禁止传入范围表达式或 refspec。`,
    );
  }
}

/** 校验标签列表只读查询请求 */
export function validateTagListRequest(request: unknown): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['TagListRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(request, TAG_LIST_ALLOWED_KEYS, 'TagListRequest', errors);
  validateStrictTokenField(request.repoId, 'repoId', errors);
  if (
    request.verifySignatures !== undefined &&
    typeof request.verifySignatures !== 'boolean'
  ) {
    errors.push('verifySignatures 必须为布尔值。');
  }
  return { ok: errors.length === 0, errors };
}

/** 校验创建本地标签请求 */
export function validateTagCreateRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['TagCreateRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    TAG_CREATE_ALLOWED_KEYS,
    'TagCreateRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateTagNameField(request.name, 'name', errors);
  validateTagTargetRefField(request.targetRef, 'targetRef', errors);
  validateRequiredCommitOidField(
    request.expectedTargetOid,
    'expectedTargetOid',
    errors,
  );
  let sign = false;
  if (request.sign !== undefined) {
    if (typeof request.sign !== 'boolean') {
      errors.push('sign 必须为布尔值。');
    } else {
      sign = request.sign;
    }
  }
  if (!isTagKind(request.kind)) {
    errors.push(`kind 必须为 ${TAG_KINDS.join(' / ')} 之一。`);
  } else if (request.kind === 'Lightweight') {
    if (request.message !== undefined && request.message !== null) {
      errors.push('轻量标签（Lightweight）不支持附注说明 message。');
    }
    if (sign) {
      errors.push('轻量标签（Lightweight）不支持签名。');
    }
    if (request.signingKey !== undefined && request.signingKey !== null) {
      errors.push('轻量标签（Lightweight）不支持指定 signingKey。');
    }
  } else {
    if (
      typeof request.message !== 'string' ||
      isBlankUnicodeOrBom(request.message)
    ) {
      errors.push('附注标签（Annotated）必须提供非空的附注说明（message）。');
    } else {
      if (UTF8_ENCODER.encode(request.message).length > MAX_TAG_MESSAGE_BYTES) {
        errors.push(
          `附注标签说明（message）长度超出上限（最大 ${MAX_TAG_MESSAGE_BYTES} 字节）。`,
        );
      }
      if (hasDisallowedTagMessageControlChar(request.message)) {
        errors.push('附注标签说明（message）不得包含 NUL 或非法控制字符。');
      }
    }
    if (
      !sign &&
      request.signingKey !== undefined &&
      request.signingKey !== null
    ) {
      errors.push('未启用签名（sign=false）时禁止指定 signingKey。');
    }
    if (request.signingKey !== undefined && request.signingKey !== null) {
      validateStrictTokenField(request.signingKey, 'signingKey', errors);
      if (
        typeof request.signingKey === 'string' &&
        request.signingKey.startsWith('-')
      ) {
        errors.push("signingKey 不得以 '-' 开头（防止 Git 参数注入）。");
      }
    }
  }

  validateStrictTokenField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  return { ok: errors.length === 0, errors };
}

/** 校验删除本地标签请求 */
export function validateTagDeleteLocalRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['TagDeleteLocalRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    TAG_DELETE_LOCAL_ALLOWED_KEYS,
    'TagDeleteLocalRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateTagNameField(request.name, 'name', errors);
  validateRequiredCommitOidField(
    request.expectedObjectOid,
    'expectedObjectOid',
    errors,
  );
  validateStrictTokenField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  return { ok: errors.length === 0, errors };
}

/** 校验推送标签请求 */
export function validateTagPushRequest(request: unknown): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['TagPushRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(request, TAG_PUSH_ALLOWED_KEYS, 'TagPushRequest', errors);
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateRemoteNameField(request.remoteName, 'remoteName', errors);
  validateRequiredPushUrlField(
    request.expectedPushUrl,
    'expectedPushUrl',
    errors,
  );

  const validTagNames: string[] = [];
  if (!Array.isArray(request.expectedTags) || request.expectedTags.length === 0) {
    errors.push(
      'expectedTags 不能为空，推送标签必须绑定已确认的标签对象 OID 快照集合。',
    );
  } else {
    const seenNames = new Set<string>();
    request.expectedTags.forEach((item, idx) => {
      if (!isPlainObject(item)) {
        errors.push(`expectedTags[${idx}] 必须为普通对象。`);
        return;
      }
      validateAllowedKeys(
        item,
        TAG_PUSH_EXPECTED_REF_ALLOWED_KEYS,
        `expectedTags[${idx}]`,
        errors,
      );
      validateTagNameField(item.tagName, `expectedTags[${idx}].tagName`, errors);
      validateRequiredCommitOidField(
        item.objectOid,
        `expectedTags[${idx}].objectOid`,
        errors,
      );
      if (typeof item.tagName === 'string') {
        if (seenNames.has(item.tagName)) {
          errors.push(`expectedTags 包含重复标签名 "${item.tagName}"。`);
        } else {
          seenNames.add(item.tagName);
          validTagNames.push(item.tagName);
        }
      }
    });
  }

  if (!isPlainObject(request.mode)) {
    errors.push('mode 必须为合法的 TagPushMode 对象。');
  } else if (request.mode.kind === 'single') {
    validateAllowedKeys(
      request.mode,
      TAG_PUSH_MODE_SINGLE_ALLOWED_KEYS,
      'TagPushMode(single)',
      errors,
    );
    validateTagNameField(request.mode.tagName, 'mode.tagName', errors);
    if (
      typeof request.mode.tagName === 'string' &&
      Array.isArray(request.expectedTags) &&
      (request.expectedTags.length !== 1 ||
        validTagNames.length !== 1 ||
        validTagNames[0] !== request.mode.tagName)
    ) {
      errors.push(
        `单推模式（mode.kind='single'）要求 expectedTags 恰好包含目标标签 "${request.mode.tagName}"。`,
      );
    }
  } else if (request.mode.kind === 'all') {
    validateAllowedKeys(
      request.mode,
      TAG_PUSH_MODE_ALL_ALLOWED_KEYS,
      'TagPushMode(all)',
      errors,
    );
  } else {
    errors.push("mode.kind 必须为 'single' 或 'all'。");
  }

  if (!isSyncAuthMode(request.authMode)) {
    errors.push(`authMode 必须为 ${SYNC_AUTH_MODES.join(' / ')} 之一。`);
  }
  validateStrictTokenField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  return { ok: errors.length === 0, errors };
}

/** 校验准备删除远端标签只读探针请求（12E.1 / W4A-R2-P1-05） */
export function validatePrepareTagDeleteRemoteRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return {
      ok: false,
      errors: ['PrepareTagDeleteRemoteRequest 必须为普通对象。'],
    };
  }
  validateAllowedKeys(
    request,
    PREPARE_TAG_DELETE_REMOTE_ALLOWED_KEYS,
    'PrepareTagDeleteRemoteRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateRemoteNameField(request.remoteName, 'remoteName', errors);
  validateTagNameField(request.tagName, 'tagName', errors);
  validateStrictTokenField(request.operationId, 'operationId', errors);
  if (request.authMode !== undefined && !isSyncAuthMode(request.authMode)) {
    errors.push(`authMode 必须为 ${SYNC_AUTH_MODES.join(' / ')} 之一。`);
  }
  return { ok: errors.length === 0, errors };
}

/** 校验删除远端标签请求 */
export function validateTagDeleteRemoteRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return {
      ok: false,
      errors: ['TagDeleteRemoteRequest 必须为普通对象。'],
    };
  }
  validateAllowedKeys(
    request,
    TAG_DELETE_REMOTE_ALLOWED_KEYS,
    'TagDeleteRemoteRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateRemoteNameField(request.remoteName, 'remoteName', errors);
  validateRequiredPushUrlField(
    request.expectedPushUrl,
    'expectedPushUrl',
    errors,
  );
  validateTagNameField(request.tagName, 'tagName', errors);
  validateRequiredCommitOidField(
    request.expectedRemoteObjectOid,
    'expectedRemoteObjectOid',
    errors,
  );
  if (!isSyncAuthMode(request.authMode)) {
    errors.push(`authMode 必须为 ${SYNC_AUTH_MODES.join(' / ')} 之一。`);
  }
  validateStrictTokenField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  return { ok: errors.length === 0, errors };
}
