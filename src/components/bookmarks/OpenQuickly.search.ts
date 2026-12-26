import type { CommandError } from '$lib/ipc';
import type {
  OpenQuicklyKeyEventLike,
  OpenQuicklyShortcutOptions,
  OpenQuicklyCandidate,
  OpenQuicklyKeyAction,
  OpenQuicklyFocusableTarget,
} from './OpenQuickly.types';

/** 检测当前宿主平台类型 */
export function detectOpenQuicklyPlatform(): 'macos' | 'windows' | 'linux' {
  if (typeof navigator === 'undefined') {
    return 'macos';
  }
  const source = `${navigator.platform ?? ''} ${navigator.userAgent ?? ''}`;
  if (/Mac|iPhone|iPad|iPod/i.test(source)) {
    return 'macos';
  }
  if (/Win/i.test(source)) {
    return 'windows';
  }
  return 'linux';
}

/** 判断路径是否明确呈 Windows 盘符绝对路径（C:\... 或 C:/...）或 UNC 形态（盘符相对路径仅在 Windows 宿主下解析，P2-03） */
function isExplicitWindowsPath(rawPath: string): boolean {
  return /^[A-Za-z]:[\\/]/.test(rawPath) || rawPath.startsWith('\\\\');
}

/**
 * 按宿主路径语义归一化比较键（不改动传给后端的原始路径，绝不盲目 trim 破坏合法路径字符，R1-P1-16）：
 * - POSIX（macOS / Linux）下反斜杠 `\` 为合法文件名字符，绝不无条件替换为 `/`；
 * - 仅在 Windows 宿主或明确 Windows 路径形态（盘符 / UNC）下将 `\` 规范为 `/`；
 * - 保留根目录（`/`、`C:/`、`//`），仅剥除非根目录尾随目录分隔符。
 */
export function normalizeOpenQuicklyPathKey(
  rawPath: string,
  platform?: 'macos' | 'windows' | 'linux',
): string {
  const resolvedPlatform = platform ?? detectOpenQuicklyPlatform();
  const treatBackslashAsSeparator =
    resolvedPlatform === 'windows' || isExplicitWindowsPath(rawPath);

  if (treatBackslashAsSeparator) {
    let replaced = rawPath.replace(/\\/g, '/');
    if (/^[a-z]:/.test(replaced)) {
      replaced = `${replaced[0].toUpperCase()}${replaced.slice(1)}`;
    }
    if (replaced === '/' || replaced === '//' || /^[A-Z]:\/$/.test(replaced)) {
      return replaced;
    }
    if (/^\/+$/.test(replaced)) {
      return '/';
    }
    return replaced.replace(/\/+$/, '');
  }

  if (/^\/+$/.test(rawPath)) {
    return '/';
  }
  return rawPath.replace(/\/+$/, '');
}

export function formatBranchShortName(headRef: string | null): string | null {
  if (headRef === null) {
    return null;
  }
  const trimmed = headRef.trim();
  if (trimmed.length === 0) {
    return null;
  }
  if (trimmed.startsWith('refs/heads/')) {
    return trimmed.slice('refs/heads/'.length);
  }
  if (trimmed.startsWith('refs/remotes/')) {
    return trimmed.slice('refs/remotes/'.length);
  }
  if (trimmed.startsWith('refs/tags/')) {
    return trimmed.slice('refs/tags/'.length);
  }
  return trimmed;
}

export function derivePathTitle(
  rawPath: string,
  platform?: 'macos' | 'windows' | 'linux',
): string {
  if (rawPath.trim().length === 0) {
    return 'Repository';
  }
  const normalized = normalizeOpenQuicklyPathKey(rawPath, platform);
  if (normalized.length === 0) {
    return 'Repository';
  }
  const parts = normalized.split('/').filter((segment) => segment.length > 0);
  return parts[parts.length - 1] ?? normalized;
}

export function containsControlChar(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) {
      return true;
    }
  }
  return false;
}

