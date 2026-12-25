
// 提交历史 ref 徽标解析、筛选选项、分页去重与时间格式化纯逻辑
import {
  MAX_HISTORY_PAGE_LIMIT,
  type CommitSummaryEntry,
  type RefTreeSnapshot,
} from '$lib/ipc_m11';
import {
  DEFAULT_HISTORY_PAGE_LIMIT,
  type CommitRefBadge,
  type CommitRefBadgeKind,
  type CommitRefFilterOption,
} from './commit-list-types';

const DEFAULT_COMMON_REMOTE_PREFIXES: readonly string[] = ['origin', 'upstream'];

/** 规范化提交 OID 为小写去空白字符串 */
export function normalizeCommitOid(oid: string): string {
  return oid.trim().toLowerCase();
}

/** 将分页条数钳位到后端冻结范围 `1..=MAX_HISTORY_PAGE_LIMIT` */
export function clampHistoryPageLimit(limit: number | undefined): number {
  if (typeof limit !== 'number' || !Number.isFinite(limit)) {
    return DEFAULT_HISTORY_PAGE_LIMIT;
  }
  const floored = Math.floor(limit);
  if (floored < 1) {
    return 1;
  }
  if (floored > MAX_HISTORY_PAGE_LIMIT) {
    return MAX_HISTORY_PAGE_LIMIT;
  }
  return floored;
}

/** 规范化可选引用筛选字符串（空或纯空白统一归为 null，表示默认 HEAD） */
export function normalizeRefName(refName: string | null | undefined): string | null {
  if (typeof refName !== 'string') {
    return null;
  }
  const trimmed = refName.trim();
  return trimmed.length > 0 ? trimmed : null;
}

/**
 * 严格按规范化 OID 去重合并分页提交条目：
 * 保留原有顺序，杜绝同时间戳提交在游标跨页边界重复出现或遗漏。
 */
export function deduplicateCommitEntries(
  existing: readonly CommitSummaryEntry[],
  incoming: readonly CommitSummaryEntry[],
): CommitSummaryEntry[] {
  const merged: CommitSummaryEntry[] = [];
  const seenOids = new Set<string>();

  for (const entry of existing) {
    const key = normalizeCommitOid(entry.oid);
    if (key.length === 0 || seenOids.has(key)) {
      continue;
    }
    seenOids.add(key);
    merged.push(entry);
  }

  for (const entry of incoming) {
    const key = normalizeCommitOid(entry.oid);
    if (key.length === 0 || seenOids.has(key)) {
      continue;
    }
    seenOids.add(key);
    merged.push(entry);
  }

  return merged;
}

/**
 * 解析提交引用徽标列表（兼容后端 `parse_decorate_badges` 短名格式与完整 `refs/*` 路径），
 * 区分 HEAD、本地分支、远程分支与标签四类徽标并去重。
 */
export function parseCommitRefBadges(
  refBadges: readonly string[],
  options?: {
    isHead?: boolean;
    refs?: RefTreeSnapshot | null;
    remoteNames?: readonly string[];
  },
): CommitRefBadge[] {
  const knownLocalNames = new Set<string>();
  const knownRemoteNames = new Set<string>();
  const remotePrefixes = new Set<string>(options?.remoteNames ?? []);

  if (options?.refs) {
    for (const local of options.refs.localBranches) {
      knownLocalNames.add(local.shortName);
      knownLocalNames.add(local.fullName);
    }
    for (const remote of options.refs.remoteBranches) {
      knownRemoteNames.add(remote.shortName);
      knownRemoteNames.add(remote.fullName);
      if (remote.remoteName && remote.remoteName.trim().length > 0) {
        remotePrefixes.add(remote.remoteName.trim());
      }
    }
  }

  const useFallbackRemotePrefixes =
    !options?.refs && (!options?.remoteNames || options.remoteNames.length === 0);

  const parsed: CommitRefBadge[] = [];
  const seenKeys = new Set<string>();
  let hasHeadBadge = false;

  const pushBadge = (badge: CommitRefBadge): void => {
    const dedupeKey = `${badge.kind}:${badge.label}`;
    if (seenKeys.has(dedupeKey)) {
      return;
    }
    seenKeys.add(dedupeKey);
    if (badge.kind === 'head') {
      hasHeadBadge = true;
    }
    parsed.push(badge);
  };

  for (const rawInput of refBadges) {
    const raw = rawInput.trim();
    if (raw.length === 0) {
      continue;
    }

    if (raw === 'HEAD') {
      pushBadge({ raw, label: 'HEAD', kind: 'head' });
      continue;
    }

    if (raw.startsWith('HEAD -> ')) {
      const target = raw.slice('HEAD -> '.length).trim();
      const shortTarget = target.startsWith('refs/heads/')
        ? target.slice('refs/heads/'.length)
        : target;
      pushBadge({
        raw,
        label: shortTarget.length > 0 ? `HEAD -> ${shortTarget}` : 'HEAD',
        kind: 'head',
      });
      continue;
    }

    if (raw.startsWith('tag: ')) {
      const tagTarget = raw.slice('tag: '.length).trim();
      const shortTag = tagTarget.startsWith('refs/tags/')
        ? tagTarget.slice('refs/tags/'.length)
        : tagTarget;
      if (shortTag.length > 0) {
        pushBadge({ raw, label: shortTag, kind: 'tag' });
      }
      continue;
    }

    if (raw.startsWith('refs/tags/')) {
      const shortTag = raw.slice('refs/tags/'.length);
      if (shortTag.length > 0) {
        pushBadge({ raw, label: shortTag, kind: 'tag' });
      }
      continue;
    }

    if (raw.startsWith('refs/remotes/')) {
      const shortRemote = raw.slice('refs/remotes/'.length);
      if (shortRemote.length > 0) {
        pushBadge({ raw, label: shortRemote, kind: 'remote' });
      }
      continue;
    }

    if (raw.startsWith('refs/heads/')) {
      const shortLocal = raw.slice('refs/heads/'.length);
      if (shortLocal.length > 0) {
        pushBadge({ raw, label: shortLocal, kind: 'local' });
      }
      continue;
    }

    if (knownRemoteNames.has(raw) && !knownLocalNames.has(raw)) {
      pushBadge({ raw, label: raw, kind: 'remote' });
      continue;
    }

    if (knownLocalNames.has(raw)) {
      pushBadge({ raw, label: raw, kind: 'local' });
      continue;
    }

    let matchedRemotePrefix = false;
    const prefixCandidates = useFallbackRemotePrefixes
      ? DEFAULT_COMMON_REMOTE_PREFIXES
      : [...remotePrefixes];
    for (const prefix of prefixCandidates) {
      if (raw.startsWith(`${prefix}/`)) {
        matchedRemotePrefix = true;
        break;
      }
    }

    pushBadge({
      raw,
      label: raw,
      kind: matchedRemotePrefix ? 'remote' : 'local',
    });
  }

  if (options?.isHead === true && !hasHeadBadge) {
    parsed.unshift({ raw: 'HEAD', label: 'HEAD', kind: 'head' });
  }

  return parsed;
}

