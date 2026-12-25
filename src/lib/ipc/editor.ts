// 冲突文件外部编辑器打开 IPC 契约类型与严格输入/输出校验（严禁对 path 做 .trim()，完整对齐 gitraw: 编码契约）

import type { CommandError } from './errors';
import {
  hasControlChar,
  isPlainObject,
  validateAllowedKeys,
  validateRequiredNonEmptyField,
  type M11ValidationResult,
} from './validation';

/** 使用系统外部编辑器打开仓库工作区文件的请求 DTO */
export interface OpenInEditorRequest {
  /** 已打开仓库唯一标识（必填非空） */
  repoId: string;
  /** 仓库工作区相对路径（支持原样 UTF-8 及全仓统一的 gitraw:/gitraw:lit: 编码，严禁自动裁剪） */
  path: string;
}

/** 使用系统外部编辑器打开仓库工作区文件的响应 DTO */
export interface OpenInEditorResult {
  /** 已打开仓库唯一标识 */
  repoId: string;
  /** 请求打开的仓库工作区相对路径 */
  path: string;
  /** 是否已成功向系统外部编辑器发起打开请求 */
  opened: boolean;
}

const OPEN_IN_EDITOR_REQUEST_KEYS: ReadonlySet<string> = new Set([
  'repoId',
  'path',
]);
const OPEN_IN_EDITOR_RESULT_KEYS: ReadonlySet<string> = new Set([
  'repoId',
  'path',
  'opened',
]);

const RAW_PATH_HEX_PREFIX = 'gitraw:';
const RAW_PATH_LIT_PREFIX = 'gitraw:lit:';
const UTF8_ENCODER = new TextEncoder();
const UTF8_FATAL_DECODER = new TextDecoder('utf-8', { fatal: true });

/** 将十六进制字符转换为 0..15 数值，非法字符返回 -1 */
function decodeHexNibble(code: number): number {
  if (code >= 0x30 && code <= 0x39) {
    return code - 0x30;
  }
  if (code >= 0x61 && code <= 0x66) {
    return code - 0x61 + 10;
  }
  if (code >= 0x41 && code <= 0x46) {
    return code - 0x41 + 10;
  }
  return -1;
}

/** 按全仓统一的 `encode_repo_path_bytes` / `decode_repo_path_bytes` 契约将 wire path 解码为原始字节 */
function decodeRepoPathBytes(
  encoded: string,
): { ok: true; bytes: Uint8Array } | { ok: false; error: string } {
  if (encoded.startsWith(RAW_PATH_LIT_PREFIX)) {
    const literal = encoded.slice(RAW_PATH_LIT_PREFIX.length);
    if (literal.length === 0) {
      return { ok: false, error: 'path 的 gitraw:lit: 字面转义内容不能为空。' };
    }
    return { ok: true, bytes: UTF8_ENCODER.encode(literal) };
  }

  if (encoded.startsWith(RAW_PATH_HEX_PREFIX)) {
    const hex = encoded.slice(RAW_PATH_HEX_PREFIX.length);
    if (hex.length === 0 || hex.length % 2 !== 0) {
      return {
        ok: false,
        error: 'path 的 gitraw: 十六进制编码长度无效。',
      };
    }
    const bytes = new Uint8Array(hex.length / 2);
    for (let i = 0; i < hex.length; i += 2) {
      const hi = decodeHexNibble(hex.charCodeAt(i));
      const lo = decodeHexNibble(hex.charCodeAt(i + 1));
      if (hi < 0 || lo < 0) {
        return {
          ok: false,
          error: 'path 的 gitraw: 十六进制编码包含非法字符。',
        };
      }
      bytes[i / 2] = (hi << 4) | lo;
    }
    return { ok: true, bytes };
  }

  return { ok: true, bytes: UTF8_ENCODER.encode(encoded) };
}

/** 判断字节数组是否按 ASCII 大小写无关等于 `.git` 或 Windows 8.3 短名 `GIT~<digits>` */
function isDotGitAsciiToken(token: string): boolean {
  const lower = token.toLowerCase();
  if (lower === '.git') {
    return true;
  }
  if (lower.startsWith('git~') && lower.length >= 5) {
    const suffix = lower.slice(4);
    return /^[0-9]+$/.test(suffix);
  }
  return false;
}

