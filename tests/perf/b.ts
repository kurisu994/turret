// P11 性能基线测量脚本：接入生产 Bookmarks / RepoStore / DraftStore / CommitList / CommitDetails 纯函数与状态机路径
//
// 测量范围：
// 1. Bookmarks 冷启水合与分组树构建（调用生产 Bookmarks.svelte 的 cloneBookmarkStoreSnapshot / groupBookmarksByFolder / buildBookmarkSummaryFromRefTree / isRepoMarkedOpen）；
// 2. 单仓切回热路径（真实驱动生产 createRepoStore + createDraftStore 执行 Bookmarks -> Repo B -> Repo A 切回与零串仓校验）；
// 3. 10,000 条基础历史快速翻页（调用生产 CommitList.svelte 的 validateCommitHistoryPageResponse / deduplicateCommitEntries / computeCommitVirtualWindow / shouldTriggerLoadMoreOnScroll / parseCommitRefBadges）；
// 4. 10,000 条基础历史键盘连选与迟到详情拦截（调用生产 CommitList.svelte 的 resolveCommitListKeyAction / computeScrollTopToRevealIndex 与 CommitDetails.svelte 的 validateCommitDetailResponse / resolveCommitParents）。
//
// 仅输出真实采样基线测量结果与分位统计（min / p50 / p95 / max / mean），
// 对需要真实 release 桌面 WebView 宿主的冷启首帧与合成器帧轨迹诚实标记 `REQUIRES_RELEASE_HOST`，
// 绝不伪造零采样假绿，亦不用基础历史列表结果替代 P20 拓扑渲染基线。

import path from 'node:path';
import { performance } from 'node:perf_hooks';
import { fileURLToPath } from 'node:url';
import type { RepoSnapshot } from '$lib/ipc';
import {
  MAX_HISTORY_PAGE_LIMIT,
  type BookmarkEntry,
  type BookmarkFolder,
  type BookmarkRepoSummary,
  type BookmarkStoreSnapshot,
  type CommitDetailResponse,
  type CommitHistoryCursor,
  type CommitHistoryPage,
  type CommitSummaryEntry,
  type RecentRepoEntry,
  type RefTreeSnapshot,
} from '$lib/ipc_m11';
import { createDraftStore } from '$stores/draft.svelte';
import { createRepoStore } from '$stores/repo.svelte';
import * as BookmarksModule from '../../src/components/bookmarks/Bookmarks.svelte';
import * as CommitDetailsModule from '../../src/components/commit-list/CommitDetails.svelte';
import * as CommitListModule from '../../src/components/commit-list/CommitList.svelte';
import {
  P10_RELEASE_HOST_CONDITIONS,
  P10_TARGETS,
  summarizeLatencySamples,
  type LatencySummary,
} from './a';
import { createMulberry32 } from './support/seed';

// ============================================================================
// 生产组件 <script module> 纯函数绑定（兼容 tsc --noEmit / svelte-check / Vitest）
// ============================================================================

function readSvelteModuleExport<T>(mod: object, exportName: string): T {
  if (!(exportName in mod)) {
    throw new Error(`Expected production module export "${exportName}" to exist`);
  }
  const candidate: unknown = Reflect.get(mod, exportName);
  const widened: unknown = candidate;
  return widened as T;
}

interface ProductionBookmarkFolderTreeGroup {
  folder: BookmarkFolder;
  depth: number;
  collapsed: boolean;
  bookmarks: BookmarkEntry[];
  totalBookmarkCount: number;
}

interface ProductionBookmarksGroupedView {
  ungrouped: BookmarkEntry[];
  folders: ProductionBookmarkFolderTreeGroup[];
}

interface ProductionOpenWindowMatchState {
  activeRepoId?: string | null;
  activeWorktreePath?: string | null;
  openRepoIds?: readonly string[] | ReadonlySet<string>;
  openRepoPaths?: readonly string[] | ReadonlySet<string>;
  openWindowsByRepoId?: Readonly<Record<string, string>>;
}

interface ProductionCommitVirtualWindowSlice<T> {
  startIndex: number;
  endIndex: number;
  totalCount: number;
  totalHeight: number;
  offsetTop: number;
  items: Array<{ index: number; top: number; size: number; item: T }>;
}

type ProductionCommitListKeyAction =
  | { type: 'select'; index: number; entry: CommitSummaryEntry }
  | { type: 'none' };

type ProductionValidationResult =
  | { valid: true; reason: null }
  | { valid: false; reason: string };

const cloneBookmarkStoreSnapshotProd = readSvelteModuleExport<
  (snapshot: BookmarkStoreSnapshot) => BookmarkStoreSnapshot
>(BookmarksModule, 'cloneBookmarkStoreSnapshot');

const groupBookmarksByFolderProd = readSvelteModuleExport<
  (
    snapshot: BookmarkStoreSnapshot,
    collapsedFolderIds?: ReadonlySet<string> | readonly string[],
  ) => ProductionBookmarksGroupedView
>(BookmarksModule, 'groupBookmarksByFolder');

const buildBookmarkSummaryFromRefTreeProd = readSvelteModuleExport<
  (refTree: RefTreeSnapshot) => BookmarkRepoSummary
>(BookmarksModule, 'buildBookmarkSummaryFromRefTree');

const isRepoMarkedOpenProd = readSvelteModuleExport<
  (
    target: {
      repoId?: string | null;
      worktreePath?: string | null;
      canonicalGitDirPath?: string | null;
    },
    openState: ProductionOpenWindowMatchState,
  ) => { isOpen: boolean; windowLabel: string | null }
>(BookmarksModule, 'isRepoMarkedOpen');

const deduplicateCommitEntriesProd = readSvelteModuleExport<
  (
    existing: readonly CommitSummaryEntry[],
    incoming: readonly CommitSummaryEntry[],
  ) => CommitSummaryEntry[]
>(CommitListModule, 'deduplicateCommitEntries');

const computeCommitVirtualWindowProd = readSvelteModuleExport<
  <T>(
    items: readonly T[],
    options?: {
      scrollTop?: number;
      viewportHeight?: number;
      rowHeight?: number;
      overscan?: number;
    },
  ) => ProductionCommitVirtualWindowSlice<T>
>(CommitListModule, 'computeCommitVirtualWindow');

const computeScrollTopToRevealIndexProd = readSvelteModuleExport<
  (params: {
    index: number;
    rowHeight: number;
    viewportHeight: number;
    currentScrollTop: number;
    totalCount: number;
  }) => number
>(CommitListModule, 'computeScrollTopToRevealIndex');

const shouldTriggerLoadMoreOnScrollProd = readSvelteModuleExport<
  (params: {
    scrollTop: number;
    clientHeight: number;
    scrollHeight: number;
    thresholdPx?: number;
    hasMore: boolean;
    loadingInitial: boolean;
    loadingMore: boolean;
  }) => boolean
>(CommitListModule, 'shouldTriggerLoadMoreOnScroll');

const resolveCommitListKeyActionProd = readSvelteModuleExport<
  (
    entries: readonly CommitSummaryEntry[],
    currentSelectedOid: string | null,
    event: {
      key: string;
      metaKey?: boolean;
      ctrlKey?: boolean;
      altKey?: boolean;
      shiftKey?: boolean;
      defaultPrevented?: boolean;
    },
  ) => ProductionCommitListKeyAction
