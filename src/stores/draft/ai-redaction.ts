// AI 错误消息与嵌套错误详情的确定性脱敏

import { normalizeCommandError } from '$lib/ipc';
import { redactSecretFromMessage } from '$stores/settings.svelte';
import type { AppError } from './types';

const URL_USERINFO_TERMINATORS: ReadonlySet<string> = new Set([
  '/',
  '?',
  '#',
  '"',
  "'",
  '<',
  '>',
  ' ',
  '\t',
  '\r',
  '\n',
]);

const EXACT_SENSITIVE_KEY_NAMES: ReadonlySet<string> = new Set([
  'authorization',
  'proxy_authorization',
  'api_key',
  'apikey',
  'x_api_key',
  'x_auth_token',
  'x_access_token',
  'x_secret_key',
  'x_token',
  'x_key',
  'auth_token',
  'access_token',
  'accesstoken',
  'refresh_token',
  'refreshtoken',
  'id_token',
  'private_token',
  'csrf_token',
  'session_token',
  'client_secret',
  'clientsecret',
  'private_key',
  'privatekey',
  'secret_key',
  'secretkey',
  'signing_key',
  'encryption_key',
  'raw_key',
  'rawkey',
  'password',
  'passwd',
  'pwd',
  'secret',
  'token',
  'credential',
  'credentials',
  'bearer',
  'cookie',
  'set_cookie',
]);

const SENSITIVE_KEY_SUFFIXES: readonly string[] = [
  '_api_key',
  '_apikey',
  '_auth_token',
  '_access_token',
  '_refresh_token',
  '_private_token',
  '_session_token',
  '_id_token',
  '_csrf_token',
  '_token',
  '_secret',
  '_secret_key',
  '_access_key',
  '_private_key',
  '_signing_key',
  '_encryption_key',
  '_auth_key',
  '_password',
  '_passwd',
  '_authorization',
  '_credential',
  '_credentials',
];

const SENSITIVE_KEY_SEGMENTS: ReadonlySet<string> = new Set([
  'secret',
  'password',
  'passwd',
  'apikey',
  'authorization',
  'credential',
  'credentials',
]);

const AUTH_HEADER_MULTI_PARAM_SCHEMES: ReadonlySet<string> = new Set([
  'digest',
  'aws4-hmac-sha256',
]);

