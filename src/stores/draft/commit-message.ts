// 提交信息解析、长度统计、Hook 日志提取与错误指引

import type { AppError, ParsedCommitPreview, ParsedFenceLine } from './types';

export function countCodePoints(text: string): number {
  return [...text].length;
}

/** 计算正文各行中的最大字符数（空正文返回 0） */
export function computeBodyMaxLineLength(body: string): number {
  if (body.length === 0) {
    return 0;
  }
  const normalized = body.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  let maxLen = 0;
  for (const line of normalized.split('\n')) {
    const len = countCodePoints(line);
    if (len > maxLen) {
      maxLen = len;
    }
  }
  return maxLen;
}

/** 解析已 trim 的单行 Markdown 围栏头或尾（与 Rust `parse_fence_line` 逐字符一致） */
export function parseFenceLine(trimmed: string): ParsedFenceLine | null {
  if (trimmed.length < 3) {
    return null;
  }
  const first = trimmed[0];
  if (first !== '`' && first !== '~') {
    return null;
  }

  let len = 0;
  while (len < trimmed.length && trimmed[len] === first) {
    len += 1;
  }
  if (len < 3) {
    return null;
  }

  const info = trimmed.slice(len).trim();
  // CommonMark 规则：反引号围栏的 info string 中不得包含反引号，避免误伤行内代码
  if (first === '`' && info.includes('`')) {
    return null;
  }

  return { char: first, length: len, info };
}

/** 仅剥离成对包裹整段文本的最外层 Markdown 代码块围栏（与 Rust `strip_outer_commit_fence` 逐字符一致） */
export function stripOuterMarkdownFence(raw: string): string {
  const normalized = raw.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  const lines = normalized.split('\n');

  let firstNonBlank = -1;
  for (let i = 0; i < lines.length; i += 1) {
    if (lines[i].trim().length > 0) {
      firstNonBlank = i;
      break;
    }
  }
  if (firstNonBlank === -1) {
    return raw;
  }

  let lastNonBlank = -1;
  for (let i = lines.length - 1; i >= firstNonBlank; i -= 1) {
    if (lines[i].trim().length > 0) {
      lastNonBlank = i;
      break;
    }
  }
  if (lastNonBlank <= firstNonBlank) {
    return raw;
  }

  const openFence = parseFenceLine(lines[firstNonBlank].trim());
  if (openFence === null) {
    return raw;
  }

  const closeFence = parseFenceLine(lines[lastNonBlank].trim());
  if (
    closeFence === null ||
    closeFence.char !== openFence.char ||
    closeFence.length < openFence.length ||
    closeFence.info !== ''
  ) {
    return raw;
  }

  // 按嵌套深度追踪同字符且宽度 >= 外层的围栏：支持同宽子代码块，同时拒绝独立双代码块误剥离
  let depth = 1;
  for (let i = firstNonBlank + 1; i < lastNonBlank; i += 1) {
    const fence = parseFenceLine(lines[i].trim());
    if (fence === null) {
      continue;
    }
    if (fence.char === openFence.char && fence.length >= openFence.length) {
      if (fence.info.length === 0) {
        depth -= 1;
        if (depth === 0) {
          return raw;
        }
      } else {
        depth += 1;
      }
    }
  }

  if (depth !== 1) {
    return raw;
  }

  return lines.slice(firstNonBlank + 1, lastNonBlank).join('\n');
}

