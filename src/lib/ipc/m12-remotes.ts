// M1.2（Wave 4A：12D.1 / 12D.2）Remotes 只读查询与串行写操作 DTO 与对称前置校验

import type { RepoSnapshot } from './models';
import type { RefTreeSnapshot } from './m11-refs';
import type { SyncAuthMode } from './m11-sync';
import { SYNC_AUTH_MODES, isSyncAuthMode } from './m11-sync';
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
import { validateStrictTokenField } from './m12-stash';
import { pushUrlContainsEmbeddedCredentials } from './m12-history';

const MAX_REMOTE_NAME_BYTES = 512;
const SHA256_HEX_PATTERN = /^[0-9a-fA-F]{64}$/;
const UTF8_ENCODER = new TextEncoder();

/** 远端列表只读查询请求 DTO（12D.2） */
export interface RemoteListRequest {
  repoId: string;
}

/** 单条远端配置 URL 条目元数据 DTO（保留配置来源、脱敏展示值与稳定不可逆条目标识，W4A-R1-P1-04） */
export interface RemoteUrlEntry {
  entryId: string;
  displayUrl: string;
  hasRedactedCredentials?: boolean;
  sourceScope: string;
  editable: boolean;
}

/** 单个已配置远端元数据 DTO（12D.2） */
export interface RemoteEntry {
  name: string;
  fetchUrls: string[];
  pushUrls: string[];
  pushUrlInherited: boolean;
  hasRedactedCredentials?: boolean;
  fetchUrlEntries?: RemoteUrlEntry[];
  pushUrlEntries?: RemoteUrlEntry[];
  configFingerprint: string;
  trackingBranches: string[];
  upstreamLocalBranches: string[];
}

/** 远端列表只读查询响应 DTO（12D.2） */
export interface RemoteListResponse {
  repoId: string;
  stateVersion: number;
  remotes: RemoteEntry[];
}

/** 新增远端请求 DTO（12D.1） */
export interface RemoteAddRequest {
  repoId: string;
  name: string;
  fetchUrl: string;
  pushUrl?: string | null;
  operationId: string;
  expectedStateVersion: number;
}

/** 编辑远端 Fetch/Push URL 或恢复 Push URL 继承请求 DTO（12D.1） */
export interface RemoteSetUrlRequest {
  repoId: string;
  name: string;
  fetchUrl?: string | null;
  pushUrl?: string | null;
  resetPushUrlToInherited?: boolean;
  expectedConfigFingerprint: string;
  targetFetchUrlEntryId?: string | null;
  targetPushUrlEntryId?: string | null;
  expectedFetchUrl?: string | null;
  expectedPushUrl?: string | null;
  operationId: string;
  expectedStateVersion: number;
}

/** 重命名远端请求 DTO（12D.1） */
export interface RemoteRenameRequest {
  repoId: string;
  oldName: string;
  newName: string;
  expectedConfigFingerprint: string;
  operationId: string;
  expectedStateVersion: number;
}

/** 删除本地远端配置请求 DTO（12D.1） */
export interface RemoteDeleteRequest {
  repoId: string;
  name: string;
  expectedConfigFingerprint: string;
  operationId: string;
  expectedStateVersion: number;
}

/** 远端本地配置变更（Add / SetUrl / Rename / Delete）统一响应 DTO（12D.1） */
export interface RemoteMutationResponse {
  operationId: string;
  snapshot: RepoSnapshot;
  remotes: RemoteEntry[];
  affectedRemoteName: string;
  previousRemoteName?: string | null;
  removedTrackingBranches: string[];
  affectedUpstreamBranches: string[];
  diagnosticOutput?: string | null;
  refreshFailed?: boolean;
  refreshError?: string | null;
}

/** 清理指定远端失效远端追踪分支请求 DTO（12D.1 / Q12） */
export interface RemotePruneRequest {
  repoId: string;
  name: string;
  expectedConfigFingerprint: string;
  authMode: SyncAuthMode;
  operationId: string;
  expectedStateVersion: number;
}

/** 远端 Prune 响应 DTO（12D.1） */
export interface RemotePruneResponse {
  operationId: string;
  remoteName: string;
  snapshot: RepoSnapshot;
  refs: RefTreeSnapshot;
  remotes: RemoteEntry[];
  prunedTrackingBranches: string[];
  prunedTrackingBranchesUnknown?: boolean;
  diagnosticOutput: string;
  refreshFailed?: boolean;
  refreshError?: string | null;
}

const REMOTE_LIST_ALLOWED_KEYS = new Set(['repoId']);

const REMOTE_ADD_ALLOWED_KEYS = new Set([
  'repoId',
  'name',
  'fetchUrl',
  'pushUrl',
  'operationId',
  'expectedStateVersion',
]);

