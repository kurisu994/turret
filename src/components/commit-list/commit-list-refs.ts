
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

/** 徽章组空间分配结果：保留完整可见的引用徽章，并将放不下的后续引用收敛为 `+N` 入口及完整悬停提示 */
export interface CommitRefBadgePartition {
  visible: CommitRefBadge[];
  hidden: CommitRefBadge[];
  overflowTitle: string | null;
}

/** 徽章组默认估算参数（与 app.css 中 11px 等宽徽章、4px 间距及 960px 响应式断点严格同源，P2-04 / P2-05） */
export const COMMIT_REF_COMPACT_VIEWPORT_BREAKPOINT_PX = 960;
export const COMMIT_REF_REGULAR_GROUP_RATIO = 0.58;
export const COMMIT_REF_COMPACT_GROUP_RATIO = 0.42;
export const COMMIT_REF_COMPACT_BADGE_MAX_WIDTH_PX = 112;
export const DEFAULT_COMMIT_REF_GROUP_BUDGET_PX = 288;
export const DEFAULT_COMMIT_REF_BADGE_MAX_WIDTH_PX = 180;
export const DEFAULT_COMMIT_REF_BADGE_GAP_PX = 4;
export const DEFAULT_COMMIT_REF_OVERFLOW_PILL_WIDTH_PX = 34;
export const COMMIT_SUBJECT_LINE_GAP_PX = 4;
/** 多位数溢出徽章（如 +128）超出基础组宽预算时激活的紧凑行右内边距与标题行间距（与 src/app.css 严格同源，P2-4） */
export const COMMIT_ROW_OVERFLOW_COMPACT_PAD_RIGHT_PX = 4;
export const COMMIT_SUBJECT_LINE_COMPACT_GAP_PX = 2;
export const COMMIT_KIND_TAG_WIDTH_PX = 44;
export const MIN_COMMIT_REF_READABLE_BADGE_WIDTH_PX = 40;
export const MIN_COMMIT_REF_GROUP_BUDGET_PX = 28;
export const MIN_COMMIT_SUBJECT_RESERVE_PX = 96;

/**
 * 根据隐藏引用数量估算 `+N` 溢出徽章所需外框宽度（UI-3）：
 * 与 CommitListRow.svelte 中 `.ref-badge-overflow` 的 11px 等宽加粗字宽、左右 2px 内边距（`--space-half`）与 1px 边框同源，
 * 确保两位（`+10`）与三位数（`+128`）溢出徽章完整展示而不被省略为 `+…` 或被父容器裁断。
 */
export function estimateCommitRefOverflowPillWidthPx(hiddenCount: number): number {
  const safeCount = Math.max(1, Math.floor(hiddenCount));
  const label = `+${safeCount}`;
  return Math.max(22, Math.ceil(label.length * 6.8 + 6));
}

/** 根据等宽字体与内边距保守估算单枚引用徽章宽度，并钳位到单个徽章最大宽度 */
export function estimateCommitRefBadgeWidthPx(
  label: string,
  maxBadgeWidthPx = DEFAULT_COMMIT_REF_BADGE_MAX_WIDTH_PX,
): number {
  let textWidth = 0;
  for (const ch of label) {
    const code = ch.codePointAt(0) ?? 0;
    textWidth += code > 0x7f ? 11 : 6.8;
  }
  const padded = Math.ceil(textWidth + 10);
  const safeMax = Math.max(24, Math.floor(maxBadgeWidthPx));
  return Math.max(24, Math.min(safeMax, padded));
}

/**
 * 依据列表行可用宽度（或实测 `.commit-subject-line` 宽度）、窗口宽度（与 CSS `@media (max-width: 960px)` 严格对齐）、
 * 提交图列宽与是否含 Merge/Root 标签计算引用徽章组可用像素预算：
 * - 视口 `<= 960px` 时严格采用与 CSS 相同的 `42%` 比例、`112px` 单徽章上限与紧凑行内边距；
 * - 视口 `> 960px` 时采用 `58%` 比例与 `180px` 单徽章上限，并始终受提交标题保底空间 `MIN_COMMIT_SUBJECT_RESERVE_PX` 约束；
 * - 由此确保 TS 分区预算严格 `<=` CSS 实际组宽上限，绝不出现 JS 判定全部显示却被 CSS 压缩裁断的不一致（P2-04）。
 */
