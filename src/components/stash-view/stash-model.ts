// Stash 展示格式化、双源预览解析、Diff 渲染行解析与 Save 表单校验纯逻辑（12B.4）
import type {
  DiffTruncatedReason,
  FileChangeStatus,
  StashDetailResponse,
  StashEntry,
  StashFileDiffPreview,
  StashFileEntry,
  StashFileSource,
} from '$lib/ipc';

const MAX_STASH_MESSAGE_BYTES = 4096;
const UTF8_ENCODER = new TextEncoder();

/** 解析后的单行 Stash Diff 展示模型 */
export interface ParsedStashDiffLine {
  readonly lineNo: number;
  readonly kind: 'meta' | 'hunk' | 'add' | 'del' | 'context';
  readonly text: string;
}

/** Save Stash 表单校验结果 */
export interface StashSaveFormValidation {
  readonly valid: boolean;
  readonly error: string | null;
  readonly byteLength: number;
}

/** 归一化 Stash 文件条目的内容来源（兼容旧版缺省 source 字段） */
export function resolveStashFileSource(file: StashFileEntry): StashFileSource {
  if (file.source !== undefined) {
    return file.source;
  }
  if (file.isUntracked) {
    return 'Untracked';
  }
  if (file.isIndexOnly) {
    return 'IndexOnly';
  }
  return 'Worktree';
}

/** 为 Stash 文件条目生成在详情列表中全局唯一的键（兼容同路径同时存在 Worktree 与 IndexOnly 条目） */
export function getStashFileRowKey(file: StashFileEntry): string {
  return `${file.repoPath}::${resolveStashFileSource(file)}`;
}

/** 返回 Stash 文件来源的简短中文徽标文本 */
export function formatStashSourceLabel(source: StashFileSource): string {
  switch (source) {
    case 'Worktree':
      return '工作区 (Worktree)';
    case 'IndexOnly':
      return '独有暂存 (IndexOnly)';
    case 'Untracked':
      return '未跟踪 (Untracked)';
  }
}

/** 返回文件变更状态单字母或中文短标 */
export function formatStashFileStatusShort(status: FileChangeStatus): string {
  switch (status) {
    case 'Added':
      return 'A';
    case 'Modified':
      return 'M';
    case 'Deleted':
      return 'D';
    case 'Renamed':
      return 'R';
    case 'Copied':
      return 'C';
    case 'TypeChanged':
      return 'T';
    case 'Untracked':
      return '?';
    case 'Conflicted':
      return 'U';
    case 'Unmodified':
      return '·';
  }
}

/** 格式化 Stash 创建时间戳为可读本地日期时间（使用等宽对齐格式） */
export function formatStashTimestamp(timestampMs: number): string {
  if (!Number.isFinite(timestampMs) || timestampMs <= 0) {
    return '未知时间';
  }
  const date = new Date(timestampMs);
  if (Number.isNaN(date.getTime())) {
    return '未知时间';
  }
  const yyyy = String(date.getFullYear());
  const mm = String(date.getMonth() + 1).padStart(2, '0');
  const dd = String(date.getDate()).padStart(2, '0');
  const hh = String(date.getHours()).padStart(2, '0');
  const mi = String(date.getMinutes()).padStart(2, '0');
  return `${yyyy}-${mm}-${dd} ${hh}:${mi}`;
}

/** 格式化 Stash 列表条目展示备注（空备注兜底中文说明） */
export function formatStashDisplayMessage(entry: StashEntry): string {
  const trimmed = entry.message.trim();
  return trimmed.length > 0 ? trimmed : '(无备注)';
}

/**
 * 判断当前 Stash 详情与选中文件是否支持在 `Worktree` 与 `IndexOnly` 两种预览来源间切换：
 * - 当 Stash 包含第二父独有暂存改动（`entry.hasIndexChanges === true`）或文件列表中存在任意 `IndexOnly` 条目，
 *   且当前选中文件不是纯未跟踪文件（`Untracked`）时，允许用户显式在 `Worktree` 与 `IndexOnly` 之间切换预览。
 */
