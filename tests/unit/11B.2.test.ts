import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { render } from 'svelte/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type CommandError,
  type DiffChunkSlice,
  type DiffLine,
  type DiffRequest,
  type DiffResponse,
  type FileChangeStatus,
} from '$lib/ipc';
import {
  MAX_HISTORY_PAGE_LIMIT,
  type CommitDetailRequest,
  type CommitDetailResponse,
  type CommitFileEntry,
  type CommitHistoryCursor,
  type CommitHistoryPage,
  type CommitHistoryRequest,
  type CommitParentSummary,
  type CommitSummaryEntry,
  type RefTreeSnapshot,
} from '$lib/ipc_m11';
import type { KeyboardEventLike } from '$stores/focus.svelte';
import CommitList from '../../src/components/commit-list/CommitList.svelte';
import * as CommitListModule from '../../src/components/commit-list/CommitList.svelte';
import CommitDetails from '../../src/components/commit-list/CommitDetails.svelte';
import * as CommitDetailsModule from '../../src/components/commit-list/CommitDetails.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushSync,
  mount,
  unmount,
} from '../ui/a-shared';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

/**
 * 兼容 tsc --noEmit（declare module '*.svelte' 仅声明 default）与 svelte-check 的模块导出读取器。
 */
function readModuleFunction<T>(mod: object, exportName: string): T {
  if (!(exportName in mod)) {
    throw new Error(`Expected module export "${exportName}" to exist`);
  }
  const candidate: unknown = Reflect.get(mod, exportName);
  if (typeof candidate !== 'function') {
    throw new Error(`Expected module export "${exportName}" to be a function`);
  }
  const widened: unknown = candidate;
  return widened as T;
}

/** 创建可手动控制决议顺序的 Deferred 句柄，用于精确复现异步竞态 */
interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason?: unknown) => void;
}

function createDeferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** 刷新多轮微任务队列，确保异步链路完全落定 */
async function flushMicrotasks(rounds = 8): Promise<void> {
  for (let i = 0; i < rounds; i += 1) {
    await Promise.resolve();
  }
}

/** 按 data-testid 提取单个 HTML 起始标签 */
function extractTagByTestId(html: string, testId: string): string {
  const escaped = testId.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = new RegExp(`<[^>]*data-testid="${escaped}"[^>]*>`).exec(html);
  expect(match, `Expected element with data-testid="${testId}" to be rendered`).not.toBeNull();
  return match?.[0] ?? '';
}

// ── 与 CommitList.svelte / CommitDetails.svelte <script module> 保持 1:1 契约对齐的局部类型声明 ──

type CommitRefBadgeKind = 'head' | 'local' | 'remote' | 'tag';

interface CommitRefBadge {
  raw: string;
  label: string;
  kind: CommitRefBadgeKind;
}

interface CommitRefFilterOption {
  value: string | null;
  label: string;
  kind: CommitRefBadgeKind;
  isHead?: boolean;
}

type CommitListValidationFailureReason =
  | 'missing_context'
  | 'disposed'
  | 'generation_mismatch'
  | 'superseded_request'
  | 'repo_mismatch'
  | 'ref_mismatch'
  | 'request_id_mismatch';

type CommitListValidationResult =
  | { valid: true; reason: null }
  | { valid: false; reason: CommitListValidationFailureReason };

interface ExpectedCommitHistoryContext {
  repoId: string;
  refName: string | null;
  requestId: string;
  generation: number;
  isLoadMore: boolean;
}

interface CommitVirtualWindowItem<T> {
  index: number;
  top: number;
  size: number;
  item: T;
}

interface CommitVirtualWindowSlice<T> {
  startIndex: number;
  endIndex: number;
  totalCount: number;
  totalHeight: number;
  offsetTop: number;
  items: CommitVirtualWindowItem<T>[];
}

type CommitListKeyAction =
  | { type: 'select'; index: number; entry: CommitSummaryEntry }
  | { type: 'none' };

interface CommitListState {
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

interface CommitListController {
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

type CommitDetailValidationFailureReason =
  | 'missing_context'
  | 'disposed'
  | 'generation_mismatch'
  | 'superseded_request'
  | 'repo_mismatch'
  | 'commit_mismatch'
  | 'parent_mismatch'
  | 'request_id_mismatch';

type CommitDetailValidationResult =
  | { valid: true; reason: null }
  | { valid: false; reason: CommitDetailValidationFailureReason };

type CommitDiffValidationFailureReason =
  | 'missing_context'
  | 'disposed'
  | 'generation_mismatch'
  | 'superseded_request'
  | 'repo_mismatch'
  | 'basis_mismatch'
  | 'commit_mismatch'
  | 'parent_mismatch'
  | 'path_mismatch'
  | 'ignore_whitespace_mismatch'
  | 'request_id_mismatch'
  | 'source_fingerprint_mismatch'
  | 'chunk_index_mismatch'
  | 'hunk_index_mismatch';

type CommitDiffValidationResult =
  | { valid: true; reason: null }
  | { valid: false; reason: CommitDiffValidationFailureReason };

interface ExpectedCommitDetailContext {
  repoId: string;
  commitOid: string;
  requestedParentOid: string | null;
  requestId: string;
  detailSeq: number;
  generation: number;
}

interface ExpectedCommitDiffContext {
  repoId: string;
  commitOid: string;
  parentOid: string | null;
  repoPath: string;
  ignoreWhitespace: boolean;
  stateVersion: number;
  indexVersion: number;
  requestId: string;
  diffSeq: number;
  generation: number;
  hunkIndex?: number | null;
  chunkIndex?: number | null;
  expectedSourceFingerprint?: string | null;
}

type CommitParentMode = 'root' | 'single' | 'merge';

interface CommitDetailsState {
  repoId: string | null;
  commitOid: string | null;
  stateVersion: number;
  indexVersion: number;
  detail: CommitDetailResponse | null;
  detailLoading: boolean;
  detailError: CommandError | null;
  availableParents: CommitParentSummary[];
  requestedParentOid: string | null;
  selectedParentOid: string | null;
  selectedFilePath: string | null;
  ignoreWhitespace: boolean;
  activeDiff: DiffResponse | null;
  expandedChunks: ReadonlyMap<string, readonly DiffLine[]>;
  expandingChunkKeys: ReadonlySet<string>;
  chunkErrors: ReadonlyMap<string, CommandError>;
  diffLoading: boolean;
  diffError: CommandError | null;
  generation: number;
  detailSeq: number;
  diffSeq: number;
  activeDetailRequestId: string | null;
  activeDiffRequestId: string | null;
  droppedStaleDetailCount: number;
  lastDroppedDetailReason: CommitDetailValidationFailureReason | null;
  droppedStaleDiffCount: number;
  lastDroppedDiffReason: CommitDiffValidationFailureReason | null;
  releasedPreviewHandles: string[];
}

interface CommitDetailsController {
  getState(): CommitDetailsState;
  subscribe(listener: (state: CommitDetailsState) => void): () => void;
  setCommit(
    params: {
      repoId: string | null;
      commitOid: string | null;
      parentOid?: string | null;
      stateVersion?: number;
      indexVersion?: number;
    } | null,
    options?: { autoFetch?: boolean },
  ): Promise<CommitDetailResponse | null>;
  syncVersions(stateVersion: number, indexVersion: number): void;
  selectParent(parentOid: string | null): Promise<CommitDetailResponse | null>;
  selectFile(repoPath: string | null): Promise<DiffResponse | null>;
  setIgnoreWhitespace(ignoreWhitespace: boolean): Promise<DiffResponse | null>;
  expandChunk(slice: DiffChunkSlice): Promise<DiffResponse | null>;
  reloadDetail(): Promise<CommitDetailResponse | null>;
  reloadDiff(): Promise<DiffResponse | null>;
  releasePreviewHandle(previewHandle: string, ctx?: { repoId?: string }): Promise<void>;
  clear(): void;
  dispose(): void;
}

// 读取 CommitList.svelte <script module> 导出的真实函数
const clampHistoryPageLimit = readModuleFunction<
  (limit: number | undefined) => number
>(CommitListModule, 'clampHistoryPageLimit');
const deduplicateCommitEntries = readModuleFunction<
  (
    existing: readonly CommitSummaryEntry[],
    incoming: readonly CommitSummaryEntry[],
  ) => CommitSummaryEntry[]
>(CommitListModule, 'deduplicateCommitEntries');
const parseCommitRefBadges = readModuleFunction<
  (
    refBadges: readonly string[],
    options?: {
      isHead?: boolean;
      refs?: RefTreeSnapshot | null;
      remoteNames?: readonly string[];
    },
  ) => CommitRefBadge[]
>(CommitListModule, 'parseCommitRefBadges');
const buildRefFilterOptions = readModuleFunction<
  (
    refs?: RefTreeSnapshot | null,
    customOptions?: readonly CommitRefFilterOption[],
    activeRefName?: string | null,
  ) => CommitRefFilterOption[]
>(CommitListModule, 'buildRefFilterOptions');
const computeCommitVirtualWindow = readModuleFunction<
  <T>(
    items: readonly T[],
    options?: {
      scrollTop?: number;
      viewportHeight?: number;
      rowHeight?: number;
      overscan?: number;
    },
  ) => CommitVirtualWindowSlice<T>
>(CommitListModule, 'computeCommitVirtualWindow');
const computeScrollTopToRevealIndex = readModuleFunction<
  (params: {
    index: number;
    rowHeight: number;
    viewportHeight: number;
    currentScrollTop: number;
    totalCount: number;
  }) => number
>(CommitListModule, 'computeScrollTopToRevealIndex');
const shouldTriggerLoadMoreOnScroll = readModuleFunction<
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
const resolveCommitListKeyAction = readModuleFunction<
  (
    entries: readonly CommitSummaryEntry[],
    currentSelectedOid: string | null,
    event: KeyboardEventLike,
  ) => CommitListKeyAction
>(CommitListModule, 'resolveCommitListKeyAction');
const validateCommitHistoryPageResponse = readModuleFunction<
  (
    response: CommitHistoryPage,
    expected: ExpectedCommitHistoryContext | null,
  ) => CommitListValidationResult
>(CommitListModule, 'validateCommitHistoryPageResponse');
const createCommitListController = readModuleFunction<
  (options?: {
    fetcher?: (request: CommitHistoryRequest) => Promise<CommitHistoryPage>;
    pageLimit?: number;
    initialRepoId?: string | null;
    initialRefName?: string | null;
    initialSelectedOid?: string | null;
    autoSelectFirst?: boolean;
    onAutoSelect?: (entry: CommitSummaryEntry) => void;
    onChange?: (state: CommitListState) => void;
  }) => CommitListController
>(CommitListModule, 'createCommitListController');

// 读取 CommitDetails.svelte <script module> 导出的真实函数
const resolveCommitParents = readModuleFunction<
  (detail: CommitDetailResponse) => CommitParentSummary[]
>(CommitDetailsModule, 'resolveCommitParents');
const getCommitParentMode = readModuleFunction<
  (detail: CommitDetailResponse) => CommitParentMode
>(CommitDetailsModule, 'getCommitParentMode');
const formatCommitCopySummary = readModuleFunction<
  (detail: CommitDetailResponse) => string
>(CommitDetailsModule, 'formatCommitCopySummary');
const validateCommitDetailResponse = readModuleFunction<
  (
    response: CommitDetailResponse,
    expected: ExpectedCommitDetailContext | null,
  ) => CommitDetailValidationResult
>(CommitDetailsModule, 'validateCommitDetailResponse');
const validateCommitDiffResponse = readModuleFunction<
  (
    response: DiffResponse,
    expected: ExpectedCommitDiffContext | null,
  ) => CommitDiffValidationResult
>(CommitDetailsModule, 'validateCommitDiffResponse');
const mergeCommitDiffChunkResponse = readModuleFunction<
  (
    baseDiff: DiffResponse,
    chunkResponse: DiffResponse,
    expandedChunks: ReadonlyMap<string, readonly DiffLine[]>,
  ) => DiffResponse
>(CommitDetailsModule, 'mergeCommitDiffChunkResponse');
const defaultCommitDiffFetcher = readModuleFunction<
  (request: DiffRequest) => Promise<DiffResponse>
>(CommitDetailsModule, 'defaultCommitDiffFetcher');
const createCommitDetailsController = readModuleFunction<
  (options?: {
    detailFetcher?: (request: CommitDetailRequest) => Promise<CommitDetailResponse>;
    diffFetcher?: (request: DiffRequest) => Promise<DiffResponse>;
    releasePreview?: (handle: string, ctx?: { repoId?: string }) => void | Promise<void>;
    initialIgnoreWhitespace?: boolean;
    onChange?: (state: CommitDetailsState) => void;
  }) => CommitDetailsController
>(CommitDetailsModule, 'createCommitDetailsController');

// ── 测试数据构造器 ──

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, '0');
}