>(CommitListModule, 'resolveCommitListKeyAction');

const validateCommitHistoryPageResponseProd = readSvelteModuleExport<
  (
    response: CommitHistoryPage,
    expected: {
      repoId: string;
      refName: string | null;
      requestId: string;
      generation: number;
      isLoadMore: boolean;
    } | null,
  ) => ProductionValidationResult
>(CommitListModule, 'validateCommitHistoryPageResponse');

const parseCommitRefBadgesProd = readSvelteModuleExport<
  (
    refBadges: readonly string[],
    options?: {
      isHead?: boolean;
      refs?: RefTreeSnapshot | null;
      remoteNames?: readonly string[];
    },
  ) => Array<{ raw: string; label: string; kind: string }>
>(CommitListModule, 'parseCommitRefBadges');

const validateCommitDetailResponseProd = readSvelteModuleExport<
  (
    response: CommitDetailResponse,
    expected: {
      repoId: string;
      commitOid: string;
      requestedParentOid: string | null;
      requestId: string;
      detailSeq: number;
      generation: number;
    } | null,
  ) => ProductionValidationResult
>(CommitDetailsModule, 'validateCommitDetailResponse');

const resolveCommitParentsProd = readSvelteModuleExport<
  (detail: CommitDetailResponse) => Array<{ oid: string; shortOid: string; subject: string }>
>(CommitDetailsModule, 'resolveCommitParents');

/** P11 本地基线已接入的生产模块清单（用于审计可溯源） */
export const P11_PRODUCTION_BINDINGS = Object.freeze([
  'src/components/bookmarks/Bookmarks.svelte::cloneBookmarkStoreSnapshot',
  'src/components/bookmarks/Bookmarks.svelte::groupBookmarksByFolder',
  'src/components/bookmarks/Bookmarks.svelte::buildBookmarkSummaryFromRefTree',
  'src/components/bookmarks/Bookmarks.svelte::isRepoMarkedOpen',
  'src/stores/repo.svelte.ts::createRepoStore',
  'src/stores/draft.svelte.ts::createDraftStore',
  'src/components/commit-list/CommitList.svelte::deduplicateCommitEntries',
  'src/components/commit-list/CommitList.svelte::validateCommitHistoryPageResponse',
  'src/components/commit-list/CommitList.svelte::computeCommitVirtualWindow',
  'src/components/commit-list/CommitList.svelte::computeScrollTopToRevealIndex',
  'src/components/commit-list/CommitList.svelte::shouldTriggerLoadMoreOnScroll',
  'src/components/commit-list/CommitList.svelte::resolveCommitListKeyAction',
  'src/components/commit-list/CommitList.svelte::parseCommitRefBadges',
  'src/components/commit-list/CommitDetails.svelte::validateCommitDetailResponse',
  'src/components/commit-list/CommitDetails.svelte::resolveCommitParents',
] as const);

/** P11 参考性能目标与数据集冻结常量（基础列表结果不可替代 P20 彩色拓扑） */
export const P11_TARGETS = Object.freeze({
  /** Bookmarks 冷启沿用 P10 冷启目标（p95 < 500ms） */
  bookmarksColdStartP95Ms: P10_TARGETS.coldStartP95Ms,
  /** 单仓切回热路径参考预算（p95 < 200ms） */
  singleRepoSwitchBackP95Ms: 200,
  /** 10,000 条基础历史数据集规模 */
  historyDatasetCommitCount: 10_000,
  /** 单页拉取默认条数（严格受限于 MAX_HISTORY_PAGE_LIMIT = 1000） */
  historyDefaultPageSize: 200,
  /** 60Hz 显示器帧时间上限（1.1 * 1000 / 60 ≈ 18.33ms） */
  frameBudget60HzMaxMs: P10_TARGETS.frameBudget60HzMaxMs,
  /** 60Hz 显示器最低有效帧率（>= 57fps） */
  frameMinFps60Hz: P10_TARGETS.frameMinFps60Hz,
  /** 120Hz 显示器帧时间上限（1.1 * 1000 / 120 ≈ 9.17ms，仅按实际宿主刷新率判定） */
  frameBudget120HzMaxMs: 9.17,
  /** 120Hz 显示器最低有效帧率（>= 114fps） */
  frameMinFps120Hz: 114,
  /** 相对冻结基线允许的最大劣化比例（> 10% 阻塞） */
  maxRegressionRatio: P10_TARGETS.maxRegressionRatio,
} as const);

/** P11 测量条件描述常量 */
export const P11_MEASUREMENT_CONDITIONS = Object.freeze({
  ...P10_RELEASE_HOST_CONDITIONS,
  historyCommitCount: P11_TARGETS.historyDatasetCommitCount,
  defaultBookmarkFolderCount: 12,
  defaultBookmarkCount: 80,
  defaultRecentCount: 32,
  defaultPageSize: P11_TARGETS.historyDefaultPageSize,
  defaultKeyboardStepsPerRun: 120,
} as const);

/** Bookmarks 索引与分组视图模型（经由生产 groupBookmarksByFolder 构建） */
export interface HydratedBookmarksViewModel {
  folderCount: number;
  bookmarkCount: number;
  recentCount: number;
  folderChildrenMap: Map<string | null, BookmarkFolder[]>;
  bookmarksByFolder: Map<string | null, BookmarkEntry[]>;
  bookmarksByCanonicalGitDir: Map<string, BookmarkEntry>;
  groupedView: ProductionBookmarksGroupedView;
  openMarkedCount: number;
  searchIndexSize: number;
}

/** Bookmarks 冷启基线测量结果 */
export interface BookmarksColdStartBaseline {
  folderCount: number;
  bookmarkCount: number;
  recentCount: number;
  serializedByteLength: number;
  warmupCount: number;
  sampleCount: number;
  latency: LatencySummary;
  targetReferenceP95Ms: number;
  rawSamplesMs: readonly number[];
}

/** 单仓切回（Bookmarks / Repo A <-> Repo B -> Repo A）基线测量结果 */
export interface SingleRepoSwitchBackBaseline {
  repoCount: number;
  warmupCount: number;
  sampleCount: number;
  crossRepoContaminationCount: number;
  latency: LatencySummary;
  targetReferenceP95Ms: number;
  rawSamplesMs: readonly number[];
}

/** 10,000 条基础历史快速翻页基线测量结果 */
export interface HistoryFastPaginationBaseline {
  commitCount: number;
  pageSize: number;
  pagesPerFullScan: number;
  warmupRuns: number;
  measuredRuns: number;
  totalPagesMeasured: number;
  duplicateOidCount: number;
  missingOidCount: number;
  invalidPageResponseCount: number;
  sameTimestampCommitCount: number;
  mergeCommitCount: number;
  perPageLatency: LatencySummary;
  fullScanLatency: LatencySummary;
}

/** 10,000 条基础历史键盘连选基线测量结果 */
export interface HistoryKeyboardSelectionBaseline {
  commitCount: number;
  stepsPerRun: number;
  warmupRuns: number;
  measuredRuns: number;
  totalStepsMeasured: number;
  injectedStaleResponses: number;
  staleDetailAppliedCount: number;
  wrongSelectionCount: number;
  perStepLatency: LatencySummary;
  perRunLatency: LatencySummary;
}

