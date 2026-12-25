// 设置与凭据错误文本脱敏及受控错误分类

import { isCommandError, type CommandErrorCode } from '$lib/ipc';
import { isPlainRecord } from './guards';

const KV_SECRET_KEY_PATTERN =
  'access_token|accesstoken|refresh_token|refreshtoken|client_secret|clientsecret|api_key|apikey|authorization|password|passwd|secret|token|key';

const ESCAPED_QUOTED_KV_SECRET_RE = new RegExp(
  `((?:\\\\"|"|')?(?:${KV_SECRET_KEY_PATTERN})(?:\\\\"|"|')?[ \\t]*[:=][ \\t]*)\\\\"(?:[^\\\\"\\r\\n]|\\\\.)*\\\\"`,
  'gi',
);

const QUOTED_KV_SECRET_RE = new RegExp(
  `((?:\\b|["'])(?:${KV_SECRET_KEY_PATTERN})["']?[ \\t]*[:=][ \\t]*)(["'])(?:(?!\\2)[^\\r\\n\\\\]|\\\\.)*\\2`,
  'gi',
);

const UNQUOTED_KV_SECRET_RE = new RegExp(
  `(\\b(?:${KV_SECRET_KEY_PATTERN})[ \\t]*[:=][ \\t]*)(?:\\[REDACTED\\]|(?:(?:Bearer|Basic)[ \\t]+)?[^\\s&;,}\\])"']+)`,
  'gi',
);