function makeCommitSummary(
  seed: number,
  overrides: Partial<CommitSummaryEntry> = {},
): CommitSummaryEntry {
  const oid = overrides.oid ?? makeOid(seed);
  const parentOids = overrides.parentOids ?? (seed > 1 ? [makeOid(seed - 1)] : []);
  return {
    oid,
    shortOid: oid.slice(0, 7),
    subject: `feat: commit #${seed}`,
    authorName: 'Alice Dev',
    authorEmail: 'alice@turret.local',
    authorTimestampSec: 1_700_000_000 + seed * 60,
    committerTimestampSec: 1_700_000_000 + seed * 60,
    parentOids,
    refBadges: [],
    isHead: false,
    isMerge: parentOids.length >= 2,
    isRoot: parentOids.length === 0,
    ...overrides,
  };
}

function makeCommitFile(
  repoPath: string,
  status: FileChangeStatus = 'Modified',
  overrides: Partial<CommitFileEntry> = {},
): CommitFileEntry {
  return {
    repoPath,
    displayPath: repoPath,
    oldPath: null,
    status,
    additions: 4,
    deletions: 1,
    ...overrides,
  };
}

function makeCommitDetail(
  overrides: Partial<CommitDetailResponse> = {},
): CommitDetailResponse {
  const commitOid = overrides.commitOid ?? makeOid(20);
  const defaultParent = makeOid(19);
  const parentOids = overrides.parentOids ?? [defaultParent];
  const parents =
    overrides.parents ??
    parentOids.map((oid, idx) => ({
      oid,
      shortOid: oid.slice(0, 7),
      subject: `parent commit #${idx + 1}`,
    }));
  return {
    repoId: 'repo-11b2',
    requestId: 'detail-req-default',
    commitOid,
    selectedParentOid:
      overrides.selectedParentOid !== undefined
        ? overrides.selectedParentOid
        : (parentOids[0] ?? null),
    parentOids,
    parents,
    subject: 'feat(history): render commit details',
    body: 'Line 1 of detailed commit body.\n\nLine 2 with extra rationale.',
    authorName: 'Alice Dev',
    authorEmail: 'alice@turret.local',
    authorTimestampSec: 1_700_000_120,
    committerName: 'Bob Maintainer',
    committerEmail: 'bob@turret.local',
    committerTimestampSec: 1_700_000_240,
    refBadges: ['HEAD -> main', 'origin/main', 'tag: v1.1.0'],
    files: [
      makeCommitFile('src/history.ts', 'Modified', { additions: 12, deletions: 3 }),
      makeCommitFile('src/new-view.svelte', 'Added', { additions: 48, deletions: 0 }),
    ],
    ...overrides,
  };
}

function makeCommitDiffResponse(
  overrides: Partial<DiffResponse> = {},
): DiffResponse {
  const lines: DiffLine[] = overrides.lines ?? [
    {
      kind: 'Context',
      hunkId: 'hunk-0',
      oldLineNumber: 1,
      newLineNumber: 1,
      content: 'export const version = 1;',
    },
    {
      kind: 'Deletion',
      hunkId: 'hunk-0',
      oldLineNumber: 2,
      newLineNumber: null,
      content: 'export const oldValue = false;',
    },
    {
      kind: 'Addition',
      hunkId: 'hunk-0',
      oldLineNumber: null,
      newLineNumber: 2,
      content: 'export const newValue = true;',
    },
  ];
  const chunks: DiffChunkSlice[] = overrides.chunks ?? [
    {
      hunkId: 'hunk-0',
      hunkIndex: 0,
      chunkIndex: 0,
      totalChunks: 1,
      offsetLines: 0,
      offsetBytes: 0,
      lineCount: lines.length,
      byteSize: lines.reduce((acc, item) => acc + item.content.length, 0),
    },
  ];

  return {
    repoId: 'repo-11b2',
    repoPath: 'src/history.ts',
    displayPath: 'src/history.ts',
    basis: 'Commit',
    kind: 'Text',
    stateVersion: 5,
    indexVersion: 2,
    requestId: 'diff-req-default',
    ignoreWhitespace: false,
    sourceFingerprint: 'sha256:commit-diff-fp',
    totalLines: lines.length,
    totalBytes: lines.reduce((acc, item) => acc + item.content.length, 0),
    maxLineChars: 40,
    summaryOnly: false,
    truncatedReasons: [],
    oldMode: '100644',
    newMode: '100644',
    oldPath: 'src/history.ts',
    newPath: 'src/history.ts',
    hunkCount: 1,
    chunkIndex: 0,
    totalChunks: chunks.length,
    offsetLines: 0,
    offsetBytes: 0,
    lines,
    chunks,
    contentText: null,
    imageDiff: null,
    commitOid: makeOid(20),
    parentOid: makeOid(19),
    ...overrides,
  };
}

function makeSampleRefTree(repoId = 'repo-11b2'): RefTreeSnapshot {
  return {
    repoId,
    stateVersion: 5,
    headRef: 'refs/heads/main',
    headOid: makeOid(20),
    dirty: false,
    lastFetchTimestampMs: 1_700_000_500_000,
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: makeOid(20),
        isHead: true,
        upstreamFullName: 'refs/remotes/origin/main',
        aheadBehind: { ahead: 1, behind: 0, diverged: false },
        remoteName: null,
      },
      {
        fullName: 'refs/heads/feature/login',
        shortName: 'feature/login',
        kind: 'LocalBranch',
        targetOid: makeOid(18),
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
    ],
    remoteBranches: [
      {
        fullName: 'refs/remotes/origin/main',
        shortName: 'origin/main',
        kind: 'RemoteBranch',
        targetOid: makeOid(19),
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: 'origin',
      },
    ],
    tags: [
      {
        fullName: 'refs/tags/v1.1.0',
        shortName: 'v1.1.0',
        kind: 'Tag',
        targetOid: makeOid(20),
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
    ],
  };
}

afterEach(() => {
  setIpcTransportAdapter(null);
});