const STANDALONE_AUTH_SCHEME_RE =
  /(^|[^A-Za-z0-9_-])(Bearer|Basic)([ \t]+)([^\s"',;}\])]+)/gi;

const STANDALONE_TOKEN_PREFIX_RE =
  /(^|[^A-Za-z0-9])(?:sk-[A-Za-z0-9_-]{4,}|(?:github_pat_|ghp_|gho_|ghu_|ghs_|ghr_|glpat-|gldt-|glrt-|xox[bpoas]-)[A-Za-z0-9_-]{6,}|AIza[0-9A-Za-z_-]{20,}|AKIA[0-9A-Z]{16}|eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{6,})/g;

function normalizeKeyForSensitivityCheck(rawKey: string): string {
  return rawKey
    .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
    .replace(/-/g, '_')
    .toLowerCase();
}

/** 判断环境变量名、HTTP Header 名或错误详情属性名是否属于敏感凭据键（支持任意下划线/连字符前缀） */
function isSensitiveFieldKey(rawKey: string): boolean {
  const normalized = normalizeKeyForSensitivityCheck(rawKey);
  if (normalized.length === 0) {
    return false;
  }
  if (EXACT_SENSITIVE_KEY_NAMES.has(normalized)) {
    return true;
  }
  for (const suffix of SENSITIVE_KEY_SUFFIXES) {
    if (normalized.endsWith(suffix)) {
      return true;
    }
  }
  const segments = normalized.split('_').filter((part) => part.length > 0);
  for (let i = 0; i < segments.length; i += 1) {
    const seg = segments[i];
    if (SENSITIVE_KEY_SEGMENTS.has(seg)) {
      return true;
    }
    const next = segments[i + 1];
    if (
      next !== undefined &&
      ((seg === 'api' && next === 'key') ||
        (seg === 'private' && next === 'key') ||
        (seg === 'access' && next === 'key') ||
        (seg === 'auth' && (next === 'key' || next === 'token')) ||
        ((seg === 'access' || seg === 'refresh' || seg === 'bearer') &&
          next === 'token'))
    ) {
      return true;
    }
  }
  return false;
}

/** 确定性扫描并脱敏 URL authority 内嵌凭据（兼容密码中含 `@` 的场景） */
function redactUrlCredentialsInText(input: string): string {
  let out = '';
  let cursor = 0;

  while (cursor < input.length) {
    const schemeIdx = input.indexOf('://', cursor);
    if (schemeIdx === -1) {
      out += input.slice(cursor);
      break;
    }

    const schemeEnd = schemeIdx + 3;
    out += input.slice(cursor, schemeEnd);

    let authorityEnd = schemeEnd;
    while (
      authorityEnd < input.length &&
      !URL_USERINFO_TERMINATORS.has(input[authorityEnd])
    ) {
      authorityEnd += 1;
    }

    const authority = input.slice(schemeEnd, authorityEnd);
    const lastAtRel = authority.lastIndexOf('@');
    if (lastAtRel >= 0) {
      const userinfo = authority.slice(0, lastAtRel);
      if (userinfo.includes(':')) {
        out += '***:***@';
      } else if (userinfo.length > 0) {
        out += '***@';
      } else {
        out += '@';
      }
      cursor = schemeEnd + lastAtRel + 1;
    } else {
      cursor = schemeEnd;
    }
  }

  return out;
}

function isKeyIdentChar(ch: string): boolean {
  return /[A-Za-z0-9_-]/.test(ch);
}

function isUnquotedSecretDelimiter(ch: string): boolean {
  return (
    ch === ' ' ||
    ch === '\t' ||
    ch === '\r' ||
    ch === '\n' ||
    ch === '&' ||
    ch === ';' ||
    ch === ',' ||
    ch === '}' ||
    ch === ']' ||
    ch === ')' ||
    ch === '"' ||
    ch === "'"
  );
}

function matchSensitiveKeyTokenAt(
  input: string,
  idx: number,
): { rawKey: string; normalizedKey: string; afterKey: number } | null {
  // 1. 转义引号键，例如 \"OPENAI_API_KEY\" 或 \"x-api-key\"
  if (input.startsWith('\\"', idx)) {
    let end = idx + 2;
    while (end < input.length && isKeyIdentChar(input[end])) {
      end += 1;
    }
    if (end > idx + 2 && input.startsWith('\\"', end)) {
      const rawKey = input.slice(idx + 2, end);
      if (isSensitiveFieldKey(rawKey)) {
        return {
          rawKey,
          normalizedKey: normalizeKeyForSensitivityCheck(rawKey),
          afterKey: end + 2,
        };
      }
    }
    return null;
  }

  // 2. 标准单/双引号键，例如 "apiKey" 或 'X-Auth-Token'
  const ch = input[idx];
  if ((ch === '"' || ch === "'") && (idx === 0 || input[idx - 1] !== '\\')) {
    let end = idx + 1;
    while (end < input.length && isKeyIdentChar(input[end])) {
      end += 1;
    }
    if (end > idx + 1 && end < input.length && input[end] === ch) {
      const rawKey = input.slice(idx + 1, end);
      if (isSensitiveFieldKey(rawKey)) {
        return {
          rawKey,
          normalizedKey: normalizeKeyForSensitivityCheck(rawKey),
          afterKey: end + 1,
        };
      }
    }
    return null;
  }

  // 3. 无引号完整标识符（要求前后都不是标识符字符，彻底避免下划线边界漏匹配与普通词误伤）
  if (
    /[A-Za-z]/.test(ch) &&
    (idx === 0 || !isKeyIdentChar(input[idx - 1]))
  ) {
    let end = idx + 1;
    while (end < input.length && isKeyIdentChar(input[end])) {
      end += 1;
    }
    const rawKey = input.slice(idx, end);
    if (isSensitiveFieldKey(rawKey)) {
      return {
        rawKey,
        normalizedKey: normalizeKeyForSensitivityCheck(rawKey),
        afterKey: end,
      };
    }
  }

  return null;
}

/** 扫描并脱敏环境变量、HTTP 认证头（含自定义认证头）与 JSON 凭据键值对 */
function redactSensitiveKeyValues(input: string): string {
  let out = '';
  let idx = 0;

  while (idx < input.length) {
    const matched = matchSensitiveKeyTokenAt(input, idx);
    if (matched !== null) {
      let sepIdx = matched.afterKey;
      while (sepIdx < input.length && (input[sepIdx] === ' ' || input[sepIdx] === '\t')) {
        sepIdx += 1;
      }

      if (sepIdx < input.length && (input[sepIdx] === '=' || input[sepIdx] === ':')) {
        let valStart = sepIdx + 1;
        while (
          valStart < input.length &&
          (input[valStart] === ' ' || input[valStart] === '\t')
        ) {
          valStart += 1;
        }

        if (valStart < input.length && input[valStart] !== '\r' && input[valStart] !== '\n') {
          // A. 转义引号值 \"...\"
          if (input.startsWith('\\"', valStart)) {
            let scan = valStart + 2;
            let closed = false;
            while (scan < input.length) {
              if (input[scan] === '\r' || input[scan] === '\n') {
                break;
              }
              if (input.startsWith('\\"', scan)) {
                scan += 2;
                closed = true;
                break;
              }
              if (input[scan] === '\\' && scan + 1 < input.length) {
                scan += 2;
              } else {
                scan += 1;
              }
            }
            if (closed) {
              out += `${input.slice(idx, valStart)}\\"[REDACTED]\\"`;
              idx = scan;
              continue;
            }
          }

          // B. 标准单/双引号值 "..." / '...'
          const quote = input[valStart];
          if (quote === '"' || quote === "'") {
            let scan = valStart + 1;
            let closed = false;
            while (scan < input.length) {
              if (input[scan] === '\r' || input[scan] === '\n') {
                break;
              }
              if (input[scan] === '\\' && scan + 1 < input.length) {
                scan += 2;
                continue;
              }
              if (input[scan] === quote) {
                scan += 1;
                closed = true;
                break;
              }
              scan += 1;
            }
            if (closed) {
              out += `${input.slice(idx, valStart)}${quote}[REDACTED]${quote}`;
              idx = scan;
              continue;
            }
          }

          // C. 无引号值（含 Authorization / Proxy-Authorization 的方案+凭据与多参数方案）
          let firstEnd = valStart;
          while (
            firstEnd < input.length &&
            !isUnquotedSecretDelimiter(input[firstEnd])
          ) {
            firstEnd += 1;
          }

          if (firstEnd > valStart) {
            const firstToken = input.slice(valStart, firstEnd);
            const firstLower = firstToken.toLowerCase();
            const isAuthHeader =
              matched.normalizedKey === 'authorization' ||
              matched.normalizedKey === 'proxy_authorization' ||
              matched.normalizedKey.endsWith('_authorization');

            if (isAuthHeader) {
              let afterFirstSpaces = firstEnd;
              while (
                afterFirstSpaces < input.length &&
                (input[afterFirstSpaces] === ' ' || input[afterFirstSpaces] === '\t')
              ) {
                afterFirstSpaces += 1;
              }

              if (
                AUTH_HEADER_MULTI_PARAM_SCHEMES.has(firstLower) &&
                afterFirstSpaces > firstEnd &&
                afterFirstSpaces < input.length &&
                input[afterFirstSpaces] !== '\r' &&
                input[afterFirstSpaces] !== '\n'
              ) {
                let paramEnd = afterFirstSpaces;
                while (
                  paramEnd < input.length &&
                  input[paramEnd] !== '\r' &&
                  input[paramEnd] !== '\n' &&
                  input[paramEnd] !== ';' &&
                  input[paramEnd] !== '}' &&
                  input[paramEnd] !== ']' &&
                  input[paramEnd] !== ')'
                ) {
                  paramEnd += 1;
                }
                out += `${input.slice(idx, afterFirstSpaces)}[REDACTED]`;
                idx = paramEnd;
                continue;
              }

              // 形如 Authorization: Bearer <tok> 或 Authorization: CustomScheme <tok>
              if (
                /^[A-Za-z][A-Za-z0-9._-]{1,31}$/.test(firstToken) &&
                afterFirstSpaces > firstEnd &&
                afterFirstSpaces < input.length &&
                !isUnquotedSecretDelimiter(input[afterFirstSpaces])
              ) {
                let credEnd = afterFirstSpaces;
                while (
                  credEnd < input.length &&
                  !isUnquotedSecretDelimiter(input[credEnd])
                ) {
                  credEnd += 1;
                }
                const nextToken = input.slice(afterFirstSpaces, credEnd);
                // 避免吞掉紧随其后的下一个 Header 名（如 `X-Next:`）
                if (!nextToken.endsWith(':')) {
                  out += `${input.slice(idx, afterFirstSpaces)}[REDACTED]`;
                  idx = credEnd;
                  continue;
                }
              }
            }

            out += `${input.slice(idx, valStart)}[REDACTED]`;
            idx = firstEnd;
            continue;
          }
        }
      }
    }

    out += input[idx];
    idx += 1;
  }

  return out;
}

/** 脱敏错误消息、stderr 与 Hook 日志中可能残留的环境变量密钥、认证头、API Key、Bearer/Basic 或 URL 凭据（P1-18） */
export function sanitizeAiErrorMessage(message: string): string {
  if (message.length === 0) {
    return message;
  }
  let scrubbed = redactUrlCredentialsInText(message);
  scrubbed = redactSensitiveKeyValues(scrubbed);
  scrubbed = scrubbed.replace(
    STANDALONE_AUTH_SCHEME_RE,
    (_match, lead: string, scheme: string, space: string) =>
      `${lead}${scheme}${space}[REDACTED]`,
  );
  scrubbed = scrubbed.replace(STANDALONE_TOKEN_PREFIX_RE, '$1[REDACTED]');
  return redactSecretFromMessage(scrubbed);
}

function sanitizeUnknownErrorDetail(
  value: unknown,
  depth = 0,
  seen: WeakSet<object> = new WeakSet(),
): unknown {
  if (depth > 8 || value === null || value === undefined) {
    return value;
  }
  if (typeof value === 'string') {
    return sanitizeAiErrorMessage(value);
  }
  if (Array.isArray(value)) {
    if (seen.has(value)) {
      return '[CIRCULAR]';
    }
    seen.add(value);
    return value.map((item) => sanitizeUnknownErrorDetail(item, depth + 1, seen));
  }
  if (typeof value === 'object') {
    if (seen.has(value)) {
      return '[CIRCULAR]';
    }
    seen.add(value);
    const cleaned: Record<string, unknown> = {};
    for (const [key, entry] of Object.entries(value)) {
      if (isSensitiveFieldKey(key)) {
        if (typeof entry === 'string') {
          cleaned[key] = entry.length > 0 ? '[REDACTED]' : '';
        } else if (entry !== null && typeof entry === 'object') {
          cleaned[key] = sanitizeUnknownErrorDetail(entry, depth + 1, seen);
        } else {
          cleaned[key] = '[REDACTED]';
        }
      } else {
        cleaned[key] = sanitizeUnknownErrorDetail(entry, depth + 1, seen);
      }
    }
    return cleaned;
  }
  return value;
}

/** 构造脱敏后的错误副本供 Store 入库与界面展示（覆盖 message 与嵌套 details，绝不泄露明文凭据） */
export function sanitizeAiError(error: AppError | null): AppError | null {
  if (error === null) {
    return null;
  }
  return {
    ...error,
    message: sanitizeAiErrorMessage(error.message),
    details: sanitizeUnknownErrorDetail(error.details),
  };
}

/** 归一化并统一脱敏未知异常为可安全入库的 AppError */
/** 归一化并统一脱敏未知异常为可安全入库的 AppError */
export function normalizeAndSanitizeError(err: unknown): AppError {
  const normalized = normalizeCommandError(err);
  return sanitizeAiError(normalized) ?? {
    ...normalized,
    message: sanitizeAiErrorMessage(normalized.message),
  };
}