/** 根据 RefTreeSnapshot 与自定义选项构造去重后的引用筛选列表 */
export function buildRefFilterOptions(
  refs?: RefTreeSnapshot | null,
  customOptions?: readonly CommitRefFilterOption[],
  activeRefName?: string | null,
): CommitRefFilterOption[] {
  const result: CommitRefFilterOption[] = [];
  const seenValues = new Set<string | null>();

  const pushOption = (option: CommitRefFilterOption): void => {
    const normalizedValue = normalizeRefName(option.value);
    if (seenValues.has(normalizedValue)) {
      return;
    }
    seenValues.add(normalizedValue);
    result.push({
      ...option,
      value: normalizedValue,
    });
  };

  if (customOptions && customOptions.length > 0) {
    for (const option of customOptions) {
      pushOption(option);
    }
  }

  if (!seenValues.has(null)) {
    const headShort = refs?.headRef
      ? refs.headRef.replace(/^refs\/heads\//, '')
      : null;
    result.unshift({
      value: null,
      label: headShort ? `HEAD (${headShort})` : 'HEAD（当前分支）',
      kind: 'head',
      isHead: true,
    });
    seenValues.add(null);
  }

  if (refs) {
    for (const branch of refs.localBranches) {
      pushOption({
        value: branch.fullName,
        label: branch.shortName,
        kind: 'local',
        isHead: branch.isHead,
      });
    }
    for (const remoteBranch of refs.remoteBranches) {
      pushOption({
        value: remoteBranch.fullName,
        label: remoteBranch.shortName,
        kind: 'remote',
      });
    }
    for (const tag of refs.tags) {
      pushOption({
        value: tag.fullName,
        label: `tag: ${tag.shortName}`,
        kind: 'tag',
      });
    }
  }

  const normalizedActive = normalizeRefName(activeRefName);
  if (normalizedActive !== null && !seenValues.has(normalizedActive)) {
    const inferredKind: CommitRefBadgeKind = normalizedActive.startsWith('refs/tags/')
      ? 'tag'
      : normalizedActive.startsWith('refs/remotes/')
        ? 'remote'
        : normalizedActive === 'HEAD'
          ? 'head'
          : 'local';
    const inferredLabel = normalizedActive
      .replace(/^refs\/heads\//, '')
      .replace(/^refs\/remotes\//, '')
      .replace(/^refs\/tags\//, 'tag: ');
    pushOption({
      value: normalizedActive,
      label: inferredLabel,
      kind: inferredKind,
    });
  }

  return result;
}

/** 将 Unix 秒级时间戳格式化为紧凑确定性日期时间文本（YYYY-MM-DD HH:mm） */
export function formatCommitTimestamp(timestampSec: number): string {
  if (typeof timestampSec !== 'number' || !Number.isFinite(timestampSec)) {
    return '—';
  }
  const date = new Date(timestampSec * 1000);
  if (Number.isNaN(date.getTime())) {
    return '—';
  }
  const year = date.getUTCFullYear();
  const month = String(date.getUTCMonth() + 1).padStart(2, '0');
  const day = String(date.getUTCDate()).padStart(2, '0');
  const hours = String(date.getUTCHours()).padStart(2, '0');
  const minutes = String(date.getUTCMinutes()).padStart(2, '0');
  return `${year}-${month}-${day} ${hours}:${minutes}`;
}

/** 将 Unix 秒级时间戳安全转换为 ISO 8601 字符串（非法值返回 undefined 避免渲染抛错） */
export function formatCommitIsoTimestamp(timestampSec: number): string | undefined {
  if (typeof timestampSec !== 'number' || !Number.isFinite(timestampSec)) {
    return undefined;
  }
  const date = new Date(timestampSec * 1000);
  if (Number.isNaN(date.getTime())) {
    return undefined;
  }
  return date.toISOString();
}
