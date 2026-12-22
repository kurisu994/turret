<script module lang="ts">
  // 历史提交列表纯逻辑、游标分页去重、虚拟窗口计算、键盘导航与跨仓/切 ref 代数保护控制器（11B.2 / b03）
  import { normalizeCommandError, type CommandError } from '$lib/ipc';
  import {
    MAX_HISTORY_PAGE_LIMIT,
    repoListHistory,
    type CommitHistoryCursor,
    type CommitHistoryPage,
    type CommitHistoryRequest,
    type CommitSummaryEntry,
    type RefTreeSnapshot,
  } from '$lib/ipc_m11';
  import type { FocusStore, KeyboardEventLike } from '$stores/focus.svelte';

  /** 默认历史分页单页条数 */
  export const DEFAULT_HISTORY_PAGE_LIMIT = 100;

  /** 默认历史列表固定行高（逻辑像素） */
  export const DEFAULT_COMMIT_ROW_HEIGHT = 44;

  /** 默认历史列表视口高度（逻辑像素，用于 SSR 与首帧估算） */
  export const DEFAULT_COMMIT_VIEWPORT_HEIGHT = 480;

  /** 默认上下预渲染缓冲区行数 */
  export const DEFAULT_COMMIT_OVERSCAN = 8;

  /** 默认触底自动加载下一页的剩余像素阈值 */
  export const DEFAULT_LOAD_MORE_THRESHOLD_PX = 160;

  /** 历史分页拉取执行器签名 */
  export type CommitHistoryFetcher = (
    request: CommitHistoryRequest,
  ) => Promise<CommitHistoryPage>;

  /** 提交引用徽标类别 */
  export type CommitRefBadgeKind = 'head' | 'local' | 'remote' | 'tag';

  /** 解析后的单条提交引用徽标 */
  export interface CommitRefBadge {
    raw: string;
    label: string;
    kind: CommitRefBadgeKind;
  }

  /** 引用筛选下拉选项结构 */
  export interface CommitRefFilterOption {
    value: string | null;
    label: string;
    kind: CommitRefBadgeKind;
    isHead?: boolean;
  }

  /** 分页响应竞态校验失败原因 */
  export type CommitListValidationFailureReason =
    | 'missing_context'
    | 'disposed'
    | 'generation_mismatch'
    | 'superseded_request'
    | 'repo_mismatch'
    | 'ref_mismatch'
    | 'request_id_mismatch';

  /** 分页响应竞态校验结果 */
  export type CommitListValidationResult =
    | { valid: true; reason: null }
    | { valid: false; reason: CommitListValidationFailureReason };

  /** 在途历史分页请求身份快照 */
  export interface ExpectedCommitHistoryContext {
    repoId: string;
    refName: string | null;
    requestId: string;
    generation: number;
    isLoadMore: boolean;
  }

  /** 虚拟窗口计算入参 */
  export interface CommitVirtualWindowOptions {
    scrollTop?: number;
    viewportHeight?: number;
    rowHeight?: number;
    overscan?: number;
  }

  /** 虚拟窗口中的单条渲染项 */
  export interface CommitVirtualWindowItem<T> {
    index: number;
    top: number;
    size: number;
    item: T;
  }

  /** 虚拟窗口计算结果 */
  export interface CommitVirtualWindowSlice<T> {
    startIndex: number;
    endIndex: number;
    totalCount: number;
    totalHeight: number;
    offsetTop: number;
    items: CommitVirtualWindowItem<T>[];
  }

  /** 提交列表键盘导航裁决结果 */
  export type CommitListKeyAction =
    | { type: 'select'; index: number; entry: CommitSummaryEntry }
    | { type: 'none' };

  /** 提交列表控制器对外只读状态快照 */
  export interface CommitListState {
    repoId: string | null;
    refName: string | null;
    entries: readonly CommitSummaryEntry[];
    nextCursor: CommitHistoryCursor | null;
    hasMore: boolean;
    selectedOid: string | null;
    loadingInitial: boolean;
    loadingMore: boolean;
    error: CommandError | null;
    stateVersion: number | null;
    generation: number;
    activeRequestId: string | null;
    droppedStaleCount: number;
    lastDroppedReason: CommitListValidationFailureReason | null;
    loadedPageCount: number;
  }

  /** 创建提交列表控制器的可选配置 */
  export interface CommitListControllerOptions {
    fetcher?: CommitHistoryFetcher;
    pageLimit?: number;
    initialRepoId?: string | null;
    initialRefName?: string | null;
    initialSelectedOid?: string | null;
    autoSelectFirst?: boolean;
    onAutoSelect?: (entry: CommitSummaryEntry) => void;
    onChange?: (state: CommitListState) => void;
  }

  /** 提交列表状态与分页竞态控制器接口 */
  export interface CommitListController {
    getState(): CommitListState;
    subscribe(listener: (state: CommitListState) => void): () => void;
    setContext(
      repoId: string | null,
      refName?: string | null,
      options?: { autoLoad?: boolean },
    ): Promise<CommitHistoryPage | null>;
    setRefName(
      refName: string | null,
      options?: { autoLoad?: boolean },
    ): Promise<CommitHistoryPage | null>;
    loadInitial(): Promise<CommitHistoryPage | null>;
    loadMore(): Promise<CommitHistoryPage | null>;
    refresh(): Promise<CommitHistoryPage | null>;
    selectCommit(oid: string | null): CommitSummaryEntry | null;
    clear(): void;
    dispose(): void;
  }

  /** CommitList 组件 Props 契约（供 App.svelte 接入与单测复用） */
  export interface CommitListProps {
    /** 可注入外部控制器实例（单测或父级共享状态） */
    controller?: CommitListController;
    /** 当前活跃仓库 ID；变化或置为 null 时自动清空旧列表并递增代数 */
    repoId?: string | null;
    /** 当前筛选的引用名（null 表示默认 HEAD；配合 onRefChange 时为受控模式） */
    refName?: string | null;
    /** 可选引用树快照（用于渲染 ref 筛选下拉列表与精确区分本地/远端徽标） */
    refs?: RefTreeSnapshot | null;
    /** 可选自定义 ref 筛选选项列表（覆盖或补充 refs 自动推导项） */
    refOptions?: readonly CommitRefFilterOption[];
    /** 可选受控/直传提交列表（纯展示或 SSR 快照模式） */
    entries?: readonly CommitSummaryEntry[];
    /** 当前选中提交 OID（配合 onSelectCommit 时作为受控真值） */
    selectedOid?: string | null;
    /** 是否在首页加载完成且尚无选中时自动选中首条提交（默认 false） */
    autoSelectFirst?: boolean;
    /** 切换仓库或引用时是否自动拉取首页（默认 true） */
    autoLoad?: boolean;
    /** 可选外部定向刷新序号（值变化时在不销毁实例前提下触发同仓同 ref 刷新并保留有效选中，R1-P1-15） */
    refreshSeq?: number;
    /** 每页查询条数（1..=1000，默认 100） */
    pageLimit?: number;
    /** 虚拟滚动容器高度（逻辑像素，默认 480） */
    viewportHeight?: number;
    /** 单行固定高度（逻辑像素，默认 44） */
    rowHeight?: number;
    /** 上下预渲染缓冲区行数（默认 8） */
    overscan?: number;
    /** 初始滚动偏移（逻辑像素，默认 0） */
    initialScrollTop?: number;
    /** 触底自动加载下一页的距离阈值（逻辑像素，默认 160） */
    loadMoreThresholdPx?: number;
    /** 自定义历史分页请求执行器（缺省走 $lib/ipc_m11 的 repoListHistory） */
    fetcher?: CommitHistoryFetcher;
    /** 绑定的焦点 Store 实例（可选；提供时同步 commit_list 焦点作用域与可复制提交摘要） */
    focus?: FocusStore;
    /** 选中提交变化回调 */
    onSelectCommit?: (entry: CommitSummaryEntry | null) => void;
    /** 引用筛选切换回调 */
    onRefChange?: (refName: string | null) => void;
  }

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
  function normalizeRefName(refName: string | null | undefined): string | null {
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

  /** 等高虚拟窗口计算器：仅输出视口与 overscan 缓冲区内条目，兼容 SSR/jsdom 降级渲染 */
  export function computeCommitVirtualWindow<T>(
    items: readonly T[],
    options: CommitVirtualWindowOptions = {},
  ): CommitVirtualWindowSlice<T> {
    const totalCount = items.length;
    const rowHeight = Math.max(
      1,
      typeof options.rowHeight === 'number' && Number.isFinite(options.rowHeight)
        ? options.rowHeight
        : DEFAULT_COMMIT_ROW_HEIGHT,
    );
    const viewportHeight = Math.max(
      rowHeight,
      typeof options.viewportHeight === 'number' && Number.isFinite(options.viewportHeight)
        ? options.viewportHeight
        : DEFAULT_COMMIT_VIEWPORT_HEIGHT,
    );
    const overscan = Math.max(
      0,
      Math.floor(
        typeof options.overscan === 'number' && Number.isFinite(options.overscan)
          ? options.overscan
          : DEFAULT_COMMIT_OVERSCAN,
      ),
    );

    if (totalCount === 0) {
      return {
        startIndex: 0,
        endIndex: -1,
        totalCount: 0,
        totalHeight: 0,
        offsetTop: 0,
        items: [],
      };
    }

    const totalHeight = totalCount * rowHeight;
    const maxScrollTop = Math.max(0, totalHeight - viewportHeight);
    const rawScrollTop =
      typeof options.scrollTop === 'number' && Number.isFinite(options.scrollTop)
        ? options.scrollTop
        : 0;
    const scrollTop = Math.min(Math.max(0, rawScrollTop), maxScrollTop);

    const visibleStart = Math.floor(scrollTop / rowHeight);
    const visibleEnd = Math.ceil((scrollTop + viewportHeight) / rowHeight) - 1;
    const startIndex = Math.max(0, visibleStart - overscan);
    const endIndex = Math.min(totalCount - 1, Math.max(visibleStart, visibleEnd) + overscan);

    const sliceItems: CommitVirtualWindowItem<T>[] = [];
    for (let idx = startIndex; idx <= endIndex; idx += 1) {
      sliceItems.push({
        index: idx,
        top: idx * rowHeight,
        size: rowHeight,
        item: items[idx],
      });
    }

    return {
      startIndex,
      endIndex,
      totalCount,
      totalHeight,
      offsetTop: startIndex * rowHeight,
      items: sliceItems,
    };
  }

  /** 计算使指定索引行完整进入可见视口所需的最小 scrollTop 偏移 */
  export function computeScrollTopToRevealIndex(params: {
    index: number;
    rowHeight: number;
    viewportHeight: number;
    currentScrollTop: number;
    totalCount: number;
  }): number {
    const safeRowHeight = Math.max(
      1,
      Number.isFinite(params.rowHeight) ? params.rowHeight : DEFAULT_COMMIT_ROW_HEIGHT,
    );
    const safeViewportHeight = Math.max(
      safeRowHeight,
      Number.isFinite(params.viewportHeight)
        ? params.viewportHeight
        : DEFAULT_COMMIT_VIEWPORT_HEIGHT,
    );
    const safeTotal = Math.max(0, Math.floor(params.totalCount));
    if (safeTotal === 0) {
      return 0;
    }

    const clampedIndex = Math.min(Math.max(0, Math.floor(params.index)), safeTotal - 1);
    const maxScrollTop = Math.max(0, safeTotal * safeRowHeight - safeViewportHeight);
    const current = Math.min(
      Math.max(0, Number.isFinite(params.currentScrollTop) ? params.currentScrollTop : 0),
      maxScrollTop,
    );

    const itemTop = clampedIndex * safeRowHeight;
    const itemBottom = itemTop + safeRowHeight;

    if (itemTop < current) {
      return itemTop;
    }
    if (itemBottom > current + safeViewportHeight) {
      return Math.min(maxScrollTop, Math.max(0, itemBottom - safeViewportHeight));
    }
    return current;
  }

  /** 判断滚动容器是否接近底部并应自动触发下一页游标分页加载 */
  export function shouldTriggerLoadMoreOnScroll(params: {
    scrollTop: number;
    clientHeight: number;
    scrollHeight: number;
    thresholdPx?: number;
    hasMore: boolean;
    loadingInitial: boolean;
    loadingMore: boolean;
  }): boolean {
    if (!params.hasMore || params.loadingInitial || params.loadingMore) {
      return false;
    }
    if (
      !Number.isFinite(params.scrollTop) ||
      !Number.isFinite(params.clientHeight) ||
      !Number.isFinite(params.scrollHeight)
    ) {
      return false;
    }
    if (params.scrollHeight <= 0 || params.clientHeight <= 0) {
      return false;
    }
    const threshold = Math.max(
      0,
      typeof params.thresholdPx === 'number' && Number.isFinite(params.thresholdPx)
        ? params.thresholdPx
        : DEFAULT_LOAD_MORE_THRESHOLD_PX,
    );
    return params.scrollTop + params.clientHeight >= params.scrollHeight - threshold;
  }

  /**
   * 裁决提交历史列表键盘导航（支持 ArrowUp / ArrowDown / Home / End 连续按键翻选），
   * 严禁劫持带 Cmd/Ctrl/Alt 修饰键的全局快捷组合。
   */
  export function resolveCommitListKeyAction(
    entries: readonly CommitSummaryEntry[],
    currentSelectedOid: string | null,
    event: KeyboardEventLike,
  ): CommitListKeyAction {
    if (entries.length === 0 || event.defaultPrevented === true) {
      return { type: 'none' };
    }
    if (event.metaKey || event.ctrlKey || event.altKey) {
      return { type: 'none' };
    }

    const normalizedSelected =
      currentSelectedOid !== null ? normalizeCommitOid(currentSelectedOid) : null;
    const currentIndex =
      normalizedSelected !== null
        ? entries.findIndex((entry) => normalizeCommitOid(entry.oid) === normalizedSelected)
        : -1;

    switch (event.key) {
      case 'ArrowDown': {
        const nextIndex = Math.min(entries.length - 1, currentIndex < 0 ? 0 : currentIndex + 1);
        return { type: 'select', index: nextIndex, entry: entries[nextIndex] };
      }
      case 'ArrowUp': {
        const prevIndex = currentIndex < 0 ? entries.length - 1 : Math.max(0, currentIndex - 1);
        return { type: 'select', index: prevIndex, entry: entries[prevIndex] };
      }
      case 'Home': {
        return { type: 'select', index: 0, entry: entries[0] };
      }
      case 'End': {
        const lastIndex = entries.length - 1;
        return { type: 'select', index: lastIndex, entry: entries[lastIndex] };
      }
      default:
        return { type: 'none' };
    }
  }

  /** 严格校验分页响应与在途上下文（repoId / refName / requestId）是否完全一致 */
  export function validateCommitHistoryPageResponse(
    response: CommitHistoryPage,
    expected: ExpectedCommitHistoryContext | null,
  ): CommitListValidationResult {
    if (expected === null) {
      return { valid: false, reason: 'missing_context' };
    }
    if (response.repoId !== expected.repoId) {
      return { valid: false, reason: 'repo_mismatch' };
    }
    if (normalizeRefName(response.refName) !== normalizeRefName(expected.refName)) {
      return { valid: false, reason: 'ref_mismatch' };
    }
    if (
      typeof response.requestId !== 'string' ||
      response.requestId.length === 0 ||
      response.requestId !== expected.requestId
    ) {
      return { valid: false, reason: 'request_id_mismatch' };
    }
    return { valid: true, reason: null };
  }

  /** 默认历史分页拉取器：统一经由 $lib/ipc_m11 调用 repoListHistory */
  export function defaultCommitHistoryFetcher(
    request: CommitHistoryRequest,
  ): Promise<CommitHistoryPage> {
    return repoListHistory(request);
  }

  /**
   * 创建提交历史列表控制器：
   * - 维护游标分页、OID 严格去重、选中提交与跨仓/切 ref 代数保护；
   * - 迟到或被覆盖的分页响应一律丢弃，严禁污染当前列表或抢占当前选中提交；
   * - 切仓或关闭仓库时立即清空旧列表与游标状态。
   */
  export function createCommitListController(
    options: CommitListControllerOptions = {},
  ): CommitListController {
    const fetcher: CommitHistoryFetcher = options.fetcher ?? defaultCommitHistoryFetcher;
    const pageLimit = clampHistoryPageLimit(options.pageLimit);
    const autoSelectFirst = options.autoSelectFirst ?? false;

    let repoId: string | null =
      typeof options.initialRepoId === 'string' && options.initialRepoId.trim().length > 0
        ? options.initialRepoId.trim()
        : null;
    let refName: string | null = normalizeRefName(options.initialRefName);
    let entries: CommitSummaryEntry[] = [];
    let nextCursor: CommitHistoryCursor | null = null;
    let hasMore = false;
    let selectedOid: string | null =
      typeof options.initialSelectedOid === 'string' &&
      options.initialSelectedOid.trim().length > 0
        ? normalizeCommitOid(options.initialSelectedOid)
        : null;
    let loadingInitial = false;
    let loadingMore = false;
    let error: CommandError | null = null;
    let stateVersion: number | null = null;
    let generation = 1;
    let requestCounter = 0;
    let selectionSeq = 0;
    let activePending: ExpectedCommitHistoryContext | null = null;
    let activeInitialPromise: Promise<CommitHistoryPage | null> | null = null;
    let activeLoadMorePromise: Promise<CommitHistoryPage | null> | null = null;
    let droppedStaleCount = 0;
    let lastDroppedReason: CommitListValidationFailureReason | null = null;
    let loadedPageCount = 0;
    let disposed = false;

    const listeners = new Set<(state: CommitListState) => void>();
    if (options.onChange) {
      listeners.add(options.onChange);
    }

    function snapshotState(): CommitListState {
      return {
        repoId,
        refName,
        entries: [...entries],
        nextCursor: nextCursor !== null ? { ...nextCursor } : null,
        hasMore,
        selectedOid,
        loadingInitial,
        loadingMore,
        error,
        stateVersion,
        generation,
        activeRequestId: activePending?.requestId ?? null,
        droppedStaleCount,
        lastDroppedReason,
        loadedPageCount,
      };
    }

    function emitChange(): void {
      const snap = snapshotState();
      for (const listener of listeners) {
        listener(snap);
      }
    }

    function resetEntriesAndPagination(clearSelection: boolean): void {
      entries = [];
      nextCursor = null;
      hasMore = false;
      loadingInitial = false;
      loadingMore = false;
      error = null;
      stateVersion = null;
      activePending = null;
      activeInitialPromise = null;
      activeLoadMorePromise = null;
      loadedPageCount = 0;
      if (clearSelection) {
        selectedOid = null;
      }
    }

    async function fetchPage(params: {
      cursor: CommitHistoryCursor | null;
      isLoadMore: boolean;
      preserveSelectionOnReplace: boolean;
    }): Promise<CommitHistoryPage | null> {
      if (disposed || repoId === null) {
        return null;
      }

      const capturedGeneration = generation;
      const capturedSelectionSeq = selectionSeq;
      const capturedRepoId = repoId;
      const capturedRefName = refName;
      requestCounter += 1;
      const requestId = `history-req-${capturedGeneration}-${requestCounter}`;

      const expected: ExpectedCommitHistoryContext = {
        repoId: capturedRepoId,
        refName: capturedRefName,
        requestId,
        generation: capturedGeneration,
        isLoadMore: params.isLoadMore,
      };

      activePending = expected;
      if (params.isLoadMore) {
        loadingMore = true;
      } else {
        loadingInitial = true;
        loadingMore = false;
      }
      error = null;

      const requestPayload: CommitHistoryRequest = {
        repoId: capturedRepoId,
        refName: capturedRefName,
        cursor: params.cursor !== null ? { ...params.cursor } : null,
        limit: pageLimit,
        requestId,
      };

      let promiseRef: Promise<CommitHistoryPage | null> | null = null;
      promiseRef = (async (): Promise<CommitHistoryPage | null> => {
        try {
          const response = await fetcher(requestPayload);

          // 竞态检查 1：组件卸载、切仓/切 ref 导致代数变化或已有更新请求覆盖
          if (disposed) {
            droppedStaleCount += 1;
            lastDroppedReason = 'disposed';
            return null;
          }
          if (capturedGeneration !== generation) {
            droppedStaleCount += 1;
            lastDroppedReason = 'generation_mismatch';
            emitChange();
            return null;
          }
          if (activePending === null || activePending.requestId !== requestId) {
            droppedStaleCount += 1;
            lastDroppedReason = 'superseded_request';
            emitChange();
            return null;
          }

          // 竞态检查 2：响应体自身 repoId / refName / requestId 强绑定校验
          const validation = validateCommitHistoryPageResponse(response, expected);
          if (!validation.valid) {
            droppedStaleCount += 1;
            lastDroppedReason = validation.reason;
            if (params.isLoadMore) {
              loadingMore = false;
            } else {
              loadingInitial = false;
            }
            activePending = null;
            emitChange();
            return null;
          }

          const mergedEntries = params.isLoadMore
            ? deduplicateCommitEntries(entries, response.entries)
            : deduplicateCommitEntries([], response.entries);

          entries = mergedEntries;
          nextCursor = response.nextCursor !== null ? { ...response.nextCursor } : null;
          hasMore = Boolean(response.hasMore && response.nextCursor !== null);
          stateVersion = response.stateVersion;
          loadedPageCount = params.isLoadMore ? loadedPageCount + 1 : 1;
          loadingInitial = false;
          loadingMore = false;
          error = null;
          activePending = null;

          // 对包括 preserveSelectionOnReplace 在内的所有首页自动选择统一执行 selectionSeq 代次检查；
          // 续页绝不抢占既有选中，首页刷新也绝不抢走第二页或尚未重新加载到的用户选中项（R1-P1-12）
          let autoSelectedEntry: CommitSummaryEntry | null = null;
          if (!params.isLoadMore && selectionSeq === capturedSelectionSeq) {
            if (
              params.preserveSelectionOnReplace &&
              selectedOid !== null &&
              !mergedEntries.some((item) => normalizeCommitOid(item.oid) === selectedOid)
            ) {
              // 仅当全部历史已加载完（hasMore === false）确认原选中已不存在于当前 ref 时才回退；
              // 若仍有未重载后续分页（hasMore === true），保留用户原选中（如第二页提交）绝不抢回
              if (!hasMore) {
                if (autoSelectFirst && mergedEntries.length > 0) {
                  selectedOid = normalizeCommitOid(mergedEntries[0].oid);
                  autoSelectedEntry = mergedEntries[0];
                } else {
                  selectedOid = null;
                }
              }
            } else if (
              autoSelectFirst &&
              selectedOid === null &&
              mergedEntries.length > 0
            ) {
              selectedOid = normalizeCommitOid(mergedEntries[0].oid);
              autoSelectedEntry = mergedEntries[0];
            }
          }

          emitChange();
          if (autoSelectedEntry !== null) {
            options.onAutoSelect?.(autoSelectedEntry);
          }
          return response;
        } catch (err) {
          if (disposed) {
            droppedStaleCount += 1;
            lastDroppedReason = 'disposed';
            return null;
          }
          if (capturedGeneration !== generation) {
            droppedStaleCount += 1;
            lastDroppedReason = 'generation_mismatch';
            emitChange();
            return null;
          }
          if (activePending === null || activePending.requestId !== requestId) {
            droppedStaleCount += 1;
            lastDroppedReason = 'superseded_request';
            emitChange();
            return null;
          }

          if (params.isLoadMore) {
            loadingMore = false;
          } else {
            loadingInitial = false;
          }
          activePending = null;
          error = normalizeCommandError(err);
          emitChange();
          return null;
        } finally {
          if (activeInitialPromise === promiseRef) {
            activeInitialPromise = null;
          }
          if (activeLoadMorePromise === promiseRef) {
            activeLoadMorePromise = null;
          }
        }
      })();

      if (params.isLoadMore) {
        activeLoadMorePromise = promiseRef;
      } else {
        activeInitialPromise = promiseRef;
      }
      emitChange();
      return await promiseRef;
    }

    async function loadInitial(): Promise<CommitHistoryPage | null> {
      if (disposed || repoId === null) {
        return null;
      }
      if (loadingInitial && activeInitialPromise !== null) {
        return await activeInitialPromise;
      }
      generation += 1;
      resetEntriesAndPagination(false);
      return await fetchPage({
        cursor: null,
        isLoadMore: false,
        preserveSelectionOnReplace: true,
      });
    }

    async function loadMore(): Promise<CommitHistoryPage | null> {
      if (disposed || repoId === null) {
        return null;
      }
      if (loadingInitial) {
        return null;
      }
      if (loadingMore && activeLoadMorePromise !== null) {
        return await activeLoadMorePromise;
      }
      if (!hasMore || nextCursor === null) {
        return null;
      }
      return await fetchPage({
        cursor: nextCursor,
        isLoadMore: true,
        preserveSelectionOnReplace: true,
      });
    }

    async function refresh(): Promise<CommitHistoryPage | null> {
      if (disposed || repoId === null) {
        return null;
      }
      generation += 1;
      activePending = null;
      activeInitialPromise = null;
      activeLoadMorePromise = null;
      loadingMore = false;
      nextCursor = null;
      hasMore = false;
      return await fetchPage({
        cursor: null,
        isLoadMore: false,
        preserveSelectionOnReplace: true,
      });
    }

    async function setContext(
      nextRepoIdInput: string | null,
      nextRefNameInput?: string | null,
      setOptions: { autoLoad?: boolean } = {},
    ): Promise<CommitHistoryPage | null> {
      const normalizedRepoId =
        typeof nextRepoIdInput === 'string' && nextRepoIdInput.trim().length > 0
          ? nextRepoIdInput.trim()
          : null;
      const normalizedRef =
        nextRefNameInput !== undefined ? normalizeRefName(nextRefNameInput) : refName;

      const repoChanged = normalizedRepoId !== repoId;
      const refChanged = normalizedRef !== refName;

      // 空仓库幂等短路，避免重复递增代数与无效广播
      if (
        !repoChanged &&
        !refChanged &&
        normalizedRepoId === null &&
        entries.length === 0 &&
        !loadingInitial &&
        !loadingMore &&
        error === null
      ) {
        return null;
      }

      // 同仓同 ref 且已有数据或在途首页请求时复用，不重复发请求
      if (!repoChanged && !refChanged) {
        if (loadingInitial && activeInitialPromise !== null) {
          return await activeInitialPromise;
        }
        if (loadedPageCount > 0 || setOptions.autoLoad === false) {
          return null;
        }
        return await fetchPage({
          cursor: null,
          isLoadMore: false,
          preserveSelectionOnReplace: true,
        });
      }

      generation += 1;
      repoId = normalizedRepoId;
      refName = normalizedRepoId === null ? null : normalizedRef;
      // 切仓或切换 ref 时立即清空旧列表与旧选中，防止跨仓/跨分支残留
      resetEntriesAndPagination(true);
      emitChange();

      if (repoId === null || setOptions.autoLoad === false) {
        return null;
      }
      return await fetchPage({
        cursor: null,
        isLoadMore: false,
        preserveSelectionOnReplace: false,
      });
    }

    async function setRefName(
      nextRefNameInput: string | null,
      setOptions: { autoLoad?: boolean } = {},
    ): Promise<CommitHistoryPage | null> {
      return await setContext(repoId, nextRefNameInput, setOptions);
    }

    function selectCommit(oid: string | null): CommitSummaryEntry | null {
      const normalized =
        oid !== null && oid.trim().length > 0 ? normalizeCommitOid(oid) : null;
      if (normalized === null) {
        // 冗余的 null -> null 同步绝不推进 selectionSeq，避免受控初始 selectedOid=null 阻断首条自动选择（R1-P1-12）
        if (selectedOid === null) {
          return null;
        }
        selectionSeq += 1;
        selectedOid = null;
        emitChange();
        return null;
      }
      selectionSeq += 1;
      const matched =
        entries.find((entry) => normalizeCommitOid(entry.oid) === normalized) ?? null;
      if (selectedOid !== normalized) {
        selectedOid = normalized;
        emitChange();
      }
      return matched;
    }

    function clear(): void {
      generation += 1;
      repoId = null;
      refName = null;
      resetEntriesAndPagination(true);
      emitChange();
    }

    function subscribe(listener: (state: CommitListState) => void): () => void {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    }

    function dispose(): void {
      if (disposed) {
        return;
      }
      disposed = true;
      generation += 1;
      activePending = null;
      activeInitialPromise = null;
      activeLoadMorePromise = null;
      listeners.clear();
    }

    return {
      getState: snapshotState,
      subscribe,
      setContext,
      setRefName,
      loadInitial,
      loadMore,
      refresh,
      selectCommit,
      clear,
      dispose,
    };
  }
</script>

<script lang="ts">
  // 历史提交虚拟滚动列表组件：游标分页、OID 去重、ref 筛选、上下键连选自动滚动与跨仓隔离
  import { untrack } from 'svelte';
  import {
    createVirtualizer,
    type SvelteVirtualizer,
    type VirtualItem,
  } from '@tanstack/svelte-virtual';

  let {
    controller,
    repoId = undefined,
    refName = undefined,
    refs = null,
    refOptions = undefined,
    entries = undefined,
    selectedOid = undefined,
    autoSelectFirst = false,
    autoLoad = true,
    refreshSeq = undefined,
    pageLimit = DEFAULT_HISTORY_PAGE_LIMIT,
    viewportHeight = DEFAULT_COMMIT_VIEWPORT_HEIGHT,
    rowHeight = DEFAULT_COMMIT_ROW_HEIGHT,
    overscan = DEFAULT_COMMIT_OVERSCAN,
    initialScrollTop = 0,
    loadMoreThresholdPx = DEFAULT_LOAD_MORE_THRESHOLD_PX,
    fetcher = undefined,
    focus = undefined,
    onSelectCommit = undefined,
    onRefChange = undefined,
  }: CommitListProps = $props();

  let ownedController = $state<CommitListController | null>(null);
  let controllerVersion = $state<number>(0);

  let localRefName = $state<string | null>(null);
  let localSelectedOid = $state<string | null>(null);

  let scrollContainerEl = $state<HTMLDivElement | null>(null);
  let userScrollTop = $state<number | null>(null);
  let tanstackItems = $state<readonly VirtualItem[] | null>(null);
  let tanstackTotalSize = $state<number | null>(null);
  let virtualizerReady = $state<boolean>(false);
  let virtualizerRef: SvelteVirtualizer<HTMLDivElement, HTMLDivElement> | null = null;

  let lastSyncedRepoId: string | null | undefined = undefined;
  let lastAppliedRefProp: string | null | undefined = undefined;
  let lastAppliedSelectedProp: string | null | undefined = undefined;
  let lastAppliedRefreshSeq: number | undefined = undefined;

  const isRefControlled = $derived<boolean>(
    refName !== undefined && onRefChange !== undefined,
  );
  const isSelectionControlled = $derived<boolean>(
    selectedOid !== undefined && onSelectCommit !== undefined,
  );
  const shouldOwnController = $derived<boolean>(
    controller === undefined && entries === undefined,
  );

  const safeRowHeight = $derived<number>(
    Number.isFinite(rowHeight) && rowHeight > 0 ? rowHeight : DEFAULT_COMMIT_ROW_HEIGHT,
  );
  const safeViewportHeight = $derived<number>(
    Number.isFinite(viewportHeight) && viewportHeight > 0
      ? viewportHeight
      : DEFAULT_COMMIT_VIEWPORT_HEIGHT,
  );
  const safeOverscan = $derived<number>(
    Number.isFinite(overscan) && overscan >= 0 ? Math.floor(overscan) : DEFAULT_COMMIT_OVERSCAN,
  );

  // 客户端按需自建内部控制器，并在依赖实例变化或组件卸载时释放
  $effect(() => {
    if (!shouldOwnController) {
      ownedController = null;
      return;
    }
    const currentFetcher = fetcher;
    const currentLimit = pageLimit;
    const currentAutoSelect = autoSelectFirst;
    const created = untrack(() =>
      createCommitListController({
        fetcher: currentFetcher,
        pageLimit: currentLimit,
        autoSelectFirst: currentAutoSelect,
        onAutoSelect: (entry) => {
          onSelectCommit?.(entry);
        },
      }),
    );
    ownedController = created;
    return () => {
      created.dispose();
      if (ownedController === created) {
        ownedController = null;
      }
    };
  });

  const activeController = $derived<CommitListController | null>(
    controller ?? ownedController,
  );

  // 订阅控制器状态快照变更，使用 untrack 避免响应式循环
  $effect(() => {
    const current = activeController;
    if (current === null) {
      return;
    }
    const unsub = current.subscribe(() => {
      untrack(() => {
        controllerVersion += 1;
      });
    });
    untrack(() => {
      controllerVersion += 1;
    });
    return () => {
      unsub();
    };
  });

  // 同步外部 repoId、refName 与定向刷新序号 refreshSeq 到控制器，切仓时重置滚动位置并清空旧选择，同仓刷新保留实例与有效选中（R1-P1-12 / R1-P1-15）
  $effect(() => {
    const current = activeController;
    const hasRepoIdProp = repoId !== undefined;
    const nextRepoId =
      typeof repoId === 'string' && repoId.trim().length > 0 ? repoId.trim() : null;
    const nextRefProp = refName;
    const nextRefreshSeq = refreshSeq;
    const refControlled = isRefControlled;
    const selectionControlled = isSelectionControlled;
    const shouldAutoLoad = autoLoad;

    untrack(() => {
      if (!hasRepoIdProp && nextRefProp === undefined && nextRefreshSeq === undefined) {
        return;
      }

      const repoChanged =
        hasRepoIdProp && lastSyncedRepoId !== undefined && lastSyncedRepoId !== nextRepoId;
      const shouldSyncRefProp =
        nextRefProp !== undefined && (refControlled || nextRefProp !== lastAppliedRefProp);

      if (shouldSyncRefProp) {
        lastAppliedRefProp = nextRefProp;
        if (!refControlled) {
          localRefName = nextRefProp;
        }
      } else if (repoChanged && !refControlled) {
        localRefName = null;
      }

      const resolvedRef: string | null = refControlled
        ? (nextRefProp ?? null)
        : nextRefProp !== undefined && shouldSyncRefProp
          ? (nextRefProp ?? null)
          : localRefName;

      if (repoChanged) {
        userScrollTop = null;
        if (scrollContainerEl !== null) {
          scrollContainerEl.scrollTop = 0;
        }
        if (!selectionControlled) {
          localSelectedOid = null;
        }
        onSelectCommit?.(null);
      }

      if (hasRepoIdProp) {
        lastSyncedRepoId = nextRepoId;
      }

      const prevControllerRepoId = current?.getState().repoId ?? null;
      const prevControllerRefName = current?.getState().refName ?? null;
      const normalizedResolvedRef =
        resolvedRef !== null && resolvedRef.trim().length > 0 ? resolvedRef.trim() : null;
      const contextChanged =
        (hasRepoIdProp && nextRepoId !== prevControllerRepoId) ||
        (shouldSyncRefProp && normalizedResolvedRef !== prevControllerRefName);

      let refreshTriggered = false;
      if (nextRefreshSeq !== undefined) {
        if (lastAppliedRefreshSeq === undefined) {
          lastAppliedRefreshSeq = nextRefreshSeq;
        } else if (nextRefreshSeq !== lastAppliedRefreshSeq) {
          lastAppliedRefreshSeq = nextRefreshSeq;
          refreshTriggered = true;
        }
      } else {
        lastAppliedRefreshSeq = undefined;
      }

      if (current !== null) {
        if (hasRepoIdProp && (contextChanged || !refreshTriggered)) {
          void current.setContext(nextRepoId, resolvedRef, { autoLoad: shouldAutoLoad });
        } else if (shouldSyncRefProp && (contextChanged || !refreshTriggered)) {
          void current.setRefName(resolvedRef, { autoLoad: shouldAutoLoad });
        }
        if (refreshTriggered && !contextChanged && current.getState().repoId !== null) {
          void current.refresh();
        }
      }
    });
  });

  // 同步外部 selectedOid prop 到内部控制器（跳过与控制器当前值一致的冗余同步，防止受控初始 null 误推进 selectionSeq，R1-P1-12）
  $effect(() => {
    const current = activeController;
    const nextSelectedProp = selectedOid;
    const selectionControlled = isSelectionControlled;

    untrack(() => {
      const shouldSync =
        nextSelectedProp !== undefined &&
        (selectionControlled || nextSelectedProp !== lastAppliedSelectedProp);
      if (!shouldSync) {
        return;
      }
      lastAppliedSelectedProp = nextSelectedProp;
      const normalizedNext =
        nextSelectedProp !== null && nextSelectedProp.trim().length > 0
          ? normalizeCommitOid(nextSelectedProp)
          : null;
      if (current !== null) {
        if (normalizedNext !== current.getState().selectedOid) {
          current.selectCommit(normalizedNext);
        }
      } else if (!selectionControlled) {
        localSelectedOid = normalizedNext;
      }
    });
  });

  const controllerState = $derived.by<CommitListState | null>(() => {
    void controllerVersion;
    return activeController !== null ? activeController.getState() : null;
  });

  const effectiveRepoId = $derived<string | null>(
    repoId !== undefined
      ? typeof repoId === 'string' && repoId.trim().length > 0
        ? repoId.trim()
        : null
      : (controllerState?.repoId ?? null),
  );

  const activeEntries = $derived<readonly CommitSummaryEntry[]>(
    entries !== undefined ? entries : (controllerState?.entries ?? []),
  );

  const activeRefName = $derived<string | null>(
    isRefControlled
      ? (refName ?? null)
      : controllerState !== null
        ? controllerState.refName
        : localRefName,
  );

  const activeSelectedOid = $derived<string | null>(
    isSelectionControlled
      ? selectedOid !== null && selectedOid !== undefined
        ? normalizeCommitOid(selectedOid)
        : null
      : controllerState !== null
        ? controllerState.selectedOid
        : localSelectedOid !== null
          ? normalizeCommitOid(localSelectedOid)
          : null,
  );

  const isLoadingInitial = $derived<boolean>(controllerState?.loadingInitial ?? false);
  const isLoadingMore = $derived<boolean>(controllerState?.loadingMore ?? false);
  const hasMore = $derived<boolean>(controllerState?.hasMore ?? false);
  const activeError = $derived<CommandError | null>(controllerState?.error ?? null);

  const effectiveRefOptions = $derived<CommitRefFilterOption[]>(
    buildRefFilterOptions(refs, refOptions, activeRefName),
  );

  const effectiveScrollTop = $derived<number>(userScrollTop ?? initialScrollTop);

  const fallbackWindow = $derived<CommitVirtualWindowSlice<CommitSummaryEntry>>(
    computeCommitVirtualWindow(activeEntries, {
      scrollTop: effectiveScrollTop,
      viewportHeight: safeViewportHeight,
      rowHeight: safeRowHeight,
      overscan: safeOverscan,
    }),
  );

  const renderedItems = $derived.by<CommitVirtualWindowItem<CommitSummaryEntry>[]>(() => {
    if (tanstackItems !== null && tanstackItems.length > 0) {
      const mapped: CommitVirtualWindowItem<CommitSummaryEntry>[] = [];
      for (const vItem of tanstackItems) {
        const entry = activeEntries[vItem.index];
        if (entry !== undefined) {
          mapped.push({
            index: vItem.index,
            top: vItem.start,
            size: vItem.size,
            item: entry,
          });
        }
      }
      if (mapped.length > 0) {
        return mapped;
      }
    }
    return fallbackWindow.items;
  });

  const totalHeight = $derived<number>(
    tanstackTotalSize !== null && tanstackItems !== null && tanstackItems.length > 0
      ? tanstackTotalSize
      : fallbackWindow.totalHeight,
  );

  const renderedStartIndex = $derived<number>(
    renderedItems.length > 0 ? renderedItems[0].index : 0,
  );
  const renderedEndIndex = $derived<number>(
    renderedItems.length > 0 ? renderedItems[renderedItems.length - 1].index : -1,
  );

  const activeDescendantId = $derived.by<string | undefined>(() => {
    if (activeSelectedOid === null) {
      return undefined;
    }
    const matched = activeEntries.find(
      (item) => normalizeCommitOid(item.oid) === activeSelectedOid,
    );
    return matched ? `commit-row-${matched.oid}` : undefined;
  });

  // 浏览器运行时挂载 @tanstack/svelte-virtual；在 SSR/jsdom 受限环境下安全降级到 fallbackWindow
  $effect(() => {
    if (typeof window === 'undefined' || scrollContainerEl === null) {
      virtualizerRef = null;
      virtualizerReady = false;
      tanstackItems = null;
      tanstackTotalSize = null;
      return;
    }

    const hostEl = scrollContainerEl;
    const initCount = untrack(() => activeEntries.length);
    const initSize = untrack(() => safeRowHeight);
    const initScan = untrack(() => safeOverscan);
    const initHeight = untrack(() => safeViewportHeight);
    const initOffset = untrack(() => effectiveScrollTop);

    try {
      const virtualizerStore = createVirtualizer<HTMLDivElement, HTMLDivElement>({
        count: initCount,
        getScrollElement: () => hostEl,
        estimateSize: () => initSize,
        overscan: initScan,
        initialRect: { width: 600, height: initHeight },
        initialOffset: initOffset,
      });

      const unsubscribe = virtualizerStore.subscribe(
        (instance: SvelteVirtualizer<HTMLDivElement, HTMLDivElement>) => {
          virtualizerRef = instance;
          virtualizerReady = true;
          tanstackItems = instance.getVirtualItems();
          tanstackTotalSize = instance.getTotalSize();
        },
      );

      return () => {
        unsubscribe();
        virtualizerRef = null;
        virtualizerReady = false;
        tanstackItems = null;
        tanstackTotalSize = null;
      };
    } catch {
      // jsdom 或受限宿主缺失 ResizeObserver 时优雅降级为内置等高窗口切片
      virtualizerRef = null;
      virtualizerReady = false;
      tanstackItems = null;
      tanstackTotalSize = null;
      return;
    }
  });

  // 列表条目或尺寸变化时增量更新虚拟化器参数，不重建滚动容器实例
  $effect(() => {
    if (!virtualizerReady) {
      return;
    }
    const count = activeEntries.length;
    const estSize = safeRowHeight;
    const scan = safeOverscan;
    const vpHeight = safeViewportHeight;
    untrack(() => {
      try {
        virtualizerRef?.setOptions({
          count,
          estimateSize: () => estSize,
          overscan: scan,
          initialRect: { width: 600, height: vpHeight },
        });
      } catch {
        // 忽略受限环境增量更新异常
      }
    });
  });

  function scrollIndexIntoView(index: number): void {
    const measuredViewport =
      scrollContainerEl !== null && scrollContainerEl.clientHeight > 0
        ? scrollContainerEl.clientHeight
        : safeViewportHeight;
    const currentTop =
      scrollContainerEl !== null ? scrollContainerEl.scrollTop : effectiveScrollTop;
    const nextTop = computeScrollTopToRevealIndex({
      index,
      rowHeight: safeRowHeight,
      viewportHeight: measuredViewport,
      currentScrollTop: currentTop,
      totalCount: activeEntries.length,
    });

    userScrollTop = nextTop;
    if (scrollContainerEl !== null) {
      scrollContainerEl.scrollTop = nextTop;
    }
    if (virtualizerRef !== null) {
      try {
        virtualizerRef.scrollToIndex(index, { align: 'auto' });
      } catch {
        // jsdom 未实现 scrollTo 时保留 scrollTop 定位兜底
      }
    }
  }

  /** 将 DOM 焦点统一保持在 listbox 容器上，虚拟行滚出卸载时绝不丢失焦点（R1-P2-04） */
  function focusListboxContainer(): void {
    const el = scrollContainerEl;
    if (el === null || typeof el.focus !== 'function') {
      return;
    }
    const activeEl = typeof document !== 'undefined' ? document.activeElement : null;
    if (activeEl !== el) {
      try {
        el.focus({ preventScroll: true });
      } catch {
        el.focus();
      }
    }
  }

  function handleRowMouseDown(event: MouseEvent): void {
    event.preventDefault();
    focusListboxContainer();
  }

  function handleSelectEntry(
    entry: CommitSummaryEntry,
    index: number,
    reveal: boolean,
    ensureFocus = true,
  ): void {
    if (ensureFocus) {
      focusListboxContainer();
    }
    focus?.setScope('commit_list', { isTextInputFocused: false });
    focus?.setSelectedCommitDetailsText(`${entry.shortOid} ${entry.subject}`);

    // 无论受控与否均立即同步到控制器以递增 selectionSeq，防止点击与父 prop 回流间的微任务窗口被迟到刷新抢选（R1-P1-12）
    if (activeController !== null) {
      activeController.selectCommit(entry.oid);
    } else if (!isSelectionControlled) {
      localSelectedOid = normalizeCommitOid(entry.oid);
    }
    if (reveal) {
      scrollIndexIntoView(index);
    }
    onSelectCommit?.(entry);
  }

  function handleRefSelectChange(event: Event & { currentTarget: HTMLSelectElement }): void {
    const rawValue = event.currentTarget.value;
    const nextRef = rawValue.length > 0 ? rawValue : null;
    userScrollTop = null;
    if (scrollContainerEl !== null) {
      scrollContainerEl.scrollTop = 0;
    }
    onRefChange?.(nextRef);
    if (isRefControlled) {
      return;
    }
    localRefName = nextRef;
    if (activeController !== null) {
      void activeController.setRefName(nextRef, { autoLoad });
    }
  }

  function handleViewportScroll(event: UIEvent & { currentTarget: HTMLDivElement }): void {
    const el = event.currentTarget;
    userScrollTop = el.scrollTop;

    if (
      activeController !== null &&
      shouldTriggerLoadMoreOnScroll({
        scrollTop: el.scrollTop,
        clientHeight: el.clientHeight > 0 ? el.clientHeight : safeViewportHeight,
        scrollHeight: el.scrollHeight > 0 ? el.scrollHeight : totalHeight,
        thresholdPx: loadMoreThresholdPx,
        hasMore,
        loadingInitial: isLoadingInitial,
        loadingMore: isLoadingMore,
      })
    ) {
      void activeController.loadMore();
    }
  }

  function handleListKeyDown(event: KeyboardEvent): void {
    const action = resolveCommitListKeyAction(activeEntries, activeSelectedOid, event);
    if (action.type !== 'select') {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    handleSelectEntry(action.entry, action.index, true);

    // 键盘连续向下翻选接近尾部时自动预加载下一页历史
    if (
      activeController !== null &&
      hasMore &&
      !isLoadingInitial &&
      !isLoadingMore &&
      action.index >= Math.max(0, activeEntries.length - 3)
    ) {
      void activeController.loadMore();
    }
  }

  function handleFocusIn(): void {
    focus?.setScope('commit_list', { isTextInputFocused: false });
  }

  function handleLoadMoreClick(): void {
    if (activeController !== null) {
      void activeController.loadMore();
    }
  }

  function handleRefreshClick(): void {
    if (activeController !== null) {
      void activeController.refresh();
    }
  }
</script>

<section
  class="commit-list-root"
  data-testid="commit-list-root"
  data-focus-scope="commit_list"
  data-repo-id={effectiveRepoId ?? ''}
  data-ref-name={activeRefName ?? ''}
  data-entry-count={activeEntries.length}
  data-has-more={hasMore ? 'true' : 'false'}
  aria-label="提交历史列表"
  onfocusin={handleFocusIn}
>
  <header class="commit-list-toolbar" data-testid="commit-list-toolbar">
    <div class="toolbar-ref-filter">
      <label class="ref-filter-label" for="commit-list-ref-select">引用</label>
      <select
        id="commit-list-ref-select"
        class="ref-filter-select"
        data-testid="commit-list-ref-select"
        aria-label="按引用筛选提交历史"
        value={activeRefName ?? ''}
        disabled={effectiveRepoId === null && entries === undefined}
        onchange={handleRefSelectChange}
      >
        {#each effectiveRefOptions as opt (opt.value ?? '__HEAD__')}
          <option value={opt.value ?? ''}>{opt.label}</option>
        {/each}
      </select>
    </div>

    <div class="toolbar-meta">
      <span class="commit-count" data-testid="commit-list-count">
        已加载 {activeEntries.length} 条{#if hasMore}+{/if}
      </span>
      {#if activeController !== null}
        <button
          type="button"
          class="toolbar-btn"
          data-testid="commit-list-refresh-btn"
          disabled={effectiveRepoId === null || isLoadingInitial}
          onclick={handleRefreshClick}
        >
          {isLoadingInitial ? '加载中...' : '刷新'}
        </button>
      {/if}
    </div>
  </header>

  {#if activeError !== null}
    <div
      class="commit-list-error"
      data-testid="commit-list-error"
      data-error-code={activeError.code}
      role="alert"
    >
      <span class="error-message">[{activeError.code}] {activeError.message}</span>
      {#if activeController !== null}
        <button
          type="button"
          class="toolbar-btn"
          data-testid="commit-list-retry-btn"
          onclick={handleRefreshClick}
        >
          重新加载
        </button>
      {/if}
    </div>
  {/if}

  <div class="commit-list-body">
    {#if effectiveRepoId === null && entries === undefined && activeEntries.length === 0}
      <div class="commit-list-empty" data-testid="commit-list-no-repo">
        请先打开本地仓库以浏览提交历史。
      </div>
    {:else if isLoadingInitial && activeEntries.length === 0}
      <div class="commit-list-empty" data-testid="commit-list-loading" role="status" aria-live="polite">
        正在加载提交历史...
      </div>
    {:else if activeEntries.length === 0}
      <div class="commit-list-empty" data-testid="commit-list-empty">
        当前引用下尚无提交记录。
      </div>
    {:else}
      <div
        {@attach (node) => {
          scrollContainerEl = node;
          return () => {
            scrollContainerEl = null;
          };
        }}
        class="commit-viewport"
        data-testid="commit-list-viewport"
        data-total-rows={activeEntries.length}
        data-rendered-rows={renderedItems.length}
        data-start-index={renderedStartIndex}
        data-end-index={renderedEndIndex}
        role="listbox"
        tabindex="0"
        aria-label="提交历史虚拟列表"
        aria-activedescendant={activeDescendantId}
        style={`height: ${safeViewportHeight}px;`}
        onscroll={handleViewportScroll}
        onkeydown={handleListKeyDown}
      >
        <div class="commit-virtual-canvas" style={`height: ${totalHeight}px;`}>
          {#each renderedItems as vItem (vItem.item.oid)}
            {@const entry = vItem.item}
            {@const isSelected =
              activeSelectedOid !== null && normalizeCommitOid(entry.oid) === activeSelectedOid}
            {@const badges = parseCommitRefBadges(entry.refBadges, {
              isHead: entry.isHead,
              refs,
            })}
            {@const isMergeCommit = entry.isMerge || entry.parentOids.length >= 2}
            {@const isRootCommit = entry.isRoot || entry.parentOids.length === 0}
            <div
              id={`commit-row-${entry.oid}`}
              class={['commit-row', isSelected && 'commit-row-selected']}
              role="option"
              aria-selected={isSelected}
              data-testid="commit-list-row"
              data-virtual-index={vItem.index}
              data-commit-oid={entry.oid}
              data-is-head={entry.isHead ? 'true' : 'false'}
              data-is-merge={isMergeCommit ? 'true' : 'false'}
              data-is-root={isRootCommit ? 'true' : 'false'}
              style={`transform: translateY(${vItem.top}px); height: ${vItem.size}px;`}
              onmousedown={handleRowMouseDown}
              onclick={() => handleSelectEntry(entry, vItem.index, false, true)}
              onkeydown={handleListKeyDown}
            >
              <div class="commit-row-main">
                <div class="commit-subject-line">
                  {#if isMergeCommit}
                    <span
                      class="commit-kind-tag commit-kind-merge"
                      data-testid="commit-merge-badge"
                      title={`合并提交（${entry.parentOids.length} 个父节点）`}
                    >
                      Merge
                    </span>
                  {:else if isRootCommit}
                    <span
                      class="commit-kind-tag commit-kind-root"
                      data-testid="commit-root-badge"
                      title="根提交（无父提交）"
                    >
                      Root
                    </span>
                  {/if}

                  {#if badges.length > 0}
                    <span class="ref-badge-group" data-testid="commit-ref-badges">
                      {#each badges as badge (`${badge.kind}:${badge.label}`)}
                        <span
                          class={[
                            'ref-badge',
                            badge.kind === 'head' && 'ref-badge-head',
                            badge.kind === 'local' && 'ref-badge-local',
                            badge.kind === 'remote' && 'ref-badge-remote',
                            badge.kind === 'tag' && 'ref-badge-tag',
                          ]}
                          data-testid="commit-ref-badge"
                          data-badge-kind={badge.kind}
                          title={badge.raw}
                        >
                          {badge.label}
                        </span>
                      {/each}
                    </span>
                  {/if}

                  <span class="commit-subject" data-testid="commit-row-subject" title={entry.subject}>
                    {entry.subject.length > 0 ? entry.subject : '(无提交说明)'}
                  </span>
                </div>

                <div class="commit-meta-line">
                  <span
                    class="commit-author"
                    data-testid="commit-row-author"
                    title={entry.authorEmail ? `${entry.authorName} <${entry.authorEmail}>` : entry.authorName}
                  >
                    {entry.authorName}
                  </span>
                  <span class="meta-sep" aria-hidden="true">·</span>
                  <code class="commit-short-sha" data-testid="commit-row-sha">
                    {entry.shortOid}
                  </code>
                  <span class="meta-sep" aria-hidden="true">·</span>
                  <time
                    class="commit-time"
                    data-testid="commit-row-time"
                    datetime={formatCommitIsoTimestamp(entry.authorTimestampSec)}
                  >
                    {formatCommitTimestamp(entry.authorTimestampSec)}
                  </time>
                </div>
              </div>
            </div>
          {/each}
        </div>
      </div>

      <footer class="commit-list-footer" data-testid="commit-list-footer">
        {#if hasMore}
          <button
            type="button"
            class="load-more-btn"
            data-testid="commit-list-load-more-btn"
            disabled={isLoadingMore || isLoadingInitial || activeController === null}
            aria-busy={isLoadingMore ? 'true' : undefined}
            onclick={handleLoadMoreClick}
          >
            {isLoadingMore ? '正在加载更多提交...' : '加载更多提交'}
          </button>
        {:else}
          <span class="footer-end-label" data-testid="commit-list-end-label">
            已加载全部 {activeEntries.length} 条提交
          </span>
        {/if}
      </footer>
    {/if}
  </div>
</section>

<style>
  .commit-list-root {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    min-width: 0;
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    user-select: none;
    -webkit-user-select: none;
  }

  .commit-list-toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    min-height: var(--toolbar-height);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .toolbar-ref-filter {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    flex: 1;
  }

  .ref-filter-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
    white-space: nowrap;
  }

  .ref-filter-select {
    min-width: 0;
    max-width: 100%;
    flex: 1;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .ref-filter-select:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .toolbar-meta {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-shrink: 0;
  }

  .commit-count {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    white-space: nowrap;
  }

  .toolbar-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
  }

  .toolbar-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .toolbar-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .toolbar-btn:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .commit-list-error {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .error-message {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .commit-list-body {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
  }

  .commit-list-empty {
    padding: var(--space-3);
    color: var(--text-muted);
    font-size: var(--font-size-sm);
  }

  .commit-viewport {
    position: relative;
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overflow-x: hidden;
    overscroll-behavior: none;
    background: var(--bg-panel);
  }

  .commit-viewport:focus-visible {
    outline: none;
    box-shadow: inset var(--focus-ring);
  }

  .commit-virtual-canvas {
    position: relative;
    width: 100%;
  }

  .commit-row {
    position: absolute;
    top: 0;
    left: 0;
    width: 100%;
    box-sizing: border-box;
    display: flex;
    align-items: center;
    padding: var(--space-1) var(--space-3);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    cursor: pointer;
  }

  .commit-row:hover {
    background: var(--bg-surface-hover);
  }

  .commit-row-selected,
  .commit-row-selected:hover {
    background: var(--bg-selected);
  }

  .commit-row-main {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
    width: 100%;
  }

  .commit-subject-line {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .commit-subject {
    font-size: var(--font-size-sm);
    font-weight: 500;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
    flex: 1;
  }

  .commit-kind-tag {
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    font-weight: 600;
    flex-shrink: 0;
  }

  .commit-kind-merge {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .commit-kind-root {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .ref-badge-group {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
    max-width: 45%;
    overflow: hidden;
  }

  .ref-badge {
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .ref-badge-head {
    background: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .ref-badge-local {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .ref-badge-remote {
    background: var(--bg-selected);
    color: var(--text-primary);
    border: var(--space-hairline) solid var(--border-strong);
  }

  .ref-badge-tag {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .commit-meta-line {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    min-width: 0;
  }

  .commit-author {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 45%;
    color: var(--text-secondary);
  }

  .commit-short-sha {
    font-family: var(--font-mono);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .commit-time {
    font-family: var(--font-mono);
    white-space: nowrap;
    flex-shrink: 0;
  }

  .meta-sep {
    color: var(--border-strong);
    flex-shrink: 0;
  }

  .commit-list-footer {
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--space-2) var(--space-3);
    border-top: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  .load-more-btn {
    padding: var(--space-1) var(--space-3);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
  }

  .load-more-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .load-more-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .load-more-btn:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }

  .footer-end-label {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }
</style>