/** 仍需真实 release 桌面宿主补采的 P11 指标诚实占位条目 */
export interface P11ReleaseHostRequiredMetric {
  metric:
    | 'bookmarksColdStartReleaseP95Ms'
    | 'singleRepoSwitchBackReleaseP95Ms'
    | 'history10kScrollFrameBudgetP95Ms'
    | 'history10kScrollMinFps';
  status: 'REQUIRES_RELEASE_HOST';
  targetDescription: string;
  requiredConditions: string;
  reason: string;
}

/** P11 完整基线测量配置选项 */
export interface P11BaselineOptions {
  seed?: number;
  folderCount?: number;
  bookmarkCount?: number;
  recentCount?: number;
  coldStartWarmup?: number;
  coldStartSamples?: number;
  switchWarmup?: number;
  switchSamples?: number;
  historyCommitCount?: number;
  historyPageSize?: number;
  paginationWarmupRuns?: number;
  paginationMeasuredRuns?: number;
  keyboardStepsPerRun?: number;
  keyboardWarmupRuns?: number;
  keyboardMeasuredRuns?: number;
}

/** P11 本地基线测量报告（仅输出实测统计，绝不伪造零采样假绿） */
export interface P11BaselineReport {
  stage: 'P11';
  milestone: 'M1.1';
  status: 'BASELINE_MEASURED_LOCAL_ONLY';
  note: string;
  seed: number;
  integrityPassed: boolean;
  productionBindings: readonly string[];
  bookmarksColdStart: BookmarksColdStartBaseline;
  singleRepoSwitchBack: SingleRepoSwitchBackBaseline;
  historyFastPagination: HistoryFastPaginationBaseline;
  historyKeyboardSelection: HistoryKeyboardSelectionBaseline;
  releaseHostRequiredMetrics: readonly P11ReleaseHostRequiredMetric[];
}

/** 生成确定性的书签、嵌套分组文件夹与最近打开仓库快照 */
export function generateSeededBookmarkStore(
  seed: number,
  folderCount: number = P11_MEASUREMENT_CONDITIONS.defaultBookmarkFolderCount,
  bookmarkCount: number = P11_MEASUREMENT_CONDITIONS.defaultBookmarkCount,
  recentCount: number = P11_MEASUREMENT_CONDITIONS.defaultRecentCount,
): BookmarkStoreSnapshot {
  const rng = createMulberry32(seed);
  const safeFolders = Math.max(1, Math.floor(folderCount));
  const safeBookmarks = Math.max(2, Math.floor(bookmarkCount));
  const safeRecents = Math.max(1, Math.floor(recentCount));

  const folders: BookmarkFolder[] = [];
  for (let i = 0; i < safeFolders; i += 1) {
    const parentId = i >= 4 && i % 3 === 0 ? folders[i % 4].id : null;
    folders.push({
      id: `folder-${String(i + 1).padStart(3, '0')}`,
      name: `Group ${String(i + 1).padStart(2, '0')} (${rng.nextHex(4)})`,
      parentId,
      sortOrder: i,
    });
  }

  const bookmarks: BookmarkEntry[] = [];
  const baseMs = 1_720_000_000_000;
  for (let i = 0; i < safeBookmarks; i += 1) {
    const folderId = i % 5 === 0 ? null : folders[i % folders.length].id;
    const ahead = rng.nextInt(0, 6);
    const behind = rng.nextInt(0, 4);
    const repoSlug = `repo-${String(i + 1).padStart(3, '0')}-${rng.nextHex(6)}`;
    const worktreePath = `/workspace/projects/${repoSlug}`;
    bookmarks.push({
      id: `bm-${String(i + 1).padStart(4, '0')}`,
      name: `Project ${String(i + 1).padStart(3, '0')}`,
      worktreePath,
      canonicalGitDirPath: `${worktreePath}/.git`,
      folderId,
      sortOrder: i,
      addedAtMs: baseMs + i * 60_000,
      summary: {
        repoId: i < 4 ? `open-repo-${i + 1}` : null,
        headRef: i % 4 === 0 ? 'refs/heads/feat/ui/refs' : 'refs/heads/main',
        ahead,
        behind,
        diverged: ahead > 0 && behind > 0,
        dirty: i % 3 === 0,
        lastFetchTimestampMs: baseMs + i * 60_000 + 15_000,
      },
    });
  }

  const recents: RecentRepoEntry[] = [];
  const actualRecentCount = Math.min(safeRecents, bookmarks.length);
  for (let i = 0; i < actualRecentCount; i += 1) {
    const bm = bookmarks[i];
    recents.push({
      worktreePath: bm.worktreePath,
      canonicalGitDirPath: bm.canonicalGitDirPath,
      displayName: bm.name,
      lastOpenedAtMs: baseMs + (actualRecentCount - i) * 30_000,
    });
  }

  return {
    schemaVersion: 1,
    folders,
    bookmarks,
    recents,
  };
}

/** 经由生产 Bookmarks.svelte 纯函数执行冷启 JSON 解析、树形分组与打开窗口态匹配 */
export function hydrateBookmarksSnapshot(
  rawJsonPayload: string,
  openState: ProductionOpenWindowMatchState = {},
): HydratedBookmarksViewModel {
  const parsed: unknown = JSON.parse(rawJsonPayload);
  if (parsed === null || typeof parsed !== 'object') {
    throw new Error('Bookmarks snapshot payload must be an object');
  }
  const foldersRaw = Reflect.get(parsed, 'folders');
  const bookmarksRaw = Reflect.get(parsed, 'bookmarks');
  const recentsRaw = Reflect.get(parsed, 'recents');
  const schemaVersionRaw = Reflect.get(parsed, 'schemaVersion');
  if (
    !Array.isArray(foldersRaw) ||
    !Array.isArray(bookmarksRaw) ||
    !Array.isArray(recentsRaw)
  ) {
    throw new Error('Bookmarks snapshot missing folders/bookmarks/recents arrays');
  }

  const typedSnapshot = cloneBookmarkStoreSnapshotProd({
    schemaVersion: typeof schemaVersionRaw === 'number' ? schemaVersionRaw : 1,
    folders: foldersRaw as BookmarkFolder[],
    bookmarks: bookmarksRaw as BookmarkEntry[],
    recents: recentsRaw as RecentRepoEntry[],
  });

  // 真实调用生产 Bookmarks.svelte 的分组树构造与已打开窗口匹配函数
  const groupedView = groupBookmarksByFolderProd(typedSnapshot);

  const folderChildrenMap = new Map<string | null, BookmarkFolder[]>();
  for (const folder of typedSnapshot.folders) {
    const siblings = folderChildrenMap.get(folder.parentId) ?? [];
    siblings.push(folder);
    folderChildrenMap.set(folder.parentId, siblings);
  }

  const bookmarksByFolder = new Map<string | null, BookmarkEntry[]>();
  bookmarksByFolder.set(null, [...groupedView.ungrouped]);
  for (const group of groupedView.folders) {
    bookmarksByFolder.set(group.folder.id, [...group.bookmarks]);
  }

  const bookmarksByCanonicalGitDir = new Map<string, BookmarkEntry>();
  const searchTokens: string[] = [];
  let openMarkedCount = 0;
  for (const bm of typedSnapshot.bookmarks) {
    bookmarksByCanonicalGitDir.set(bm.canonicalGitDirPath, bm);
    searchTokens.push(`${bm.name.toLowerCase()}\u0000${bm.worktreePath.toLowerCase()}`);
    if (
      isRepoMarkedOpenProd(
        {
          repoId: bm.summary?.repoId ?? null,
          worktreePath: bm.worktreePath,
          canonicalGitDirPath: bm.canonicalGitDirPath,
        },
        openState,
      ).isOpen
    ) {
      openMarkedCount += 1;
    }
  }

  return {
    folderCount: typedSnapshot.folders.length,
    bookmarkCount: bookmarksByCanonicalGitDir.size,
    recentCount: typedSnapshot.recents.length,
    folderChildrenMap,
    bookmarksByFolder,
    bookmarksByCanonicalGitDir,
    groupedView,
    openMarkedCount,
    searchIndexSize: searchTokens.length,
  };
}