const REMOTE_SET_URL_ALLOWED_KEYS = new Set([
  'repoId',
  'name',
  'fetchUrl',
  'pushUrl',
  'resetPushUrlToInherited',
  'expectedConfigFingerprint',
  'targetFetchUrlEntryId',
  'targetPushUrlEntryId',
  'expectedFetchUrl',
  'expectedPushUrl',
  'operationId',
  'expectedStateVersion',
]);

const REMOTE_RENAME_ALLOWED_KEYS = new Set([
  'repoId',
  'oldName',
  'newName',
  'expectedConfigFingerprint',
  'operationId',
  'expectedStateVersion',
]);

const REMOTE_DELETE_ALLOWED_KEYS = new Set([
  'repoId',
  'name',
  'expectedConfigFingerprint',
  'operationId',
  'expectedStateVersion',
]);

const REMOTE_PRUNE_ALLOWED_KEYS = new Set([
  'repoId',
  'name',
  'expectedConfigFingerprint',
  'authMode',
  'operationId',
  'expectedStateVersion',
]);

/** 校验必填 64 位非全零十六进制 SHA-256 指纹或条目标识（与 Rust `validate_sha256_hex_token` 严格对称） */
export function validateSha256HexField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (typeof value !== 'string' || value.length === 0) {
    errors.push(`${fieldName} 为必填 64 位十六进制指纹，不能为空。`);
    return;
  }
  if (hasWhitespaceOrControlChar(value)) {
    errors.push(`${fieldName} 不得包含空白、控制字符或零宽 BOM。`);
    return;
  }
  if (!SHA256_HEX_PATTERN.test(value)) {
    errors.push(`${fieldName} 必须为 64 位十六进制 SHA-256 指纹。`);
    return;
  }
  if (/^0+$/.test(value)) {
    errors.push(`${fieldName} 不得为全零无效指纹。`);
  }
}

/** 校验远端别名（与 Rust `validate_remote_name` 严格逐码点对称） */
export function validateRemoteNameField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (typeof value !== 'string' || isBlankUnicodeOrBom(value)) {
    errors.push(`${fieldName} 不能为空。`);
    return;
  }
  if (UTF8_ENCODER.encode(value).length > MAX_REMOTE_NAME_BYTES) {
    errors.push(
      `${fieldName} 长度超出上限（最大 ${MAX_REMOTE_NAME_BYTES} 字节）。`,
    );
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
  if (
    value === '.' ||
    value === '..' ||
    value === '@' ||
    value === 'HEAD' ||
    value.startsWith('./') ||
    value.startsWith('../') ||
    value.startsWith('/') ||
    value.startsWith('\\') ||
    value.startsWith('refs/') ||
    value.endsWith('/') ||
    value.endsWith('.') ||
    value.includes('://') ||
    value.includes('//') ||
    value.includes('..') ||
    value.includes('@{')
  ) {
    errors.push(`${fieldName} 包含非法的远端名称格式。`);
    return;
  }
  if (/[:~^?*[\\\x7f]/.test(value)) {
    errors.push(`${fieldName} 包含 Git 远端名禁止字符。`);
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
      errors.push(`${fieldName} 包含非法路径段 "${segment}"。`);
      return;
    }
  }
}

/** 校验新写入的远端 URL（与 Rust `validate_remote_url` 严格对称，禁止嵌入明文凭据与 HTTP(S) 用户信息） */
export function validateRemoteUrlField(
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
    errors.push(`${fieldName} 不得包含换行符、NUL、控制字符或零宽 BOM。`);
  }
  if (value.startsWith('-')) {
    errors.push(`${fieldName} 不得以 '-' 开头（防止 Git 参数注入）。`);
  }
  if (pushUrlContainsEmbeddedCredentials(value)) {
    errors.push(
      `${fieldName} 不得在远端地址中嵌入明文凭据、HTTP(S) 用户信息或敏感查询参数，请改用系统凭据管理器或 SSH 密钥认证。`,
    );
  }
}

/** 校验乐观并发核对用的预期远端 URL（与 Rust `validate_expected_remote_url_snapshot` 对称） */
function validateExpectedRemoteUrlField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (typeof value !== 'string' || isBlankUnicodeOrBom(value)) {
    errors.push(`${fieldName} 指定时不能为空。`);
    return;
  }
  if (hasLeadingOrTrailingUnicodeWhitespaceOrBom(value)) {
    errors.push(`${fieldName} 不得包含前导或尾随空白字符或 BOM。`);
  }
  if (hasControlChar(value) || hasBomChar(value)) {
    errors.push(`${fieldName} 不得包含换行符、NUL、控制字符或零宽 BOM。`);
  }
}

/** 校验远端列表只读查询请求 */
export function validateRemoteListRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['RemoteListRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    REMOTE_LIST_ALLOWED_KEYS,
    'RemoteListRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  return { ok: errors.length === 0, errors };
}

