// 提交作者本地确定性头像占位模型
// 严格仅基于 authorName 在本地计算确定性缩写与语义色索引，绝不接触作者邮箱、绝不生成或请求任何外部图片 URL。

/** 头像语义色盘数量（与 src/app.css 的 --commit-avatar-*-0..7 一一对应） */
export const COMMIT_AUTHOR_AVATAR_PALETTE_SIZE = 8;

/** 本地确定性头像展示数据 */
export interface CommitAuthorAvatarModel {
  /** 1-2 字符确定性缩写（缺失时回退为 "?"） */
  initials: string;
  /** 语义色盘索引（0..paletteSize-1） */
  paletteIndex: number;
  /** 是否为缺失作者名触发的中性回退占位 */
  isFallback: boolean;
  /** 经清洗的非邮箱展示名称（空值时为空串） */
  displayName: string;
}

const HAN_CHAR_RE = /\p{Script=Han}/u;
const WORD_CHAR_RE = /[\p{L}\p{N}]/u;

/**
 * 清洗作者名用于头像提取：
 * 若输入意外为邮箱形式（如 "alice@example.com"），仅截断保留 "@" 之前的本地前缀，
 * 严禁将域名或完整邮箱字符串暴露至头像缩写与哈希语义中。
 */
function sanitizeAuthorNameInput(authorName: string | null | undefined): string {
  if (typeof authorName !== 'string') {
    return '';
  }
  const trimmed = authorName.trim();
  if (trimmed.length === 0) {
    return '';
  }
  const atIndex = trimmed.indexOf('@');
  const withoutEmailDomain = atIndex >= 0 ? trimmed.slice(0, atIndex).trim() : trimmed;
  return withoutEmailDomain;
}

/** 提取字符串中首个有效字母/数字/汉字字符 */
function firstReadableChar(segment: string): string {
  for (const ch of segment) {
    if (WORD_CHAR_RE.test(ch)) {
      return ch;
    }
  }
  return '';
}

/** 提取字符串中全部有效字母/数字/汉字字符列表 */
function collectReadableChars(text: string): string[] {
  const chars: string[] = [];
  for (const ch of text) {
    if (WORD_CHAR_RE.test(ch)) {
      chars.push(ch);
    }
  }
  return chars;
}

/**
 * 基于 authorName 确定性提取 1-2 字符头像缩写：
 * - 多词英文/拼音/分隔名（如 "Alice Dev"、"jane-doe"）：取首词首字母 + 末词首字母并转大写（"AD"、"JD"）；
 * - 中文姓名/词组（如 "风堇"、"张小凡"）：取前 2 个汉字（单字取 1 字）；
 * - 单词英文/数字名（如 "Alice"、"kurisu"）：取前 2 个字符并转大写（"AL"、"KU"）；
 * - 缺失或无有效可读字符时返回 "?"。
 */
export function extractAuthorInitials(authorName: string | null | undefined): string {
  const cleaned = sanitizeAuthorNameInput(authorName);
  if (cleaned.length === 0) {
    return '?';
  }

  const segments = cleaned
    .split(/[\s._\-/]+/)
    .map((part) => part.trim())
    .filter((part) => firstReadableChar(part).length > 0);

  if (segments.length >= 2) {
    const first = firstReadableChar(segments[0]);
    const last = firstReadableChar(segments[segments.length - 1]);
    const combined = `${first}${last}`;
    if (combined.length > 0) {
      return HAN_CHAR_RE.test(combined) ? combined : combined.toUpperCase();
    }
  }

  const readable = collectReadableChars(cleaned);
  if (readable.length === 0) {
    return '?';
  }

  if (readable.some((ch) => HAN_CHAR_RE.test(ch))) {
    const hanOnly = readable.filter((ch) => HAN_CHAR_RE.test(ch));
    const chosen = hanOnly.length >= 2 ? hanOnly.slice(0, 2) : readable.slice(0, 2);
    return chosen.join('');
  }

  return readable.slice(0, 2).join('').toUpperCase();
}

/**
 * 使用纯本地 FNV-1a 32 位哈希将作者名确定性映射到语义色盘索引：
 * 纯文本计算、跨平台确定、零网络请求。
 */
export function hashAuthorNameToPaletteIndex(
  authorName: string | null | undefined,
  paletteSize = COMMIT_AUTHOR_AVATAR_PALETTE_SIZE,
): number {
  const safePalette =
    typeof paletteSize === 'number' && Number.isFinite(paletteSize)
      ? Math.max(1, Math.floor(paletteSize))
      : COMMIT_AUTHOR_AVATAR_PALETTE_SIZE;
  const cleaned = sanitizeAuthorNameInput(authorName).toLowerCase();
  if (cleaned.length === 0) {
    return 0;
  }

  let hash = 0x811c9dc5;
  for (let i = 0; i < cleaned.length; i += 1) {
    hash ^= cleaned.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash % safePalette;
}

/** 构建本地确定性作者头像占位展示模型 */
export function buildAuthorAvatarModel(
  authorName: string | null | undefined,
  paletteSize = COMMIT_AUTHOR_AVATAR_PALETTE_SIZE,
): CommitAuthorAvatarModel {
  const displayName = sanitizeAuthorNameInput(authorName);
  const initials = extractAuthorInitials(authorName);
  const isFallback = initials === '?';
  const paletteIndex = isFallback
    ? 0
    : hashAuthorNameToPaletteIndex(displayName, paletteSize);

  return {
    initials,
    paletteIndex,
    isFallback,
    displayName,
  };
}