/** 生成确定性的 10,000 条基础提交历史数据集（含同时间戳批次、双父合并提交与根提交） */
export function generateSeededCommitHistory(
  seed: number,
  commitCount: number = P11_TARGETS.historyDatasetCommitCount,
): CommitSummaryEntry[] {
  const safeCount = Math.max(10, Math.floor(commitCount));
  const rng = createMulberry32(seed);
  const oids: string[] = new Array<string>(safeCount);
  for (let i = 0; i < safeCount; i += 1) {
    oids[i] = rng.nextHex(40);
  }

  const baseTimestamp = 1_730_000_000;
  const entries: CommitSummaryEntry[] = new Array<CommitSummaryEntry>(safeCount);

  for (let i = 0; i < safeCount; i += 1) {
    const oid = oids[i];
    const isRoot = i === safeCount - 1;
    const isHead = i === 0;
    const isMerge = !isRoot && i + 2 < safeCount && i % 12 === 3;
    const parentOids: string[] = isRoot
      ? []
      : isMerge
        ? [oids[i + 1], oids[i + 2]]
        : [oids[i + 1]];

    // 每 5 条构造 3 条连续相同提交时间戳，用于压力验证游标稳定翻页
    const bucket = Math.floor(i / 5);
    const inBucket = i % 5;
    const timestampOffset =
      inBucket < 3 ? bucket * 300 : bucket * 300 + (inBucket - 2) * 30;
    const committerTimestampSec = baseTimestamp - timestampOffset;
    const authorTimestampSec = committerTimestampSec - rng.nextInt(0, 45);

    const refBadges: string[] = [];
    if (isHead) {
      refBadges.push('HEAD -> main', 'origin/main');
    } else if (i % 1_000 === 0) {
      refBadges.push(`tag: v0.${Math.floor((safeCount - i) / 1_000)}.0`);
    } else if (i % 500 === 0) {
      refBadges.push(`feat/milestone-${i}`);
    }

    entries[i] = {
      oid,
      shortOid: oid.slice(0, 7),
      subject: isRoot
        ? 'chore: initial repository root commit'
        : isMerge
          ? `merge: integrate topic-${i} into main`
          : `feat(core): deterministic change #${safeCount - i}`,
      authorName: i % 2 === 0 ? 'Alice Developer' : 'Bob Maintainer',
      authorEmail: i % 2 === 0 ? 'alice@turret.local' : 'bob@turret.local',
      authorTimestampSec,
      committerTimestampSec,
      parentOids,
      refBadges,
      isHead,
      isMerge,
      isRoot,
    };
  }

  return entries;
}

/** 按冻结的 `CommitHistoryCursor` 语义执行单页历史切片（与 Rust 游标契约同源） */
export function sliceCommitHistoryPage(
  dataset: readonly CommitSummaryEntry[],
  cursor: CommitHistoryCursor | null,
  limit: number,
  repoId: string,
  refName: string | null,
  requestId: string,
  stateVersion: number = 1,
): CommitHistoryPage {
  if (!Number.isInteger(limit) || limit < 1 || limit > MAX_HISTORY_PAGE_LIMIT) {
    throw new Error(
      `sliceCommitHistoryPage limit must be integer in 1..=${MAX_HISTORY_PAGE_LIMIT}, got ${String(limit)}`,
    );
  }

  let startOffset = 0;
  if (cursor !== null) {
    const candidateOffset = cursor.offset;
    if (
      candidateOffset > 0 &&
      candidateOffset <= dataset.length &&
      dataset[candidateOffset - 1].oid === cursor.lastOid &&
      dataset[candidateOffset - 1].committerTimestampSec ===
        cursor.lastCommitterTimestampSec
    ) {
      startOffset = candidateOffset;
    } else {
      const foundIdx = dataset.findIndex((entry) => entry.oid === cursor.lastOid);
      if (foundIdx < 0) {
        throw new Error(`Cursor lastOid "${cursor.lastOid}" not found in history dataset`);
      }
      startOffset = foundIdx + 1;
    }
  }

  const endOffset = Math.min(dataset.length, startOffset + limit);
  const pageEntries = dataset.slice(startOffset, endOffset);
  const hasMore = endOffset < dataset.length;
  const lastEntry = pageEntries.length > 0 ? pageEntries[pageEntries.length - 1] : null;
  const nextCursor: CommitHistoryCursor | null =
    hasMore && lastEntry !== null
      ? {
          lastOid: lastEntry.oid,
          lastCommitterTimestampSec: lastEntry.committerTimestampSec,
          offset: endOffset,
        }
      : null;

  return {
    repoId,
    refName,
    requestId,
    stateVersion,
    entries: pageEntries,
    nextCursor,
    hasMore,
  };
}

function buildSeededRepoSnapshot(bookmark: BookmarkEntry, version: number): RepoSnapshot {
  return {
    repoId: `repo-${bookmark.id}`,
    worktreePath: bookmark.worktreePath,
    gitDirPath: bookmark.canonicalGitDirPath,
    stateVersion: version,
    indexVersion: version,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: 'a'.repeat(40),
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [
      {
        repoPath: 'src/main.ts',
        displayPath: 'src/main.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: bookmark.summary?.dirty ? 'Modified' : 'Unmodified',
        oldPath: null,
        isConflicted: false,
      },
    ],
    allowedActions: {
      hasStagedChanges: false,
      canCommit: false,
      canStage: Boolean(bookmark.summary?.dirty),
      canUnstage: false,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    },
  };
}

function buildSeededRefTreeForBookmark(
  bookmark: BookmarkEntry,
  snap: RepoSnapshot,
): RefTreeSnapshot {
  return {
    repoId: snap.repoId,
    stateVersion: snap.stateVersion,
    headRef: 'refs/heads/main',
    headOid: snap.headOid,
    dirty: Boolean(bookmark.summary?.dirty),
    lastFetchTimestampMs: bookmark.summary?.lastFetchTimestampMs ?? null,
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: snap.headOid ?? 'a'.repeat(40),
        isHead: true,
        upstreamFullName: 'refs/remotes/origin/main',
        aheadBehind: {
          ahead: bookmark.summary?.ahead ?? 0,
          behind: bookmark.summary?.behind ?? 0,
          diverged: bookmark.summary?.diverged ?? false,
        },
        remoteName: 'origin',
      },
    ],
    remoteBranches: [],
    tags: [],
  };
}

