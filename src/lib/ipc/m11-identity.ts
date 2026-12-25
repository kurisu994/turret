// 单仓身份配置 DTO、枚举守卫与更新请求严格白名单校验

import type { CommandError } from './errors';
import type { M11ValidationResult } from './validation';
import {
  hasControlChar,
  isPlainObject,
  validateAllowedKeys,
  validateRequiredNonEmptyField,
} from './validation';

/** 单仓身份允许读写的 Git 配置键白名单 */
export const ALLOWED_REPO_IDENTITY_GIT_KEYS = [
  'user.name',
  'user.email',
  'commit.gpgSign',
] as const;

/** 单仓身份允许的 Git 配置键联合类型 */
export type AllowedRepoIdentityGitKey =
  (typeof ALLOWED_REPO_IDENTITY_GIT_KEYS)[number];

/** 单仓身份允许的 Git 配置键别名（与 Rust `RepoIdentityGitConfigKey` 命名保持一致） */
export type RepoIdentityGitConfigKey = AllowedRepoIdentityGitKey;

/** 单仓身份允许读写的字段常量 */
export const REPO_IDENTITY_FIELDS = [
  'userName',
  'userEmail',
  'gpgSign',
] as const;

/** 单仓身份字段枚举 */
export type RepoIdentityField = (typeof REPO_IDENTITY_FIELDS)[number];

/** 单仓身份补丁操作类型常量 */
export const REPO_IDENTITY_PATCH_OPS = ['keep', 'set', 'clear'] as const;

/** 单仓身份补丁操作联合类型 */
export type RepoIdentityPatchOp = (typeof REPO_IDENTITY_PATCH_OPS)[number];

/** 单仓身份字段到 Git 配置键的冻结映射 */
export const REPO_IDENTITY_FIELD_TO_GIT_KEY: Readonly<
  Record<RepoIdentityField, AllowedRepoIdentityGitKey>
> = {
  userName: 'user.name',
  userEmail: 'user.email',
  gpgSign: 'commit.gpgSign',
};

/** commit.gpgSign 三态配置常量 */
export const GPG_SIGN_SETTINGS = ['Inherit', 'Enabled', 'Disabled'] as const;

/** commit.gpgSign 三态配置类型 */
export type GpgSignSetting = (typeof GPG_SIGN_SETTINGS)[number];

/** 身份配置值来源常量 */
export const IDENTITY_VALUE_ORIGINS = [
  'Local',
  'Global',
  'System',
  'Inherited',
  'Unset',
] as const;

/** 身份配置值来源类型 */
export type IdentityValueOrigin = (typeof IDENTITY_VALUE_ORIGINS)[number];

/** 单仓字符串身份字段快照 */
export interface RepoIdentityStringField {
  localValue: string | null;
  effectiveValue: string | null;
  origin: IdentityValueOrigin;
}

/** 单仓 GPG 签名字段快照 */
export interface RepoIdentityGpgSignField {
  localSetting: GpgSignSetting;
  effectiveEnabled: boolean | null;
  origin: IdentityValueOrigin;
}

/** 读取单仓身份配置请求 */
export interface RepoIdentityRequest {
  repoId: string;
}

/** 单仓身份配置快照 */
export interface RepoIdentitySnapshot {
  repoId: string;
  gitDirPath: string;
  commonGitDirPath: string;
  sharesGitDir: boolean;
  configVersion: string;
  userName: RepoIdentityStringField;
  userEmail: RepoIdentityStringField;
  gpgSign: RepoIdentityGpgSignField;
}

/** 字符串字段局部变更补丁 */
export type StringFieldPatch =
  | { op: 'keep' }
  | { op: 'set'; value: string }
  | { op: 'clear' };

/** GPG 签名字段局部变更补丁 */
export type GpgSignFieldPatch =
  | { op: 'keep' }
  | { op: 'set'; value: GpgSignSetting }
  | { op: 'clear' };

/** 更新单仓身份配置请求 */
export interface RepoIdentityUpdateRequest {
  repoId: string;
  operationId: string;
  expectedConfigVersion: string;
  expectedCommonGitDirPath: string;
  userName: StringFieldPatch;
  userEmail: StringFieldPatch;
  gpgSign: GpgSignFieldPatch;
}

/** 单仓身份单个字段的写入结果 */
export interface RepoIdentityFieldWriteResult {
  field: RepoIdentityField;
  gitConfigKey: AllowedRepoIdentityGitKey;
  requestedOp: RepoIdentityPatchOp;
  succeeded: boolean;
  error: CommandError | null;
}

/** 更新单仓身份配置响应 */
export interface RepoIdentityUpdateResponse {
  repoId: string;
  operationId: string;
  allSucceeded: boolean;
  results: RepoIdentityFieldWriteResult[];
  snapshot: RepoIdentitySnapshot;
}

const ALLOWED_REPO_IDENTITY_GIT_KEY_SET: ReadonlySet<string> = new Set(
  ALLOWED_REPO_IDENTITY_GIT_KEYS,
);
const REPO_IDENTITY_FIELD_SET: ReadonlySet<string> = new Set(
  REPO_IDENTITY_FIELDS,
);
const REPO_IDENTITY_PATCH_OP_SET: ReadonlySet<string> = new Set(
  REPO_IDENTITY_PATCH_OPS,
);
const GPG_SIGN_SETTING_SET: ReadonlySet<string> = new Set(GPG_SIGN_SETTINGS);
const IDENTITY_VALUE_ORIGIN_SET: ReadonlySet<string> = new Set(
  IDENTITY_VALUE_ORIGINS,
);

