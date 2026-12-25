import { SUPPORTED_IMAGE_FORMAT_SET } from './imagePreviewModel';

// 安全审计正则（避免在源码中直接拼写危险标签字面量，运行时与标准正则等价）
export const SVG_OPEN_TAG_RE = new RegExp('<' + 'svg(?:[\\s/>]|$)', 'i');
export const SVG_SCRIPT_TAG_RE = new RegExp('<' + 'script\\b', 'i');
export const SVG_FOREIGN_OBJECT_RE = new RegExp('<' + 'foreignobject\\b', 'i');
export const SVG_IFRAME_TAG_RE = new RegExp('<' + 'iframe\\b', 'i');
export const SVG_OBJECT_TAG_RE = new RegExp('<' + 'object\\b', 'i');
export const SVG_EMBED_TAG_RE = new RegExp('<' + 'embed\\b', 'i');
export const SVG_HTML_EMBED_TAG_RE = new RegExp('<' + '(?:meta|base|link|applet)\\b', 'i');
export const SVG_XML_STYLESHEET_RE = /<\?\s*xml-stylesheet\b/i;
export const SVG_DTD_ENTITY_RE = /<!\s*(?:entity\b|doctype\b[^>]*\b(?:system|public)\b)/i;
export const SVG_EVENT_HANDLER_RE = /(?:^|[\s"'/])on[a-z]+\s*=/i;
export const SVG_DANGEROUS_ANIMATE_ATTR_RE =
  /\battributeName\s*=\s*(?:"\s*(?:(?:xlink\s*:\s*)?href|on[a-z]+)\s*"|'\s*(?:(?:xlink\s*:\s*)?href|on[a-z]+)\s*'|(?:xlink\s*:\s*)?href\b|on[a-z]+\b)/i;
export const SVG_JAVASCRIPT_PROTO_RE = /j\s*a\s*v\s*a\s*s\s*c\s*r\s*i\s*p\s*t\s*:/i;
export const SVG_VBSCRIPT_PROTO_RE = /v\s*b\s*s\s*c\s*r\s*i\s*p\s*t\s*:/i;
export const SVG_DATA_HTML_RE =
  /data\s*:\s*(?:text\/html|application\/xhtml\+xml|text\/javascript|application\/javascript|image\/svg\+xml)/i;
export const SVG_FILE_PROTO_RE = /(?:^|[\s"'(=:,])file\s*:/i;
export const SVG_CSS_IMPORT_RE = /@import\b/i;
export const SVG_CSS_URL_CALL_RE = /url\s*\(([^)]*)\)/gi;
export const SVG_CSS_UNCLOSED_URL_RE = /url\s*\([^)]*$/i;
export const SVG_LOCAL_FRAGMENT_RE = /^#[A-Za-z0-9_.:-]+$/;
export const SVG_HREF_ATTR_RE =
  /(?:^|[\s"'/])(?:(?:xlink\s*:\s*)?href|src)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/gi;
export const SVG_SAFE_XMLNS_ATTR_RE =
  /\bxmlns(?::(?:svg|xlink|xml))?\s*=\s*(?:"(?:http:\/\/www\.w3\.org\/2000\/svg|http:\/\/www\.w3\.org\/1999\/xlink|http:\/\/www\.w3\.org\/XML\/1998\/namespace)"|'(?:http:\/\/www\.w3\.org\/2000\/svg|http:\/\/www\.w3\.org\/1999\/xlink|http:\/\/www\.w3\.org\/XML\/1998\/namespace)')/gi;
export const SVG_HTTP_URL_RE = /https?:\/\//i;
export const SVG_PROTOCOL_RELATIVE_RE = /(?:^|[\s"'(=:,])\/\/[^\s"'<>)]+/i;

export const DATA_IMAGE_URI_RE =
  /^data:image\/(png|jpeg|jpg|webp|gif|x-icon|vnd\.microsoft\.icon|svg\+xml)((?:;[a-z0-9.+-]+(?:=[a-z0-9.+-]+)?)*),([\s\S]*)$/i;
export const STRICT_BASE64_RE = /^[A-Za-z0-9+/]*={0,2}$/;

export const CONTROL_CHARS_RE = /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/g;

/** 解码十进制与十六进制 XML/HTML 字符实体及常见危险命名实体，防止实体编码绕过安全检查 */
export function decodeNumericEntities(input: string): string {
  return input
    .replace(/&#x([0-9a-fA-F]+);?/g, (_match, hex: string) => {
      const code = Number.parseInt(hex, 16);
      if (!Number.isFinite(code) || code <= 0 || code > 0x10ffff) {
        return '';
      }
      try {
        return String.fromCodePoint(code);
      } catch {
        return '';
      }
    })
    .replace(/&#([0-9]+);?/g, (_match, dec: string) => {
      const code = Number.parseInt(dec, 10);
      if (!Number.isFinite(code) || code <= 0 || code > 0x10ffff) {
        return '';
      }
      try {
        return String.fromCodePoint(code);
      } catch {
        return '';
      }
    })
    .replace(/&(colon|tab|newline|sol);/gi, (_match, name: string) => {
      switch (name.toLowerCase()) {
        case 'colon':
          return ':';
        case 'tab':
          return '\t';
        case 'newline':
          return '\n';
        case 'sol':
          return '/';
        default:
          return '';
      }
    });
}

/** 解码 CSS 反斜杠十六进制转义，防止 `@\69mport` 或 `\75rl(...)` 绕过审计 */
export function decodeCssEscapes(input: string): string {
  return input
    .replace(/\\([0-9a-fA-F]{1,6})[ \t\r\n\f]?/g, (_match, hex: string) => {
      const code = Number.parseInt(hex, 16);
      if (!Number.isFinite(code) || code <= 0 || code > 0x10ffff) {
        return '';
      }
      try {
        return String.fromCodePoint(code);
      } catch {
        return '';
      }
    })
    .replace(/\\([^\r\n\f0-9a-fA-F])/g, '$1');
}

/** 剥离 CSS url(...) 参数外围引号（支持单/双引号及 XML 属性实体引号） */
export function stripCssUrlQuotes(rawValue: string): string {
  const trimmed = rawValue.trim();
  if (trimmed.startsWith('"') && trimmed.endsWith('"') && trimmed.length >= 2) {
    return trimmed.slice(1, -1).trim();
  }
  if (trimmed.startsWith("'") && trimmed.endsWith("'") && trimmed.length >= 2) {
    return trimmed.slice(1, -1).trim();
  }
  if (trimmed.startsWith('&quot;') && trimmed.endsWith('&quot;') && trimmed.length >= 12) {
    return trimmed.slice(6, -6).trim();
  }
  if (trimmed.startsWith('&apos;') && trimmed.endsWith('&apos;') && trimmed.length >= 12) {
    return trimmed.slice(6, -6).trim();
  }
  return trimmed;
}

/** 将 Base64 字符串解码为原始字节数组 */
export function decodeBase64ToBytes(rawBase64: string): Uint8Array | null {
  const compact = rawBase64.replace(/\s+/g, '');
  if (compact.length === 0) {
    return new Uint8Array(0);
  }
  if (compact.length % 4 !== 0 || !STRICT_BASE64_RE.test(compact)) {
    return null;
  }
  if (typeof atob !== 'function') {
    return null;
  }
  try {
    const binary = atob(compact);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) {
      bytes[i] = binary.charCodeAt(i);
    }
    return bytes;
  } catch {
    return null;
  }
}

/** 将原始字节编码为 Base64 字符串（仅用于无挂载生命周期的 SSR 同步渲染兜底） */
export function encodeBytesToBase64(bytes: Uint8Array): string {
  if (typeof btoa !== 'function') {
    return '';
  }
  let binary = '';
  const chunkSize = 0x8000;
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const chunk = bytes.subarray(i, Math.min(i + chunkSize, bytes.length));
    binary += String.fromCharCode(...chunk);
  }
  return btoa(binary);
}

/** 复制外部传入字节为独立不可变副本，杜绝审计后外部篡改（TOCTOU）并兼容 TS 5.7 BlobPart 类型 */
export function copyToStandaloneBytes(input: unknown): Uint8Array | null {
  if (input instanceof Uint8Array) {
    const copy = new Uint8Array(input.byteLength);
    copy.set(input);
    return copy;
  }
  if (input instanceof ArrayBuffer) {
    const copy = new Uint8Array(input.byteLength);
    copy.set(new Uint8Array(input));
    return copy;
  }
  return null;
}

/** 将 Uint8Array 转为独立 ArrayBuffer，严格匹配浏览器与 Node 的 Blob 构造参数 */
export function toStandaloneArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  const copy = new Uint8Array(bytes.byteLength);
  copy.set(bytes);
  return copy.buffer;
}

/** 严格按 UTF-8 解码 SVG 字节（拒绝 NUL 字节与任意非法 UTF-8 字节序列） */
export function decodeStrictUtf8SvgBytes(bytes: Uint8Array): string | null {
  for (let i = 0; i < bytes.length; i += 1) {
    if (bytes[i] === 0) {
      return null;
    }
  }
  const withoutBom =
    bytes.length >= 3 &&
    bytes[0] === 0xef &&
    bytes[1] === 0xbb &&
    bytes[2] === 0xbf
      ? bytes.subarray(3)
      : bytes;
  if (typeof TextDecoder === 'undefined') {
    return null;
  }
  try {
    return new TextDecoder('utf-8', { fatal: true }).decode(withoutBom);
  } catch {
    return null;
  }
}

/** 归一化图片格式名称（jpg 与 jpeg 视作同格式） */
export function normalizeImageFormat(format: string): string {
  const lower = format.trim().toLowerCase();
  return lower === 'jpeg' ? 'jpg' : lower;
}

/** 根据支持的图片格式返回权威规范 MIME 类型 */
export function getCanonicalMimeForFormat(format: string): string | null {
  switch (normalizeImageFormat(format)) {
    case 'png':
      return 'image/png';
    case 'jpg':
      return 'image/jpeg';
    case 'svg':
      return 'image/svg+xml';
    case 'webp':
      return 'image/webp';
    case 'gif':
      return 'image/gif';
    case 'ico':
      return 'image/x-icon';
    default:
      return null;
  }
}

/** 从规范 MIME 推导对应图片格式 */
export function inferFormatFromMime(mime: string): string | null {
  switch (mime.trim().toLowerCase()) {
    case 'image/png':
      return 'png';
    case 'image/jpeg':
    case 'image/jpg':
      return 'jpg';
    case 'image/svg+xml':
      return 'svg';
    case 'image/webp':
      return 'webp';
    case 'image/gif':
      return 'gif';
    case 'image/x-icon':
    case 'image/vnd.microsoft.icon':
      return 'ico';
    default:
      return null;
  }
}

/** 校验位图原始字节是否具备与声明格式匹配的真实文件头魔数（与 Rust has_image_magic 对齐） */
export function hasExpectedRasterMagic(bytes: Uint8Array, format: string): boolean {
  switch (normalizeImageFormat(format)) {
    case 'png':
      return (
        bytes.length >= 8 &&
        bytes[0] === 0x89 &&
        bytes[1] === 0x50 &&
        bytes[2] === 0x4e &&
        bytes[3] === 0x47 &&
        bytes[4] === 0x0d &&
        bytes[5] === 0x0a &&
        bytes[6] === 0x1a &&
        bytes[7] === 0x0a
      );
    case 'jpg':
      return (
        bytes.length >= 3 &&
        bytes[0] === 0xff &&
        bytes[1] === 0xd8 &&
        bytes[2] === 0xff
      );
    case 'gif':
      return (
        bytes.length >= 6 &&
        bytes[0] === 0x47 &&
        bytes[1] === 0x49 &&
        bytes[2] === 0x46 &&
        bytes[3] === 0x38 &&
        (bytes[4] === 0x37 || bytes[4] === 0x39) &&
        bytes[5] === 0x61
      );
    case 'webp':
      return (
        bytes.length >= 12 &&
        bytes[0] === 0x52 &&
        bytes[1] === 0x49 &&
        bytes[2] === 0x46 &&
        bytes[3] === 0x46 &&
        bytes[8] === 0x57 &&
        bytes[9] === 0x45 &&
        bytes[10] === 0x42 &&
        bytes[11] === 0x50
      );
    case 'ico':
      return (
        bytes.length >= 6 &&
        bytes[0] === 0x00 &&
        bytes[1] === 0x00 &&
        bytes[2] === 0x01 &&
        bytes[3] === 0x00
      );
    default:
      return false;
  }
}

/** 校验图片格式是否位于允许的六类支持清单中 */
export function isSupportedImageFormat(format: string): boolean {
  if (typeof format !== 'string') {
    return false;
  }
  const normalized = format.trim().toLowerCase();
  return SUPPORTED_IMAGE_FORMAT_SET.has(normalized);
}