export function evaluateStashPreviewSourceOptions(
  detail: StashDetailResponse | null,
  selectedPreviewPath: string | null,
  selectedPreviewSource: StashFileSource | null,
): {
  readonly canToggleWorktreeAndIndexOnly: boolean;
  readonly hasIndexOnlyForCurrentPath: boolean;
  readonly hasWorktreeForCurrentPath: boolean;
  readonly activeSource: StashFileSource;
} {
  if (detail === null) {
    return {
      canToggleWorktreeAndIndexOnly: false,
      hasIndexOnlyForCurrentPath: false,
      hasWorktreeForCurrentPath: false,
      activeSource: 'Worktree',
    };
  }

  const effectivePath =
    selectedPreviewPath ??
    detail.preview?.repoPath ??
    detail.files[0]?.repoPath ??
    null;

  const matchingEntries =
    effectivePath !== null
      ? detail.files.filter((file) => file.repoPath === effectivePath)
      : [];
  const hasUntrackedOnly =
    matchingEntries.length > 0 &&
    matchingEntries.every((file) => resolveStashFileSource(file) === 'Untracked');
  const hasIndexOnlyForCurrentPath = matchingEntries.some(
    (file) => resolveStashFileSource(file) === 'IndexOnly',
  );
  const hasWorktreeForCurrentPath = matchingEntries.some(
    (file) => resolveStashFileSource(file) === 'Worktree',
  );
  const stashHasAnyIndexOnly =
    detail.entry.hasIndexChanges ||
    detail.files.some((file) => resolveStashFileSource(file) === 'IndexOnly');

  const activeSource: StashFileSource =
    selectedPreviewSource ??
    detail.preview?.source ??
    (detail.preview?.isUntracked
      ? 'Untracked'
      : detail.preview?.isIndexOnly
        ? 'IndexOnly'
        : matchingEntries[0] !== undefined
          ? resolveStashFileSource(matchingEntries[0])
          : 'Worktree');

  const canToggleWorktreeAndIndexOnly =
    effectivePath !== null &&
    !hasUntrackedOnly &&
    (stashHasAnyIndexOnly || hasIndexOnlyForCurrentPath);

  return {
    canToggleWorktreeAndIndexOnly,
    hasIndexOnlyForCurrentPath,
    hasWorktreeForCurrentPath,
    activeSource,
  };
}

/** 将大 Diff 截断原因码翻译为清晰中文说明 */
export function formatStashTruncatedReasons(
  reasons: readonly DiffTruncatedReason[] | undefined,
): string {
  if (!reasons || reasons.length === 0) {
    return '内容过大已截断预览';
  }
  const labels = reasons.map((reason) => {
    switch (reason) {
      case 'MaxBytes':
        return '超出最大预览字节阈值';
      case 'MaxLines':
        return '超出最大预览行数阈值';
      case 'MaxLineChars':
        return '包含超长单行已截断';
    }
  });
  return labels.join('、');
}

/** 将 Stash 单文件 Diff 文本解析为结构化展示行 */
export function parseStashDiffPreviewLines(
  preview: StashFileDiffPreview | null | undefined,
): ParsedStashDiffLine[] {
  if (!preview || preview.isBinary || preview.diffText.length === 0) {
    return [];
  }
  const rawLines = preview.diffText.replace(/\r\n/g, '\n').split('\n');
  // 去掉末尾空终止行
  if (rawLines.length > 0 && rawLines[rawLines.length - 1] === '') {
    rawLines.pop();
  }
  return rawLines.map((text, idx) => {
    let kind: ParsedStashDiffLine['kind'] = 'context';
    if (text.startsWith('@@')) {
      kind = 'hunk';
    } else if (
      text.startsWith('diff --git ') ||
      text.startsWith('index ') ||
      text.startsWith('--- ') ||
      text.startsWith('+++ ') ||
      text.startsWith('new file mode ') ||
      text.startsWith('deleted file mode ') ||
      text.startsWith('rename from ') ||
      text.startsWith('rename to ')
    ) {
      kind = 'meta';
    } else if (text.startsWith('+')) {
      kind = 'add';
    } else if (text.startsWith('-')) {
      kind = 'del';
    }
    return {
      lineNo: idx + 1,
      kind,
      text,
    };
  });
}

/** 校验 Save Stash 自定义备注输入（与 Wave 3A `validateStashSaveRequest` 严格对称） */
export function validateStashSaveMessageInput(
  rawMessage: string,
): StashSaveFormValidation {
  const byteLength = UTF8_ENCODER.encode(rawMessage).length;
  if (byteLength > MAX_STASH_MESSAGE_BYTES) {
    return {
      valid: false,
      error: `备注长度超出上限（${byteLength} / ${MAX_STASH_MESSAGE_BYTES} 字节）。`,
      byteLength,
    };
  }
  if (/[\x00-\x1f\x7f]/.test(rawMessage)) {
    return {
      valid: false,
      error: '备注不得包含换行符或控制字符。',
      byteLength,
    };
  }
  return {
    valid: true,
    error: null,
    byteLength,
  };
}