const REPO_IDENTITY_UPDATE_REQUEST_ALLOWED_KEYS: ReadonlySet<string> = new Set([
  'repoId',
  'operationId',
  'expectedConfigVersion',
  'expectedCommonGitDirPath',
  'userName',
  'userEmail',
  'gpgSign',
]);
const PATCH_OP_ONLY_ALLOWED_KEYS: ReadonlySet<string> = new Set(['op']);
const PATCH_SET_ALLOWED_KEYS: ReadonlySet<string> = new Set(['op', 'value']);

/** 判定给定键名是否属于单仓身份允许的 3 个 Git 配置键白名单 */
export function isAllowedRepoIdentityGitKey(
  value: unknown,
): value is AllowedRepoIdentityGitKey {
  return typeof value === 'string' && ALLOWED_REPO_IDENTITY_GIT_KEY_SET.has(value);
}

/** 判定给定值是否为合法的单仓身份字段标识 */
export function isRepoIdentityField(
  value: unknown,
): value is RepoIdentityField {
  return typeof value === 'string' && REPO_IDENTITY_FIELD_SET.has(value);
}

/** 判定给定值是否为合法的单仓身份补丁操作类型 */
export function isRepoIdentityPatchOp(
  value: unknown,
): value is RepoIdentityPatchOp {
  return typeof value === 'string' && REPO_IDENTITY_PATCH_OP_SET.has(value);
}

/** 判定给定值是否为合法的 GpgSignSetting */
export function isGpgSignSetting(value: unknown): value is GpgSignSetting {
  return typeof value === 'string' && GPG_SIGN_SETTING_SET.has(value);
}

/** 判定给定值是否为合法的 IdentityValueOrigin */
export function isIdentityValueOrigin(
  value: unknown,
): value is IdentityValueOrigin {
  return typeof value === 'string' && IDENTITY_VALUE_ORIGIN_SET.has(value);
}

function validateStringFieldPatch(
  patch: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (!isPlainObject(patch)) {
    errors.push(`${fieldName} 补丁必须为对象。`);
    return;
  }
  const op: unknown = Reflect.get(patch, 'op');
  if (op === 'keep' || op === 'clear') {
    validateAllowedKeys(
      patch,
      PATCH_OP_ONLY_ALLOWED_KEYS,
      `${fieldName}(op="${op}")`,
      errors,
    );
    return;
  }
  if (op === 'set') {
    validateAllowedKeys(
      patch,
      PATCH_SET_ALLOWED_KEYS,
      `${fieldName}(op="set")`,
      errors,
    );
    const value: unknown = Reflect.get(patch, 'value');
    if (typeof value !== 'string' || value.trim().length === 0) {
      errors.push(`${fieldName}.value 在 op 为 "set" 时必须为非空字符串。`);
      return;
    }
    if (hasControlChar(value)) {
      errors.push(`${fieldName}.value 不得包含 NUL、换行符或控制字符。`);
    }
    return;
  }
  validateAllowedKeys(patch, PATCH_SET_ALLOWED_KEYS, fieldName, errors);
  errors.push(`${fieldName}.op 必须为 "keep"、"set" 或 "clear" 之一。`);
}

function validateGpgSignFieldPatch(
  patch: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (!isPlainObject(patch)) {
    errors.push(`${fieldName} 补丁必须为对象。`);
    return;
  }
  const op: unknown = Reflect.get(patch, 'op');
  if (op === 'keep' || op === 'clear') {
    validateAllowedKeys(
      patch,
      PATCH_OP_ONLY_ALLOWED_KEYS,
      `${fieldName}(op="${op}")`,
      errors,
    );
    return;
  }
  if (op === 'set') {
    validateAllowedKeys(
      patch,
      PATCH_SET_ALLOWED_KEYS,
      `${fieldName}(op="set")`,
      errors,
    );
    const value: unknown = Reflect.get(patch, 'value');
    if (!isGpgSignSetting(value)) {
      errors.push(
        `${fieldName}.value 在 op 为 "set" 时必须为 ${GPG_SIGN_SETTINGS.join(' / ')} 之一。`,
      );
    }
    return;
  }
  validateAllowedKeys(patch, PATCH_SET_ALLOWED_KEYS, fieldName, errors);
  errors.push(`${fieldName}.op 必须为 "keep"、"set" 或 "clear" 之一。`);
}

/**
 * 校验单仓身份更新请求契约（P1-05 严格白名单）：
 * - 对顶层请求与 3 个补丁对象均执行精确白名单键集合校验，拒绝 `userSigningKey` 等未知键及 `keep`/`clear` 多余 `value`；
 * - 校验必填字符串字段非空且无控制字符；
 * - 校验 userName / userEmail 补丁 op 合法且 set 值非空无控制字符，gpgSign set 值为合法三态枚举。
 */
export function validateRepoIdentityUpdateRequest(
  request: RepoIdentityUpdateRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['RepoIdentityUpdateRequest 必须为普通对象。'] };
  }

  validateAllowedKeys(
    request,
    REPO_IDENTITY_UPDATE_REQUEST_ALLOWED_KEYS,
    'RepoIdentityUpdateRequest',
    errors,
  );

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateRequiredNonEmptyField(
    request.expectedConfigVersion,
    'expectedConfigVersion',
    errors,
  );
  validateRequiredNonEmptyField(
    request.expectedCommonGitDirPath,
    'expectedCommonGitDirPath',
    errors,
  );

  validateStringFieldPatch(request.userName, 'userName', errors);
  validateStringFieldPatch(request.userEmail, 'userEmail', errors);
  validateGpgSignFieldPatch(request.gpgSign, 'gpgSign', errors);

  return { ok: errors.length === 0, errors };
}