describe('11B.2 CommitList：同时间戳游标分页、OID 去重、根/普通/合并提交与 ref 徽标（b03）', () => {
  it('同时间戳提交跨多页游标分页并遇到边界重叠 OID 时严格去重，无重复无漏项', async () => {
    const sameTs = 1_700_000_000;
    const cRoot = makeCommitSummary(1, {
      subject: 'root: initial commit',
      parentOids: [],
      isRoot: true,
      isMerge: false,
      authorTimestampSec: sameTs,
      committerTimestampSec: sameTs,
    });
    const cNormal = makeCommitSummary(2, {
      subject: 'feat: normal commit',
      parentOids: [cRoot.oid],
      isRoot: false,
      isMerge: false,
      authorTimestampSec: sameTs,
      committerTimestampSec: sameTs,
    });
    const cBranch = makeCommitSummary(3, {
      subject: 'feat: side branch commit',
      parentOids: [cRoot.oid],
      isRoot: false,
      isMerge: false,
      authorTimestampSec: sameTs,
      committerTimestampSec: sameTs,
    });
    const cMerge = makeCommitSummary(4, {
      subject: 'Merge branch feature into main',
      parentOids: [cNormal.oid, cBranch.oid],
      isRoot: false,
      isMerge: true,
      isHead: true,
      refBadges: ['HEAD -> main', 'origin/main', 'tag: v1.1.0'],
      authorTimestampSec: sameTs,
      committerTimestampSec: sameTs,
    });
    const cExtra = makeCommitSummary(5, {
      subject: 'chore: same timestamp top commit',
      parentOids: [cMerge.oid],
      isRoot: false,
      isMerge: false,
      authorTimestampSec: sameTs,
      committerTimestampSec: sameTs,
    });

    const receivedRequests: CommitHistoryRequest[] = [];
    const controller = createCommitListController({
      pageLimit: 2,
      fetcher: async (request) => {
        receivedRequests.push(request);
        if (request.cursor === null) {
          return {
            repoId: request.repoId,
            refName: request.refName,
            requestId: request.requestId,
            stateVersion: 10,
            entries: [cExtra, cMerge],
            nextCursor: {
              lastOid: cMerge.oid,
              lastCommitterTimestampSec: sameTs,
              offset: 2,
            },
            hasMore: true,
          };
        }
        if (request.cursor.offset === 2) {
          // 刻意在页 2 开头混入重复的 cMerge 边界项，验证前端按 OID 严格去重不产生重复行
          return {
            repoId: request.repoId,
            refName: request.refName,
            requestId: request.requestId,
            stateVersion: 10,
            entries: [cMerge, cBranch, cNormal],
            nextCursor: {
              lastOid: cNormal.oid,
              lastCommitterTimestampSec: sameTs,
              offset: 4,
            },
            hasMore: true,
          };
        }
        return {
          repoId: request.repoId,
          refName: request.refName,
          requestId: request.requestId,
          stateVersion: 10,
          entries: [cRoot],
          nextCursor: null,
          hasMore: false,
        };
      },
    });

    await controller.setContext('repo-same-ts', null);
    expect(controller.getState().entries.map((item) => item.oid)).toEqual([
      cExtra.oid,
      cMerge.oid,
    ]);
    expect(controller.getState().hasMore).toBe(true);

    // 选中 cMerge 后继续翻页，续页绝不能抢占已选提交
    controller.selectCommit(cMerge.oid);
    await controller.loadMore();
    expect(controller.getState().entries.map((item) => item.oid)).toEqual([
      cExtra.oid,
      cMerge.oid,
      cBranch.oid,
      cNormal.oid,
    ]);
    expect(controller.getState().selectedOid).toBe(cMerge.oid);

    await controller.loadMore();
    const finalState = controller.getState();
    expect(finalState.entries.map((item) => item.oid)).toEqual([
      cExtra.oid,
      cMerge.oid,
      cBranch.oid,
      cNormal.oid,
      cRoot.oid,
    ]);
    expect(finalState.hasMore).toBe(false);
    expect(finalState.nextCursor).toBeNull();
    expect(finalState.selectedOid).toBe(cMerge.oid);
    expect(receivedRequests).toHaveLength(3);
    expect(receivedRequests[0]?.cursor).toBeNull();
    expect(receivedRequests[1]?.cursor).toEqual({
      lastOid: cMerge.oid,
      lastCommitterTimestampSec: sameTs,
      offset: 2,
    });
    expect(receivedRequests[2]?.cursor).toEqual({
      lastOid: cNormal.oid,
      lastCommitterTimestampSec: sameTs,
      offset: 4,
    });

    // 单独验证纯函数去重和分页上限钳位
    expect(deduplicateCommitEntries([cExtra, cMerge], [cMerge, cRoot]).map((c) => c.oid)).toEqual([
      cExtra.oid,
      cMerge.oid,
      cRoot.oid,
    ]);
    expect(clampHistoryPageLimit(0)).toBe(1);
    expect(clampHistoryPageLimit(MAX_HISTORY_PAGE_LIMIT + 500)).toBe(MAX_HISTORY_PAGE_LIMIT);

    controller.dispose();
  });

  it('ref 徽标解析与 ref 筛选选项正确区分 HEAD、本地分支、远端分支与标签', () => {
    const refs = makeSampleRefTree();
    const badges = parseCommitRefBadges(
      ['HEAD -> main', 'feature/login', 'origin/main', 'tag: v1.1.0', 'refs/tags/v1.0.0'],
      { isHead: true, refs },
    );

    expect(badges).toEqual([
      { raw: 'HEAD -> main', label: 'HEAD -> main', kind: 'head' },
      { raw: 'feature/login', label: 'feature/login', kind: 'local' },
      { raw: 'origin/main', label: 'origin/main', kind: 'remote' },
      { raw: 'tag: v1.1.0', label: 'v1.1.0', kind: 'tag' },
      { raw: 'refs/tags/v1.0.0', label: 'v1.0.0', kind: 'tag' },
    ]);

    // isHead 为 true 且后端未提供 HEAD 徽标时自动补齐 HEAD 徽标
    const headOnly = parseCommitRefBadges(['feature/login'], { isHead: true, refs });
    expect(headOnly[0]).toEqual({ raw: 'HEAD', label: 'HEAD', kind: 'head' });

    const options = buildRefFilterOptions(refs, undefined, 'refs/heads/release/2.0');
    expect(options.map((opt) => opt.value)).toEqual([
      null,
      'refs/heads/main',
      'refs/heads/feature/login',
      'refs/remotes/origin/main',
      'refs/tags/v1.1.0',
      'refs/heads/release/2.0',
    ]);
  });

  it('CommitList SSR 虚拟化渲染 1,000 条提交且展示主题、作者、短 SHA、ref 徽标与 Merge/Root 标记', () => {
    const entries: CommitSummaryEntry[] = [];
    for (let i = 1000; i >= 1; i -= 1) {
      entries.push(
        makeCommitSummary(i, {
          parentOids: i === 1 ? [] : i === 999 ? [makeOid(998), makeOid(997)] : [makeOid(i - 1)],
          isHead: i === 1000,
          isMerge: i === 999,
          isRoot: i === 1,
          refBadges: i === 1000 ? ['HEAD -> main', 'origin/main', 'tag: v1.1.0'] : [],
        }),
      );
    }

    const { body } = render(CommitList, {
      props: {
        repoId: 'repo-11b2',
        refs: makeSampleRefTree(),
        entries,
        selectedOid: entries[0].oid,
        viewportHeight: 220,
        rowHeight: 44,
        overscan: 4,
      },
    });

    const viewportTag = extractTagByTestId(body, 'commit-list-viewport');
    expect(viewportTag).toContain('data-total-rows="1000"');
    const renderedMatch = /data-rendered-rows="(\d+)"/.exec(viewportTag);
    expect(renderedMatch).not.toBeNull();
    const renderedCount = Number.parseInt(renderedMatch?.[1] ?? '0', 10);
    // 220/44 = 5 行可见 + overscan 4 = 最多渲染约 9 行，绝不全量挂载 1000 行
    expect(renderedCount).toBeGreaterThan(0);
    expect(renderedCount).toBeLessThan(20);

    expect(body).toContain('data-focus-scope="commit_list"');
    expect(body).toContain('data-badge-kind="head"');
    expect(body).toContain('data-badge-kind="remote"');
    expect(body).toContain('data-badge-kind="tag"');
    expect(body).toContain('data-testid="commit-merge-badge"');
    expect(body).toContain(entries[0].shortOid);
    expect(body).toContain('Alice Dev');
    expect(body).toContain('feat: commit #1000');
  });
});

describe('11B.2 CommitList：万级虚拟窗口、上下方向键连选、滚动定位与触底分页（b03 / P11）', () => {
  it('10,000 条提交下虚拟窗口切片、ArrowDown/ArrowUp/Home/End 连选与自动滚动定位准确无漂移', () => {
    const total = 10_000;
    const entries: CommitSummaryEntry[] = [];
    for (let i = 0; i < total; i += 1) {
      entries.push(makeCommitSummary(total - i));
    }

    // 顶部、中部、底部三个视口切片仅输出小窗口
    const topSlice = computeCommitVirtualWindow(entries, {
      scrollTop: 0,
      viewportHeight: 440,
      rowHeight: 44,
      overscan: 5,
    });
    expect(topSlice.totalCount).toBe(total);
    expect(topSlice.totalHeight).toBe(total * 44);
    expect(topSlice.startIndex).toBe(0);
    expect(topSlice.endIndex).toBe(14);
    expect(topSlice.items).toHaveLength(15);

    const midSlice = computeCommitVirtualWindow(entries, {
      scrollTop: 5000 * 44,
      viewportHeight: 440,
      rowHeight: 44,
      overscan: 5,
    });
    expect(midSlice.startIndex).toBe(4995);
    expect(midSlice.endIndex).toBe(5014);
    expect(midSlice.items[0]?.item.oid).toBe(entries[4995].oid);

    // 模拟未选中起手，连按 ArrowDown（含长按 repeat: true）-> ArrowUp -> End -> Home
    let selectedOid: string | null = null;
    let scrollTop = 0;
    const stepKeys: KeyboardEventLike[] = [
      { key: 'ArrowDown' },
      { key: 'ArrowDown', repeat: true },
      { key: 'ArrowDown', repeat: true },
      { key: 'ArrowUp' },
      { key: 'End' },
      { key: 'Home' },
    ];
    const visitedIndices: number[] = [];

    for (const ev of stepKeys) {
      const action = resolveCommitListKeyAction(entries, selectedOid, ev);
      expect(action.type).toBe('select');
      if (action.type === 'select') {
        selectedOid = action.entry.oid;
        visitedIndices.push(action.index);
        scrollTop = computeScrollTopToRevealIndex({
          index: action.index,
          rowHeight: 44,
          viewportHeight: 440,
          currentScrollTop: scrollTop,
          totalCount: entries.length,
        });
      }
    }

    expect(visitedIndices).toEqual([0, 1, 2, 1, total - 1, 0]);
    expect(scrollTop).toBe(0);

    // 跳至底部 End 时计算出的 scrollTop 精确落在末屏
    const bottomScrollTop = computeScrollTopToRevealIndex({
      index: total - 1,
      rowHeight: 44,
      viewportHeight: 440,
      currentScrollTop: 0,
      totalCount: total,
    });
    expect(bottomScrollTop).toBe(total * 44 - 440);

    // 严禁劫持带修饰键组合（如 Cmd+C / Ctrl+Z / Alt+ArrowDown）
    expect(
      resolveCommitListKeyAction(entries, entries[0].oid, {
        key: 'ArrowDown',
        metaKey: true,
      }).type,
    ).toBe('none');
    expect(
      resolveCommitListKeyAction(entries, entries[0].oid, {
        key: 'c',
        ctrlKey: true,
      }).type,
    ).toBe('none');

    // 触底分页触发阈值校验
    expect(
      shouldTriggerLoadMoreOnScroll({
        scrollTop: 800,
        clientHeight: 440,
        scrollHeight: 1320,
        thresholdPx: 160,
        hasMore: true,
        loadingInitial: false,
        loadingMore: false,
      }),
    ).toBe(true);
    expect(
      shouldTriggerLoadMoreOnScroll({
        scrollTop: 800,
        clientHeight: 440,
        scrollHeight: 1320,
        thresholdPx: 160,
        hasMore: true,
        loadingInitial: false,
        loadingMore: true,
      }),
    ).toBe(false);
    expect(
      shouldTriggerLoadMoreOnScroll({
        scrollTop: 100,
        clientHeight: 440,
        scrollHeight: 2000,
        thresholdPx: 160,
        hasMore: true,
        loadingInitial: false,
        loadingMore: false,
      }),
    ).toBe(false);
  });
});

