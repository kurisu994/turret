// M1.2（Wave 3A）History 动作（Revert / Reset，严禁 Cherry-pick）与独立安全 Force-Push（显式 lease）DTO 与对称前置校验

import type { RepoSnapshot } from './models';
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
  validateRequiredGitArgField,
  validateU32Field,
} from './validation';
import {
  validateRequiredCommitOidField,
  validateStrictTokenField,
} from './m12-stash';

/** Git Reset 模式常量 */
export const RESET_MODES = ['Soft', 'Mixed', 'Hard'] as const;

/** Git Reset 模式类型 */
export type ResetMode = (typeof RESET_MODES)[number];

/** 判定未知值是否为合法 ResetMode */
export function isResetMode(value: unknown): value is ResetMode {
  return value === 'Soft' || value === 'Mixed' || value === 'Hard';
}

/** 历史提交 Revert 请求 DTO（严禁 Cherry-pick） */
export interface RevertCommitRequest {
  repoId: string;
  targetCommitOid: string;
  expectedHeadOid: string;
  mainline?: number | null;
  noCommit?: boolean;
  operationId: string;
  expectedStateVersion: number;
}

/** 继续进行中的 Revert 请求 DTO */
export interface RevertContinueRequest {
  repoId: string;
  operationId: string;
  expectedStateVersion: number;
  expectedIndexVersion?: number | null;
}

/** 中止进行中的 Revert 请求 DTO */
export interface RevertAbortRequest {
  repoId: string;
  operationId: string;
  expectedStateVersion: number;
  expectedIndexVersion?: number | null;
}

/** Revert（发起 / 继续 / 中止）统一响应 DTO */
export interface RevertCommitResponse {
  operationId: string;
  snapshot: RepoSnapshot;
  hasConflicts: boolean;
  createdCommitOid?: string | null;
  diagnosticOutput?: string | null;
}

/** 历史提交 Reset 请求 DTO */
export interface ResetCommitRequest {
  repoId: string;
  targetCommitOid: string;
  mode: ResetMode;
  expectedHeadOid: string;
  operationId: string;
  expectedStateVersion: number;
  expectedIndexVersion: number;
}

/** 历史提交 Reset 响应 DTO */
export interface ResetCommitResponse {
  operationId: string;
  snapshot: RepoSnapshot;
  previousHeadOid: string;
  newHeadOid: string;
  mode: ResetMode;
}

/** 独立安全 Force-Push 请求 DTO（固定 `--force-with-lease=<canonical_remote_ref>:<expected_remote_oid>` 并锁定远端 URL 与本地源 OID） */
export interface ForcePushWithLeaseRequest {
  repoId: string;
  remoteName: string;
  expectedPushUrl: string;
  localBranch: string;
  expectedLocalOid: string;
  remoteRef: string;
  expectedRemoteOid: string;
  authMode: SyncAuthMode;
  operationId: string;
  expectedStateVersion: number;
}

const REVERT_COMMIT_ALLOWED_KEYS = new Set([
  'repoId',
  'targetCommitOid',
  'expectedHeadOid',
  'mainline',
  'noCommit',
  'operationId',
  'expectedStateVersion',
]);

const REVERT_EXIT_ALLOWED_KEYS = new Set([
  'repoId',
  'operationId',
  'expectedStateVersion',
  'expectedIndexVersion',
]);

const RESET_COMMIT_ALLOWED_KEYS = new Set([
  'repoId',
  'targetCommitOid',
  'mode',
  'expectedHeadOid',
  'operationId',
  'expectedStateVersion',
  'expectedIndexVersion',
]);

const FORCE_PUSH_WITH_LEASE_ALLOWED_KEYS = new Set([
  'repoId',
  'remoteName',
  'expectedPushUrl',
  'localBranch',
  'expectedLocalOid',
  'remoteRef',
  'expectedRemoteOid',
  'authMode',
  'operationId',
  'expectedStateVersion',
]);

/** 与 Rust `validate_required_remote_name` 严格对称的远端别名校验 */
function validateRequiredRemoteAliasField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  validateRequiredGitArgField(value, fieldName, errors);
  if (typeof value !== 'string') {
    return;
  }
  if (
    value === '.' ||
    value === '..' ||
    value.startsWith('./') ||
    value.startsWith('../') ||
    value.startsWith('/') ||
    value.startsWith('\\') ||
    value.includes('://') ||
    value.includes('\\')
  ) {
    errors.push(`${fieldName} 必须为已配置的远端别名，禁止传入本地路径或 URL。`);
  }
}