/** 测量 Bookmarks 冷启水合（生产 Bookmarks.svelte 分组路径）与单仓切回热路径（真实驱动生产 RepoStore + DraftStore） */
export function measureBookmarksColdStartAndSwitchBack(
  options: {
    seed?: number;
    folderCount?: number;
    bookmarkCount?: number;
    recentCount?: number;
    coldStartWarmup?: number;
    coldStartSamples?: number;
    switchWarmup?: number;
    switchSamples?: number;
  } = {},
): {
  bookmarksColdStart: BookmarksColdStartBaseline;
  singleRepoSwitchBack: SingleRepoSwitchBackBaseline;
} {
  const seed = options.seed ?? 20261111;
  const store = generateSeededBookmarkStore(
    seed,
    options.folderCount,
    options.bookmarkCount,
    options.recentCount,
  );
  const serializedPayload = JSON.stringify(store);
  const serializedByteLength = Buffer.byteLength(serializedPayload, 'utf8');
  const openState: ProductionOpenWindowMatchState = {
    openRepoIds: ['open-repo-1', 'open-repo-2'],
    openWindowsByRepoId: {
      'open-repo-1': 'main',
      'open-repo-2': 'win-repo-2',
    },
  };

  const coldWarmup = Math.max(1, Math.floor(options.coldStartWarmup ?? 3));
  const coldSamplesCount = Math.max(
    5,
    Math.floor(options.coldStartSamples ?? P11_MEASUREMENT_CONDITIONS.coldStartSamples),
  );

  for (let i = 0; i < coldWarmup; i += 1) {
    const hydrated = hydrateBookmarksSnapshot(serializedPayload, openState);
    if (hydrated.bookmarkCount !== store.bookmarks.length || hydrated.openMarkedCount < 2) {
      throw new Error('Warmup bookmark hydration mismatch');
    }
  }

  const coldSamplesMs: number[] = [];
  for (let i = 0; i < coldSamplesCount; i += 1) {
    const t0 = performance.now();
    const hydrated = hydrateBookmarksSnapshot(serializedPayload, openState);
    const elapsedMs = Math.max(0, performance.now() - t0);
    if (
      hydrated.folderCount !== store.folders.length ||
      hydrated.bookmarkCount !== store.bookmarks.length ||
      hydrated.recentCount !== store.recents.length
    ) {
      throw new Error('Cold start bookmark hydration count mismatch');
    }
    coldSamplesMs.push(elapsedMs);
  }

  // 单仓切回基线：真实驱动生产 createRepoStore + createDraftStore + Bookmarks 摘要归约执行切仓回切
  const switchWarmup = Math.max(
    1,
    Math.floor(options.switchWarmup ?? P11_MEASUREMENT_CONDITIONS.warmOperationWarmup),
  );
  const switchSamplesCount = Math.max(
    5,
    Math.floor(options.switchSamples ?? P11_MEASUREMENT_CONDITIONS.warmOperationSamples),
  );

  const trackedBookmarks = store.bookmarks.slice(0, Math.min(8, store.bookmarks.length));
  const seededSnapshots = new Map<string, RepoSnapshot>();
  const seededRefTrees = new Map<string, RefTreeSnapshot>();
  const prodRepoStore = createRepoStore();
  const prodDraftStore = createDraftStore();

  for (let i = 0; i < trackedBookmarks.length; i += 1) {
    const bm = trackedBookmarks[i];
    const snap = buildSeededRepoSnapshot(bm, i + 1);
    seededSnapshots.set(snap.repoId, snap);
    seededRefTrees.set(snap.repoId, buildSeededRefTreeForBookmark(bm, snap));
    const gen = prodRepoStore.selectRepo(snap.repoId);
    prodRepoStore.applySnapshot(snap, { generation: gen });
    prodDraftStore.syncRepoSnapshot(snap);
    prodDraftStore.setSubject(`wip(${snap.repoId}): local draft subject`);
    prodDraftStore.setBody(`Draft body isolated to ${snap.repoId}`);
  }

  const repoIds = [...seededSnapshots.keys()];
  const primaryRepoId = repoIds[0];
  const secondaryRepoId = repoIds[1];
  const primaryRefTree = seededRefTrees.get(primaryRepoId)!;
  let crossRepoContaminationCount = 0;

  const runSwitchCycle = (): void => {
    // 1. 切到 Bookmarks 视图并执行生产分组与 RefTree 摘要归约
    const bookmarksVm = hydrateBookmarksSnapshot(serializedPayload, openState);
    const derivedSummary = buildBookmarkSummaryFromRefTreeProd(primaryRefTree);
    if (bookmarksVm.bookmarkCount === 0 || derivedSummary.repoId !== primaryRepoId) {
      crossRepoContaminationCount += 1;
    }

    // 2. 经生产 RepoStore + DraftStore 切到次仓 Repo B，校验零串仓
    const snapB = seededSnapshots.get(secondaryRepoId)!;
    const genB = prodRepoStore.selectRepo(secondaryRepoId);
    const tokenB = prodRepoStore.issueReloadToken(secondaryRepoId);
    prodRepoStore.applySnapshot(snapB, { generation: genB, reloadToken: tokenB });
    prodDraftStore.syncRepoSnapshot(snapB);
    if (
      prodRepoStore.activeRepoId !== secondaryRepoId ||
      prodRepoStore.snapshot?.repoId !== secondaryRepoId ||
      !prodDraftStore.subject.includes(secondaryRepoId)
    ) {
      crossRepoContaminationCount += 1;
    }

    // 3. 切回主仓 Repo A，校验生产快照与草稿恢复且零串仓
    const snapA = seededSnapshots.get(primaryRepoId)!;
    const genA = prodRepoStore.selectRepo(primaryRepoId);
    const tokenA = prodRepoStore.issueReloadToken(primaryRepoId);
    prodRepoStore.applySnapshot(snapA, { generation: genA, reloadToken: tokenA });
    prodDraftStore.syncRepoSnapshot(snapA);
    if (
      prodRepoStore.activeRepoId !== primaryRepoId ||
      prodRepoStore.snapshot?.repoId !== primaryRepoId ||
      !prodDraftStore.subject.includes(primaryRepoId) ||
      !prodDraftStore.body.includes(primaryRepoId)
    ) {
      crossRepoContaminationCount += 1;
    }
  };

  for (let i = 0; i < switchWarmup; i += 1) {
    runSwitchCycle();
  }

  const switchSamplesMs: number[] = [];
  for (let i = 0; i < switchSamplesCount; i += 1) {
    const t0 = performance.now();
    runSwitchCycle();
    switchSamplesMs.push(Math.max(0, performance.now() - t0));
  }

  prodRepoStore.reset();
  prodDraftStore.reset();

  return {
    bookmarksColdStart: {
      folderCount: store.folders.length,
      bookmarkCount: store.bookmarks.length,
      recentCount: store.recents.length,
      serializedByteLength,
      warmupCount: coldWarmup,
      sampleCount: coldSamplesMs.length,
      latency: summarizeLatencySamples(coldSamplesMs),
      targetReferenceP95Ms: P11_TARGETS.bookmarksColdStartP95Ms,
      rawSamplesMs: coldSamplesMs,
    },
    singleRepoSwitchBack: {
      repoCount: trackedBookmarks.length,
      warmupCount: switchWarmup,
      sampleCount: switchSamplesMs.length,
      crossRepoContaminationCount,
      latency: summarizeLatencySamples(switchSamplesMs),
      targetReferenceP95Ms: P11_TARGETS.singleRepoSwitchBackP95Ms,
      rawSamplesMs: switchSamplesMs,
    },
  };
}