export function sanitizeOpenQuicklyError(error: CommandError): CommandError {
  const redactedMessage = error.message
    .replace(/([a-zA-Z][a-zA-Z0-9+.-]*:\/\/[^/\s:@]+):[^@\s/]+@/g, '$1:***@')
    .replace(/\b(Bearer\s+)[A-Za-z0-9._~+/=-]{8,}/gi, '$1***');
  if (redactedMessage === error.message) {
    return error;
  }
  return {
    ...error,
    message: redactedMessage,
  };
}

/** 判断字符位置是否位于词首或路径分隔边界 */
function isBoundaryIndex(text: string, index: number): boolean {
  if (index === 0) {
    return true;
  }
  const prev = text[index - 1];
  return (
    prev === '/' ||
    prev === '\\' ||
    prev === '-' ||
    prev === '_' ||
    prev === '.' ||
    prev === ' '
  );
}

/**
 * 计算实时模糊检索得分（不区分大小写）：
 * - 精确匹配 > 前缀匹配 > 词边界连续子串 > 普通连续子串 > 顺序子序列模糊匹配；
 * - 返回 0 表示不匹配。
 */
export function computeFuzzyMatchScore(query: string, target: string): number {
  const q = query.trim().toLowerCase();
  if (q.length === 0) {
    return 1;
  }
  const t = target.trim().toLowerCase();
  if (t.length === 0) {
    return 0;
  }

  if (t === q) {
    return 1000;
  }
  if (t.startsWith(q)) {
    return 840 - Math.min(120, t.length - q.length);
  }

  const subIdx = t.indexOf(q);
  if (subIdx !== -1) {
    const boundaryBonus = isBoundaryIndex(t, subIdx) ? 160 : 0;
    return 520 + boundaryBonus - Math.min(160, subIdx * 2);
  }

  // 顺序子序列模糊匹配：连续命中与词边界命中获得加分
  let qi = 0;
  let score = 0;
  let consecutive = 0;
  let firstMatchIdx = -1;

  for (let ti = 0; ti < t.length && qi < q.length; ti += 1) {
    if (t[ti] === q[qi]) {
      if (firstMatchIdx === -1) {
        firstMatchIdx = ti;
      }
      consecutive += 1;
      score += 18 + consecutive * 10 + (isBoundaryIndex(t, ti) ? 24 : 0);
      qi += 1;
    } else {
      consecutive = 0;
    }
  }

  if (qi !== q.length) {
    return 0;
  }

  const spanPenalty = Math.min(120, Math.max(0, t.length - q.length));
  const startPenalty = Math.min(60, Math.max(0, firstMatchIdx));
  return Math.max(10, score - spanPenalty - startPenalty);
}

/** 判断输入是否明确为直接文件系统路径（绝对路径、~、./、../、Windows 盘符或 UNC，不盲目 trim） */
export function isExplicitDirectRepoPath(
  rawQuery: string,
  platform?: 'macos' | 'windows' | 'linux',
): boolean {
  if (
    rawQuery.length === 0 ||
    rawQuery.trim().length === 0 ||
    containsControlChar(rawQuery)
  ) {
    return false;
  }
  const resolvedPlatform = platform ?? detectOpenQuicklyPlatform();
  if (
    rawQuery.startsWith('/') ||
    rawQuery.startsWith('~/') ||
    rawQuery === '~' ||
    rawQuery.startsWith('./') ||
    rawQuery.startsWith('../') ||
    /^[A-Za-z]:[\\/]/.test(rawQuery) ||
    rawQuery.startsWith('\\\\')
  ) {
    return true;
  }
  if (
    resolvedPlatform === 'windows' &&
    (rawQuery.startsWith('.\\') ||
      rawQuery.startsWith('..\\') ||
      rawQuery.startsWith('~\\'))
  ) {
    return true;
  }
  return false;
}

/** 判断输入检索词是否形似本地文件系统路径（按宿主语义区分 POSIX 反斜杠与 Windows 分隔符，不盲目 trim） */
export function isLikelyDirectRepoPath(
  rawQuery: string,
  platform?: 'macos' | 'windows' | 'linux',
): boolean {
  if (
    rawQuery.length === 0 ||
    rawQuery.trim().length === 0 ||
    containsControlChar(rawQuery)
  ) {
    return false;
  }
  const resolvedPlatform = platform ?? detectOpenQuicklyPlatform();
  if (isExplicitDirectRepoPath(rawQuery, resolvedPlatform)) {
    return true;
  }
  if (rawQuery.includes('/')) {
    return true;
  }
  if (resolvedPlatform === 'windows' && rawQuery.includes('\\')) {
    return true;
  }
  return false;
}