const SENSITIVE_EXACT_KEYS = new Set([
  'access_token',
  'accesstoken',
  'access-token',
  'refresh_token',
  'refreshtoken',
  'refresh-token',
  'client_secret',
  'clientsecret',
  'client-secret',
  'private_key',
  'privatekey',
  'private-key',
  'api_key',
  'apikey',
  'api-key',
  'api_secret',
  'apisecret',
  'api-secret',
  'auth_token',
  'authtoken',
  'auth-token',
  'auth_key',
  'authkey',
  'auth-key',
  'session_token',
  'sessiontoken',
  'session-token',
  'bearer_token',
  'bearer-token',
  'authorization',
  'proxy-authorization',
  'proxy_authorization',
  'password',
  'passwd',
  'secret',
  'secret_key',
  'secretkey',
  'secret-key',
  'token',
  'credential',
  'credentials',
  'cookie',
  'set-cookie',
  'set_cookie',
  'x-api-key',
  'x_api_key',
  'x-auth-token',
  'x_auth_token',
  'x-access-token',
  'x_access_token',
  'x-secret-key',
  'x_secret_key',
  'x-token',
  'x_token',
  'x-auth',
  'x_auth',
  'x-credential',
  'x_credential',
  'x-password',
  'x_password',
  // URL 查询串常见认证键（与 Rust `is_sensitive_url_query_key` 严格对称）
  'auth',
  'authn',
  'authz',
  'sig',
  'signature',
  'pwd',
  'pass',
  'pat',
  'jwt',
  'bearer',
  'access_key',
  'accesskey',
  'access-key',
  'sas',
  'oauth',
  'x-amz-signature',
  'x-amz-credential',
  'x-amz-security-token',
  'x-goog-signature',
  'x-goog-credential',
]);

const SENSITIVE_KEY_SUFFIXES = [
  'api_key',
  'api-key',
  'apikey',
  'api_secret',
  'api-secret',
  'apisecret',
  'access_token',
  'access-token',
  'accesstoken',
  'refresh_token',
  'refresh-token',
  'refreshtoken',
  'auth_token',
  'auth-token',
  'authtoken',
  'auth_key',
  'auth-key',
  'authkey',
  'access_key',
  'access-key',
  'accesskey',
  'secret_key',
  'secret-key',
  'secretkey',
  'private_key',
  'private-key',
  'privatekey',
  'client_secret',
  'client-secret',
  'clientsecret',
  'session_token',
  'session-token',
  'authorization',
  'credential',
  'credentials',
  'password',
  'passwd',
  'secret',
  'token',
  'sig',
  'signature',
  'auth',
  'authn',
  'authz',
  'pwd',
  'pass',
  'pat',
  'jwt',
] as const;

const SENSITIVE_KEY_SEGMENTS = new Set([
  'secret',
  'secrets',
  'password',
  'passwords',
  'passwd',
  'credential',
  'credentials',
  'apikey',
  'apisecret',
  'authtoken',
  'accesstoken',
  'refreshtoken',
  'secretkey',
  'privatekey',
  'accesskey',
  'authkey',
  'authorization',
]);

const SENSITIVE_ADJACENT_PAIRS = new Set([
  'api:key',
  'api:secret',
  'auth:token',
  'auth:key',
  'access:token',
  'access:key',
  'refresh:token',
  'secret:key',
  'private:key',
  'signing:key',
  'encryption:key',
  'master:key',
  'client:key',
  'service:key',
  'client:secret',
  'session:token',
  'bearer:token',
]);

const NON_SECRET_TOKEN_METRIC_SUFFIXES = new Set([
  'count',
  'len',
  'length',
  'size',
  'limit',
  'max',
  'min',
  'budget',
  'index',
  'offset',
  'ttl',
  'timeout',
  'type',
  'kind',
]);

/** 轻量解码 ASCII 百分号转义（与 Rust `percent_decode_ascii_lossy` 对称） */
function percentDecodeAsciiLossy(raw: string): string {
  return raw.replace(/%([0-9a-fA-F]{2})/g, (_m, hex: string) =>
    String.fromCharCode(Number.parseInt(hex, 16)),
  );
}