export function resolveCommitRefBadgeGroupBudgetPx(params: {
  availableRowWidthPx?: number | null;
  windowWidthPx?: number | null;
  measuredSubjectLineWidthPx?: number | null;
  graphColumnWidthPx?: number;
  hasKindTag?: boolean;
}): {
  groupBudgetPx: number;
  maxBadgeWidthPx: number;
  isCompactViewport: boolean;
  groupRatio: number;
} {
  const resolvedWindowWidth =
    typeof params.windowWidthPx === 'number' &&
    Number.isFinite(params.windowWidthPx) &&
    params.windowWidthPx > 0
      ? params.windowWidthPx
      : typeof window !== 'undefined' &&
          typeof window.innerWidth === 'number' &&
          Number.isFinite(window.innerWidth) &&
          window.innerWidth > 0
        ? window.innerWidth
        : null;
  const isCompactViewport =
    resolvedWindowWidth !== null &&
    resolvedWindowWidth <= COMMIT_REF_COMPACT_VIEWPORT_BREAKPOINT_PX;
  const groupRatio = isCompactViewport
    ? COMMIT_REF_COMPACT_GROUP_RATIO
    : COMMIT_REF_REGULAR_GROUP_RATIO;
  const cssMaxBadgeWidthPx = isCompactViewport
    ? COMMIT_REF_COMPACT_BADGE_MAX_WIDTH_PX
    : DEFAULT_COMMIT_REF_BADGE_MAX_WIDTH_PX;

  const measuredSubject =
    typeof params.measuredSubjectLineWidthPx === 'number' &&
    Number.isFinite(params.measuredSubjectLineWidthPx) &&
    params.measuredSubjectLineWidthPx > 0
      ? params.measuredSubjectLineWidthPx
      : null;
  const rowWidth =
    typeof params.availableRowWidthPx === 'number' &&
    Number.isFinite(params.availableRowWidthPx) &&
    params.availableRowWidthPx > 0
      ? params.availableRowWidthPx
      : null;

  if (measuredSubject === null && rowWidth === null) {
    const fallbackBudget = isCompactViewport
      ? Math.floor(
          DEFAULT_COMMIT_REF_GROUP_BUDGET_PX *
            (COMMIT_REF_COMPACT_GROUP_RATIO / COMMIT_REF_REGULAR_GROUP_RATIO),
        )
      : DEFAULT_COMMIT_REF_GROUP_BUDGET_PX;
    return {
      groupBudgetPx: fallbackBudget,
      maxBadgeWidthPx: Math.min(cssMaxBadgeWidthPx, fallbackBudget),
      isCompactViewport,
      groupRatio,
    };
  }

  const graphCol =
    typeof params.graphColumnWidthPx === 'number' &&
    Number.isFinite(params.graphColumnWidthPx) &&
    params.graphColumnWidthPx >= 0
      ? params.graphColumnWidthPx
      : 36;
  // 与 src/app.css 的 --commit-row-pad-left / --commit-row-pad-right / --commit-row-gap 严格同源
  const rowPadLeft = isCompactViewport ? 4 : 6;
  const rowPadRight = isCompactViewport ? 8 : 12;
  const rowGap = isCompactViewport ? 6 : 8;
  const estimatedFromRow =
    rowWidth !== null
      ? Math.max(80, rowWidth - rowPadLeft - rowPadRight - graphCol - rowGap)
      : null;
  // 若同时具备实测 `.commit-subject-line` 宽度与行宽推导值，取更保守的较小值：
  // - 真实浏览器下若存在滚动条或额外缩窄，立即采用更窄的实测宽度；
  // - 无排版引擎的测试宿主默认虚拟 clientWidth 时不会被虚高值覆盖。
  const subjectLineWidth =
    measuredSubject !== null && estimatedFromRow !== null
      ? Math.max(80, Math.min(measuredSubject, estimatedFromRow))
      : measuredSubject !== null
        ? Math.max(80, measuredSubject)
        : estimatedFromRow!;
  // P2-05：统一计入 `.commit-subject-line` 内的全部固定间距与 Merge/Root 标签宽度：
  // - 普通提交：[ref-badge-group] [gap 4px] [subject] -> 固定开销 4px；
  // - Merge/Root 提交：[ref-badge-group] [gap 4px] [Merge/Root 44px] [gap 4px] [subject] -> 固定开销 52px；
  // 并在 CommitListRow.svelte 将计算得到的 groupBudgetPx 真正绑定到 CSS max-width，确保标题保住 >= 96px。
  const fixedSubjectLineOverhead = params.hasKindTag
    ? COMMIT_SUBJECT_LINE_GAP_PX +
      COMMIT_KIND_TAG_WIDTH_PX +
      COMMIT_SUBJECT_LINE_GAP_PX
    : COMMIT_SUBJECT_LINE_GAP_PX;

  // CSS `.ref-badge-group` 以 `.commit-subject-line` 宽度为百分比基准，并与绑定像素预算取 min()
  const byCssRatio = Math.floor(subjectLineWidth * groupRatio);
  const bySubjectReserve = Math.max(
    MIN_COMMIT_REF_GROUP_BUDGET_PX,
    subjectLineWidth - fixedSubjectLineOverhead - MIN_COMMIT_SUBJECT_RESERVE_PX,
  );
  const groupBudgetPx = Math.max(
    MIN_COMMIT_REF_GROUP_BUDGET_PX,
    Math.min(byCssRatio, bySubjectReserve),
  );
  return {
    groupBudgetPx,
    maxBadgeWidthPx: Math.min(cssMaxBadgeWidthPx, groupBudgetPx),
    isCompactViewport,
    groupRatio,
  };
}