describe('11B.2 CommitList：跨仓切换、切 ref 代数保护与迟到分页拦截（b03）', () => {
  it('切 ref 与切仓立即清空旧状态，迟到分页响应绝不污染当前列表或抢占选中', async () => {
    const deferredByKey = new Map<string, Deferred<CommitHistoryPage>>();
    const capturedReqs: CommitHistoryRequest[] = [];

    const controller = createCommitListController({
      fetcher: (req) => {
        capturedReqs.push(req);
        const key = `${req.repoId}|${req.refName ?? 'HEAD'}|${req.cursor?.offset ?? 0}`;
        const deferred = createDeferred<CommitHistoryPage>();
        deferredByKey.set(key, deferred);
        return deferred.promise;
      },
    });

    // 1. 打开 repo-a (HEAD) 首页，并在第 2 页在途期间切换 ref 至 refs/heads/dev
    const pRepoAPage1 = controller.setContext('repo-a', null);
    const reqA1 = capturedReqs[0];
    const cA1 = makeCommitSummary(101, { subject: 'repo-a main #1' });
    deferredByKey.get('repo-a|HEAD|0')?.resolve({
      repoId: 'repo-a',
      refName: null,
      requestId: reqA1.requestId,
      stateVersion: 1,
      entries: [cA1],
      nextCursor: { lastOid: cA1.oid, lastCommitterTimestampSec: cA1.committerTimestampSec, offset: 1 },
      hasMore: true,
    });
    await pRepoAPage1;
    controller.selectCommit(cA1.oid);

    // 触发 repo-a HEAD 第 2 页（保持悬空）
    const pRepoAPage2 = controller.loadMore();
    const reqA2 = capturedReqs[1];

    // 切换 ref 到 refs/heads/dev -> 旧列表与旧选中立刻清空
    const pRepoADev = controller.setRefName('refs/heads/dev');
    expect(controller.getState().entries).toEqual([]);
    expect(controller.getState().selectedOid).toBeNull();

    const reqDev1 = capturedReqs[2];
    const cDev1 = makeCommitSummary(201, { subject: 'repo-a dev #1' });
    deferredByKey.get('repo-a|refs/heads/dev|0')?.resolve({
      repoId: 'repo-a',
      refName: 'refs/heads/dev',
      requestId: reqDev1.requestId,
      stateVersion: 2,
      entries: [cDev1],
      nextCursor: null,
      hasMore: false,
    });
    await pRepoADev;
    controller.selectCommit(cDev1.oid);

    // 此时迟到的 repo-a HEAD 第 2 页返回：必须丢弃，绝不污染 dev 列表或抢占 cDev1
    const cA2Stale = makeCommitSummary(102, { subject: 'STALE main #2' });
    deferredByKey.get('repo-a|HEAD|1')?.resolve({
      repoId: 'repo-a',
      refName: null,
      requestId: reqA2.requestId,
      stateVersion: 1,
      entries: [cA2Stale],
      nextCursor: null,
      hasMore: false,
    });
    await pRepoAPage2;

    expect(controller.getState().refName).toBe('refs/heads/dev');
    expect(controller.getState().entries.map((item) => item.oid)).toEqual([cDev1.oid]);
    expect(controller.getState().selectedOid).toBe(cDev1.oid);
    expect(controller.getState().droppedStaleCount).toBe(1);
    expect(controller.getState().lastDroppedReason).toBe('generation_mismatch');

    // 2. 切仓到 repo-b，再切空（关闭仓库）清空所有状态
    const pRepoB = controller.setContext('repo-b', null);
    expect(controller.getState().repoId).toBe('repo-b');
    expect(controller.getState().entries).toEqual([]);
    expect(controller.getState().selectedOid).toBeNull();

    const reqB1 = capturedReqs[3];
    const cB1 = makeCommitSummary(301, { subject: 'repo-b main #1' });
    deferredByKey.get('repo-b|HEAD|0')?.resolve({
      repoId: 'repo-b',
      refName: null,
      requestId: reqB1.requestId,
      stateVersion: 1,
      entries: [cB1],
      nextCursor: null,
      hasMore: false,
    });
    await pRepoB;
    expect(controller.getState().entries.map((item) => item.oid)).toEqual([cB1.oid]);

    await controller.setContext(null);
    expect(controller.getState().repoId).toBeNull();
    expect(controller.getState().entries).toEqual([]);
    expect(controller.getState().selectedOid).toBeNull();
    expect(controller.getState().hasMore).toBe(false);

    // 校验器独立拦截异常响应体（错仓、错 ref、错 requestId）
    const expected: ExpectedCommitHistoryContext = {
      repoId: 'repo-b',
      refName: 'refs/heads/main',
      requestId: 'req-42',
      generation: 3,
      isLoadMore: false,
    };
    const basePage: CommitHistoryPage = {
      repoId: 'repo-b',
      refName: 'refs/heads/main',
      requestId: 'req-42',
      stateVersion: 1,
      entries: [],
      nextCursor: null,
      hasMore: false,
    };
    expect(validateCommitHistoryPageResponse(basePage, expected)).toEqual({
      valid: true,
      reason: null,
    });
    expect(
      validateCommitHistoryPageResponse({ ...basePage, repoId: 'repo-a' }, expected),
    ).toEqual({ valid: false, reason: 'repo_mismatch' });
    expect(
      validateCommitHistoryPageResponse({ ...basePage, refName: 'refs/heads/other' }, expected),
    ).toEqual({ valid: false, reason: 'ref_mismatch' });
    expect(
      validateCommitHistoryPageResponse({ ...basePage, requestId: 'req-99' }, expected),
    ).toEqual({ valid: false, reason: 'request_id_mismatch' });

    controller.dispose();
  });
});

describe('11B.2 CommitDetails：根提交/普通提交/合并提交、Parent 切换重算与 DiffViewer 集成（b03）', () => {
  it('根提交（0 父）、普通提交（1 父）与合并提交（多父）渲染完整元数据、徽标与 Parent 视图', () => {
    // 1. 根提交：0 父显示「根提交（相对空树）」
    const rootDetail = makeCommitDetail({
      commitOid: makeOid(1),
      selectedParentOid: null,
      parentOids: [],
      parents: [],
      subject: 'Initial repository scaffold',
      body: 'Root commit full body text.',
      refBadges: ['tag: v0.1.0'],
      files: [makeCommitFile('README.md', 'Added', { additions: 20, deletions: 0 })],
    });
    expect(getCommitParentMode(rootDetail)).toBe('root');
    expect(resolveCommitParents(rootDetail)).toEqual([]);

    const rootDiff = makeCommitDiffResponse({
      repoPath: 'README.md',
      displayPath: 'README.md',
      commitOid: rootDetail.commitOid,
      parentOid: null,
    });
    const rootRender = render(CommitDetails, {
      props: {
        detail: rootDetail,
        diff: rootDiff,
        refs: makeSampleRefTree(),
      },
    });
    expect(rootRender.body).toContain('data-parent-mode="root"');
    expect(rootRender.body).toContain('根提交（相对空树）');
    expect(rootRender.body).toContain(rootDetail.commitOid);
    expect(rootRender.body).toContain('data-testid="commit-copy-sha-btn"');
    expect(rootRender.body).toContain('Initial repository scaffold');
    expect(rootRender.body).toContain('Root commit full body text.');
    expect(rootRender.body).toContain('data-testid="diff-basis-commit"');
    expect(rootRender.body).not.toContain('data-testid="diff-basis-unstaged"');

    // 2. 普通提交：1 父显示单父摘要、作者与提交者、完整说明、ref 徽标与 commit-details-selectable
    const normalDetail = makeCommitDetail();
    expect(getCommitParentMode(normalDetail)).toBe('single');
    const normalRender = render(CommitDetails, {
      props: {
        detail: normalDetail,
        diff: makeCommitDiffResponse(),
        refs: makeSampleRefTree(),
      },
    });
    expect(normalRender.body).toContain('data-parent-mode="single"');
    expect(normalRender.body).toContain('data-testid="commit-single-parent-label"');
    expect(normalRender.body).toContain('Alice Dev');
    expect(normalRender.body).toContain('Bob Maintainer');
    expect(normalRender.body).toContain('commit-details-selectable');
    expect(normalRender.body).toContain('data-testid="commit-detail-ref-badge"');

    const summaryText = formatCommitCopySummary(normalDetail);
    expect(summaryText).toContain(normalDetail.commitOid);
    expect(summaryText).toContain(normalDetail.subject);
    expect(summaryText).toContain(normalDetail.body);

    // 3. 合并提交：2+ 父渲染可切换父节点选项按钮
    const p1 = makeOid(30);
    const p2 = makeOid(31);
    const mergeDetail = makeCommitDetail({
      commitOid: makeOid(32),
      selectedParentOid: p1,
      parentOids: [p1, p2],
      parents: [
        { oid: p1, shortOid: p1.slice(0, 7), subject: 'mainline parent' },
        { oid: p2, shortOid: p2.slice(0, 7), subject: 'feature parent' },
      ],
    });
    expect(getCommitParentMode(mergeDetail)).toBe('merge');
    const mergeRender = render(CommitDetails, {
      props: {
        detail: mergeDetail,
        diff: makeCommitDiffResponse({ commitOid: mergeDetail.commitOid, parentOid: p1 }),
      },
    });
    expect(mergeRender.body).toContain('data-parent-mode="merge"');
    expect(mergeRender.body).toContain('data-testid="commit-parent-option-0"');
    expect(mergeRender.body).toContain('data-testid="commit-parent-option-1"');
    expect(mergeRender.body).toContain('mainline parent');
    expect(mergeRender.body).toContain('feature parent');
  });

  it('切换合并提交 Parent 后按新 parentOid 重算变更文件与 basis:"Commit" Diff，且支持 Ignore Whitespace 与 IPC 透传', async () => {
    const mergeOid = makeOid(50);
    const p1 = makeOid(48);
    const p2 = makeOid(49);

    const detailRequests: CommitDetailRequest[] = [];
    const diffRequests: DiffRequest[] = [];

    const controller = createCommitDetailsController({
      detailFetcher: async (req) => {
        detailRequests.push(req);
        const chosenParent = req.parentOid ?? p1;
        return makeCommitDetail({
          repoId: req.repoId,
          requestId: req.requestId,
          commitOid: mergeOid,
          selectedParentOid: chosenParent,
          parentOids: [p1, p2],
          parents: [
            { oid: p1, shortOid: p1.slice(0, 7), subject: 'first parent' },
            { oid: p2, shortOid: p2.slice(0, 7), subject: 'second parent' },
          ],
          files:
            chosenParent === p1
              ? [makeCommitFile('src/from-p1.ts', 'Modified')]
              : [
                  makeCommitFile('src/from-p2.ts', 'Added'),
                  makeCommitFile('src/shared.ts', 'Modified'),
                ],
        });
      },
      diffFetcher: async (req) => {
        diffRequests.push(req);
        return makeCommitDiffResponse({
          repoId: req.repoId,
          repoPath: req.repoPath,
          displayPath: req.repoPath,
          basis: req.basis,
          stateVersion: req.stateVersion,
          indexVersion: req.indexVersion,
          ignoreWhitespace: req.ignoreWhitespace,
          requestId: req.requestId,
          commitOid: req.commitOid,
          parentOid: req.parentOid ?? null,
        });
      },
    });

    await controller.setCommit({
      repoId: 'repo-merge',
      commitOid: mergeOid,
      stateVersion: 7,
      indexVersion: 3,
    });
    await flushMicrotasks();

    expect(controller.getState().selectedParentOid).toBe(p1);
    expect(controller.getState().selectedFilePath).toBe('src/from-p1.ts');
    expect(controller.getState().activeDiff?.repoPath).toBe('src/from-p1.ts');
    expect(controller.getState().activeDiff?.parentOid).toBe(p1);
    expect(diffRequests[0]?.basis).toBe('Commit');
    expect(diffRequests[0]?.commitOid).toBe(mergeOid);
    expect(diffRequests[0]?.parentOid).toBe(p1);
    expect(diffRequests[0]?.stateVersion).toBe(7);
    expect(diffRequests[0]?.indexVersion).toBe(3);

    // 切换父节点 P1 -> P2：必须重新请求详情与 P2 文件 Diff
    await controller.selectParent(p2);
    await flushMicrotasks();

    expect(detailRequests).toHaveLength(2);
    expect(detailRequests[1]?.parentOid).toBe(p2);
    expect(controller.getState().selectedParentOid).toBe(p2);
    expect(controller.getState().selectedFilePath).toBe('src/from-p2.ts');
    expect(controller.getState().activeDiff?.repoPath).toBe('src/from-p2.ts');
    expect(controller.getState().activeDiff?.parentOid).toBe(p2);

    // 切换文件并开启 Ignore Whitespace
    await controller.selectFile('src/shared.ts');
    expect(controller.getState().activeDiff?.repoPath).toBe('src/shared.ts');
    await controller.setIgnoreWhitespace(true);
    expect(controller.getState().ignoreWhitespace).toBe(true);
    expect(controller.getState().activeDiff?.ignoreWhitespace).toBe(true);

    // 验证 defaultCommitDiffFetcher 经由 $lib/ipc 冻结通道调用 repo_get_diff 并前置校验 Commit 契约
    const invokeSpy = vi.fn(async (command: string, args?: Record<string, unknown>) => {
      expect(command).toBe(IPC_COMMANDS.REPO_GET_DIFF);
      const req = args?.request as DiffRequest;
      return makeCommitDiffResponse({
        repoId: req.repoId,
        repoPath: req.repoPath,
        displayPath: req.repoPath,
        requestId: req.requestId,
        commitOid: req.commitOid,
        parentOid: req.parentOid ?? null,
      });
    });
    setIpcTransportAdapter({
      invoke: async <T>(command: string, args?: Record<string, unknown>) => {
        const result: unknown = await invokeSpy(command, args);
        return result as T;
      },
    });

    const ipcDiff = await defaultCommitDiffFetcher({
      repoId: 'repo-merge',
      repoPath: 'src/shared.ts',
      basis: 'Commit',
      ignoreWhitespace: false,
      stateVersion: 7,
      indexVersion: 3,
      requestId: 'req-ipc-commit',
      commitOid: mergeOid,
      parentOid: null,
    });
    expect(ipcDiff.basis).toBe('Commit');
    expect(ipcDiff.commitOid).toBe(mergeOid);
    expect(ipcDiff.parentOid).toBeNull();
    expect(invokeSpy).toHaveBeenCalledTimes(1);

    // 缺少 commitOid 时默认执行器必须前置拦截并抛出 InvalidInput
    await expect(
      defaultCommitDiffFetcher({
        repoId: 'repo-merge',
        repoPath: 'src/shared.ts',
        basis: 'Commit',
        ignoreWhitespace: false,
        stateVersion: 7,
        indexVersion: 3,
        requestId: 'req-invalid',
        commitOid: null,
        parentOid: null,
      }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });

    controller.dispose();
  });
});