/** 校验新增远端请求 */
export function validateRemoteAddRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['RemoteAddRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    REMOTE_ADD_ALLOWED_KEYS,
    'RemoteAddRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateRemoteNameField(request.name, 'name', errors);
  validateRemoteUrlField(request.fetchUrl, 'fetchUrl', errors);
  if (request.pushUrl !== undefined && request.pushUrl !== null) {
    validateRemoteUrlField(request.pushUrl, 'pushUrl', errors);
  }
  validateStrictTokenField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  return { ok: errors.length === 0, errors };
}

/** 校验编辑远端 URL / 恢复 Push URL 继承请求 */
export function validateRemoteSetUrlRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['RemoteSetUrlRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    REMOTE_SET_URL_ALLOWED_KEYS,
    'RemoteSetUrlRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateRemoteNameField(request.name, 'name', errors);
  validateSha256HexField(
    request.expectedConfigFingerprint,
    'expectedConfigFingerprint',
    errors,
  );

  const hasFetchUrl = request.fetchUrl !== undefined && request.fetchUrl !== null;
  const hasPushUrl = request.pushUrl !== undefined && request.pushUrl !== null;
  let resetPush = false;
  if (request.resetPushUrlToInherited !== undefined) {
    if (typeof request.resetPushUrlToInherited !== 'boolean') {
      errors.push('resetPushUrlToInherited 必须为布尔值。');
    } else {
      resetPush = request.resetPushUrlToInherited;
    }
  }

  if (!hasFetchUrl && !hasPushUrl && !resetPush) {
    errors.push(
      '编辑远端地址至少需要指定 fetchUrl、pushUrl 或 resetPushUrlToInherited 之一。',
    );
  }
  if (hasPushUrl && resetPush) {
    errors.push('pushUrl 与 resetPushUrlToInherited 不能同时指定，请二选一。');
  }
  if (
    request.targetFetchUrlEntryId !== undefined &&
    request.targetFetchUrlEntryId !== null
  ) {
    if (!hasFetchUrl) {
      errors.push('指定 targetFetchUrlEntryId 时必须同时提供 fetchUrl。');
    }
    validateSha256HexField(
      request.targetFetchUrlEntryId,
      'targetFetchUrlEntryId',
      errors,
    );
  }
  if (
    request.targetPushUrlEntryId !== undefined &&
    request.targetPushUrlEntryId !== null
  ) {
    if (!hasPushUrl) {
      errors.push('指定 targetPushUrlEntryId 时必须同时提供 pushUrl。');
    }
    validateSha256HexField(
      request.targetPushUrlEntryId,
      'targetPushUrlEntryId',
      errors,
    );
  }
  if (hasFetchUrl) {
    validateRemoteUrlField(request.fetchUrl, 'fetchUrl', errors);
  }
  if (hasPushUrl) {
    validateRemoteUrlField(request.pushUrl, 'pushUrl', errors);
  }
  if (
    request.expectedFetchUrl !== undefined &&
    request.expectedFetchUrl !== null
  ) {
    validateExpectedRemoteUrlField(
      request.expectedFetchUrl,
      'expectedFetchUrl',
      errors,
    );
  }
  if (
    request.expectedPushUrl !== undefined &&
    request.expectedPushUrl !== null
  ) {
    validateExpectedRemoteUrlField(
      request.expectedPushUrl,
      'expectedPushUrl',
      errors,
    );
  }
  validateStrictTokenField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  return { ok: errors.length === 0, errors };
}

/** 校验重命名远端请求 */
export function validateRemoteRenameRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['RemoteRenameRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    REMOTE_RENAME_ALLOWED_KEYS,
    'RemoteRenameRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateRemoteNameField(request.oldName, 'oldName', errors);
  validateRemoteNameField(request.newName, 'newName', errors);
  if (
    typeof request.oldName === 'string' &&
    typeof request.newName === 'string' &&
    request.oldName === request.newName
  ) {
    errors.push('新远端名称与旧远端名称相同，无需重命名。');
  }
  validateSha256HexField(
    request.expectedConfigFingerprint,
    'expectedConfigFingerprint',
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

/** 校验删除本地远端配置请求 */
export function validateRemoteDeleteRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['RemoteDeleteRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    REMOTE_DELETE_ALLOWED_KEYS,
    'RemoteDeleteRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateRemoteNameField(request.name, 'name', errors);
  validateSha256HexField(
    request.expectedConfigFingerprint,
    'expectedConfigFingerprint',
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

/** 校验远端 Prune 请求 */
export function validateRemotePruneRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['RemotePruneRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    REMOTE_PRUNE_ALLOWED_KEYS,
    'RemotePruneRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateRemoteNameField(request.name, 'name', errors);
  validateSha256HexField(
    request.expectedConfigFingerprint,
    'expectedConfigFingerprint',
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
