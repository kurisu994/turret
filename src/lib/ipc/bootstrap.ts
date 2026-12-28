// 应用冷启动引导响应（app_bootstrap）生产运行时校验与解析：
// 与 Rust `ipc/contract.rs::AppBootstrapResponse` 严格对齐：
// - `isolatedMode` 缺省允许（向后兼容旧版响应，输出不包含该字段）；
// - `isolatedMode` 显式出现时必须为布尔值，显式 `null`、字符串、数字、对象或数组一律拒绝并抛出 SerializationError。

import type { CommandError } from './errors';
import type { DiffThresholds } from './diff';
import type { LayoutSnapshot, PlatformTarget, WindowKind } from './models';
import type { AppBootstrapResponse } from './protocol';
import { isPlainObject, isSafeNonNegativeInt } from './validation';

const VALID_PLATFORMS: ReadonlySet<string> = new Set([
  'macos',
  'windows',
  'linux',
]);

const VALID_WINDOW_KINDS: ReadonlySet<string> = new Set([
  'main',
  'bookmarks',
]);

function createBootstrapSerializationError(
  reason: string,
  field?: string,
): CommandError {
  return {
    code: 'SerializationError',
    message: `app_bootstrap 响应契约校验失败：${reason}`,
    retryable: false,
    details: {
      command: 'app_bootstrap',
      ...(field !== undefined ? { field } : {}),
    },
  };
}

function parseRequiredNonEmptyString(
  obj: Record<string, unknown>,
  field: string,
): string {
  const value = obj[field];
  if (typeof value !== 'string' || value.trim().length === 0) {
    throw createBootstrapSerializationError(
      `${field} 必须为非空字符串`,
      field,
    );
  }
  return value;
}

function parseFiniteNumber(
  obj: Record<string, unknown>,
  field: string,
  prefix: string,
): number {
  const value = obj[field];
  if (typeof value !== 'number' || !Number.isFinite(value)) {
    throw createBootstrapSerializationError(
      `${prefix}.${field} 必须为有限数字`,
      `${prefix}.${field}`,
    );
  }
  return value;
}

function parseOptionalNonNegativeInt(
  obj: Record<string, unknown>,
  field: string,
  prefix: string,
): number | undefined {
  if (!Object.prototype.hasOwnProperty.call(obj, field) || obj[field] === undefined) {
    return undefined;
  }
  const value = obj[field];
  if (!isSafeNonNegativeInt(value)) {
    throw createBootstrapSerializationError(
      `${prefix}.${field} 必须为非负安全整数`,
      `${prefix}.${field}`,
    );
  }
  return value;
}

function parseOptionalNonEmptyString(
  obj: Record<string, unknown>,
  field: string,
  prefix: string,
): string | undefined {
  if (!Object.prototype.hasOwnProperty.call(obj, field) || obj[field] === undefined) {
    return undefined;
  }
  const value = obj[field];
  if (typeof value !== 'string' || value.trim().length === 0) {
    throw createBootstrapSerializationError(
      `${prefix}.${field} 必须为非空字符串`,
      `${prefix}.${field}`,
    );
  }
  return value;
}

function parsePositiveInt(
  obj: Record<string, unknown>,
  field: string,
  prefix: string,
): number {
  const value = obj[field];
  if (!isSafeNonNegativeInt(value) || value < 1) {
    throw createBootstrapSerializationError(
      `${prefix}.${field} 必须为正安全整数`,
      `${prefix}.${field}`,
    );
  }
  return value;
}