describe('11B.2 CommitDetails：迟到详情与迟到 Diff 绝不抢选择、图片句柄释放与切仓清空（b03）', () => {
  it('连续切提交（C1 -> C2）与切父节点（P1 -> P2）时，迟到的旧详情与旧 Diff 一律丢弃且释放过期预览句柄', async () => {
    const c1 = makeOid(61);
    const c2 = makeOid(62);
    const p1 = makeOid(60);
    const p2 = makeOid(59);

    const detailDeferreds = new Map<string, Deferred<CommitDetailResponse>>();
    const diffDeferreds = new Map<string, Deferred<DiffResponse>>();
    const detailReqsByKey = new Map<string, CommitDetailRequest>();
    const diffReqsByKey = new Map<string, DiffRequest>();
    const releasedHandles: string[] = [];

    const controller = createCommitDetailsController({
      detailFetcher: (req) => {
        const key = `${req.commitOid}|${req.parentOid ?? 'default'}`;
        detailReqsByKey.set(key, req);
        const deferred = createDeferred<CommitDetailResponse>();
        detailDeferreds.set(key, deferred);
        return deferred.promise;
      },
      diffFetcher: (req) => {
        const key = `${req.commitOid}|${req.parentOid ?? 'null'}|${req.repoPath}`;
        diffReqsByKey.set(key, req);
        const deferred = createDeferred<DiffResponse>();
        diffDeferreds.set(key, deferred);
        return deferred.promise;
      },
      releasePreview: (handle) => {
        releasedHandles.push(handle);
      },
    });

    // 1. 先选 C1（慢详情），未返回时迅速改选 C2（先返回）
    const pC1 = controller.setCommit({ repoId: 'repo-race', commitOid: c1 });
    const pC2 = controller.setCommit({ repoId: 'repo-race', commitOid: c2 });

    const reqC2 = detailReqsByKey.get(`${c2}|default`);
    expect(reqC2).toBeDefined();
    detailDeferreds.get(`${c2}|default`)?.resolve(
      makeCommitDetail({
        repoId: 'repo-race',
        requestId: reqC2!.requestId,
        commitOid: c2,
        selectedParentOid: p1,
        parentOids: [p1, p2],
        parents: [
          { oid: p1, shortOid: p1.slice(0, 7), subject: 'P1' },
          { oid: p2, shortOid: p2.slice(0, 7), subject: 'P2' },
        ],
        files: [makeCommitFile('src/c2-p1.ts')],
      }),
    );
    await pC2;
    await flushMicrotasks();

    // C1 详情迟到返回 -> 必须丢弃，当前详情必须稳稳停留在 C2
    const reqC1 = detailReqsByKey.get(`${c1}|default`);
    detailDeferreds.get(`${c1}|default`)?.resolve(
      makeCommitDetail({
        repoId: 'repo-race',
        requestId: reqC1!.requestId,
        commitOid: c1,
        selectedParentOid: p1,
        parentOids: [p1],
        files: [makeCommitFile('src/c1.ts')],
      }),
    );
    await pC1;

    expect(controller.getState().commitOid).toBe(c2);
    expect(controller.getState().detail?.commitOid).toBe(c2);
    expect(controller.getState().droppedStaleDetailCount).toBe(1);
    expect(controller.getState().lastDroppedDetailReason).toBe('generation_mismatch');

    // 2. C2 在 P1 的文件 Diff 仍在途时，迅速切换 Parent 到 P2
    const diffReqC2P1 = diffReqsByKey.get(`${c2}|${p1}|src/c2-p1.ts`);
    expect(diffReqC2P1).toBeDefined();

    const pSwitchP2 = controller.selectParent(p2);
    const detailReqC2P2 = detailReqsByKey.get(`${c2}|${p2}`);
    expect(detailReqC2P2).toBeDefined();

    detailDeferreds.get(`${c2}|${p2}`)?.resolve(
      makeCommitDetail({
        repoId: 'repo-race',
        requestId: detailReqC2P2!.requestId,
        commitOid: c2,
        selectedParentOid: p2,
        parentOids: [p1, p2],
        parents: [
          { oid: p1, shortOid: p1.slice(0, 7), subject: 'P1' },
          { oid: p2, shortOid: p2.slice(0, 7), subject: 'P2' },
        ],
        files: [makeCommitFile('src/c2-p2.ts')],
      }),
    );
    await pSwitchP2;
    await flushMicrotasks();

    const diffReqC2P2 = diffReqsByKey.get(`${c2}|${p2}|src/c2-p2.ts`);
    expect(diffReqC2P2).toBeDefined();

    // P2 的 Diff 先返回并落定
    diffDeferreds.get(`${c2}|${p2}|src/c2-p2.ts`)?.resolve(
      makeCommitDiffResponse({
        repoId: 'repo-race',
        repoPath: 'src/c2-p2.ts',
        displayPath: 'src/c2-p2.ts',
        requestId: diffReqC2P2!.requestId,
        commitOid: c2,
        parentOid: p2,
        stateVersion: 0,
        indexVersion: 0,
      }),
    );
    await flushMicrotasks();

    // 迟到的 P1 Diff（携带图片预览句柄）随后到达 -> 必须丢弃并立即释放预览句柄，绝不覆盖 P2 Diff
    diffDeferreds.get(`${c2}|${p1}|src/c2-p1.ts`)?.resolve(
      makeCommitDiffResponse({
        repoId: 'repo-race',
        repoPath: 'src/c2-p1.ts',
        displayPath: 'src/c2-p1.ts',
        kind: 'Image',
        requestId: diffReqC2P1!.requestId,
        commitOid: c2,
        parentOid: p1,
        stateVersion: 0,
        indexVersion: 0,
        imageDiff: {
          oldSide: {
            fingerprint: 'fp-old',
            previewHandle: 'stale-handle-old',
            width: 10,
            height: 10,
            byteSize: 100,
            format: 'png',
          },
          newSide: {
            fingerprint: 'fp-new',
            previewHandle: 'stale-handle-new',
            width: 12,
            height: 12,
            byteSize: 120,
            format: 'png',
          },
        },
      }),
    );
    await flushMicrotasks();

    expect(controller.getState().selectedParentOid).toBe(p2);
    expect(controller.getState().activeDiff?.repoPath).toBe('src/c2-p2.ts');
    expect(controller.getState().activeDiff?.parentOid).toBe(p2);
    expect(controller.getState().droppedStaleDiffCount).toBe(1);
    expect(controller.getState().lastDroppedDiffReason).toBe('generation_mismatch');
    expect(releasedHandles).toEqual(['stale-handle-old', 'stale-handle-new']);

    // 3. 切仓或清空 commitOid 立即清空全部详情与 Diff 状态
    await controller.setCommit({ repoId: 'repo-other', commitOid: null });
    expect(controller.getState().repoId).toBe('repo-other');
    expect(controller.getState().commitOid).toBeNull();
    expect(controller.getState().detail).toBeNull();
    expect(controller.getState().selectedParentOid).toBeNull();
    expect(controller.getState().selectedFilePath).toBeNull();
    expect(controller.getState().activeDiff).toBeNull();

    controller.dispose();
  });

  it('校验器精确拦截伪造/错配的 repoId、commitOid、parentOid、basis 与 requestId 响应', () => {
    const commitOid = makeOid(70);
    const p1 = makeOid(68);
    const p2 = makeOid(69);

    const expectedDetail: ExpectedCommitDetailContext = {
      repoId: 'repo-1',
      commitOid,
      requestedParentOid: p2,
      requestId: 'detail-7',
      detailSeq: 7,
      generation: 4,
    };
    const validDetail = makeCommitDetail({
      repoId: 'repo-1',
      commitOid,
      selectedParentOid: p2,
      parentOids: [p1, p2],
      requestId: 'detail-7',
    });

    expect(validateCommitDetailResponse(validDetail, expectedDetail)).toEqual({
      valid: true,
      reason: null,
    });
    expect(
      validateCommitDetailResponse({ ...validDetail, repoId: 'repo-2' }, expectedDetail),
    ).toEqual({ valid: false, reason: 'repo_mismatch' });
    expect(
      validateCommitDetailResponse({ ...validDetail, commitOid: makeOid(71) }, expectedDetail),
    ).toEqual({ valid: false, reason: 'commit_mismatch' });
    expect(
      validateCommitDetailResponse({ ...validDetail, selectedParentOid: p1 }, expectedDetail),
    ).toEqual({ valid: false, reason: 'parent_mismatch' });
    expect(
      validateCommitDetailResponse({ ...validDetail, requestId: 'detail-6' }, expectedDetail),
    ).toEqual({ valid: false, reason: 'request_id_mismatch' });

    const expectedDiff: ExpectedCommitDiffContext = {
      repoId: 'repo-1',
      commitOid,
      parentOid: p2,
      repoPath: 'src/app.ts',
      ignoreWhitespace: false,
      stateVersion: 5,
      indexVersion: 2,
      requestId: 'diff-9',
      diffSeq: 9,
      generation: 4,
      chunkIndex: 0,
      hunkIndex: null,
    };
    const validDiff = makeCommitDiffResponse({
      repoId: 'repo-1',
      repoPath: 'src/app.ts',
      basis: 'Commit',
      commitOid,
      parentOid: p2,
      ignoreWhitespace: false,
      requestId: 'diff-9',
      chunkIndex: 0,
    });

    expect(validateCommitDiffResponse(validDiff, expectedDiff)).toEqual({
      valid: true,
      reason: null,
    });
    expect(
      validateCommitDiffResponse({ ...validDiff, basis: 'Unstaged' }, expectedDiff),
    ).toEqual({ valid: false, reason: 'basis_mismatch' });
    expect(
      validateCommitDiffResponse({ ...validDiff, commitOid: makeOid(72) }, expectedDiff),
    ).toEqual({ valid: false, reason: 'commit_mismatch' });
    expect(
      validateCommitDiffResponse({ ...validDiff, parentOid: p1 }, expectedDiff),
    ).toEqual({ valid: false, reason: 'parent_mismatch' });
    expect(
      validateCommitDiffResponse({ ...validDiff, repoPath: 'src/other.ts' }, expectedDiff),
    ).toEqual({ valid: false, reason: 'path_mismatch' });
    expect(
      validateCommitDiffResponse({ ...validDiff, ignoreWhitespace: true }, expectedDiff),
    ).toEqual({ valid: false, reason: 'ignore_whitespace_mismatch' });
    expect(
      validateCommitDiffResponse({ ...validDiff, requestId: 'diff-8' }, expectedDiff),
    ).toEqual({ valid: false, reason: 'request_id_mismatch' });
  });
});