/** 判断给定键盘事件是否为 Open Quickly 唤起快捷键（Cmd+Shift+O / Ctrl+Shift+O，Windows 同时支持官方 Ctrl+O） */
export function isOpenQuicklyShortcut(
  event: OpenQuicklyKeyEventLike,
  options?: OpenQuicklyShortcutOptions,
): boolean {
  if (event.defaultPrevented || event.repeat) {
    return false;
  }
  if (event.altKey) {
    return false;
  }
  const isKeyO =
    event.code === 'KeyO' ||
    (typeof event.key === 'string' && event.key.toLowerCase() === 'o');
  if (!isKeyO) {
    return false;
  }

  const meta = event.metaKey === true;
  const ctrl = event.ctrlKey === true;
  const shift = event.shiftKey === true;

  // macOS Cmd+Shift+O 与跨平台 Ctrl+Shift+O 均支持唤起
  if (meta && shift && !ctrl) {
    return true;
  }
  if (ctrl && shift && !meta) {
    return true;
  }

  // 对齐官方 Tower Windows 快捷键 Ctrl+O（仅在 Windows 平台或显式启用时生效，绝不误截 macOS Cmd+O）
  const platform = options?.platform ?? detectOpenQuicklyPlatform();
  const allowWindowsCtrlO =
    options?.allowWindowsCtrlO ?? platform === 'windows';
  if (allowWindowsCtrlO && ctrl && !shift && !meta) {
    return true;
  }

  return false;
}

/** 循环计算候选列表的下一个高亮索引（供 ArrowUp / ArrowDown 循环连选使用） */
export function wrapCandidateIndex(
  currentIndex: number,
  delta: number,
  count: number,
): number {
  if (count <= 0) {
    return -1;
  }
  if (currentIndex < 0 || currentIndex >= count) {
    return delta >= 0 ? 0 : count - 1;
  }
  return (((currentIndex + delta) % count) + count) % count;
}

/** 根据按键裁决 Open Quickly 面板内的导航、确认打开或 Escape 关闭意图 */
export function resolveOpenQuicklyKeyAction(
  candidates: readonly OpenQuicklyCandidate[],
  activeIndex: number,
  event: OpenQuicklyKeyEventLike,
): OpenQuicklyKeyAction {
  if (event.key === 'Escape') {
    return { type: 'close' };
  }
  if (event.key === 'ArrowDown') {
    return {
      type: 'move',
      nextIndex: wrapCandidateIndex(activeIndex, 1, candidates.length),
    };
  }
  if (event.key === 'ArrowUp') {
    return {
      type: 'move',
      nextIndex: wrapCandidateIndex(activeIndex, -1, candidates.length),
    };
  }
  if (event.key === 'Home' && candidates.length > 0) {
    return { type: 'move', nextIndex: 0 };
  }
  if (event.key === 'End' && candidates.length > 0) {
    return { type: 'move', nextIndex: candidates.length - 1 };
  }
  if (event.key === 'Enter') {
    const candidate =
      activeIndex >= 0 && activeIndex < candidates.length
        ? candidates[activeIndex]
        : (candidates[0] ?? null);
    return { type: 'confirm', candidate };
  }
  return { type: 'none' };
}

/** 安全捕获拥有 focus() 方法的 DOM 元素，供 Escape/关闭后精准恢复焦点（零不安全类型强转） */
export function captureRestoreFocusTarget(
  element: unknown,
): OpenQuicklyFocusableTarget | null {
  if (element === null || element === undefined || typeof element !== 'object') {
    return null;
  }
  const focusFn: unknown = Reflect.get(element, 'focus');
  if (typeof focusFn !== 'function') {
    return null;
  }
  return {
    focus() {
      Reflect.apply(focusFn, element, []);
    },
  };
}