const URL_USERINFO_RE = /([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)([^\s/@"'<>?#]+)@/g;
const AUTH_SCHEME_RE = /\b(Bearer|Basic)([ \t]+)([^\s"',;]+)/gi;
const KNOWN_TOKEN_PREFIX_RE =
  /\b(?:sk-[A-Za-z0-9_-]{4,}|(?:github_pat_|ghp_|gho_|ghu_|ghs_|ghr_|glpat-|xox[bpoas]-)[A-Za-z0-9_-]{6,})/g;

/** 擦除异常信息中可能意外回显的明文密钥与常见敏感凭据模式（sk- / Bearer / Basic / password / token / key= / URL 凭据） */
export function redactSecretFromMessage(
  message: string,
  secretsToScrub: readonly string[] = [],
): string {
  let scrubbed = message;
  for (const candidate of secretsToScrub) {
    if (candidate.length > 0) {
      scrubbed = scrubbed.split(candidate).join('[REDACTED]');
    }
    const trimmed = candidate.trim();
    if (trimmed.length > 0 && trimmed !== candidate) {
      scrubbed = scrubbed.split(trimmed).join('[REDACTED]');
    }
  }

  scrubbed = scrubbed.replace(
    URL_USERINFO_RE,
    (_match, scheme: string, userinfo: string) =>
      userinfo.includes(':') ? `${scheme}***:***@` : `${scheme}***@`,
  );
  scrubbed = scrubbed.replace(
    AUTH_SCHEME_RE,
    (_match, scheme: string, space: string) => `${scheme}${space}[REDACTED]`,
  );
  scrubbed = scrubbed.replace(ESCAPED_QUOTED_KV_SECRET_RE, '$1\\"[REDACTED]\\"');
  scrubbed = scrubbed.replace(QUOTED_KV_SECRET_RE, '$1$2[REDACTED]$2');
  scrubbed = scrubbed.replace(UNQUOTED_KV_SECRET_RE, '$1[REDACTED]');
  scrubbed = scrubbed.replace(KNOWN_TOKEN_PREFIX_RE, '[REDACTED]');

  return scrubbed;
}

type SecretOperationKind = 'save' | 'clear' | 'check';

/** 受控凭据错误分类结果（绝不透传底层原始异常正文） */
export interface SecretErrorClassification {
  code: CommandErrorCode;
  message: string;
}

/** 受控凭据错误文案表（按错误码与操作类别映射） */
export const SECRET_ERROR_MESSAGES: Readonly<
  Record<
    | 'NotImplemented'
    | 'AuthFailed'
    | 'InvalidInput'
    | 'Cancelled'
    | 'IoError'
    | 'SerializationError'
    | 'Internal',
    Readonly<Record<SecretOperationKind, string>>
  >
> = {
  NotImplemented: {
    save: '当前环境尚未接入系统凭据库，无法保存 API Key（NotImplemented）',
    clear: '当前环境尚未接入系统凭据库，无法清除 API Key（NotImplemented）',
    check: '当前环境尚未接入系统凭据库，无法查询 API Key 配置状态（NotImplemented）',
  },
  AuthFailed: {
    save: '系统凭据库访问被拒绝或已锁定，无法保存 API Key',
    clear: '系统凭据库访问被拒绝或已锁定，无法清除 API Key',
    check: '系统凭据库访问被拒绝或已锁定，无法查询 API Key 配置状态',
  },
  InvalidInput: {
    save: '凭据参数校验未通过，无法保存 API Key',
    clear: '凭据参数无效，无法清除 API Key',
    check: '凭据参数无效，无法查询 API Key 配置状态',
  },
  Cancelled: {
    save: '已取消保存 API Key',
    clear: '已取消清除 API Key',
    check: '已取消查询 API Key 配置状态',
  },
  IoError: {
    save: '系统凭据库通信失败或暂时不可用，无法保存 API Key，请稍后重试',
    clear: '系统凭据库通信失败或暂时不可用，无法清除 API Key，请稍后重试',
    check: '系统凭据库通信失败或暂时不可用，无法查询 API Key 配置状态，请稍后重试',
  },
  SerializationError: {
    save: '系统凭据库响应格式异常，无法确认保存 API Key',
    clear: '系统凭据库响应格式异常，无法确认清除 API Key',
    check: '系统凭据状态响应格式异常（缺少有效布尔 configured 字段），已按未配置阻断',
  },
  Internal: {
    save: '保存 API Key 到系统凭据库失败（原始异常详情已脱敏隐藏）',
    clear: '从系统凭据库清除 API Key 失败（原始异常详情已脱敏隐藏）',
    check: '查询系统凭据库 API Key 配置状态失败（原始异常详情已脱敏隐藏）',
  },
};

function extractRawErrorTextForClassification(err: unknown): string {
  if (err instanceof Error) {
    return `${err.name} ${err.message}`;
  }
  if (typeof err === 'string') {
    return err;
  }
  if (isPlainRecord(err)) {
    const name = typeof err.name === 'string' ? err.name : '';
    const msg = typeof err.message === 'string' ? err.message : '';
    return `${name} ${msg}`;
  }
  return '';
}

/**
 * 将凭据适配器抛出的任意异常映射为固定受控错误分类：
 * 仅用于内部判别错误码，绝不将原始异常中的任何文本或敏感内容回显到 Store 或 UI。
 */
export function classifySecretAdapterError(
  err: unknown,
  action: SecretOperationKind,
): SecretErrorClassification {
  let code: CommandErrorCode | null = null;

  if (isCommandError(err)) {
    code = err.code;
  } else if (isPlainRecord(err) && typeof err.code === 'string') {
    if (
      err.code === 'NotImplemented' ||
      err.code === 'AuthFailed' ||
      err.code === 'InvalidInput' ||
      err.code === 'Cancelled' ||
      err.code === 'IoError' ||
      err.code === 'SerializationError' ||
      err.code === 'Internal'
    ) {
      code = err.code;
    }
  }

  if (code === null) {
    const raw = extractRawErrorTextForClassification(err);
    if (/not\s*implemented|unsupported|unavailable|未接入|不可用/i.test(raw)) {
      code = 'NotImplemented';
    } else if (/denied|permission|locked|unauthori[sz]ed|auth|拒绝|锁定|权限/i.test(raw)) {
      code = 'AuthFailed';
    } else if (/cancel/i.test(raw)) {
      code = 'Cancelled';
    } else if (/invalid|empty|control/i.test(raw)) {
      code = 'InvalidInput';
    } else if (/io|timeout|timed\s*out|ipc|daemon|keychain\s*service|bus/i.test(raw)) {
      code = 'IoError';
    } else {
      code = 'Internal';
    }
  }

  const bucket =
    code === 'NotImplemented' ||
    code === 'AuthFailed' ||
    code === 'InvalidInput' ||
    code === 'Cancelled' ||
    code === 'IoError' ||
    code === 'SerializationError'
      ? code
      : 'Internal';

  return {
    code,
    message: SECRET_ERROR_MESSAGES[bucket][action],
  };
}

/** 将未知异常格式化为脱敏文本并限制回退文案 */
export function formatUnknownError(
  err: unknown,
  fallback: string,
  secretsToScrub: readonly string[] = [],
): string {
  let rawMessage = fallback;
  if (err instanceof Error && err.message.trim().length > 0) {
    rawMessage = err.message;
  } else if (typeof err === 'string' && err.trim().length > 0) {
    rawMessage = err;
  } else if (
    isPlainRecord(err) &&
    typeof err.message === 'string' &&
    err.message.trim().length > 0
  ) {
    rawMessage = err.message;
  }
  return redactSecretFromMessage(rawMessage, secretsToScrub);
}