describe('11B.2 静态红线与设计 Token 合规自检', () => {
  it('CommitList.svelte 与 CommitDetails.svelte 零非法强转、零调试日志、零越层 Tauri 导入且样式全用 Token', () => {
    const files = [
      path.join(REPO_ROOT, 'src/components/commit-list/CommitList.svelte'),
      path.join(REPO_ROOT, 'src/components/commit-list/CommitDetails.svelte'),
    ];

    for (const filePath of files) {
      const source = fs.readFileSync(filePath, 'utf8');
      expect(source).not.toMatch(/\bas\s+unknown\s+as\b/);
      expect(source).not.toMatch(/\bconsole\.(?:log|debug)\s*\(/);
      expect(source).not.toMatch(/@ts-(?:ignore|nocheck)\b/);
      expect(source).not.toMatch(/@tauri-apps\/api/);

      const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(source);
      expect(styleMatch).not.toBeNull();
      const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
      expect(styleBody).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em)\b/);
    }
  });
});

// ============================================================================
// 波次 11B R2 确定性回归测试：R1-P1-12 / R1-P1-13 / R1-P1-14 / R1-P2-04
// ============================================================================

describe('11B.2 R2 回归：CommitList 迟到首页刷新不抢选择与受控首条自动选择（R1-P1-12）', () => {
  it('延迟首页刷新在途期间用户选中第二页提交，首页返回（无论 hasMore 真假）均不得抢回选择', async () => {
    const page1Entries = [
      makeCommitSummary(101, { subject: 'page1 #1' }),
      makeCommitSummary(102, { subject: 'page1 #2' }),
      makeCommitSummary(103, { subject: 'page1 #3' }),
    ];
    const page2Entries = [
      makeCommitSummary(201, { subject: 'page2 #1' }),
      makeCommitSummary(202, { subject: 'page2 #2' }),
      makeCommitSummary(203, { subject: 'page2 #3' }),
    ];

    const autoSelectedOids: string[] = [];
    let pendingRefresh: Deferred<CommitHistoryPage> | null = null;
    let pendingRefreshReqId = '';
    let refreshRound = 0;

    const controller = createCommitListController({
      autoSelectFirst: true,
      onAutoSelect: (entry) => {
        autoSelectedOids.push(entry.oid);
      },
      fetcher: (req) => {
        if (req.cursor !== null && req.cursor !== undefined) {
          return Promise.resolve({
            repoId: req.repoId,
            refName: req.refName ?? null,
            requestId: req.requestId,
            stateVersion: 1,
            entries: page2Entries,
            nextCursor: null,
            hasMore: false,
          });
        }
        refreshRound += 1;
        if (refreshRound === 1) {
          return Promise.resolve({
            repoId: req.repoId,
            refName: req.refName ?? null,
            requestId: req.requestId,
            stateVersion: 1,
            entries: page1Entries,
            nextCursor: {
              lastOid: page1Entries[2].oid,
              lastCommitterTimestampSec: page1Entries[2].committerTimestampSec,
              offset: 3,
            },
            hasMore: true,
          });
        }
        pendingRefreshReqId = req.requestId;
        pendingRefresh = createDeferred<CommitHistoryPage>();
        return pendingRefresh.promise;
      },
    });

    // 1. 初始加载第 1 页并加载第 2 页，首条自动选中 page1[0]
    await controller.setContext('repo-r1-p1-12', null);
    expect(controller.getState().selectedOid).toBe(page1Entries[0].oid);
    expect(autoSelectedOids).toEqual([page1Entries[0].oid]);

    await controller.loadMore();
    expect(controller.getState().entries).toHaveLength(6);

    // 2. 发起延迟首页 refresh()，在首页返回前用户选中第 2 页提交 page2[1]
    const delayedRefreshA = controller.refresh();
    expect(pendingRefresh).not.toBeNull();
    controller.selectCommit(page2Entries[1].oid);
    expect(controller.getState().selectedOid).toBe(page2Entries[1].oid);

    // 迟到首页以 hasMore: false 返回（不包含 page2[1]）：因 selectionSeq 已变，绝不可抢回为 page1[0]
    pendingRefresh!.resolve({
      repoId: 'repo-r1-p1-12',
      refName: null,
      requestId: pendingRefreshReqId,
      stateVersion: 2,
      entries: page1Entries,
      nextCursor: null,
      hasMore: false,
    });
    await delayedRefreshA;

    expect(controller.getState().selectedOid).toBe(page2Entries[1].oid);
    expect(autoSelectedOids).toEqual([page1Entries[0].oid]);

    // 3. 已选中第 2 页提交后再次发起 refresh()，首页以 hasMore: true 返回（第 2 页尚未重新加载到）-> 仍保留第 2 页选择
    const delayedRefreshB = controller.refresh();
    pendingRefresh!.resolve({
      repoId: 'repo-r1-p1-12',
      refName: null,
      requestId: pendingRefreshReqId,
      stateVersion: 3,
      entries: page1Entries,
      nextCursor: {
        lastOid: page1Entries[2].oid,
        lastCommitterTimestampSec: page1Entries[2].committerTimestampSec,
        offset: 3,
      },
      hasMore: true,
    });
    await delayedRefreshB;

    expect(controller.getState().selectedOid).toBe(page2Entries[1].oid);
    expect(autoSelectedOids).toEqual([page1Entries[0].oid]);

    controller.dispose();
  });

  it('真实挂载 CommitList.svelte：受控 selectedOid=null + autoSelectFirst=true 首屏自动选中首条，且延迟首页刷新不抢回第二页用户选择', async () => {
    const page1Entries = Array.from({ length: 10 }, (_, idx) =>
      makeCommitSummary(300 + idx, { subject: `mounted page1 #${idx}` }),
    );
    const page2Entries = Array.from({ length: 10 }, (_, idx) =>
      makeCommitSummary(400 + idx, { subject: `mounted page2 #${idx}` }),
    );

    const selectedEvents: string[] = [];
    let delayedRefresh: Deferred<CommitHistoryPage> | null = null;
    let delayedReqId = '';
    let page1FetchCount = 0;

    const fetcher = (req: CommitHistoryRequest): Promise<CommitHistoryPage> => {
      if (req.cursor !== null && req.cursor !== undefined) {
        return Promise.resolve({
          repoId: req.repoId,
          refName: req.refName ?? null,
          requestId: req.requestId,
          stateVersion: 1,
          entries: page2Entries,
          nextCursor: null,
          hasMore: false,
        });
      }
      page1FetchCount += 1;
      if (page1FetchCount === 1) {
        return Promise.resolve({
          repoId: req.repoId,
          refName: req.refName ?? null,
          requestId: req.requestId,
          stateVersion: 1,
          entries: page1Entries,
          nextCursor: {
            lastOid: page1Entries[page1Entries.length - 1].oid,
            lastCommitterTimestampSec:
              page1Entries[page1Entries.length - 1].committerTimestampSec,
            offset: page1Entries.length,
          },
          hasMore: true,
        });
      }
      delayedReqId = req.requestId;
      delayedRefresh = createDeferred<CommitHistoryPage>();
      return delayedRefresh.promise;
    };

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mountedComp: Record<string, unknown> | null = null;
    const controller = createCommitListController({
      fetcher,
      autoSelectFirst: true,
      onAutoSelect: (entry) => {
        selectedEvents.push(entry.oid);
      },
    });

    try {
      const ClientCommitList = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitList.svelte',
        host.renderer,
      );
      // 模拟 App.svelte 初始挂载时传入受控 selectedOid: null + autoSelectFirst: true
      mountedComp = mount(ClientCommitList, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          repoId: 'repo-mounted-r1-12',
          refName: null,
          selectedOid: null,
          autoSelectFirst: true,
          onSelectCommit: (entry: CommitSummaryEntry) => {
            selectedEvents.push(entry.oid);
          },
        },
      });
      flushSync();
      await flushMicrotasks(12);
      flushSync();

      // 缺陷修复验证：受控 selectedOid=null 初始化绝不能因空值同步递增 selectionSeq 而吞掉首条自动选择
      expect(controller.getState().selectedOid).toBe(page1Entries[0].oid);
      expect(selectedEvents).toContain(page1Entries[0].oid);

      // 加载第二页并触发延迟首页刷新，刷新在途时用户切选第二页提交
      await controller.loadMore();
      flushSync();
      const refreshBtn = host.findByTestId(root, 'commit-list-refresh-btn');
      expect(refreshBtn).not.toBeNull();
      host.dispatchEvent(refreshBtn!, 'click');
      await flushMicrotasks(4);
      expect(delayedRefresh).not.toBeNull();

      // 用户选中第二页第 2 条提交（page2Entries[1]）
      controller.selectCommit(page2Entries[1].oid);
      const countBeforeLateResolve = selectedEvents.length;

      // 迟到首页返回 -> 绝不可覆盖为 page1Entries[0]
      delayedRefresh!.resolve({
        repoId: 'repo-mounted-r1-12',
        refName: null,
        requestId: delayedReqId,
        stateVersion: 2,
        entries: page1Entries,
        nextCursor: {
          lastOid: page1Entries[page1Entries.length - 1].oid,
          lastCommitterTimestampSec:
            page1Entries[page1Entries.length - 1].committerTimestampSec,
          offset: page1Entries.length,
        },
        hasMore: true,
      });
      await flushMicrotasks(10);
      flushSync();

      expect(controller.getState().selectedOid).toBe(page2Entries[1].oid);
      expect(selectedEvents.length).toBe(countBeforeLateResolve);
    } finally {
      if (mountedComp !== null) {
        unmount(mountedComp);
        flushSync();
      }
      controller.dispose();
      restoreGlobals();
    }

    // 追加验证 App.svelte 同款无外部 controller（自建 ownedController）模式：受控 selectedOid=null + autoSelectFirst=true 必触发 onSelectCommit(首条)
    const ownedSelected: string[] = [];
    const hostOwned = createInMemorySvelteRenderer();
    const restoreOwnedGlobals = hostOwned.installDomGlobals();
    const rootOwned = hostOwned.createHostRoot();
    let mountedOwned: Record<string, unknown> | null = null;
    try {
      const ClientCommitListOwned = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitList.svelte',
        hostOwned.renderer,
      );
      mountedOwned = mount(ClientCommitListOwned, {
        target: rootOwned,
        renderer: hostOwned.renderer,
        props: {
          repoId: 'repo-owned-r1-12',
          refName: null,
          selectedOid: null,
          autoSelectFirst: true,
          fetcher: async (req: CommitHistoryRequest): Promise<CommitHistoryPage> => ({
            repoId: req.repoId,
            refName: req.refName ?? null,
            requestId: req.requestId,
            stateVersion: 1,
            entries: page1Entries,
            nextCursor: null,
            hasMore: false,
          }),
          onSelectCommit: (entry: CommitSummaryEntry) => {
            ownedSelected.push(entry.oid);
          },
        },
      });
      flushSync();
      await flushMicrotasks(12);
      flushSync();

      expect(ownedSelected).toEqual([page1Entries[0].oid]);
    } finally {
      if (mountedOwned !== null) {
        unmount(mountedOwned);
        flushSync();
      }
      restoreOwnedGlobals();
    }
  });
});