/** 去除 HFS+/APFS 路径比较默认忽略的不可见 Unicode 码点 */
function stripHfsIgnorableChars(text: string): string {
  return text.replace(/[\u200C-\u200F\u202A-\u202E\u206A-\u206F\uFEFF]/g, '');
}

/** 判断单个原始字节路径段是否命中 `.git` 元数据目录/指针名（不区分大小写，防御尾部点/空白、NTFS 流、HFS+ 隐形字符与 `GIT~1` 短名） */
function isDotGitSegmentBytes(segment: Uint8Array): boolean {
  let end = segment.length;
  while (end > 0 && (segment[end - 1] === 0x2e || segment[end - 1] === 0x20)) {
    end -= 1;
  }
  const trimmedAscii = String.fromCharCode(...segment.subarray(0, end));
  if (isDotGitAsciiToken(trimmedAscii)) {
    return true;
  }

  try {
    const utf8 = UTF8_FATAL_DECODER.decode(segment);
    const cleaned = stripHfsIgnorableChars(utf8).replace(/[. ]+$/, '');
    if (isDotGitAsciiToken(cleaned)) {
      return true;
    }
    const colonIdx = cleaned.indexOf(':');
    if (colonIdx >= 0) {
      const beforeColon = cleaned.slice(0, colonIdx).replace(/[. ]+$/, '');
      if (isDotGitAsciiToken(beforeColon)) {
        return true;
      }
    }
  } catch {
    const colonIdx = trimmedAscii.indexOf(':');
    if (colonIdx >= 0) {
      const beforeColon = trimmedAscii.slice(0, colonIdx).replace(/[. ]+$/, '');
      if (isDotGitAsciiToken(beforeColon)) {
        return true;
      }
    }
  }

  return false;
}

/** 判断字节序列是否严格等于 ASCII `.` 或 `..` */
function isDotOrParentBytes(segment: Uint8Array): boolean {
  return (
    (segment.length === 1 && segment[0] === 0x2e) ||
    (segment.length === 2 && segment[0] === 0x2e && segment[1] === 0x2e)
  );
}

/** 按给定分隔字节集合切分原始字节数组 */
function splitBytes(
  bytes: Uint8Array,
  isSeparator: (byte: number) => boolean,
): Uint8Array[] {
  const parts: Uint8Array[] = [];
  let start = 0;
  for (let i = 0; i < bytes.length; i += 1) {
    if (isSeparator(bytes[i])) {
      parts.push(bytes.subarray(start, i));
      start = i + 1;
    }
  }
  parts.push(bytes.subarray(start));
  return parts;
}

function isAsciiAlpha(byte: number): boolean {
  return (byte >= 0x41 && byte <= 0x5a) || (byte >= 0x61 && byte <= 0x7a);
}