/** 确定性解析流式文本：剥离最外层围栏后取首非空行为 Subject，仅消费标题后唯一约定空行分隔符并完整保留正文首尾空行与换行 */
export function parseCommitMessagePreview(raw: string): ParsedCommitPreview {
  const stripped = stripOuterMarkdownFence(raw);
  const normalized = stripped.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  const lines = normalized.split('\n');

  let subjectIdx = -1;
  for (let i = 0; i < lines.length; i += 1) {
    if (lines[i].trim().length > 0) {
      subjectIdx = i;
      break;
    }
  }

  if (subjectIdx === -1) {
    return { subject: '', body: '' };
  }

  const subject = lines[subjectIdx].trim();
  const rest = lines.slice(subjectIdx + 1);
  const hasNonBlankBody = rest.some((line) => line.trim().length > 0);
  if (!hasNonBlankBody) {
    return { subject, body: '' };
  }

  // 仅当标题后第一行为空白行时消费这唯一 1 行作为约定分隔符，正文内部与首尾空行全部保留
  const bodyLines = rest[0].trim().length === 0 ? rest.slice(1) : rest;
  return { subject, body: bodyLines.join('\n') };
}

/** 与 Rust `parse_commit_message` 对齐的导出别名 */
export const parseCommitMessage = parseCommitMessagePreview;

/** 从结构化 AppError.details 中提取脱敏后的 stderr 与可选流截断说明 */
export function extractErrorStderr(error: AppError | null): string | null {
  if (error === null || error.details === null || typeof error.details !== 'object') {
    return null;
  }

  const record = error.details as Record<string, unknown>;
  const parts: string[] = [];

  if (typeof record.stderr === 'string' && record.stderr.trim().length > 0) {
    parts.push(record.stderr.replace(/\r\n/g, '\n').replace(/\r/g, '\n'));
  }

  if (
    typeof record.hookStreamNote === 'string' &&
    record.hookStreamNote.trim().length > 0
  ) {
    const note = record.hookStreamNote.trim();
    if (!parts.some((chunk) => chunk.includes(note))) {
      parts.push(note);
    }
  }

  return parts.length > 0 ? parts.join('\n') : null;
}

/** 将多行 stderr 拆分为用于 Hook 面板展示的日志行数组 */
export function extractHookLogLines(stderr: string | null): string[] {
  if (stderr === null || stderr.trim().length === 0) {
    return [];
  }
  const normalized = stderr.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  const lines = normalized.split('\n');
  while (lines.length > 0 && lines[lines.length - 1].length === 0) {
    lines.pop();
  }
  return lines;
}

/** 为提交失败错误生成简洁客观的中文操作指引 */
export function getCommitErrorGuidance(error: AppError): string {
  switch (error.code) {
    case 'HookFailed':
      return '本地 Git Hook 拒绝了本次提交。已完整保留提交草稿，请查看下方 stderr 输出并确认最新仓库快照后重试，或按需勾选 --no-verify 仅跳过可跳过客户端钩子。';
    case 'ExternalLock':
      return '检测到外部 Git 进程持有锁文件（如 index.lock），未自动删锁。已保留提交草稿，请等待外部操作完成后重试。';
    case 'StaleState':
      return '仓库 HEAD 或暂存区已在外部发生变化。已保留提交草稿，请刷新并确认最新暂存内容后重试提交。';
    case 'RepoConflict':
      return '当前工作区存在未解决的合并冲突，无法直接提交。已保留提交草稿，请先解决冲突并暂存。';
    case 'InvalidInput':
      return '提交参数或当前暂存状态不满足要求，已保留草稿，请检查后重试。';
    case 'Cancelled':
      return '提交操作已取消，当前草稿内容已完整保留。';
    case 'GitCliFailed':
      return 'Git 提交命令返回非零退出码，已保留草稿，请展开下方详细输出排查原因。';
    case 'AuthFailed':
      return '身份或签名校验失败，已保留草稿，请检查本机签名密钥与认证配置。';
    case 'IoError':
      return '本地文件读写失败，已保留草稿，请检查磁盘与目录权限。';
    case 'NotImplemented':
      return '当前功能尚未接入。';
    case 'SerializationError':
      return '前后端数据序列化异常，请检查请求参数。';
    case 'Internal':
      return '提交执行期间发生内部错误，草稿内容已完整保留。';
  }
}