/** 测量 10,000 条基础历史游标快速翻页（经生产 CommitList.svelte 分页校验、去重与虚拟窗口计算） */
export function measureHistoryFastPagination(
  dataset: readonly CommitSummaryEntry[],
  options: {
    pageSize?: number;
    warmupRuns?: number;
    measuredRuns?: number;
  } = {},
): HistoryFastPaginationBaseline {
  const pageSize = Math.min(
    MAX_HISTORY_PAGE_LIMIT,
    Math.max(10, Math.floor(options.pageSize ?? P11_TARGETS.historyDefaultPageSize)),
  );
  const warmupRuns = Math.max(1, Math.floor(options.warmupRuns ?? 2));
  const measuredRuns = Math.max(3, Math.floor(options.measuredRuns ?? 10));

  let sameTimestampCommitCount = 0;
  let mergeCommitCount = 0;
  for (let i = 0; i < dataset.length; i += 1) {
    if (dataset[i].isMerge) {
      mergeCommitCount += 1;
    }
    if (
      i > 0 &&
      dataset[i].committerTimestampSec === dataset[i - 1].committerTimestampSec
    ) {
      sameTimestampCommitCount += 1;
    }
  }

  const runFullScan = (
    runIndex: number,
    collectPageTimings: number[] | null,
  ): {
    pages: number;
    duplicates: number;
    missing: number;
    invalidPages: number;
  } => {
    let cursor: CommitHistoryCursor | null = null;
    let pages = 0;
    let duplicates = 0;
    let invalidPages = 0;
    let accumulated: CommitSummaryEntry[] = [];
    const seen = new Set<string>();
    const maxSafePages = Math.ceil(dataset.length / pageSize) + 2;

    while (pages < maxSafePages) {
      pages += 1;
      const requestId = `req-p11-page-${runIndex}-${pages}`;
      const t0 = performance.now();
      const page = sliceCommitHistoryPage(
        dataset,
        cursor,
        pageSize,
        'repo-p11-history',
        'refs/heads/main',
        requestId,
      );
      // 接入生产 CommitList 分页响应校验、去重归并、徽标解析与虚拟滚动窗口计算
      const validation = validateCommitHistoryPageResponseProd(page, {
        repoId: 'repo-p11-history',
        refName: 'refs/heads/main',
        requestId,
        generation: 1,
        isLoadMore: pages > 1,
      });
      if (!validation.valid) {
        invalidPages += 1;
      }
      accumulated = deduplicateCommitEntriesProd(accumulated, page.entries);
      const vwin = computeCommitVirtualWindowProd(accumulated, {
        scrollTop: Math.max(0, (accumulated.length - 12) * 44),
        viewportHeight: 480,
        rowHeight: 44,
        overscan: 8,
      });
      for (const row of vwin.items) {
        if (row.item.refBadges.length > 0) {
          parseCommitRefBadgesProd(row.item.refBadges, { isHead: row.item.isHead });
        }
      }
      shouldTriggerLoadMoreOnScrollProd({
        scrollTop: Math.max(0, vwin.totalHeight - 500),
        clientHeight: 480,
        scrollHeight: vwin.totalHeight,
        hasMore: page.hasMore,
        loadingInitial: false,
        loadingMore: false,
      });
      const elapsedMs = Math.max(0, performance.now() - t0);
      if (collectPageTimings !== null) {
        collectPageTimings.push(elapsedMs);
      }

      for (const entry of page.entries) {
        if (seen.has(entry.oid)) {
          duplicates += 1;
        } else {
          seen.add(entry.oid);
        }
      }

      if (!page.hasMore) {
        break;
      }
      cursor = page.nextCursor;
      if (cursor === null) {
        throw new Error('Pagination returned hasMore=true with null nextCursor');
      }
    }

    const missing = Math.max(0, dataset.length - accumulated.length);
    return { pages, duplicates, missing, invalidPages };
  };

  for (let w = 0; w < warmupRuns; w += 1) {
    const res = runFullScan(-w - 1, null);
    if (res.duplicates > 0 || res.missing > 0 || res.invalidPages > 0) {
      throw new Error(
        `Warmup pagination integrity failed (duplicates=${res.duplicates}, missing=${res.missing}, invalid=${res.invalidPages})`,
      );
    }
  }

  const perPageSamplesMs: number[] = [];
  const fullScanSamplesMs: number[] = [];
  let duplicateOidCount = 0;
  let missingOidCount = 0;
  let invalidPageResponseCount = 0;
  let pagesPerFullScan = 0;

  for (let r = 0; r < measuredRuns; r += 1) {
    const t0 = performance.now();
    const res = runFullScan(r + 1, perPageSamplesMs);
    fullScanSamplesMs.push(Math.max(0, performance.now() - t0));
    pagesPerFullScan = res.pages;
    duplicateOidCount += res.duplicates;
    missingOidCount += res.missing;
    invalidPageResponseCount += res.invalidPages;
  }

  return {
    commitCount: dataset.length,
    pageSize,
    pagesPerFullScan,
    warmupRuns,
    measuredRuns,
    totalPagesMeasured: perPageSamplesMs.length,
    duplicateOidCount,
    missingOidCount,
    invalidPageResponseCount,
    sameTimestampCommitCount,
    mergeCommitCount,
    perPageLatency: summarizeLatencySamples(perPageSamplesMs),
    fullScanLatency: summarizeLatencySamples(fullScanSamplesMs),
  };
}

function buildSyntheticCommitDetail(
  entry: CommitSummaryEntry,
  requestId: string,
): CommitDetailResponse {
  const selectedParentOid = entry.parentOids.length > 0 ? entry.parentOids[0] : null;
  return {
    repoId: 'repo-p11-history',
    requestId,
    commitOid: entry.oid,
    selectedParentOid,
    parentOids: [...entry.parentOids],
    parents: entry.parentOids.map((oid, idx) => ({
      oid,
      shortOid: oid.slice(0, 7),
      subject: `parent #${idx + 1} of ${entry.shortOid}`,
    })),
    subject: entry.subject,
    body: `Detailed body for commit ${entry.oid}`,
    authorName: entry.authorName,
    authorEmail: entry.authorEmail,
    authorTimestampSec: entry.authorTimestampSec,
    committerName: entry.authorName,
    committerEmail: entry.authorEmail,
    committerTimestampSec: entry.committerTimestampSec,
    refBadges: [...entry.refBadges],
    files: [
      {
        repoPath: `src/module_${entry.shortOid}.ts`,
        displayPath: `src/module_${entry.shortOid}.ts`,
        oldPath: null,
        status: 'Modified',
        additions: 12,
        deletions: 4,
      },
    ],
  };
}