describe('11B.2 R2 回归：CommitDetails 切换 Parent 失败原子保护（R1-P1-13）', () => {
  it('两个 Parent 切换在途与失败时严禁“新 Parent 配旧文件集合”，错误醒目可见且允许切回正常 Parent', async () => {
    const mergeOid = makeOid(810);
    const p1 = makeOid(801);
    const p2 = makeOid(802);

    let pendingP2: Deferred<CommitDetailResponse> | null = null;
    let p1Loads = 0;

    const detailFetcher = (req: CommitDetailRequest): Promise<CommitDetailResponse> => {
      const targetParent = req.parentOid ?? p1;
      if (targetParent === p1) {
        p1Loads += 1;
        return Promise.resolve(
          makeCommitDetail({
            repoId: req.repoId,
            requestId: req.requestId,
            commitOid: mergeOid,
            selectedParentOid: p1,
            parentOids: [p1, p2],
            parents: [
              { oid: p1, shortOid: p1.slice(0, 7), subject: 'mainline parent' },
              { oid: p2, shortOid: p2.slice(0, 7), subject: 'broken parent' },
            ],
            files: [makeCommitFile('src/only-in-p1.ts', 'Modified')],
          }),
        );
      }
      pendingP2 = createDeferred<CommitDetailResponse>();
      return pendingP2.promise;
    };

    const diffFetcher = async (req: DiffRequest): Promise<DiffResponse> =>
      makeCommitDiffResponse({
        repoId: req.repoId,
        repoPath: req.repoPath,
        displayPath: req.repoPath,
        requestId: req.requestId,
        commitOid: req.commitOid,
        parentOid: req.parentOid ?? null,
      });

    const controller = createCommitDetailsController({
      detailFetcher,
      diffFetcher,
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mountedDetails: Record<string, unknown> | null = null;

    try {
      const ClientCommitDetails = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitDetails.svelte',
        host.renderer,
      );
      mountedDetails = mount(ClientCommitDetails, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          repoId: 'repo-r1-p1-13',
          commitOid: mergeOid,
        },
      });
      flushSync();
      await flushMicrotasks(12);
      flushSync();

      // 1. P1 正常加载：展示 P1 文件与激活的 P1 按钮
      expect(controller.getState().selectedParentOid).toBe(p1);
      expect(controller.getState().detail?.files.map((f) => f.repoPath)).toEqual([
        'src/only-in-p1.ts',
      ]);
      const p1Rows = host.findAllByTestId(root, 'commit-file-row');
      expect(p1Rows).toHaveLength(1);
      expect(p1Rows[0].getAttribute('data-repo-path')).toBe('src/only-in-p1.ts');

      const p2Btn = host.findByTestId(root, 'commit-parent-option-1');
      expect(p2Btn).not.toBeNull();

      // 2. 点击切换到 P2（请求在途）：旧 P1 文件与旧选中状态必须立即原子清空
      host.dispatchEvent(p2Btn!, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(pendingP2).not.toBeNull();
      expect(controller.getState().detailLoading).toBe(true);
      expect(controller.getState().detail).toBeNull();
      expect(controller.getState().selectedParentOid).toBeNull();
      expect(controller.getState().activeDiff).toBeNull();
      expect(host.findByTestId(root, 'commit-details-loading')).not.toBeNull();
      expect(host.findAllByTestId(root, 'commit-file-row')).toHaveLength(0);

      // 3. P2 请求失败：严禁显示 P1 旧文件集合，主错误态醒目可见且未将 P2 标为已选中
      const failureErr: CommandError = {
        code: 'GitCliFailed',
        message: '无法计算相对第二个父节点的树差异',
        retryable: true,
        details: null,
      };
      pendingP2!.reject(failureErr);
      await flushMicrotasks(10);
      flushSync();

      expect(controller.getState().detailLoading).toBe(false);
      expect(controller.getState().detail).toBeNull();
      expect(controller.getState().selectedParentOid).toBeNull();
      expect(controller.getState().selectedFilePath).toBeNull();
      expect(controller.getState().activeDiff).toBeNull();
      expect(controller.getState().detailError?.code).toBe('GitCliFailed');

      const errorPanel = host.findByTestId(root, 'commit-details-error');
      expect(errorPanel).not.toBeNull();
      expect(errorPanel!.getAttribute('data-error-code')).toBe('GitCliFailed');
      expect(host.getTextContent(errorPanel!)).toContain('无法计算相对第二个父节点的树差异');
      expect(host.findAllByTestId(root, 'commit-file-row')).toHaveLength(0);

      const p1RecoveryBtn = host.findByTestId(root, 'commit-parent-option-0');
      const p2FailedBtn = host.findByTestId(root, 'commit-parent-option-1');
      expect(p1RecoveryBtn).not.toBeNull();
      expect(p2FailedBtn).not.toBeNull();
      expect(p1RecoveryBtn!.getAttribute('aria-pressed')).toBe('false');
      expect(p2FailedBtn!.getAttribute('aria-pressed')).toBe('false');

      // 4. 在失败界面点击 P1 恢复：成功回到 P1 详情并清除错误
      host.dispatchEvent(p1RecoveryBtn!, 'click');
      await flushMicrotasks(12);
      flushSync();

      expect(p1Loads).toBe(2);
      expect(controller.getState().detailError).toBeNull();
      expect(controller.getState().selectedParentOid).toBe(p1);
      expect(host.findByTestId(root, 'commit-details-error')).toBeNull();
      expect(host.findAllByTestId(root, 'commit-file-row')).toHaveLength(1);
    } finally {
      if (mountedDetails !== null) {
        unmount(mountedDetails);
        flushSync();
      }
      controller.dispose();
      restoreGlobals();
    }
  });
});

