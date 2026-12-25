// AI Base URL 安全校验、百分号编码防护与端点指纹规范化

import {
  hasControlCharacters,
  isLoopbackHostname,
  isValidPortString,
} from './general-validation';
import type { ValidateBaseUrlOptions } from './types';

/** Base URL 迭代百分号解码最大轮次（10I P0-04，与后端 client.rs `MAX_BASE_URL_PERCENT_DECODE_ROUNDS = 16` 严格对齐） */
export const MAX_BASE_URL_PERCENT_DECODE_PASSES = 16;

/** Base URL 路径参数与凭据赋值拦截敏感键集合（25 项 ASCII 小写，与后端 client.rs `BASE_URL_CREDENTIAL_KEYS` 100% 一致） */
export const BASE_URL_CREDENTIAL_KEYS: readonly string[] = Object.freeze([
  'api_key',
  'api-key',
  'apikey',
  'access_token',
  'access-token',
  'accesstoken',
  'refresh_token',
  'refresh-token',
  'refreshtoken',
  'auth_token',
  'auth-token',
  'authtoken',
  'client_secret',
  'client-secret',
  'clientsecret',
  'token',
  'secret',
  'password',
  'passwd',
  'pwd',
  'key',
  'authorization',
  'auth',
  'credentials',
  'credential',
]);

function isHexDigitCharCode(code: number): boolean {
  return (
    (code >= 0x30 && code <= 0x39) ||
    (code >= 0x41 && code <= 0x46) ||
    (code >= 0x61 && code <= 0x66)
  );
}

/** 校验字符串中全部百分号序列均合法且完整（`%` 后必须紧跟两位十六进制字符 `[0-9a-fA-F]{2}`，与后端 client.rs 对齐） */
function validatePercentEncodingSyntax(input: string): string | null {
  let i = 0;
  while (i < input.length) {
    if (input.charCodeAt(i) === 0x25) {
      if (i + 2 >= input.length) {
        return 'Base URL 包含不完整的百分号编码序列';
      }
      if (
        !isHexDigitCharCode(input.charCodeAt(i + 1)) ||
        !isHexDigitCharCode(input.charCodeAt(i + 2))
      ) {
        return 'Base URL 包含非法的百分号编码序列';
      }
      i += 3;
      continue;
    }
    i += 1;
  }
  return null;
}

/**
 * 仅对单字节 ASCII 百分号转义（%00–%7F）执行单轮安全解码，避免畸形序列抛错或破坏多字节 UTF-8。
 */
function decodeAsciiPercentOnce(input: string): string {
  return input.replace(/%([0-9a-fA-F]{2})/g, (match, hex: string) => {
    const code = Number.parseInt(hex, 16);
    return code >= 0x00 && code <= 0x7f ? String.fromCharCode(code) : match;
  });
}

/** 检查字符串是否仍包含任何可解码的 `%[0-9a-fA-F]{2}` 百分号编码序列 */
function containsPercentHexSequence(input: string): boolean {
  for (let i = 0; i + 2 < input.length; i += 1) {
    if (
      input.charCodeAt(i) === 0x25 &&
      isHexDigitCharCode(input.charCodeAt(i + 1)) &&
      isHexDigitCharCode(input.charCodeAt(i + 2))
    ) {
      return true;
    }
  }
  return false;
}

/** 检查路径段中是否存在 `;...=` 形式的矩阵参数赋值 */
function pathHasMatrixAssignment(path: string): boolean {
  let offset = 0;
  while (offset < path.length) {
    const semiIdx = path.indexOf(';', offset);
    if (semiIdx === -1) {
      return false;
    }
    const afterSemi = path.slice(semiIdx + 1);
    const slashIdx = afterSemi.indexOf('/');
    const segment = slashIdx === -1 ? afterSemi : afterSemi.slice(0, slashIdx);
    if (segment.includes('=')) {
      return true;
    }
    offset = semiIdx + 1;
  }
  return false;
}

function pathContainsCredentialKeywordCi(path: string): boolean {
  const lowered = path.toLowerCase();
  return BASE_URL_CREDENTIAL_KEYS.some((key) => lowered.includes(key));
}