/** 校验 OpenInEditorRequest（严格禁止对 path 做 .trim()，支持 gitraw: 编码与 POSIX 字面反斜杠文件名，拒绝穿越、绝对路径、控制字符与 .git 路径） */
export function validateOpenInEditorRequest(
  request: unknown,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['OpenInEditorRequest 必须为普通对象。'] };
  }
  validateAllowedKeys(
    request,
    OPEN_IN_EDITOR_REQUEST_KEYS,
    'OpenInEditorRequest',
    errors,
  );
  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);

  const rawPath = request.path;
  if (typeof rawPath !== 'string' || rawPath.length === 0) {
    errors.push('path 必须为非空相对路径字符串。');
    return { ok: errors.length === 0, errors };
  }
  if (rawPath.includes('\0') || hasControlChar(rawPath)) {
    errors.push('path 不得包含 NUL 或控制字符。');
    return { ok: errors.length === 0, errors };
  }

  const decoded = decodeRepoPathBytes(rawPath);
  if (!decoded.ok) {
    errors.push(decoded.error);
    return { ok: errors.length === 0, errors };
  }
  const rawBytes = decoded.bytes;
  if (rawBytes.length === 0) {
    errors.push('解码后的 path 不能为空。');
    return { ok: errors.length === 0, errors };
  }
  for (const byte of rawBytes) {
    if (byte === 0x00 || byte < 0x20 || byte === 0x7f) {
      errors.push('path 不得包含 NUL 或 ASCII 控制字符。');
      return { ok: errors.length === 0, errors };
    }
  }
  try {
    const decodedUtf8 = UTF8_FATAL_DECODER.decode(rawBytes);
    if (hasControlChar(decodedUtf8)) {
      errors.push('path 不得包含非法 Unicode 控制字符。');
      return { ok: errors.length === 0, errors };
    }
  } catch {
    // 非 UTF-8 原始字节路径经 gitraw:<hex> 编码后在 POSIX 平台合法，由后端进一步按平台规则解析
  }

  if (rawBytes[0] === 0x2f || rawBytes[0] === 0x5c) {
    errors.push('path 必须为仓库工作区相对路径，禁止绝对路径或 UNC 路径。');
  }
  if (rawBytes.length >= 2 && isAsciiAlpha(rawBytes[0]) && rawBytes[1] === 0x3a) {
    errors.push('path 禁止包含 Windows 盘符前缀。');
  }

  // 仅按 `/` 拒绝空路径段、`.`、`..` 与 `.git` 变体
  const slashSegments = splitBytes(rawBytes, (b) => b === 0x2f);
  for (const segment of slashSegments) {
    if (segment.length === 0) {
      errors.push('path 不得包含空路径段或重复/尾部斜杠。');
      break;
    }
    if (isDotOrParentBytes(segment)) {
      errors.push('path 禁止包含 "." 或 ".." 目录穿越段。');
      break;
    }
    if (isDotGitSegmentBytes(segment)) {
      errors.push('path 禁止指向 .git 内部元数据目录。');
      break;
    }
  }

  // 跨平台防御 `\` 分隔下的 `.` / `..` 穿越与 `.git` 段访问（不拒绝 `\` 产生的空段以保留 POSIX 合法含反斜杠文件名）
  const crossPlatformSegments = splitBytes(
    rawBytes,
    (b) => b === 0x2f || b === 0x5c,
  );
  for (const segment of crossPlatformSegments) {
    if (isDotOrParentBytes(segment)) {
      if (!errors.includes('path 禁止包含 "." 或 ".." 目录穿越段。')) {
        errors.push('path 禁止包含 "." 或 ".." 目录穿越段。');
      }
      break;
    }
    if (isDotGitSegmentBytes(segment)) {
      if (!errors.includes('path 禁止指向 .git 内部元数据目录。')) {
        errors.push('path 禁止指向 .git 内部元数据目录。');
      }
      break;
    }
  }

  return { ok: errors.length === 0, errors };
}

/** 严格校验并解析后端返回的 OpenInEditorResult（零不安全强转，不裁剪 path） */
export function parseOpenInEditorResult(
  raw: unknown,
  expected?: OpenInEditorRequest,
): OpenInEditorResult {
  const buildMalformedError = (reason: string): CommandError => ({
    code: 'SerializationError',
    message: `外部编辑器打开响应格式无效：${reason}`,
    retryable: false,
    details: { command: 'repo_open_in_editor', reason },
  });

  if (!isPlainObject(raw)) {
    throw buildMalformedError('响应必须为普通对象。');
  }
  const keyErrors: string[] = [];
  validateAllowedKeys(
    raw,
    OPEN_IN_EDITOR_RESULT_KEYS,
    'OpenInEditorResult',
    keyErrors,
  );
  if (keyErrors.length > 0) {
    throw buildMalformedError(keyErrors.join('；'));
  }

  const repoId = raw.repoId;
  const path = raw.path;
  const opened = raw.opened;

  if (
    typeof repoId !== 'string' ||
    repoId.trim().length === 0 ||
    hasControlChar(repoId)
  ) {
    throw buildMalformedError('响应 repoId 必须为非空合法字符串。');
  }
  if (typeof path !== 'string' || path.length === 0 || hasControlChar(path)) {
    throw buildMalformedError('响应 path 必须为非空合法路径字符串。');
  }
  if (typeof opened !== 'boolean') {
    throw buildMalformedError('响应 opened 必须为布尔值。');
  }
  if (expected !== undefined) {
    if (repoId !== expected.repoId || path !== expected.path) {
      throw buildMalformedError('响应仓库或文件路径与请求不一致。');
    }
  }

  return { repoId, path, opened };
}