describe('11B.2 R2 回归：大 Diff 双 Hunk 增量分片合并保留完整目录（R1-P1-14）', () => {
  it('展开首个分片后 activeDiff.chunks 保持 [0, 1]，支持继续展开第二 Hunk 且拒绝指纹错配分片', async () => {
    const commitOid = makeOid(910);
    const parentOid = makeOid(909);

    const hunk0Slice: DiffChunkSlice = {
      hunkId: 'hunk-0',
      hunkIndex: 0,
      chunkIndex: 0,
      totalChunks: 1,
      offsetLines: 0,
      offsetBytes: 0,
      lineCount: 2,
      byteSize: 64,
    };
    const hunk1Slice: DiffChunkSlice = {
      hunkId: 'hunk-1',
      hunkIndex: 1,
      chunkIndex: 0,
      totalChunks: 1,
      offsetLines: 0,
      offsetBytes: 0,
      lineCount: 2,
      byteSize: 72,
    };

    const hunk0Lines: DiffLine[] = [
      {
        kind: 'Deletion',
        hunkId: 'hunk-0',
        oldLineNumber: 10,
        newLineNumber: null,
        content: 'const oldHunkZero = 1;',
      },
      {
        kind: 'Addition',
        hunkId: 'hunk-0',
        oldLineNumber: null,
        newLineNumber: 10,
        content: 'const newHunkZero = 2;',
      },
    ];
    const hunk1Lines: DiffLine[] = [
      {
        kind: 'Deletion',
        hunkId: 'hunk-1',
        oldLineNumber: 80,
        newLineNumber: null,
        content: 'const oldHunkOne = "a";',
      },
      {
        kind: 'Addition',
        hunkId: 'hunk-1',
        oldLineNumber: null,
        newLineNumber: 80,
        content: 'const newHunkOne = "b";',
      },
    ];

    const summaryDiffBase = makeCommitDiffResponse({
      repoId: 'repo-r1-p1-14',
      repoPath: 'src/large-file.ts',
      displayPath: 'src/large-file.ts',
      commitOid,
      parentOid,
      sourceFingerprint: 'fp-large-commit-v1',
      summaryOnly: true,
      truncatedReasons: ['MaxLines'],
      hunkCount: 2,
      totalLines: 4500,
      totalBytes: 600_000,
      lines: [],
      chunks: [hunk0Slice, hunk1Slice],
    });

    // 1. 纯合并函数验证：单 Hunk 响应绝不抹除其他 Hunk 目录
    const singleHunk0Response = makeCommitDiffResponse({
      ...summaryDiffBase,
      summaryOnly: false,
      hunkCount: 1,
      chunkIndex: 0,
      chunks: [hunk0Slice],
      lines: hunk0Lines,
    });
    const pureMerged = mergeCommitDiffChunkResponse(
      summaryDiffBase,
      singleHunk0Response,
      new Map([['0:0', hunk0Lines]]),
    );
    expect(pureMerged.summaryOnly).toBe(true);
    expect(pureMerged.chunks.map((c) => c.hunkIndex)).toEqual([0, 1]);
    expect(pureMerged.hunkCount).toBe(2);
    expect(pureMerged.lines).toEqual(hunk0Lines);

    // 2. 真实挂载 CommitDetails + DiffViewer + UnifiedDiff 端到端展开 Hunk 0 与 Hunk 1
    let injectBadFingerprintOnNextChunk = false;
    const diffFetcher = async (req: DiffRequest): Promise<DiffResponse> => {
      if (req.hunkIndex === undefined || req.hunkIndex === null) {
        return {
          ...summaryDiffBase,
          requestId: req.requestId,
        };
      }
      if (injectBadFingerprintOnNextChunk) {
        injectBadFingerprintOnNextChunk = false;
        return makeCommitDiffResponse({
          ...summaryDiffBase,
          requestId: req.requestId,
          sourceFingerprint: 'fp-corrupted-other',
          summaryOnly: false,
          hunkCount: 1,
          chunkIndex: req.chunkIndex ?? 0,
          chunks: [hunk1Slice],
          lines: hunk1Lines,
        });
      }
      // 严格复现 reader.rs:9740-9768 单 Hunk 分片响应（chunks 仅包含请求的那 1 个 Hunk）
      if (req.hunkIndex === 0) {
        return makeCommitDiffResponse({
          ...summaryDiffBase,
          requestId: req.requestId,
          summaryOnly: false,
          hunkCount: 1,
          chunkIndex: req.chunkIndex ?? 0,
          chunks: [hunk0Slice],
          lines: hunk0Lines,
        });
      }
      return makeCommitDiffResponse({
        ...summaryDiffBase,
        requestId: req.requestId,
        summaryOnly: false,
        hunkCount: 1,
        chunkIndex: req.chunkIndex ?? 0,
        chunks: [hunk1Slice],
        lines: hunk1Lines,
      });
    };

    const controller = createCommitDetailsController({
      detailFetcher: async (req) =>
        makeCommitDetail({
          repoId: req.repoId,
          requestId: req.requestId,
          commitOid,
          selectedParentOid: parentOid,
          parentOids: [parentOid],
          files: [makeCommitFile('src/large-file.ts', 'Modified')],
        }),
      diffFetcher,
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mountedDetails: Record<string, unknown> | null = null;

    try {
      const ClientCommitDetails = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitDetails.svelte',
        host.renderer,
      );
      mountedDetails = mount(ClientCommitDetails, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          repoId: 'repo-r1-p1-14',
          commitOid,
        },
      });
      flushSync();
      await flushMicrotasks(14);
      flushSync();

      // 初始摘要模式：两个 Hunk 展开按钮均可见
      expect(controller.getState().activeDiff?.chunks.map((c) => c.hunkIndex)).toEqual([0, 1]);
      const expandHunk0Btn = host.findByTestId(root, 'diff-hunk-expand-btn-0');
      const expandHunk1Btn = host.findByTestId(root, 'diff-hunk-expand-btn-1');
      expect(expandHunk0Btn).not.toBeNull();
      expect(expandHunk1Btn).not.toBeNull();

      // 点击展开 Hunk 0：目录必须仍为 [0, 1]，Hunk 0 代码行可见且 Hunk 1 展开按钮仍可点击
      host.dispatchEvent(expandHunk0Btn!, 'click');
      await flushMicrotasks(12);
      flushSync();

      expect(controller.getState().activeDiff?.chunks.map((c) => c.hunkIndex)).toEqual([0, 1]);
      expect(controller.getState().expandedChunks.get('0:0')).toEqual(hunk0Lines);
      expect(controller.getState().expandedChunks.has('1:0')).toBe(false);
      expect(host.getTextContent(root)).toContain('const newHunkZero = 2;');
      expect(host.findByTestId(root, 'diff-hunk-expand-btn-1')).not.toBeNull();

      // 注入错配 sourceFingerprint 的 Hunk 1 响应：必须被拒收且目录/已展开 Hunk 0 完好无损
      injectBadFingerprintOnNextChunk = true;
      await controller.expandChunk(hunk1Slice);
      flushSync();
      expect(controller.getState().lastDroppedDiffReason).toBe('source_fingerprint_mismatch');
      expect(controller.getState().activeDiff?.chunks.map((c) => c.hunkIndex)).toEqual([0, 1]);
      expect(controller.getState().expandedChunks.has('1:0')).toBe(false);

      // 再次点击展开 Hunk 1（合法响应）：双 Hunk 代码行同时展示且目录仍为 [0, 1]
      const expandHunk1BtnAgain = host.findByTestId(root, 'diff-hunk-expand-btn-1');
      expect(expandHunk1BtnAgain).not.toBeNull();
      host.dispatchEvent(expandHunk1BtnAgain!, 'click');
      await flushMicrotasks(12);
      flushSync();

      expect(controller.getState().activeDiff?.chunks.map((c) => c.hunkIndex)).toEqual([0, 1]);
      expect(controller.getState().expandedChunks.get('0:0')).toEqual(hunk0Lines);
      expect(controller.getState().expandedChunks.get('1:0')).toEqual(hunk1Lines);
      const renderedText = host.getTextContent(root);
      expect(renderedText).toContain('const newHunkZero = 2;');
      expect(renderedText).toContain('const newHunkOne = "b";');
    } finally {
      if (mountedDetails !== null) {
        unmount(mountedDetails);
        flushSync();
      }
      controller.dispose();
      restoreGlobals();
    }
  });
});

describe('11B.2 R2 回归：CommitList 统一 listbox 焦点与跨屏连续键盘导航（R1-P2-04）', () => {
  it('由 listbox 容器统一持有 DOM 焦点并维护 aria-activedescendant，行滚出虚拟窗口卸载后焦点绝不丢失', async () => {
    const entries = Array.from({ length: 80 }, (_, idx) =>
      makeCommitSummary(1000 + idx, { subject: `nav commit #${idx}` }),
    );
    const selectedOids: string[] = [];

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mountedList: Record<string, unknown> | null = null;

    try {
      const ClientCommitList = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitList.svelte',
        host.renderer,
      );
      mountedList = mount(ClientCommitList, {
        target: root,
        renderer: host.renderer,
        props: {
          entries,
          rowHeight: 44,
          viewportHeight: 220,
          overscan: 2,
          onSelectCommit: (entry: CommitSummaryEntry) => {
            selectedOids.push(entry.oid);
          },
        },
      });
      flushSync();

      const viewport = host.findByTestId(root, 'commit-list-viewport');
      expect(viewport).not.toBeNull();
      viewport!.clientHeight = 220;
      expect(viewport!.getAttribute('role')).toBe('listbox');
      expect(viewport!.getAttribute('tabindex')).toBe('0');

      // 所有虚拟行均不得设置 tabindex，防止行抢占焦点并在滚出虚拟窗口时丢失焦点
      const initialRows = host.findAllByTestId(root, 'commit-list-row');
      expect(initialRows.length).toBeGreaterThan(0);
      expect(initialRows.length).toBeLessThan(entries.length);
      for (const row of initialRows) {
        expect(row.hasAttribute('tabindex')).toBe(false);
      }

      // 点击第 0 行后，DOM 焦点必须归属到 listbox 容器本身
      host.dispatchEvent(initialRows[0], 'mousedown');
      host.dispatchEvent(initialRows[0], 'click');
      expect(document.activeElement).toBe(viewport);
      expect(viewport!.getAttribute('aria-activedescendant')).toBe(
        `commit-row-${entries[0].oid}`,
      );

      // 连续向下按键跨越多屏（24 次 ArrowDown），模拟真实浏览器 scrollTop 变更后的 scroll 事件
      for (let step = 1; step <= 24; step += 1) {
        const prevScrollTop = viewport!.scrollTop;
        host.dispatchEvent(
          viewport!,
          'keydown',
          { key: 'ArrowDown' },
        );
        if (viewport!.scrollTop !== prevScrollTop) {
          host.dispatchEvent(viewport!, 'scroll');
        }
        expect(document.activeElement).toBe(viewport);
        expect(viewport!.getAttribute('aria-activedescendant')).toBe(
          `commit-row-${entries[step].oid}`,
        );
      }

      // 第 0 行已彻底滚出虚拟窗口并从 DOM 卸载，但 listbox 焦点完好且选中精确落在 entries[24]
      const rowsAfterMultiScreen = host.findAllByTestId(root, 'commit-list-row');
      expect(
        rowsAfterMultiScreen.some((r) => r.getAttribute('data-commit-oid') === entries[0].oid),
      ).toBe(false);
      expect(
        rowsAfterMultiScreen.some((r) => r.getAttribute('data-commit-oid') === entries[24].oid),
      ).toBe(true);
      expect(document.activeElement).toBe(viewport);
      expect(selectedOids[selectedOids.length - 1]).toBe(entries[24].oid);

      // 继续向上导航 4 步，确认双向连续导航稳定不丢焦
      for (let step = 23; step >= 20; step -= 1) {
        const prevScrollTop = viewport!.scrollTop;
        host.dispatchEvent(
          viewport!,
          'keydown',
          { key: 'ArrowUp' },
        );
        if (viewport!.scrollTop !== prevScrollTop) {
          host.dispatchEvent(viewport!, 'scroll');
        }
        expect(document.activeElement).toBe(viewport);
        expect(viewport!.getAttribute('aria-activedescendant')).toBe(
          `commit-row-${entries[step].oid}`,
        );
      }
      expect(selectedOids[selectedOids.length - 1]).toBe(entries[20].oid);
    } finally {
      if (mountedList !== null) {
        unmount(mountedList);
        flushSync();
      }
      restoreGlobals();
    }
  });
});
