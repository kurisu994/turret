// 常规设置字段校验与基础文本约束

import {
  DEFAULT_AI_KEYCHAIN_ACCOUNT,
  type GeneralSettingsField,
  type GeneralSettingsState,
  type GeneralValidationErrors,
  type ValidationResult,
} from './types';

/** 钥匙串账号名最大 UTF-8 字节长度（与后端 keychain.rs 对齐） */
const MAX_KEYCHAIN_ACCOUNT_BYTES = 256;

/** 检查单行字符串是否包含控制字符（含 ASCII C0、DEL 与 C1 控制字符，与后端 char::is_control 对齐） */
export function hasControlCharacters(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) {
      return true;
    }
  }
  return false;
}

/** 检查多行文本是否包含除常规换行/制表符以外的非法控制字符（如 NUL、DEL、C1 控制字符） */
export function hasDisallowedMultilineControlChars(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code === 0x09 || code === 0x0a || code === 0x0d) {
      continue;
    }
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) {
      return true;
    }
  }
  return false;
}

/** 规范化系统钥匙串账号名：去首尾空白并转小写，异常时安全回退默认账号 */
export function normalizeKeychainAccount(rawAccount?: string): string {
  if (typeof rawAccount !== 'string') {
    return DEFAULT_AI_KEYCHAIN_ACCOUNT;
  }
  const trimmed = rawAccount.trim();
  if (trimmed.length === 0 || hasControlCharacters(trimmed)) {
    return DEFAULT_AI_KEYCHAIN_ACCOUNT;
  }
  const byteLength = new TextEncoder().encode(trimmed).length;
  if (byteLength > MAX_KEYCHAIN_ACCOUNT_BYTES) {
    return DEFAULT_AI_KEYCHAIN_ACCOUNT;
  }
  return trimmed.toLowerCase();
}

/** 严格解析整数输入框值：拒绝空串、小数与非法字符，避免 Number('') === 0 误判 */
export function parseStrictIntegerInput(raw: string | number): number {
  if (typeof raw === 'number') {
    return raw;
  }
  const trimmed = raw.trim();
  if (trimmed.length === 0 || !/^-?\d+$/.test(trimmed)) {
    return Number.NaN;
  }
  return Number.parseInt(trimmed, 10);
}

/** 校验 Git 可执行路径：允许空串自动探测与包含空格的合法路径，禁止控制字符与 NUL */
export function validateGitPath(rawPath: string): string | null {
  if (typeof rawPath !== 'string') {
    return 'Git 路径必须为文本字符串';
  }
  if (hasControlCharacters(rawPath)) {
    return 'Git 路径不能包含控制字符或 NUL 字符';
  }
  return null;
}

/** 校验外部工具路径/命令：允许空串与带空格路径/参数，禁止控制字符与 NUL */
export function validateExternalToolPath(rawValue: string, label: string): string | null {
  if (typeof rawValue !== 'string') {
    return `${label}必须为文本字符串`;
  }
  if (hasControlCharacters(rawValue)) {
    return `${label}不能包含控制字符或 NUL 字符`;
  }
  return null;
}

/** 校验完整常规设置对象 */
export function validateGeneralSettings(
  input: GeneralSettingsState,
): ValidationResult<GeneralSettingsField> {
  const errors: GeneralValidationErrors = {};

  const gitPathError = validateGitPath(input.gitPath);
  if (gitPathError !== null) {
    errors.gitPath = gitPathError;
  }

  const editorError = validateExternalToolPath(input.externalEditor, '外部编辑器路径');
  if (editorError !== null) {
    errors.externalEditor = editorError;
  }

  const diffToolError = validateExternalToolPath(
    input.externalDiffTool,
    '外部 Diff 工具路径',
  );
  if (diffToolError !== null) {
    errors.externalDiffTool = diffToolError;
  }

  return {
    valid: Object.keys(errors).length === 0,
    errors,
  };
}

const STRICT_IPV4_LOOPBACK_RE =
  /^127\.(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$/;

/** 判断字符串是否为 1..=65535 的合法端口数字串 */
export function isValidPortString(portStr: string): boolean {
  if (portStr.length === 0 || !/^\d+$/.test(portStr)) {
    return false;
  }
  const port = Number(portStr);
  return Number.isInteger(port) && port >= 1 && port <= 65535;
}

/** 判定主机是否为允许明文 http:// 的本地回环地址（localhost / 127.0.0.0/8 / [::1]） */
export function isLoopbackHostname(
  rawHost: string,
  parsedHostname: string,
  isBracketedIpv6: boolean,
): boolean {
  if (isBracketedIpv6) {
    return parsedHostname === '[::1]';
  }
  const lowerRaw = rawHost.toLowerCase();
  if (lowerRaw === 'localhost' && parsedHostname === 'localhost') {
    return true;
  }
  if (STRICT_IPV4_LOOPBACK_RE.test(rawHost) && parsedHostname === rawHost) {
    return true;
  }
  return false;
}