/** 测量 10,000 条基础历史键盘连选（经生产 CommitList 键盘裁决与 CommitDetails 详情响应竞态校验器） */
export function measureHistoryKeyboardRapidSelection(
  dataset: readonly CommitSummaryEntry[],
  options: {
    stepsPerRun?: number;
    warmupRuns?: number;
    measuredRuns?: number;
  } = {},
): HistoryKeyboardSelectionBaseline {
  const stepsPerRun = Math.max(
    10,
    Math.floor(options.stepsPerRun ?? P11_MEASUREMENT_CONDITIONS.defaultKeyboardStepsPerRun),
  );
  const warmupRuns = Math.max(1, Math.floor(options.warmupRuns ?? 2));
  const measuredRuns = Math.max(3, Math.floor(options.measuredRuns ?? 15));

  const runKeyboardSelectionPass = (
    runIndex: number,
    collectStepTimings: number[] | null,
  ): { injectedStale: number; staleApplied: number; wrongSelections: number } => {
    let selectedOid: string | null = dataset[0].oid;
    // I-R2-P2-04：维护独立参考索引，校验生产键盘裁决器在跨 100 条分页边界及 Home/End/ArrowUp/ArrowDown 下绝对精确
    let expectedIndex = 0;
    let currentScrollTop = 0;
    let detailSeq = 0;
    let lastActiveRequestId = '';
    let appliedDetail: CommitDetailResponse | null = null;
    const delayedResponses: CommitDetailResponse[] = [];

    let injectedStale = 0;
    let staleApplied = 0;
    let wrongSelections = 0;

    for (let step = 0; step < stepsPerRun; step += 1) {
      const t0 = performance.now();

      // 经生产 CommitList.svelte 键盘裁决器执行 ArrowDown / ArrowUp / End / Home 连续导航（支持持续推进跨过 100 条页边界）
      const key =
        step === stepsPerRun - 2
          ? 'End'
          : step === stepsPerRun - 1
            ? 'Home'
            : step % 17 === 0 && step > 0
              ? 'ArrowUp'
              : 'ArrowDown';
      expectedIndex =
        key === 'Home'
          ? 0
          : key === 'End'
            ? dataset.length - 1
            : key === 'ArrowUp'
              ? Math.max(0, expectedIndex - 1)
              : Math.min(dataset.length - 1, expectedIndex + 1);
      const action = resolveCommitListKeyActionProd(dataset, selectedOid, { key });
      const expectedEntry = dataset[expectedIndex];
      if (
        action.type !== 'select' ||
        action.index !== expectedIndex ||
        action.entry.oid !== expectedEntry.oid
      ) {
        wrongSelections += 1;
        continue;
      }

      selectedOid = action.entry.oid;
      const targetEntry = action.entry;
      currentScrollTop = computeScrollTopToRevealIndexProd({
        index: action.index,
        rowHeight: 44,
        viewportHeight: 480,
        currentScrollTop,
        totalCount: dataset.length,
      });
      computeCommitVirtualWindowProd(dataset, {
        scrollTop: currentScrollTop,
        viewportHeight: 480,
        rowHeight: 44,
        overscan: 8,
      });

      detailSeq += 1;
      const activeRequestId = `req-p11-kbd-${runIndex}-${step}-${detailSeq}`;
      lastActiveRequestId = activeRequestId;
      const expectedDetailCtx = {
        repoId: 'repo-p11-history',
        commitOid: targetEntry.oid,
        requestedParentOid: targetEntry.parentOids[0] ?? null,
        requestId: activeRequestId,
        detailSeq,
        generation: 1,
      };

      const currentDetail = buildSyntheticCommitDetail(targetEntry, activeRequestId);
      // 每 3 步留存一份旧响应在后续步骤迟到回流，经生产 validateCommitDetailResponse 验证防过期详情覆盖
      if (step % 3 === 0) {
        delayedResponses.push(currentDetail);
      }

      const currentCheck = validateCommitDetailResponseProd(
        currentDetail,
        expectedDetailCtx,
      );
      if (currentCheck.valid) {
        resolveCommitParentsProd(currentDetail);
        appliedDetail = currentDetail;
      } else {
        wrongSelections += 1;
      }

      if (delayedResponses.length > 1) {
        const staleDetail = delayedResponses.shift();
        if (staleDetail !== undefined) {
          injectedStale += 1;
          const staleCheck = validateCommitDetailResponseProd(
            staleDetail,
            expectedDetailCtx,
          );
          if (staleCheck.valid) {
            appliedDetail = staleDetail;
            staleApplied += 1;
          }
        }
      }

      if (appliedDetail === null || appliedDetail.commitOid !== expectedEntry.oid) {
        wrongSelections += 1;
      }

      const elapsedMs = Math.max(0, performance.now() - t0);
      if (collectStepTimings !== null) {
        collectStepTimings.push(elapsedMs);
      }
    }

    // 末尾再次冲刷所有残余迟到旧响应，必须 100% 被生产校验器拒绝，且最终应用详情必须对齐独立参考索引
    const finalEntry = dataset[expectedIndex];
    const finalExpectedCtx = {
      repoId: 'repo-p11-history',
      commitOid: finalEntry.oid,
      requestedParentOid: finalEntry.parentOids[0] ?? null,
      requestId: lastActiveRequestId,
      detailSeq,
      generation: 1,
    };
    while (delayedResponses.length > 0) {
      const staleDetail = delayedResponses.shift();
      if (staleDetail !== undefined && staleDetail.requestId !== finalExpectedCtx.requestId) {
        injectedStale += 1;
        if (validateCommitDetailResponseProd(staleDetail, finalExpectedCtx).valid) {
          appliedDetail = staleDetail;
          staleApplied += 1;
        }
      }
    }

    if (
      selectedOid !== finalEntry.oid ||
      appliedDetail === null ||
      appliedDetail.commitOid !== finalEntry.oid
    ) {
      wrongSelections += 1;
    }

    return { injectedStale, staleApplied, wrongSelections };
  };

  for (let w = 0; w < warmupRuns; w += 1) {
    const res = runKeyboardSelectionPass(-w - 1, null);
    if (res.staleApplied > 0 || res.wrongSelections > 0) {
      throw new Error('Warmup keyboard selection guard violated');
    }
  }

  const perStepSamplesMs: number[] = [];
  const perRunSamplesMs: number[] = [];
  let injectedStaleResponses = 0;
  let staleDetailAppliedCount = 0;
  let wrongSelectionCount = 0;

  for (let r = 0; r < measuredRuns; r += 1) {
    const t0 = performance.now();
    const res = runKeyboardSelectionPass(r + 1, perStepSamplesMs);
    perRunSamplesMs.push(Math.max(0, performance.now() - t0));
    injectedStaleResponses += res.injectedStale;
    staleDetailAppliedCount += res.staleApplied;
    wrongSelectionCount += res.wrongSelections;
  }

  return {
    commitCount: dataset.length,
    stepsPerRun,
    warmupRuns,
    measuredRuns,
    totalStepsMeasured: perStepSamplesMs.length,
    injectedStaleResponses,
    staleDetailAppliedCount,
    wrongSelectionCount,
    perStepLatency: summarizeLatencySamples(perStepSamplesMs),
    perRunLatency: summarizeLatencySamples(perRunSamplesMs),
  };
}