/** 检查路径中是否存在 `(/|;|&|,|%|^)<凭据键>=` 赋值结构（大小写不敏感，与后端 client.rs 逐项一致） */
function pathHasCredentialAssignment(path: string): boolean {
  const lowered = path.toLowerCase();
  for (let idx = 0; idx < lowered.length; idx += 1) {
    const prev = idx === 0 ? '' : lowered[idx - 1];
    const validPrefix =
      idx === 0 ||
      prev === '/' ||
      prev === ';' ||
      prev === '&' ||
      prev === ',' ||
      prev === '%';
    if (!validPrefix) {
      continue;
    }
    const tail = lowered.slice(idx);
    for (const key of BASE_URL_CREDENTIAL_KEYS) {
      if (tail.startsWith(key)) {
        const afterKey = tail.slice(key.length).replace(/^[ \t\r\n]+/, '');
        if (afterKey.startsWith('=')) {
          return true;
        }
      }
    }
  }
  return false;
}

/** 校验单层（原始或任一解码轮次）Base URL 是否包含敏感分隔符或路径参数凭据注入结构 */
function checkBaseUrlLayerInjection(
  wholeLayer: string,
  pathLayer: string,
): string | null {
  if (hasControlCharacters(wholeLayer)) {
    return 'Base URL 不允许包含百分号编码的控制字符';
  }
  if (wholeLayer.includes('?')) {
    return 'Base URL 不允许包含查询参数或编码后的查询分隔符 (? / %3F)，请勿在 URL 中携带 API Key 或查询参数';
  }
  if (wholeLayer.includes('#')) {
    return 'Base URL 不允许包含片段标识符或编码后的片段分隔符 (# / %23)';
  }
  if (wholeLayer.includes('@')) {
    return 'Base URL 不允许内嵌或编码用户名/凭据 (@ / %40)，请通过下方 API Key 区域配置凭据';
  }
  if (wholeLayer.includes('{') || wholeLayer.includes('}')) {
    return 'Base URL 不允许包含花括号 ({})';
  }
  if (wholeLayer.includes('\\')) {
    return 'Base URL 不允许包含反斜杠 (\\)';
  }
  if (pathLayer.includes('[') || pathLayer.includes(']')) {
    return 'Base URL 路径不允许包含方括号 ([])';
  }

  // 检查路径参数（;param=value、;api_key=...、;credentials=...、;token=... 等，大小写不敏感）
  if (
    pathLayer.includes(';') &&
    (pathHasMatrixAssignment(pathLayer) || pathContainsCredentialKeywordCi(pathLayer))
  ) {
    return 'Base URL 路径不允许包含路径参数或凭据赋值结构 (; / %3B)，请通过下方 API Key 区域配置凭据';
  }

  if (pathHasCredentialAssignment(pathLayer)) {
    return 'Base URL 路径不允许包含凭据键值对赋值（含 %3D 编码赋值），请通过下方 API Key 区域配置凭据';
  }

  return null;
}

/**
 * 检测 Base URL 中的路径参数凭据赋值与多层百分号编码敏感分隔/凭据结构（10D P0-01 / 10I P0-04）：
 * - 迭代执行 ASCII 百分号解码直至不动点（上限 16 轮）；
 * - 第 0 轮（解码前）及每轮解码后均执行百分号语法完整性校验（任意非法/不完整 `%` 立即拒绝）与敏感参数/凭据键/userinfo/query/fragment 检查；
 * - 达到 16 轮上限仍未收敛到不动点且仍包含任何 `%[0-9a-fA-F]{2}` 时立即拒绝。
 */
function detectBaseUrlCredentialInjection(
  trimmed: string,
  rawPath: string,
): string | null {
  const initialWholeSyntaxErr = validatePercentEncodingSyntax(trimmed);
  if (initialWholeSyntaxErr !== null) {
    return initialWholeSyntaxErr;
  }
  const initialPathSyntaxErr = validatePercentEncodingSyntax(rawPath);
  if (initialPathSyntaxErr !== null) {
    return initialPathSyntaxErr;
  }

  let currentWhole = trimmed;
  let currentPath = rawPath;

  const initialError = checkBaseUrlLayerInjection(currentWhole, currentPath);
  if (initialError !== null) {
    return initialError;
  }

  let converged = false;
  for (let pass = 0; pass < MAX_BASE_URL_PERCENT_DECODE_PASSES; pass += 1) {
    const nextWhole = decodeAsciiPercentOnce(currentWhole);
    const nextPath = decodeAsciiPercentOnce(currentPath);
    if (nextWhole === currentWhole && nextPath === currentPath) {
      converged = true;
      break;
    }
    currentWhole = nextWhole;
    currentPath = nextPath;

    const wholeSyntaxErr = validatePercentEncodingSyntax(currentWhole);
    if (wholeSyntaxErr !== null) {
      return wholeSyntaxErr;
    }
    const pathSyntaxErr = validatePercentEncodingSyntax(currentPath);
    if (pathSyntaxErr !== null) {
      return pathSyntaxErr;
    }

    const layerError = checkBaseUrlLayerInjection(currentWhole, currentPath);
    if (layerError !== null) {
      return layerError;
    }
  }

  if (
    !converged &&
    (containsPercentHexSequence(currentWhole) ||
      containsPercentHexSequence(currentPath))
  ) {
    return 'Base URL 达到最大百分号解码轮次（16 轮）后仍未收敛，仍包含可解码的百分号编码序列，已拒绝以防凭据注入绕过';
  }

  return null;
}

