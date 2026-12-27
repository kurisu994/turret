import type { CommandError } from '$lib/ipc';
import { inheritBranchCommandErrorFeedback } from '../../app/branch-operation-feedback';
import { inheritSyncErrorIdentity } from '../../app/sync-outcome';

const URL_USERINFO_TERMINATORS = new Set([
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

function isWordBoundaryBefore(text: string, index: number): boolean {
  if (index <= 0) {
    return true;
  }
  const prev = text[index - 1];
  return !/[A-Za-z0-9_-]/.test(prev);
}

function isKeyBoundaryAfter(text: string, endIndex: number): boolean {
  if (endIndex >= text.length) {
    return true;
  }
  const next = text[endIndex];
  return !/[A-Za-z0-9_-]/.test(next);
}

/** 脱敏 URL 内嵌凭据（含密码中包含 `@` 字符的 authority 段） */
function redactUrlCredentials(input: string): string {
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

    // 扫描到当前 URL authority 结束处，取 authority 内最后一个 `@` 以完整覆盖密码中的 `@`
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

const SENSITIVE_KEY_EXACT: ReadonlySet<string> = new Set([
  'proxy-authorization',
  'proxy_authorization',
  'x-authorization',
  'x_authorization',
  'authorization',
  'x-api-key',
  'x_api_key',
  'x-key',
  'x_key',
  'x-auth-token',
  'x_auth_token',
  'x-access-token',
  'x_access_token',
  'raw-key',
  'raw_key',
  'rawkey',
  'access_token',
  'accesstoken',
  'refresh_token',
  'refreshtoken',
  'id_token',
  'idtoken',
  'auth_token',
  'authtoken',
  'session_token',
  'sessiontoken',
  'client_secret',
  'clientsecret',
  'private_key',
  'privatekey',
  'secret_key',
  'secretkey',
  'access_key',
  'accesskey',
  'signing_key',
  'signingkey',
  'api-key',
  'api_key',
  'apikey',
  'password',
  'passwd',
  'pwd',
  'secret',
  'token',
  'credential',
  'credentials',
]);

const SENSITIVE_LAST_SEGMENTS: ReadonlySet<string> = new Set([
  'token',
  'secret',
  'password',
  'passwd',
  'apikey',
  'authtoken',
  'accesstoken',
  'refreshtoken',
  'idtoken',
  'sessiontoken',
  'authorization',
  'credential',
  'credentials',
  'privatekey',
  'secretkey',
  'accesskey',
  'signingkey',
  'clientsecret',
]);

const SENSITIVE_KEY_PREFIX_SEGMENTS: ReadonlySet<string> = new Set([
  'api',
  'access',
  'secret',
  'private',
  'auth',
  'signing',
  'client',
  'master',
  'encryption',
  'bearer',
  'session',
  'ssh',
  'gpg',
  'app',
  'service',
  'token',
]);

/**
 * 按词段判断完整键名（环境变量名、HTTP Header 名或 JSON 属性名）是否为敏感凭据键：
 * - 完整覆盖 `OPENAI_API_KEY`、`GITHUB_TOKEN`、`AWS_SECRET_ACCESS_KEY`、`X-Auth-Token`、`Api-Key`、`Proxy-Authorization` 等；
 * - 避免误伤 `tokenizer`、`token_count`、`max_tokens`、`password_policy`、`primary_key` 等普通诊断字段。
 */
export function isSensitiveKeyName(rawKey: string): boolean {
  const trimmed = rawKey.trim();
  if (trimmed.length === 0) {
    return false;
  }
  const lower = trimmed.toLowerCase();
  if (SENSITIVE_KEY_EXACT.has(lower)) {
    return true;
  }

  const segments = trimmed
    .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
    .replace(/([A-Z]+)([A-Z][a-z])/g, '$1_$2')
    .toLowerCase()
    .split(/[_-]+/)
    .filter((part) => part.length > 0);

  if (segments.length === 0) {
    return false;
  }

  const last = segments[segments.length - 1];
  if (SENSITIVE_LAST_SEGMENTS.has(last)) {
    return true;
  }

  if (last === 'key' && segments.length >= 2) {
    const prev = segments[segments.length - 2];
    if (SENSITIVE_KEY_PREFIX_SEGMENTS.has(prev)) {
      return true;
    }
  }

  // 自定义 X-* 认证头，如 X-Auth / X-Custom-Auth
  if (segments[0] === 'x' && last === 'auth') {
    return true;
  }

  return false;
}

function isAuthorizationStyleKey(normalizedKey: string): boolean {
  const lower = normalizedKey.toLowerCase();
  return (
    lower === 'authorization' ||
    lower.endsWith('-authorization') ||
    lower.endsWith('_authorization') ||
    lower.endsWith('authorization')
  );
}

function isKeyIdentifierChar(ch: string): boolean {
  return /[A-Za-z0-9_-]/.test(ch);
}

function matchSensitiveKeyAt(
  input: string,
  idx: number,
): { key: string; afterKey: number } | null {
  // 1. 转义双引号键，例如 \"OPENAI_API_KEY\" 或 \"x-auth-token\"
  if (input.startsWith('\\"', idx)) {
    const keyStart = idx + 2;
    let keyEnd = keyStart;
    while (keyEnd < input.length && isKeyIdentifierChar(input[keyEnd])) {
      keyEnd += 1;
    }
    if (keyEnd > keyStart && input.startsWith('\\"', keyEnd)) {
      const candidate = input.slice(keyStart, keyEnd);
      if (isSensitiveKeyName(candidate)) {
        return { key: candidate.toLowerCase(), afterKey: keyEnd + 2 };
      }
    }
    return null;
  }

  // 2. 标准单/双引号键，例如 "OPENAI_API_KEY"、"apiKey" 或 'x-api-key'
  const ch = input[idx];
  if ((ch === '"' || ch === "'") && (idx === 0 || input[idx - 1] !== '\\')) {
    const keyStart = idx + 1;
    let keyEnd = keyStart;
    while (keyEnd < input.length && isKeyIdentifierChar(input[keyEnd])) {
      keyEnd += 1;
    }
    if (keyEnd > keyStart && keyEnd < input.length && input[keyEnd] === ch) {
      const candidate = input.slice(keyStart, keyEnd);
      if (isSensitiveKeyName(candidate)) {
        return { key: candidate.toLowerCase(), afterKey: keyEnd + 1 };
      }
    }
    return null;
  }

  // 3. 无引号完整标识符键（如 OPENAI_API_KEY=...、GITHUB_TOKEN=...、X-Auth-Token: ...），消除 \b 被下划线割裂的缺陷
  if (isWordBoundaryBefore(input, idx) && isKeyIdentifierChar(input[idx])) {
    let keyEnd = idx;
    while (keyEnd < input.length && isKeyIdentifierChar(input[keyEnd])) {
      keyEnd += 1;
    }
    if (keyEnd > idx && isKeyBoundaryAfter(input, keyEnd)) {
      const candidate = input.slice(idx, keyEnd);
      if (isSensitiveKeyName(candidate)) {
        return { key: candidate.toLowerCase(), afterKey: keyEnd };
      }
    }
  }

  return null;
}

function isUnquotedValueDelimiter(ch: string): boolean {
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

const HTTP_AUTH_SCHEMES: ReadonlySet<string> = new Set([
  'bearer',
  'basic',
  'token',
  'negotiate',
  'ntlm',
  'oauth',
  'apikey',
]);

const MULTI_PARAM_AUTH_SCHEMES: ReadonlySet<string> = new Set([
  'digest',
  'aws4-hmac-sha256',
]);

/** 脱敏敏感键值对、含下划线环境变量、HTTP Header（Authorization / X-API-Key / 自定义认证头）与 JSON 凭据字段 */
function redactKeyValueSecrets(input: string): string {
  let out = '';
  let idx = 0;

  while (idx < input.length) {
    const matched = matchSensitiveKeyAt(input, idx);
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

        if (valStart < input.length) {
          // A. 转义引号包裹值 \"...\"
          if (input.startsWith('\\"', valStart)) {
            let scan = valStart + 2;
            let closed = false;
            while (scan < input.length) {
              if (input[scan] === '\n' || input[scan] === '\r') {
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
            out += input.slice(idx, valStart) + '\\"[REDACTED]' + (closed ? '\\"' : '');
            idx = scan;
            continue;
          }

          // B. 单/双引号包裹值 "..." 或 '...'
          const quote = input[valStart];
          if (quote === '"' || quote === "'") {
            let scan = valStart + 1;
            let closed = false;
            while (scan < input.length) {
              if (input[scan] === '\n' || input[scan] === '\r') {
                break;
              }
              if (input[scan] === '\\' && scan + 1 < input.length) {
                scan += 2;
              } else if (input[scan] === quote) {
                scan += 1;
                closed = true;
                break;
              } else {
                scan += 1;
              }
            }
            out +=
              input.slice(idx, valStart) + quote + '[REDACTED]' + (closed ? quote : '');
            idx = scan;
            continue;
          }

          // C. 无引号值（Authorization 与携带认证方案前缀的自定义头均支持 Scheme + Credential 双词及多参数脱敏）
          let valEnd = valStart;
          while (valEnd < input.length && !isUnquotedValueDelimiter(input[valEnd])) {
            valEnd += 1;
          }

          if (valEnd > valStart) {
            const firstLower = input.slice(valStart, valEnd).toLowerCase();
            const isAuthHeader = isAuthorizationStyleKey(matched.key);
            const startsWithAuthScheme =
              HTTP_AUTH_SCHEMES.has(firstLower) ||
              MULTI_PARAM_AUTH_SCHEMES.has(firstLower);

            if (isAuthHeader || startsWithAuthScheme) {
              let next = valEnd;
              while (
                next < input.length &&
                (input[next] === ' ' || input[next] === '\t')
              ) {
                next += 1;
              }
              if (next > valEnd && next < input.length) {
                if (MULTI_PARAM_AUTH_SCHEMES.has(firstLower)) {
                  // Digest / AWS4-HMAC-SHA256 等多参数认证头脱敏至当前行尾
                  let lineEnd = next;
                  while (
                    lineEnd < input.length &&
                    input[lineEnd] !== '\n' &&
                    input[lineEnd] !== '\r'
                  ) {
                    lineEnd += 1;
                  }
                  valEnd = lineEnd;
                } else {
                  let secondEnd = next;
                  while (
                    secondEnd < input.length &&
                    !isUnquotedValueDelimiter(input[secondEnd])
                  ) {
                    secondEnd += 1;
                  }
                  const secondSlice = input.slice(next, secondEnd);
                  if (secondSlice.length > 0) {
                    if (HTTP_AUTH_SCHEMES.has(firstLower)) {
                      // 明确认证方案（Basic / Bearer / Token 等）紧随的凭据允许包含 Base64 `=`/`==` 及 `:`/`=`
                      valEnd = secondEnd;
                    } else if (
                      isAuthHeader &&
                      !secondSlice.includes('=') &&
                      !secondSlice.includes(':')
                    ) {
                      valEnd = secondEnd;
                    }
                  }
                }
              }
            }

            out += input.slice(idx, valStart) + '[REDACTED]';
            idx = valEnd;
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

/** 脱敏独立出现的 Bearer / Basic 认证令牌 */
function redactAuthSchemes(input: string): string {
  return input.replace(
    /(^|[^A-Za-z0-9_-])(Bearer|Basic)[ \t]+([^\s"',;]+)/gi,
    (_match, lead: string, scheme: string) => {
      const normalizedScheme =
        scheme.toLowerCase() === 'bearer' ? 'Bearer' : 'Basic';
      return `${lead}${normalizedScheme} [REDACTED]`;
    },
  );
}

/** 脱敏裸露的常见 API Key、Git 平台 PAT、云密钥与 JWT 令牌 */
function redactKnownTokenPrefixes(input: string): string {
  let text = input;
  text = text.replace(
    /(^|[^A-Za-z0-9_-])(?:github_pat_[A-Za-z0-9_-]{10,}|gh[pousr]_[A-Za-z0-9_-]{10,}|gl(?:pat|dt|rt)-[A-Za-z0-9_-]{10,}|xox[baprs]-[A-Za-z0-9-]{10,}|npm_[A-Za-z0-9_-]{10,}|pypi-[A-Za-z0-9_-]{10,})/g,
    (_match, lead: string) => `${lead}[REDACTED_TOKEN]`,
  );
  text = text.replace(
    /(^|[^A-Za-z0-9_-])(?:sk-[A-Za-z0-9_-]{8,}|(?:AKIA|ASIA)[0-9A-Z]{16})(?![A-Za-z0-9_-])/g,
    (_match, lead: string) => `${lead}[REDACTED_KEY]`,
  );
  text = text.replace(
    /(^|[^A-Za-z0-9_-])eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}/g,
    (_match, lead: string) => `${lead}[REDACTED_TOKEN]`,
  );
  return text;
}

/**
 * 活动面板与工具栏统一的敏感凭据前端脱敏：
 * 统一屏蔽 URL user:pass@host、含下划线环境变量、Authorization / X-API-Key / 自定义认证头、
 * Bearer / Basic 令牌、敏感 KV / JSON 字段及常见 sk- / ghp_ / glpat- / github_pat_ / AWS / JWT 凭据。
 */
export function redactActivityText(raw: string): string {
  if (raw.length === 0) {
    return '';
  }
  const step1 = redactUrlCredentials(raw);
  const step2 = redactKeyValueSecrets(step1);
  const step3 = redactAuthSchemes(step2);
  return redactKnownTokenPrefixes(step3);
}

/** 深度递归脱敏任意错误详情结构（覆盖嵌套对象敏感键名、数组与字符串，防循环引用） */
export function redactUnknownValue(
  value: unknown,
  seen: WeakSet<object> = new WeakSet(),
): unknown {
  if (value === null || value === undefined) {
    return value;
  }
  if (typeof value === 'string') {
    return redactActivityText(value);
  }
  if (typeof value !== 'object') {
    return value;
  }
  if (seen.has(value)) {
    return '[Circular]';
  }
  seen.add(value);

  if (Array.isArray(value)) {
    return value.map((item) => redactUnknownValue(item, seen));
  }

  const out: Record<string, unknown> = {};
  for (const [key, fieldValue] of Object.entries(value)) {
    if (isSensitiveKeyName(key)) {
      if (fieldValue === null || fieldValue === undefined || fieldValue === '') {
        out[key] = fieldValue;
      } else if (typeof fieldValue === 'object') {
        out[key] = redactUnknownValue(fieldValue, seen);
      } else {
        out[key] = '[REDACTED]';
      }
    } else {
      out[key] = redactUnknownValue(fieldValue, seen);
    }
  }
  return out;
}

/** 对 CommandError 的 message 与嵌套 details 执行统一递归脱敏 */
export function redactCommandError(error: CommandError): CommandError {
  const sanitizedMessage = redactActivityText(error.message);
  const sanitizedDetails =
    error.details === null || error.details === undefined
      ? error.details
      : redactUnknownValue(error.details);
  const redacted: CommandError = {
    ...error,
    message: sanitizedMessage,
    details: sanitizedDetails,
  };
  inheritSyncErrorIdentity(error, redacted);
  inheritBranchCommandErrorFeedback(error, redacted);
  return redacted;
}