function parseLayoutSnapshot(raw: unknown): LayoutSnapshot {
  if (!isPlainObject(raw)) {
    throw createBootstrapSerializationError(
      'defaultLayout 必须为对象',
      'defaultLayout',
    );
  }
  const windowKind = raw.windowKind;
  if (typeof windowKind !== 'string' || !VALID_WINDOW_KINDS.has(windowKind)) {
    throw createBootstrapSerializationError(
      'defaultLayout.windowKind 非法',
      'defaultLayout.windowKind',
    );
  }
  const repoId = raw.repoId;
  if (repoId !== null && typeof repoId !== 'string') {
    throw createBootstrapSerializationError(
      'defaultLayout.repoId 必须为字符串或 null',
      'defaultLayout.repoId',
    );
  }
  const displayId = raw.displayId;
  if (displayId !== null && typeof displayId !== 'string') {
    throw createBootstrapSerializationError(
      'defaultLayout.displayId 必须为字符串或 null',
      'defaultLayout.displayId',
    );
  }
  const sidebarRatio = parseFiniteNumber(raw, 'sidebarRatio', 'defaultLayout');
  const middleRatio = parseFiniteNumber(raw, 'middleRatio', 'defaultLayout');
  const rightRatio = parseFiniteNumber(raw, 'rightRatio', 'defaultLayout');
  const workingCopyComposerRatio = parseFiniteNumber(
    raw,
    'workingCopyComposerRatio',
    'defaultLayout',
  );
  if (workingCopyComposerRatio <= 0 || workingCopyComposerRatio >= 1) {
    throw createBootstrapSerializationError(
      'defaultLayout.workingCopyComposerRatio 必须在 (0, 1) 区间内',
      'defaultLayout.workingCopyComposerRatio',
    );
  }

  const writeSequence = parseOptionalNonNegativeInt(
    raw,
    'writeSequence',
    'defaultLayout',
  );
  const writerId = parseOptionalNonEmptyString(raw, 'writerId', 'defaultLayout');
  const writeEpoch = parseOptionalNonNegativeInt(
    raw,
    'writeEpoch',
    'defaultLayout',
  );
  const expectedBaseWriterId = parseOptionalNonEmptyString(
    raw,
    'expectedBaseWriterId',
    'defaultLayout',
  );
  const expectedBaseEpoch = parseOptionalNonNegativeInt(
    raw,
    'expectedBaseEpoch',
    'defaultLayout',
  );
  const expectedBaseSequence = parseOptionalNonNegativeInt(
    raw,
    'expectedBaseSequence',
    'defaultLayout',
  );

  return {
    version: parsePositiveInt(raw, 'version', 'defaultLayout'),
    repoId,
    windowKind: windowKind as WindowKind,
    displayId,
    x: parseFiniteNumber(raw, 'x', 'defaultLayout'),
    y: parseFiniteNumber(raw, 'y', 'defaultLayout'),
    width: parsePositiveInt(raw, 'width', 'defaultLayout'),
    height: parsePositiveInt(raw, 'height', 'defaultLayout'),
    sidebarWidth: parsePositiveInt(raw, 'sidebarWidth', 'defaultLayout'),
    rightPanelWidth: parsePositiveInt(raw, 'rightPanelWidth', 'defaultLayout'),
    sidebarRatio,
    middleRatio,
    rightRatio,
    workingCopyComposerRatio,
    ...(writeSequence !== undefined ? { writeSequence } : {}),
    ...(writerId !== undefined ? { writerId } : {}),
    ...(writeEpoch !== undefined ? { writeEpoch } : {}),
    ...(expectedBaseWriterId !== undefined ? { expectedBaseWriterId } : {}),
    ...(expectedBaseEpoch !== undefined ? { expectedBaseEpoch } : {}),
    ...(expectedBaseSequence !== undefined ? { expectedBaseSequence } : {}),
  };
}

function parseDiffThresholds(raw: unknown): DiffThresholds {
  if (!isPlainObject(raw)) {
    throw createBootstrapSerializationError(
      'diffThresholds 必须为对象',
      'diffThresholds',
    );
  }
  return {
    maxDiffLines: parsePositiveInt(raw, 'maxDiffLines', 'diffThresholds'),
    maxDiffBytes: parsePositiveInt(raw, 'maxDiffBytes', 'diffThresholds'),
    maxDiffLineChars: parsePositiveInt(raw, 'maxDiffLineChars', 'diffThresholds'),
    diffChunkMaxLines: parsePositiveInt(raw, 'diffChunkMaxLines', 'diffThresholds'),
    diffChunkMaxBytes: parsePositiveInt(raw, 'diffChunkMaxBytes', 'diffThresholds'),
  };
}

/** 生产入口校验并解析 `app_bootstrap` 返回载荷（缺省 `isolatedMode` 向后兼容，出现时严格必须为布尔值） */
export function parseAppBootstrapResponse(raw: unknown): AppBootstrapResponse {
  if (!isPlainObject(raw)) {
    throw createBootstrapSerializationError('响应体必须为 JSON 对象');
  }

  const appName = parseRequiredNonEmptyString(raw, 'appName');
  const appVersion = parseRequiredNonEmptyString(raw, 'appVersion');
  const platform = raw.platform;
  if (typeof platform !== 'string' || !VALID_PLATFORMS.has(platform)) {
    throw createBootstrapSerializationError(
      'platform 必须为 macos / windows / linux 之一',
      'platform',
    );
  }
  const arch = parseRequiredNonEmptyString(raw, 'arch');
  const appDataDir = parseRequiredNonEmptyString(raw, 'appDataDir');
  const defaultLayout = parseLayoutSnapshot(raw.defaultLayout);
  const diffThresholds = parseDiffThresholds(raw.diffThresholds);

  if (typeof raw.gitAvailable !== 'boolean') {
    throw createBootstrapSerializationError(
      'gitAvailable 必须为布尔值',
      'gitAvailable',
    );
  }
  const gitVersion = raw.gitVersion;
  if (gitVersion !== null && typeof gitVersion !== 'string') {
    throw createBootstrapSerializationError(
      'gitVersion 必须为字符串或 null',
      'gitVersion',
    );
  }

  let isolatedMode: boolean | undefined;
  if (Object.prototype.hasOwnProperty.call(raw, 'isolatedMode') && raw.isolatedMode !== undefined) {
    if (typeof raw.isolatedMode !== 'boolean') {
      throw createBootstrapSerializationError(
        'isolatedMode 若存在则必须为布尔值（禁止 null、字符串、数字或对象）',
        'isolatedMode',
      );
    }
    isolatedMode = raw.isolatedMode;
  }

  return {
    appName,
    appVersion,
    platform: platform as PlatformTarget,
    arch,
    appDataDir,
    defaultLayout,
    diffThresholds,
    gitAvailable: raw.gitAvailable,
    gitVersion,
    ...(isolatedMode !== undefined ? { isolatedMode } : {}),
  };
}