/**
 * 计算 AI Base URL 的权威规范化端点指纹（与后端 client.rs `normalize_endpoint_fingerprint` 逐字符一致）：
 * - 先经过完整 Base URL 安全校验，非法输入返回 null；
 * - scheme 与 host 转小写、IPv6 采用标准压缩形式、省略协议默认端口（http:80 / https:443）、
 *   合并连续斜杠去尾斜杠并补齐标准 Chat Completions 路径。
 */
export function normalizeAiEndpointFingerprint(
  rawUrl: string,
  options?: ValidateBaseUrlOptions,
): string | null {
  if (validateBaseUrl(rawUrl, options) !== null) {
    return null;
  }
  const trimmed = rawUrl.trim();
  const parsed = new URL(trimmed);
  const scheme = parsed.protocol === 'http:' ? 'http' : 'https';
  const defaultPort = scheme === 'http' ? '80' : '443';
  const canonicalHost = parsed.hostname.toLowerCase();
  const portSuffix =
    parsed.port.length > 0 && parsed.port !== defaultPort ? `:${parsed.port}` : '';

  const schemeSepIdx = trimmed.indexOf('://');
  const rest = trimmed.slice(schemeSepIdx + 3);
  const slashIdx = rest.indexOf('/');
  const rawPath = slashIdx === -1 ? '' : rest.slice(slashIdx);

  let collapsed = '';
  let prevSlash = false;
  for (let i = 0; i < rawPath.length; i += 1) {
    const ch = rawPath[i];
    if (ch === '/') {
      if (!prevSlash) {
        collapsed += '/';
        prevSlash = true;
      }
    } else {
      collapsed += ch;
      prevSlash = false;
    }
  }
  while (collapsed.endsWith('/')) {
    collapsed = collapsed.slice(0, -1);
  }

  const normalizedPath = collapsed.endsWith('/chat/completions')
    ? collapsed
    : collapsed.endsWith('/v1')
      ? `${collapsed}/chat/completions`
      : `${collapsed}/v1/chat/completions`;

  return `${scheme}://${canonicalHost}${portSuffix}${normalizedPath}`;
}

/**
 * 校验 AI Base URL（与后端 client.rs 规则严格对齐，含 10D P0-01 凭据注入加固）：
 * - 拒绝空值、控制字符与内部空白；
 * - 拒绝任何 query (?)、fragment (#)、userinfo (@)、花括号 ({})、反斜杠 (\)、非 IPv6 方括号 ([]) 与端口 0；
 * - 拒绝路径参数凭据赋值（如 `;api_key=...`、`;token=...` 等）及百分号编码敏感分隔与凭据结构（`%3F` / `%23` / `%40` / `%3B` / `%3D`）；
 * - 仅允许 https:// 与 http://，且默认拒绝非回环主机（localhost / 127.0.0.0/8 / [::1]）的 http:// 地址。
 */