/** 判定 URL 查询参数/片段键名是否属于敏感认证参数（与 Rust `is_sensitive_url_query_key` 严格对称，W3A-R6-P1-03） */
function isSensitiveUrlQueryKey(rawKey: string): boolean {
  const decoded = percentDecodeAsciiLossy(rawKey.trim()).trim();
  if (decoded.length === 0 || decoded.length > 128) {
    return false;
  }
  const lowered = decoded.toLowerCase();
  if (SENSITIVE_EXACT_KEYS.has(lowered)) {
    return true;
  }
  for (const suffix of SENSITIVE_KEY_SUFFIXES) {
    if (lowered.endsWith(suffix)) {
      const prefix = lowered.slice(0, lowered.length - suffix.length);
      if (
        prefix.length > 0 &&
        (prefix.endsWith('_') || prefix.endsWith('-'))
      ) {
        return true;
      }
    }
  }
  if (!lowered.includes('_') && !lowered.includes('-')) {
    return false;
  }
  const segments = lowered.split(/[_-]+/).filter((seg) => seg.length > 0);
  if (segments.length === 0) {
    return false;
  }
  for (const seg of segments) {
    if (
      SENSITIVE_KEY_SEGMENTS.has(seg) ||
      seg.startsWith('credential') ||
      seg.startsWith('password') ||
      seg.startsWith('passwd') ||
      (seg.startsWith('secret') && seg !== 'secretary')
    ) {
      return true;
    }
  }
  for (let i = 0; i + 1 < segments.length; i += 1) {
    if (SENSITIVE_ADJACENT_PAIRS.has(`${segments[i]}:${segments[i + 1]}`)) {
      return true;
    }
  }
  if (lowered.includes('-')) {
    for (const seg of segments) {
      if (
        seg === 'auth' ||
        seg === 'authn' ||
        seg === 'authz' ||
        (seg.startsWith('auth') && !seg.startsWith('author'))
      ) {
        return true;
      }
    }
    const lastSeg = segments[segments.length - 1];
    if (lastSeg === 'key' || lastSeg === 'keys') {
      return true;
    }
  }
  if (segments.some((seg) => seg === 'token' || seg === 'tokens')) {
    const lastSeg = segments[segments.length - 1] ?? '';
    if (!NON_SECRET_TOKEN_METRIC_SUFFIXES.has(lastSeg)) {
      return true;
    }
  }
  return false;
}

