
// 提交详情父节点/文件状态/复制摘要格式化纯逻辑
import type { FileChangeStatus } from '$lib/ipc';
import type {
  CommitDetailResponse,
  CommitFileEntry,
  CommitParentSummary,
} from '$lib/ipc_m11';
import {
  formatCommitTimestamp,
  type FormatCommitTimestampOptions,
} from './commit-list-refs';
import type { CommitFileStatusBadge, CommitParentMode } from './commit-details-types';

/** 解析提交详情中的全部父节点摘要（缺省 parents 时从 parentOids 自动兜底） */
export function resolveCommitParents(
  detail: CommitDetailResponse,
): CommitParentSummary[] {
  if (detail.parents.length > 0) {
    return detail.parents;
  }
  return detail.parentOids.map((oid) => ({
    oid,
    shortOid: oid.slice(0, 7),
    subject: '',
  }));
}

/** 判断当前提交父节点形态：根提交（0 父）/ 普通提交（1 父）/ 合并提交（2+ 父） */
export function getCommitParentMode(detail: CommitDetailResponse): CommitParentMode {
  const count = Math.max(detail.parents.length, detail.parentOids.length);
  if (count === 0) {
    return 'root';
  }
  if (count === 1) {
    return 'single';
  }
  return 'merge';
}

/** 将提交变更文件状态映射为紧凑单字母徽标与中文语义 */
export function getCommitFileStatusBadge(
  status: FileChangeStatus,
): CommitFileStatusBadge {
  switch (status) {
    case 'Unmodified':
      return { status, code: '·', label: '未变更', tone: 'neutral' };
    case 'Untracked':
      return { status, code: '?', label: '未跟踪', tone: 'untracked' };
    case 'Added':
      return { status, code: 'A', label: '新增', tone: 'added' };
    case 'Modified':
      return { status, code: 'M', label: '修改', tone: 'modified' };
    case 'Deleted':
      return { status, code: 'D', label: '删除', tone: 'deleted' };
    case 'Renamed':
      return { status, code: 'R', label: '重命名', tone: 'renamed' };
    case 'Copied':
      return { status, code: 'C', label: '复制', tone: 'added' };
    case 'TypeChanged':
      return { status, code: 'T', label: '类型变更', tone: 'modified' };
    case 'Conflicted':
      return { status, code: '!', label: '冲突', tone: 'conflicted' };
  }
}

/** 格式化提交文件增删行统计文案 */
export function formatCommitDiffStats(file: CommitFileEntry): string {
  if (file.additions === null && file.deletions === null) {
    return '二进制';
  }
  const adds = file.additions ?? 0;
  const dels = file.deletions ?? 0;
  return `+${adds} -${dels}`;
}

/** 组装用于 edit.copy（commit_list 作用域）的提交详情纯文本摘要（默认使用本地时区，可注入时区选项供单测） */
export function formatCommitCopySummary(
  detail: CommitDetailResponse,
  timestampOptions?: FormatCommitTimestampOptions,
): string {
  const lines: string[] = [
    `commit ${detail.commitOid}`,
    `Author: ${detail.authorName} <${detail.authorEmail}>`,
    `Date:   ${formatCommitTimestamp(detail.authorTimestampSec, timestampOptions)}`,
    '',
    detail.subject,
  ];
  if (detail.body.length > 0) {
    lines.push('', detail.body);
  }
  return lines.join('\n');
}