/**
 * 按可用组宽切分提交引用徽章（P2-05）：
 * - 全部徽章在组宽预算内可完整容纳时全部渲染；
 * - 极窄空间（例如 1280px 窗口、280px 中栏、Merge 或多泳道提交）下，若不足以保留可读徽章正文，
 *   允许仅展示 `+N` 溢出口并在 `overflowTitle` 中保留全部引用全名，确保提交标题保底可读空间；
 * - 单枚徽章若组宽达到可读下限，则保留展示并由 `.ref-badge-group` 绑定的 CSS `max-width` 硬限制宽度。
 */
export function partitionCommitRefBadges(
  badges: readonly CommitRefBadge[],
  options?: {
    availableGroupWidthPx?: number;
    maxBadgeWidthPx?: number;
    badgeGapPx?: number;
    overflowPillWidthPx?: number;
  },
): CommitRefBadgePartition {
  if (badges.length === 0) {
    return { visible: [], hidden: [], overflowTitle: null };
  }

  const groupBudget = Math.max(
    MIN_COMMIT_REF_GROUP_BUDGET_PX,
    Math.floor(options?.availableGroupWidthPx ?? DEFAULT_COMMIT_REF_GROUP_BUDGET_PX),
  );
  const maxBadgeWidth = Math.min(
    groupBudget,
    Math.max(
      24,
      Math.floor(options?.maxBadgeWidthPx ?? DEFAULT_COMMIT_REF_BADGE_MAX_WIDTH_PX),
    ),
  );
  const gap = Math.max(0, Math.floor(options?.badgeGapPx ?? DEFAULT_COMMIT_REF_BADGE_GAP_PX));
  // 未显式指定溢出口宽度时，按最大可能位数（含三位及以上 `+128`）与默认 34px 取较大值，防止可见徽章挤压多位 `+N` 徽章
  const overflowPillWidth = Math.max(
    24,
    Math.floor(
      options?.overflowPillWidthPx ??
        Math.max(
          DEFAULT_COMMIT_REF_OVERFLOW_PILL_WIDTH_PX,
          estimateCommitRefOverflowPillWidthPx(badges.length),
        ),
    ),
  );

  // 单枚徽章：若自然宽度能直接放下或组宽达到最小可读宽度，保留展示并由绑定 CSS max-width 约束省略；
  // 极窄空间（如多泳道 Merge 下组宽低于最小可读阈值且自然宽度超出预算）允许折叠为 `+1`。
  if (badges.length === 1) {
    const naturalSingleWidth = estimateCommitRefBadgeWidthPx(
      badges[0].label,
      DEFAULT_COMMIT_REF_BADGE_MAX_WIDTH_PX,
    );
    if (
      naturalSingleWidth <= groupBudget ||
      groupBudget >= MIN_COMMIT_REF_READABLE_BADGE_WIDTH_PX
    ) {
      return { visible: [badges[0]], hidden: [], overflowTitle: null };
    }
    return {
      visible: [],
      hidden: [badges[0]],
      overflowTitle: `共 1 个引用：${badges[0].raw}`,
    };
  }

  // 多枚徽章先按自然估算宽度检查能否全部完整容纳（无需折叠）
  let totalAllWidth = 0;
  const naturalWidths = badges.map((badge) =>
    estimateCommitRefBadgeWidthPx(badge.label, DEFAULT_COMMIT_REF_BADGE_MAX_WIDTH_PX),
  );
  for (let i = 0; i < naturalWidths.length; i += 1) {
    totalAllWidth += (i > 0 ? gap : 0) + naturalWidths[i];
  }
  if (totalAllWidth <= groupBudget) {
    return { visible: [...badges], hidden: [], overflowTitle: null };
  }

  // 空间不足时预留 `+N` 入口宽度；若剩余可见徽章空间低于最小可读宽度，仅展示 `+N` 以避免碎片省略并保住标题宽度
  const budgetForVisible = groupBudget - overflowPillWidth - gap;
  if (budgetForVisible < MIN_COMMIT_REF_READABLE_BADGE_WIDTH_PX) {
    return {
      visible: [],
      hidden: [...badges],
      overflowTitle: `共 ${badges.length} 个引用：${badges.map((badge) => badge.raw).join('、')}`,
    };
  }

  const widths = badges.map((badge) =>
    estimateCommitRefBadgeWidthPx(badge.label, maxBadgeWidth),
  );
  const visible: CommitRefBadge[] = [badges[0]];
  let used = widths[0];

  for (let i = 1; i < badges.length; i += 1) {
    const nextWidth = used + gap + widths[i];
    if (nextWidth <= budgetForVisible) {
      visible.push(badges[i]);
      used = nextWidth;
    } else {
      break;
    }
  }

  const hidden = badges.slice(visible.length);
  const overflowTitle =
    hidden.length > 0
      ? `其余 ${hidden.length} 个引用：${hidden.map((badge) => badge.raw).join('、')}`
      : null;

  return { visible, hidden, overflowTitle };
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

/** 提交时间格式化可选配置（默认按宿主本地时区展示；测试可注入固定偏移或 IANA 时区以实现确定性验证） */
export interface FormatCommitTimestampOptions {
  /**
   * 固定时区相对 UTC 的偏移分钟数（东区为正，例如 UTC+8 为 `480`；西区为负，例如 UTC-5 为 `-300`；UTC 为 `0`）。
   * 若同时传入 `timeZone`，优先按 `timezoneOffsetMinutes` 确定性换算。
   */
  timezoneOffsetMinutes?: number;
  /** 可选 IANA 时区名（例如 `'Asia/Shanghai'`、`'UTC'`），未传 `timezoneOffsetMinutes` 时经 `Intl.DateTimeFormat` 转换 */
  timeZone?: string;
}

/** 补零至两位十进制数字 */
function pad2(value: number): string {
  return String(value).padStart(2, '0');
}

/** 使用指定 IANA 时区将日期对象格式化为 YYYY-MM-DD HH:mm（非法时区返回 null 由调用方安全回退） */
function formatDateInIanaTimeZone(date: Date, timeZone: string): string | null {
  try {
    const formatter = new Intl.DateTimeFormat('en-CA', {
      timeZone,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      hourCycle: 'h23',
    });
    const parts = formatter.formatToParts(date);
    let year = '';
    let month = '';
    let day = '';
    let hour = '';
    let minute = '';
    for (const part of parts) {
      if (part.type === 'year') {
        year = part.value;
      } else if (part.type === 'month') {
        month = part.value;
      } else if (part.type === 'day') {
        day = part.value;
      } else if (part.type === 'hour') {
        hour = part.value === '24' ? '00' : part.value;
      } else if (part.type === 'minute') {
        minute = part.value;
      }
    }
    if (!year || !month || !day || !hour || !minute) {
      return null;
    }
    return `${year}-${month}-${day} ${hour}:${minute}`;
  } catch {
    return null;
  }
}

/**
 * 将 Unix 秒级时间戳格式化为紧凑本地日期时间文本（`YYYY-MM-DD HH:mm`）。
 * 默认按宿主本地时区展示；可通过 `options.timezoneOffsetMinutes` 或 `options.timeZone` 注入固定时区供确定性单测验证。
 */
export function formatCommitTimestamp(
  timestampSec: number,
  options?: FormatCommitTimestampOptions,
): string {
  if (typeof timestampSec !== 'number' || !Number.isFinite(timestampSec)) {
    return '—';
  }
  const timestampMs = timestampSec * 1000;
  const date = new Date(timestampMs);
  if (Number.isNaN(date.getTime())) {
    return '—';
  }

  // 1. 优先支持固定分钟偏移（东区为正），不依赖运行环境 ICU 数据，最适合跨机器单测
  if (
    typeof options?.timezoneOffsetMinutes === 'number' &&
    Number.isFinite(options.timezoneOffsetMinutes)
  ) {
    const shifted = new Date(
      timestampMs + Math.trunc(options.timezoneOffsetMinutes) * 60_000,
    );
    if (Number.isNaN(shifted.getTime())) {
      return '—';
    }
    const year = shifted.getUTCFullYear();
    const month = pad2(shifted.getUTCMonth() + 1);
    const day = pad2(shifted.getUTCDate());
    const hours = pad2(shifted.getUTCHours());
    const minutes = pad2(shifted.getUTCMinutes());
    return `${year}-${month}-${day} ${hours}:${minutes}`;
  }

  // 2. 可选 IANA 时区转换
  if (typeof options?.timeZone === 'string' && options.timeZone.trim().length > 0) {
    const formatted = formatDateInIanaTimeZone(date, options.timeZone.trim());
    if (formatted !== null) {
      return formatted;
    }
  }

  // 3. 默认使用宿主本地时区
  const year = date.getFullYear();
  const month = pad2(date.getMonth() + 1);
  const day = pad2(date.getDate());
  const hours = pad2(date.getHours());
  const minutes = pad2(date.getMinutes());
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