/** 检查 URL 查询字符串或片段中是否含敏感认证参数（与 Rust 严格对称，W3A-R6-P1-03） */
function urlQueryOrFragmentContainsSensitiveParams(raw: string): boolean {
  let start = -1;
  for (let i = 0; i < raw.length; i += 1) {
    if (raw[i] === '?' || raw[i] === '#') {
      start = i;
      break;
    }
  }
  if (start < 0) {
    return false;
  }
  const tail = raw.slice(start + 1);
  for (const part of tail.split(/[&;?#]/)) {
    const eqPos = part.indexOf('=');
    if (eqPos > 0) {
      if (isSensitiveUrlQueryKey(part.slice(0, eqPos))) {
        return true;
      }
    }
  }
  return false;
}

/** 判定是否为显式本地文件系统路径（不按 SCP `[user@]host:path` 规则解析） */
function isExplicitLocalFsPath(raw: string): boolean {
  if (
    raw.startsWith('/') ||
    raw.startsWith('./') ||
    raw.startsWith('../') ||
    raw.startsWith('\\\\') ||
    raw.startsWith('.\\') ||
    raw.startsWith('..\\')
  ) {
    return true;
  }
  return (
    raw.length >= 3 &&
    /^[A-Za-z]$/.test(raw[0] ?? '') &&
    raw[1] === ':' &&
    (raw[2] === '/' || raw[2] === '\\')
  );
}

/** 判定推送地址是否在 URL authority、SCP userinfo 或查询字符串/片段中嵌入了敏感认证/用户信息（与 Rust `push_url_contains_embedded_credentials` 严格对称，W3A-R6-P1-03） */
export function pushUrlContainsEmbeddedCredentials(raw: string): boolean {
  const schemeSep = raw.indexOf('://');
  if (schemeSep >= 0) {
    const scheme = raw.slice(0, schemeSep);
    const afterScheme = raw.slice(schemeSep + 3);
    const helperSep = scheme.lastIndexOf('::');
    const effectiveScheme = (
      helperSep >= 0 ? scheme.slice(helperSep + 2) : scheme
    ).toLowerCase();

    // 与 Rust `ipc/sanitize/url.rs` 对齐：不在 `\` 处截断 authority，完整覆盖 `DOMAIN\user:pass@host`
    if (effectiveScheme !== 'file') {
      let authorityEnd = afterScheme.length;
      for (let i = 0; i < afterScheme.length; i += 1) {
        const ch = afterScheme[i];
        if (ch === '/' || ch === '?' || ch === '#') {
          authorityEnd = i;
          break;
        }
      }
      const authority = afterScheme.slice(0, authorityEnd);
      const atPos = authority.lastIndexOf('@');
      if (atPos >= 0) {
        const userinfo = authority.slice(0, atPos);
        if (
          effectiveScheme === 'http' ||
          effectiveScheme === 'https' ||
          effectiveScheme === 'ftp' ||
          effectiveScheme === 'ftps'
        ) {
          return true;
        }
        if (
          userinfo.includes(':') ||
          percentDecodeAsciiLossy(userinfo).includes(':')
        ) {
          return true;
        }
      }
    }

    return urlQueryOrFragmentContainsSensitiveParams(afterScheme);
  }

  if (isExplicitLocalFsPath(raw)) {
    return false;
  }

  // 无 `://` 的 SCP 风格 `[user[:pass]@]host:path[?query]`
  let beforeDelimEnd = raw.length;
  for (let i = 0; i < raw.length; i += 1) {
    const ch = raw[i];
    if (ch === '/' || ch === '?' || ch === '#') {
      beforeDelimEnd = i;
      break;
    }
  }
  const beforeDelim = raw.slice(0, beforeDelimEnd);
  const atPos = beforeDelim.lastIndexOf('@');
  if (atPos >= 0) {
    const userinfo = beforeDelim.slice(0, atPos);
    const afterAt = beforeDelim.slice(atPos + 1);
    if (
      afterAt.includes(':') &&
      (userinfo.includes(':') ||
        percentDecodeAsciiLossy(userinfo).includes(':'))
    ) {
      return true;
    }
  }

  return urlQueryOrFragmentContainsSensitiveParams(raw);
}

/** 校验必填已确认远端推送地址（与 Rust `validate_required_push_url` 严格逐码点对称，W3A-R2-P1-11 / W3A-R6-P1-03） */
export function validateRequiredPushUrlField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (typeof value !== 'string' || isBlankUnicodeOrBom(value)) {
    errors.push(`${fieldName} 为必填已确认推送地址，不能为空。`);
    return;
  }
  if (hasLeadingOrTrailingUnicodeWhitespaceOrBom(value)) {
    errors.push(`${fieldName} 不得包含前导或尾随空白字符或 BOM。`);
  }
  if (hasControlChar(value) || hasBomChar(value)) {
    errors.push(`${fieldName} 不得包含换行符、NUL、控制字符或零宽 BOM。`);
  }
  if (pushUrlContainsEmbeddedCredentials(value)) {
    errors.push(
      `${fieldName} 不得在推送地址中嵌入明文凭据或 HTTP(S) 用户信息，请改用系统凭据管理器或 SSH 密钥认证。`,
    );
  }
}

/** 与 Rust `validate_plain_branch_name` 严格对称的分支短名校验 */
function validatePlainBranchShortName(
  value: unknown,
  fieldName: string,
  allowLeadingPlus: boolean,
  errors: string[],
): void {
  validateRequiredGitArgField(value, fieldName, errors);
  if (typeof value !== 'string') {
    return;
  }
  const trimmed = value.trim();
  if (trimmed.length === 0) {
    return;
  }
  if (trimmed.includes(':')) {
    errors.push(`${fieldName} 不得包含 ':' refspec 映射语义。`);
  }
  if (!allowLeadingPlus && trimmed.startsWith('+')) {
    errors.push(`${fieldName} 不得以 '+' 开头。`);
  }
  if (trimmed.startsWith('refs/')) {
    errors.push(`${fieldName} 必须为分支短名，不得以 'refs/' 开头。`);
  }
  if (trimmed === 'HEAD' || trimmed === '@') {
    errors.push(`${fieldName} 不得使用 Git 保留引用名 "${trimmed}"。`);
  }
  if (
    trimmed.includes('..') ||
    trimmed.includes('@{') ||
    trimmed.includes('//') ||
    /[~^?*[\\\x7f]/.test(trimmed) ||
    trimmed.startsWith('/') ||
    trimmed.endsWith('/') ||
    trimmed.endsWith('.')
  ) {
    errors.push(`${fieldName} 包含非法的 Git 分支名字符或格式。`);
    return;
  }
  for (const segment of trimmed.split('/')) {
    if (
      segment.length === 0 ||
      segment === '.' ||
      segment === '..' ||
      segment.startsWith('.') ||
      segment.endsWith('.lock')
    ) {
      errors.push(`${fieldName} 的路径段 "${segment}" 不符合 Git 引用命名规范。`);
      break;
    }
  }
}

/** 校验 Force-Push 的目标远端分支完整引用（仅允许合法 `refs/heads/<branch>`） */
export function validateCanonicalRemoteHeadRefField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (typeof value !== 'string' || isBlankUnicodeOrBom(value)) {
    errors.push(`${fieldName} 不能为空，必须为 refs/heads/<branch> 格式。`);
    return;
  }
  if (hasWhitespaceOrControlChar(value)) {
    errors.push(`${fieldName} 不得包含空白或控制字符。`);
    return;
  }
  if (value.startsWith('-') || value.startsWith('+')) {
    errors.push(`${fieldName} 不得以 '-' 或 '+' 开头。`);
    return;
  }
  if (!value.startsWith('refs/heads/')) {
    errors.push(`${fieldName} 必须为完整远端分支引用 'refs/heads/<branch>'。`);
    return;
  }
  const shortBranch = value.slice('refs/heads/'.length);
  validatePlainBranchShortName(shortBranch, fieldName, false, errors);
}

/** 校验历史提交 Revert 请求参数 */
export function validateRevertCommitRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['RevertCommitRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    REVERT_COMMIT_ALLOWED_KEYS,
    'RevertCommitRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateRequiredCommitOidField(
    request.targetCommitOid,
    'targetCommitOid',
    errors,
  );
  validateRequiredCommitOidField(
    request.expectedHeadOid,
    'expectedHeadOid',
    errors,
  );
  if (request.mainline !== undefined && request.mainline !== null) {
    validateU32Field(request.mainline, 'mainline', errors, 1);
  }
  if (
    request.noCommit !== undefined &&
    typeof request.noCommit !== 'boolean'
  ) {
    errors.push('noCommit 必须为布尔值。');
  }
  validateStrictTokenField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  return { ok: errors.length === 0, errors };
}