export function validateBaseUrl(
  rawUrl: string,
  options?: ValidateBaseUrlOptions,
): string | null {
  if (typeof rawUrl !== 'string') {
    return 'Base URL 必须为文本字符串';
  }
  if (hasControlCharacters(rawUrl)) {
    return 'Base URL 不能包含控制字符或换行符';
  }
  const trimmed = rawUrl.trim();
  if (trimmed.length === 0) {
    return 'Base URL 不能为空';
  }
  if (/\s/.test(trimmed)) {
    return 'Base URL 不能包含空白字符';
  }
  if (trimmed.includes('?')) {
    return 'Base URL 不允许包含查询参数 (?)，请勿在 URL 中携带 API Key 或任何查询参数';
  }
  if (trimmed.includes('#')) {
    return 'Base URL 不允许包含片段标识符 (#)';
  }
  if (trimmed.includes('@')) {
    return 'Base URL 不允许内嵌用户名、密码或凭据 (@)，请通过下方 API Key 区域配置凭据';
  }
  if (trimmed.includes('{') || trimmed.includes('}')) {
    return 'Base URL 不允许包含花括号 ({})';
  }
  if (trimmed.includes('\\')) {
    return 'Base URL 不允许包含反斜杠 (\\)';
  }

  const schemeSepIdx = trimmed.indexOf('://');
  if (schemeSepIdx <= 0) {
    return 'Base URL 必须包含 http:// 或 https:// 协议前缀';
  }
  const rawScheme = trimmed.slice(0, schemeSepIdx).toLowerCase();
  if (rawScheme !== 'http' && rawScheme !== 'https') {
    return 'Base URL 仅支持 http:// 或 https:// 协议';
  }

  const rest = trimmed.slice(schemeSepIdx + 3);
  const slashIdx = rest.indexOf('/');
  const authority = slashIdx === -1 ? rest : rest.slice(0, slashIdx);
  const rawPath = slashIdx === -1 ? '' : rest.slice(slashIdx);

  const injectionError = detectBaseUrlCredentialInjection(trimmed, rawPath);
  if (injectionError !== null) {
    return injectionError;
  }

  if (authority.length === 0) {
    return 'Base URL 必须包含有效主机名 (host)';
  }
  if (authority.includes('@')) {
    return 'Base URL 不允许内嵌用户名或密码，请通过下方 API Key 区域配置凭据';
  }
  if (rawPath.includes('[') || rawPath.includes(']')) {
    return 'Base URL 路径不允许包含方括号 ([])';
  }

  let rawHost: string;
  let isBracketedIpv6 = false;

  if (authority.startsWith('[')) {
    isBracketedIpv6 = true;
    const closeIdx = authority.indexOf(']');
    if (closeIdx === -1) {
      return 'Base URL 的 IPv6 主机地址缺少闭合方括号';
    }
    const ipv6Host = authority.slice(1, closeIdx);
    if (
      ipv6Host.length === 0 ||
      !ipv6Host.includes(':') ||
      !/^[0-9a-fA-F:.]+$/.test(ipv6Host)
    ) {
      return 'Base URL 包含非法的 IPv6 主机地址';
    }
    const afterClose = authority.slice(closeIdx + 1);
    if (afterClose.length > 0) {
      if (!afterClose.startsWith(':')) {
        return 'Base URL 的 IPv6 主机后包含非法字符或端口格式';
      }
      if (!isValidPortString(afterClose.slice(1))) {
        return 'Base URL 端口号无效（必须为 1–65535 之间的整数，禁止端口 0）';
      }
    }
    rawHost = ipv6Host;
  } else {
    if (authority.includes('[') || authority.includes(']')) {
      return 'Base URL 非 IPv6 主机不允许包含方括号 ([])';
    }
    const firstColon = authority.indexOf(':');
    if (firstColon !== -1) {
      if (authority.indexOf(':', firstColon + 1) !== -1) {
        return 'Base URL 主机段包含多个冒号（IPv6 地址须使用方括号包裹）';
      }
      rawHost = authority.slice(0, firstColon);
      if (!isValidPortString(authority.slice(firstColon + 1))) {
        return 'Base URL 端口号无效（必须为 1–65535 之间的整数，禁止端口 0）';
      }
    } else {
      rawHost = authority;
    }

    if (
      rawHost.length === 0 ||
      rawHost === '.' ||
      rawHost === '..' ||
      rawHost.startsWith('.')
    ) {
      return 'Base URL 主机名格式无效';
    }
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return 'Base URL 格式无效，请输入合法的 http:// 或 https:// 地址';
  }

  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    return 'Base URL 仅支持 http:// 或 https:// 协议';
  }
  if (parsed.hostname.trim().length === 0) {
    return 'Base URL 必须包含有效主机名 (host)';
  }
  if (parsed.username.length > 0 || parsed.password.length > 0) {
    return 'Base URL 不允许内嵌用户名或密码，请通过下方 API Key 区域配置凭据';
  }
  if (parsed.search.length > 0) {
    return 'Base URL 不允许包含查询参数 (?)';
  }
  if (parsed.hash.length > 0) {
    return 'Base URL 不允许包含片段标识符 (#)';
  }
  if (parsed.port === '0') {
    return 'Base URL 端口号不能为 0';
  }

  const allowInsecureRemoteHttp = options?.allowInsecureRemoteHttp === true;
  if (
    parsed.protocol === 'http:' &&
    !allowInsecureRemoteHttp &&
    !isLoopbackHostname(rawHost, parsed.hostname, isBracketedIpv6)
  ) {
    return '非本地回环地址仅允许使用 https:// 协议（本地服务支持 http://localhost、http://127.0.0.0/8 或 http://[::1]）';
  }

  return null;
}

/** 校验模型名称（拒绝空值与控制字符，与后端 client.rs 规则对齐） */