function buildP11ReleaseHostRequiredMetrics(): readonly P11ReleaseHostRequiredMetric[] {
  return [
    {
      metric: 'bookmarksColdStartReleaseP95Ms',
      status: 'REQUIRES_RELEASE_HOST',
      targetDescription: `p95 < ${P11_TARGETS.bookmarksColdStartP95Ms}ms`,
      requiredConditions: `${P11_MEASUREMENT_CONDITIONS.buildProfile}; ${P11_MEASUREMENT_CONDITIONS.coldStartSamples} 次独立进程冷启至 Bookmarks 首屏可交互`,
      reason: '需真实 release 桌面包与 WebView 首帧打点，本地脚本已接入生产 Bookmarks.svelte 分组逻辑但仅输出内存态基线；scripts/perf.mjs 正式入口留待真实宿主接入。',
    },
    {
      metric: 'singleRepoSwitchBackReleaseP95Ms',
      status: 'REQUIRES_RELEASE_HOST',
      targetDescription: `p95 < ${P11_TARGETS.singleRepoSwitchBackP95Ms}ms`,
      requiredConditions: `${P11_MEASUREMENT_CONDITIONS.buildProfile}; 预热 ${P11_MEASUREMENT_CONDITIONS.warmOperationWarmup} 次后采 ${P11_MEASUREMENT_CONDITIONS.warmOperationSamples} 次单仓切回首帧`,
      reason: '需真实 Tauri 窗口聚焦/路由切回与 WebView 渲染完成时间戳（本地脚本已驱动生产 RepoStore + DraftStore 验证零串仓）。',
    },
    {
      metric: 'history10kScrollFrameBudgetP95Ms',
      status: 'REQUIRES_RELEASE_HOST',
      targetDescription: `60Hz <= ${P11_TARGETS.frameBudget60HzMaxMs}ms / 120Hz <= ${P11_TARGETS.frameBudget120HzMaxMs}ms（按本机实际刷新率判定）`,
      requiredConditions: `${P11_MEASUREMENT_CONDITIONS.repoScale}; 持续滚动 ${P11_MEASUREMENT_CONDITIONS.scrollDurationSeconds}s × ${P11_MEASUREMENT_CONDITIONS.scrollRepeats} 轮`,
      reason: '需真实桌面合成器原生帧轨迹与录屏核验，基础列表结果不能替代 P20 拓扑渲染。',
    },
    {
      metric: 'history10kScrollMinFps',
      status: 'REQUIRES_RELEASE_HOST',
      targetDescription: `60Hz >= ${P11_TARGETS.frameMinFps60Hz}fps / 120Hz >= ${P11_TARGETS.frameMinFps120Hz}fps（按本机实际刷新率判定）`,
      requiredConditions: `${P11_MEASUREMENT_CONDITIONS.repoScale}; 持续滚动 ${P11_MEASUREMENT_CONDITIONS.scrollDurationSeconds}s × ${P11_MEASUREMENT_CONDITIONS.scrollRepeats} 轮`,
      reason: '严禁无头脚本伪造帧率放行；缺少另一刷新率档位须登记 DEFERRED_CROSS_HOST。',
    },
  ];
}

/**
 * 执行完整 P11 本地基线测量（接入生产 Bookmarks / RepoStore / DraftStore / CommitList / CommitDetails 路径）：
 * 1. Bookmarks 冷启水合与单仓切回基线；
 * 2. 10,000 条基础历史游标快速翻页基线（校验零重复/零漏项/零非法响应）；
 * 3. 10,000 条基础历史键盘连选与迟到旧详情防护基线（校验零错选/零过期详情覆盖）。
 * 仅输出基线测量结果与统计（p50/p95/max），不伪造零采样假绿。
 */
export function runP11BaselineMeasurement(
  options: P11BaselineOptions = {},
): P11BaselineReport {
  const seed = options.seed ?? 20261111;
  const commitCount = Math.max(
    100,
    Math.floor(options.historyCommitCount ?? P11_TARGETS.historyDatasetCommitCount),
  );

  const { bookmarksColdStart, singleRepoSwitchBack } =
    measureBookmarksColdStartAndSwitchBack({
      seed,
      folderCount: options.folderCount,
      bookmarkCount: options.bookmarkCount,
      recentCount: options.recentCount,
      coldStartWarmup: options.coldStartWarmup,
      coldStartSamples: options.coldStartSamples,
      switchWarmup: options.switchWarmup,
      switchSamples: options.switchSamples,
    });

  const historyDataset = generateSeededCommitHistory(seed + 17, commitCount);
  const historyFastPagination = measureHistoryFastPagination(historyDataset, {
    pageSize: options.historyPageSize,
    warmupRuns: options.paginationWarmupRuns,
    measuredRuns: options.paginationMeasuredRuns,
  });
  const historyKeyboardSelection = measureHistoryKeyboardRapidSelection(
    historyDataset,
    {
      stepsPerRun: options.keyboardStepsPerRun,
      warmupRuns: options.keyboardWarmupRuns,
      measuredRuns: options.keyboardMeasuredRuns,
    },
  );

  const integrityPassed =
    bookmarksColdStart.sampleCount > 0 &&
    singleRepoSwitchBack.sampleCount > 0 &&
    singleRepoSwitchBack.crossRepoContaminationCount === 0 &&
    historyFastPagination.totalPagesMeasured > 0 &&
    historyFastPagination.duplicateOidCount === 0 &&
    historyFastPagination.missingOidCount === 0 &&
    historyFastPagination.invalidPageResponseCount === 0 &&
    historyKeyboardSelection.totalStepsMeasured > 0 &&
    historyKeyboardSelection.injectedStaleResponses > 0 &&
    historyKeyboardSelection.staleDetailAppliedCount === 0 &&
    historyKeyboardSelection.wrongSelectionCount === 0;

  return {
    stage: 'P11',
    milestone: 'M1.1',
    status: 'BASELINE_MEASURED_LOCAL_ONLY',
    note: '已接入生产 Bookmarks / RepoStore / DraftStore / CommitList / CommitDetails 纯函数与状态机路径，仅输出本地真实采样基线统计（p50/p95/max）；桌面 WebView 冷启与合成器帧轨迹须在 release 宿主独立采证。',
    seed,
    integrityPassed,
    productionBindings: P11_PRODUCTION_BINDINGS,
    bookmarksColdStart,
    singleRepoSwitchBack,
    historyFastPagination,
    historyKeyboardSelection,
    releaseHostRequiredMetrics: buildP11ReleaseHostRequiredMetrics(),
  };
}

function isDirectCliExecution(): boolean {
  const entry = process.argv[1];
  if (typeof entry !== 'string' || entry.length === 0) {
    return false;
  }
  const currentFile = path.resolve(fileURLToPath(import.meta.url));
  const invokedFile = path.resolve(entry);
  return currentFile === invokedFile;
}

if (isDirectCliExecution()) {
  const report = runP11BaselineMeasurement();
  console.log(JSON.stringify(report, null, 2));
  if (!report.integrityPassed) {
    process.exitCode = 1;
  }
}