/** 校验继续进行中 Revert 请求参数 */
export function validateRevertContinueRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['RevertContinueRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    REVERT_EXIT_ALLOWED_KEYS,
    'RevertContinueRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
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

/** 校验中止进行中 Revert 请求参数 */
export function validateRevertAbortRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['RevertAbortRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    REVERT_EXIT_ALLOWED_KEYS,
    'RevertAbortRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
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

/** 校验历史提交 Reset 请求参数 */
export function validateResetCommitRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['ResetCommitRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    RESET_COMMIT_ALLOWED_KEYS,
    'ResetCommitRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateRequiredCommitOidField(
    request.targetCommitOid,
    'targetCommitOid',
    errors,
  );
  if (!isResetMode(request.mode)) {
    errors.push(`mode 必须为 ${RESET_MODES.join(' / ')} 之一。`);
  }
  validateRequiredCommitOidField(
    request.expectedHeadOid,
    'expectedHeadOid',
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

/** 校验独立安全 Force-Push（显式预期 OID 租约）请求参数 */
export function validateForcePushWithLeaseRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return {
      ok: false,
      errors: ['ForcePushWithLeaseRequest 必须为普通对象。'],
    };
  }
  validateAllowedKeys(
    request,
    FORCE_PUSH_WITH_LEASE_ALLOWED_KEYS,
    'ForcePushWithLeaseRequest',
    errors,
  );
  validateStrictTokenField(request.repoId, 'repoId', errors);
  validateRequiredRemoteAliasField(request.remoteName, 'remoteName', errors);
  validateRequiredPushUrlField(
    request.expectedPushUrl,
    'expectedPushUrl',
    errors,
  );
  validatePlainBranchShortName(
    request.localBranch,
    'localBranch',
    true,
    errors,
  );
  validateRequiredCommitOidField(
    request.expectedLocalOid,
    'expectedLocalOid',
    errors,
  );
  validateCanonicalRemoteHeadRefField(request.remoteRef, 'remoteRef', errors);
  validateRequiredCommitOidField(
    request.expectedRemoteOid,
    'expectedRemoteOid',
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
