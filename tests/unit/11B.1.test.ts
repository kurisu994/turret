import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { render } from 'svelte/server';
import type * as SvelteStoreNamespace from 'svelte/store';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type CommandError,
  type RepoSnapshot,
} from '$lib/ipc';
import type {
  BookmarkEntry,
  BookmarkFolder,
  BookmarkMutationRequest,
  BookmarkRepoSummary,
  BookmarkStoreSnapshot,
  InitRepoRequest,
  InitRepoResponse,
  ListRefsRequest,
  RecentRepoEntry,
  RefTreeSnapshot,
  WindowFocusRequest,
  WindowFocusResponse,
} from '$lib/ipc_m11';
import Bookmarks from '../../src/components/bookmarks/Bookmarks.svelte';
import * as BookmarksModule from '../../src/components/bookmarks/Bookmarks.svelte';
import OpenQuickly from '../../src/components/bookmarks/OpenQuickly.svelte';
import * as OpenQuicklyModule from '../../src/components/bookmarks/OpenQuickly.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  mount,
  unmount,
} from '../ui/a-shared';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

const svelteStoreClientUrl = pathToFileURL(
  fs.realpathSync(
    path.resolve(REPO_ROOT, 'node_modules/svelte/src/store/index-client.js'),
  ),
).href;
const { fromStore, writable }: typeof SvelteStoreNamespace = await import(
  svelteStoreClientUrl
);

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason?: unknown) => void;
}

/** 创建可手工精确控序的 Deferred 句柄，用于确定性复现异步竞态 */
function createDeferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/**
 * 以兼容 tsc --noEmit 与 svelte-check 的方式读取 .svelte 组件 <script module> 导出值
 */
function readModuleExport<T>(mod: object, exportName: string): T {
  if (!(exportName in mod)) {
    throw new Error(`Expected module export "${exportName}" to exist`);
  }
  const candidate: unknown = Reflect.get(mod, exportName);
  const widened: unknown = candidate;
  return widened as T;
}

/** 将测试桩返回值转为泛型调用结果，避免使用被静态门禁禁止的双重强转 */
function castIpcMockResult<T>(value: unknown): T {
  return value as T;
}

// ── 与 Bookmarks.svelte <script module> 对齐的测试契约类型 ──
interface BookmarksCloneRequest {
  folderId: string | null;
  suggestedTargetPath: string | null;
}

interface BookmarksOpenRepoResult {
  ok: boolean;
  response: WindowFocusResponse | null;
  focusedExistingWindow: boolean;
  openedNewWindow: boolean;
  reservedConcurrent: boolean;
  initializedDefaultBranch?: string | null;
  initBookmarkError?: CommandError | null;
  error: CommandError | null;
}

interface BookmarksInitRepoCallbackMeta {
  bookmarkAdded: boolean;
  bookmarkError: CommandError | null;
}

interface BookmarksInitRepoInput {
  targetPath: string;
  defaultBranch?: string | null;
  bookmarkName?: string | null;
  folderId?: string | null;
  addToBookmarks?: boolean;
  openAfterInit?: boolean;
}

interface BookmarksInitRepoResult {
  ok: boolean;
  initResponse: InitRepoResponse | null;
  bookmarkAdded: boolean;
  bookmarkError?: CommandError | null;
  openResult: BookmarksOpenRepoResult | null;
  openError?: CommandError | null;
  partialSuccess?: boolean;
  snapshot: BookmarkStoreSnapshot | null;
  error: CommandError | null;
}

interface BookmarksActionResult<T = BookmarkStoreSnapshot> {
  ok: boolean;
  data: T | null;
  error: CommandError | null;
  stale?: boolean;
}

interface BookmarkFolderTreeGroup {
  folder: BookmarkFolder;
  depth: number;
  collapsed: boolean;
  bookmarks: BookmarkEntry[];
  totalBookmarkCount: number;
}

interface BookmarksGroupedView {
  ungrouped: BookmarkEntry[];
  folders: BookmarkFolderTreeGroup[];
}

interface BookmarksRefreshSummaryOptions {
  bookmarkIds?: readonly string[];
  preferListRefs?: boolean;
}

interface BookmarksControllerState {
  snapshot: BookmarkStoreSnapshot;
  loaded: boolean;
  loading: boolean;
  refreshingSummaries: boolean;
  mutating: boolean;
  openingPath: string | null;
  initializing: boolean;
  collapsedFolderIds: readonly string[];
  lastError: CommandError | null;
  lastNotice: string | null;
  lastNoticeCategory?: 'general' | 'repo_open' | 'repo_init' | null;
  lastFocusedResult: BookmarksOpenRepoResult | null;
  knownOpenRepoIds: readonly string[];
  knownOpenPaths: readonly string[];
  knownWindowsByRepoId: Readonly<Record<string, string>>;
  disposed: boolean;
}

interface BookmarksControllerOptions {
  initialSnapshot?: BookmarkStoreSnapshot | null;
  initialCollapsedFolderIds?: readonly string[];
  openRepoIds?: readonly string[] | ReadonlySet<string>;
  openRepoPaths?: readonly string[] | ReadonlySet<string>;
  openWindowsByRepoId?: Readonly<Record<string, string>>;
  preferredWindowLabel?: string | null;
  platform?: 'macos' | 'windows' | 'linux';
  now?: () => number;
  listBookmarks?: () => Promise<BookmarkStoreSnapshot>;
  mutateBookmarks?: (
    request: BookmarkMutationRequest,
  ) => Promise<BookmarkStoreSnapshot>;
  focusOrOpenRepo?: (
    request: WindowFocusRequest,
  ) => Promise<WindowFocusResponse>;
  initRepo?: (request: InitRepoRequest) => Promise<InitRepoResponse>;
  listRefs?: (request: ListRefsRequest) => Promise<RefTreeSnapshot>;
  onSnapshotChange?: (snapshot: BookmarkStoreSnapshot) => void;
  onRepoOpened?: (result: BookmarksOpenRepoResult) => void;
  onRepoInitialized?: (
    response: InitRepoResponse,
    meta?: BookmarksInitRepoCallbackMeta,
  ) => void;
  onRequestClone?: (request: BookmarksCloneRequest) => void;
}

interface BookmarksController {
  getState(): BookmarksControllerState;
  subscribe(listener: (state: BookmarksControllerState) => void): () => void;
  setExternalSnapshot(snapshot: BookmarkStoreSnapshot): void;
  setOpenWindowInfo(info: {
    activeRepoId?: string | null;
    activeWorktreePath?: string | null;
    openRepoIds?: readonly string[] | ReadonlySet<string>;
    openRepoPaths?: readonly string[] | ReadonlySet<string>;
    openWindowsByRepoId?: Readonly<Record<string, string>>;
  }): void;
  isFolderCollapsed(folderId: string): boolean;
  toggleFolderCollapsed(folderId: string): boolean;
  setFolderCollapsed(folderId: string, collapsed: boolean): void;
  refreshBookmarks(): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  refreshSummaries(
    options?: BookmarksRefreshSummaryOptions,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  createFolder(
    name: string,
    parentId?: string | null,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  renameFolder(
    folderId: string,
    name: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  removeFolder(
    folderId: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  addBookmark(input: {
    name?: string;
    worktreePath: string;
    folderId?: string | null;
  }): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  updateBookmark(input: {
    bookmarkId: string;
    name: string;
    folderId: string | null;
  }): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  removeBookmark(
    bookmarkId: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  pinBookmark(
    bookmarkId: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  openRepo(
    path: string,
    preferredWindowLabel?: string | null,
  ): Promise<BookmarksOpenRepoResult>;
  initRepo(input: BookmarksInitRepoInput): Promise<BookmarksInitRepoResult>;
  requestClone(request?: Partial<BookmarksCloneRequest>): void;
  clearFeedback(): void;
  dispose(): void;
}

// ── 与 OpenQuickly.svelte <script module> 对齐的测试契约类型 ──
type OpenQuicklyCandidateKind = 'bookmark' | 'recent' | 'direct_path';
type OpenQuicklyMatchField = 'name' | 'path' | 'branch' | 'direct';

interface OpenQuicklyCandidate {
  id: string;
  kind: OpenQuicklyCandidateKind;
  title: string;
  worktreePath: string;
  canonicalGitDirPath: string | null;
  repoId: string | null;
  branchLabel: string | null;
  folderName: string | null;
  dirty: boolean;
  ahead: number;
  behind: number;
  diverged: boolean;
  isOpen: boolean;
  openWindowLabel: string | null;
  lastOpenedAtMs: number | null;
  score: number;
  matchedFields: readonly OpenQuicklyMatchField[];
}

interface OpenQuicklyOpenResult {
  ok: boolean;
  candidate: OpenQuicklyCandidate;
  response: WindowFocusResponse | null;
  focusedExistingWindow: boolean;
  openedNewWindow: boolean;
  reservedConcurrent: boolean;
  error: CommandError | null;
}

interface OpenQuicklyKeyEventLike {
  key: string;
  code?: string;
  metaKey?: boolean;
  ctrlKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
  repeat?: boolean;
  defaultPrevented?: boolean;
}

type OpenQuicklyKeyAction =
  | { type: 'move'; nextIndex: number }
  | { type: 'confirm'; candidate: OpenQuicklyCandidate | null }
  | { type: 'close' }
  | { type: 'none' };

interface OpenQuicklySearchInput {
  query: string;
  bookmarks: readonly BookmarkEntry[];
  recents: readonly RecentRepoEntry[];
  folders?: readonly BookmarkFolder[];
  activeRepoId?: string | null;
  activeWorktreePath?: string | null;
  openRepoIds?: readonly string[] | ReadonlySet<string>;
  openRepoPaths?: readonly string[] | ReadonlySet<string>;
  openWindowsByRepoId?: Readonly<Record<string, string>>;
  platform?: 'macos' | 'windows' | 'linux';
}

// 读取 Bookmarks.svelte 与 OpenQuickly.svelte 模块导出
const groupBookmarksByFolder = readModuleExport<
  (
    snapshot: BookmarkStoreSnapshot,
    collapsedFolderIds?: ReadonlySet<string> | readonly string[],
  ) => BookmarksGroupedView
>(BookmarksModule, 'groupBookmarksByFolder');

const buildBookmarkSummaryFromRefTree = readModuleExport<
  (refTree: RefTreeSnapshot) => BookmarkRepoSummary
>(BookmarksModule, 'buildBookmarkSummaryFromRefTree');

const buildPinnedBookmarkOrder = readModuleExport<
  (bookmarks: readonly BookmarkEntry[], bookmarkId: string) => string[] | null
>(BookmarksModule, 'buildPinnedBookmarkOrder');

const formatHeadRefLabel = readModuleExport<
  (headRef: string | null) => string
>(BookmarksModule, 'formatHeadRefLabel');

const formatLastFetchTime = readModuleExport<
  (timestampMs: number | null, nowMs?: number) => string
>(BookmarksModule, 'formatLastFetchTime');

const isRepoMarkedOpen = readModuleExport<
  (
    target: {
      repoId?: string | null;
      worktreePath?: string | null;
      canonicalGitDirPath?: string | null;
    },
    openState: {
      activeRepoId?: string | null;
      activeWorktreePath?: string | null;
      openRepoIds?: readonly string[] | ReadonlySet<string>;
      openRepoPaths?: readonly string[] | ReadonlySet<string>;
      openWindowsByRepoId?: Readonly<Record<string, string>>;
    },
    platform?: 'macos' | 'windows' | 'linux',
  ) => { isOpen: boolean; windowLabel: string | null }
>(BookmarksModule, 'isRepoMarkedOpen');

const createBookmarksController = readModuleExport<
  (options?: BookmarksControllerOptions) => BookmarksController
>(BookmarksModule, 'createBookmarksController');

const computeFuzzyMatchScore = readModuleExport<
  (query: string, target: string) => number
>(OpenQuicklyModule, 'computeFuzzyMatchScore');

const normalizeOpenQuicklyPathKey = readModuleExport<
  (rawPath: string, platform?: 'macos' | 'windows' | 'linux') => string
>(OpenQuicklyModule, 'normalizeOpenQuicklyPathKey');

const isExplicitDirectRepoPath = readModuleExport<
  (rawQuery: string, platform?: 'macos' | 'windows' | 'linux') => boolean
>(OpenQuicklyModule, 'isExplicitDirectRepoPath');

const isLikelyDirectRepoPath = readModuleExport<
  (rawQuery: string, platform?: 'macos' | 'windows' | 'linux') => boolean
>(OpenQuicklyModule, 'isLikelyDirectRepoPath');

const isOpenQuicklyShortcut = readModuleExport<
  (
    event: OpenQuicklyKeyEventLike,
    options?: {
      platform?: 'macos' | 'windows' | 'linux';
      allowWindowsCtrlO?: boolean;
    },
  ) => boolean
>(OpenQuicklyModule, 'isOpenQuicklyShortcut');

const wrapCandidateIndex = readModuleExport<
  (currentIndex: number, delta: number, count: number) => number
>(OpenQuicklyModule, 'wrapCandidateIndex');

const resolveOpenQuicklyKeyAction = readModuleExport<
  (
    candidates: readonly OpenQuicklyCandidate[],
    activeIndex: number,
    event: OpenQuicklyKeyEventLike,
  ) => OpenQuicklyKeyAction
>(OpenQuicklyModule, 'resolveOpenQuicklyKeyAction');

const captureRestoreFocusTarget = readModuleExport<
  (element: unknown) => { focus(): void } | null
>(OpenQuicklyModule, 'captureRestoreFocusTarget');

const buildOpenQuicklyCandidates = readModuleExport<
  (input: OpenQuicklySearchInput) => OpenQuicklyCandidate[]
>(OpenQuicklyModule, 'buildOpenQuicklyCandidates');

const executeOpenQuicklyCandidate = readModuleExport<
  (
    candidate: OpenQuicklyCandidate,
    options?: {
      focusOrOpenRepo?: (
        request: WindowFocusRequest,
      ) => Promise<WindowFocusResponse>;
      preferredWindowLabel?: string | null;
      now?: () => number;
    },
  ) => Promise<OpenQuicklyOpenResult>
>(OpenQuicklyModule, 'executeOpenQuicklyCandidate');

// ── 内存隔离夹具（绝不读写真实用户应用数据目录或 ~/.gitconfig） ──

function makeRepoSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: 'repo-alpha',
    worktreePath: '/tmp/turret-isolated/alpha',
    gitDirPath: '/tmp/turret-isolated/alpha/.git',
    stateVersion: 1,
    indexVersion: 1,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: '1111111111111111111111111111111111111111',
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [],
    allowedActions: {
      hasStagedChanges: false,
      canCommit: false,
      canStage: false,
      canUnstage: false,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    },
    ...overrides,
  };
}

function makeSampleBookmarkSnapshot(): BookmarkStoreSnapshot {
  return {
    schemaVersion: 1,
    folders: [
      { id: 'folder-work', name: 'Work Projects', parentId: null, sortOrder: 0 },
      {
        id: 'folder-work-ui',
        name: 'Frontend Apps',
        parentId: 'folder-work',
        sortOrder: 1,
      },
      { id: 'folder-oss', name: 'Open Source', parentId: null, sortOrder: 2 },
    ],
    bookmarks: [
      {
        id: 'bm-alpha',
        name: 'Turret Core',
        worktreePath: '/tmp/turret-isolated/alpha',
        canonicalGitDirPath: '/tmp/turret-isolated/alpha/.git',
        folderId: 'folder-work',
        sortOrder: 0,
        addedAtMs: 1_730_000_000_000,
        summary: {
          repoId: 'repo-alpha',
          headRef: 'refs/heads/feature/bookmarks',
          ahead: 2,
          behind: 1,
          diverged: true,
          dirty: true,
          lastFetchTimestampMs: 1_730_000_050_000,
        },
      },
      {
        id: 'bm-beta',
        name: 'Design Tokens',
        worktreePath: '/tmp/turret-isolated/beta',
        canonicalGitDirPath: '/tmp/turret-isolated/beta/.git',
        folderId: 'folder-work-ui',
        sortOrder: 1,
        addedAtMs: 1_730_000_010_000,
        summary: {
          repoId: 'repo-beta',
          headRef: 'refs/heads/main',
          ahead: 0,
          behind: 0,
          diverged: false,
          dirty: false,
          lastFetchTimestampMs: null,
        },
      },
      {
        id: 'bm-missing',
        name: 'Archived Sandbox',
        worktreePath: '/tmp/turret-isolated/missing-repo',
        canonicalGitDirPath: '/tmp/turret-isolated/missing-repo/.git',
        folderId: null,
        sortOrder: 2,
        addedAtMs: 1_730_000_020_000,
        summary: null,
      },
    ],
    recents: [
      {
        worktreePath: '/tmp/turret-isolated/alpha',
        canonicalGitDirPath: '/tmp/turret-isolated/alpha/.git',
        displayName: 'alpha',
        lastOpenedAtMs: 1_730_000_200_000,
      },
      {
        worktreePath: '/tmp/turret-isolated/gamma-recent',
        canonicalGitDirPath: '/tmp/turret-isolated/gamma-recent/.git',
        displayName: 'Gamma Service',
        lastOpenedAtMs: 1_730_000_180_000,
      },
    ],
  };
}

/** 构造内存书签存储替身，按冻结 BookmarkMutationRequest 契约执行变更 */
function createInMemoryBookmarkBackend(
  initial: BookmarkStoreSnapshot = makeSampleBookmarkSnapshot(),
) {
  let store: BookmarkStoreSnapshot = structuredClone(initial);
  let folderSeq = 100;
  let bookmarkSeq = 100;

  function applyMutation(request: BookmarkMutationRequest): BookmarkStoreSnapshot {
    switch (request.kind) {
      case 'createFolder': {
        folderSeq += 1;
        store.folders.push({
          id: `folder-mem-${folderSeq}`,
          name: request.name,
          parentId: request.parentId,
          sortOrder: store.folders.length,
        });
        break;
      }
      case 'renameFolder': {
        const target = store.folders.find((f) => f.id === request.folderId);
        if (!target) {
          throw {
            code: 'InvalidInput',
            message: `Folder not found: ${request.folderId}`,
            retryable: false,
            details: null,
          } satisfies CommandError;
        }
        target.name = request.name;
        break;
      }
      case 'removeFolder': {
        const idx = store.folders.findIndex((f) => f.id === request.folderId);
        if (idx !== -1) {
          const removed = store.folders.splice(idx, 1)[0];
          for (const child of store.folders) {
            if (child.parentId === removed.id) {
              child.parentId = removed.parentId;
            }
          }
          for (const bm of store.bookmarks) {
            if (bm.folderId === removed.id) {
              bm.folderId = removed.parentId;
            }
          }
        }
        break;
      }
      case 'addBookmark': {
        bookmarkSeq += 1;
        store.bookmarks.push({
          id: `bm-mem-${bookmarkSeq}`,
          name: request.name,
          worktreePath: request.worktreePath,
          canonicalGitDirPath: `${request.worktreePath}/.git`,
          folderId: request.folderId,
          sortOrder: store.bookmarks.length,
          addedAtMs: 1_730_000_999_000 + bookmarkSeq,
          summary: {
            repoId: `repo-mem-${bookmarkSeq}`,
            headRef: 'refs/heads/main',
            ahead: 0,
            behind: 0,
            diverged: false,
            dirty: false,
            lastFetchTimestampMs: null,
          },
        });
        break;
      }
      case 'updateBookmark': {
        const target = store.bookmarks.find((b) => b.id === request.bookmarkId);
        if (!target) {
          throw {
            code: 'InvalidInput',
            message: `Bookmark not found: ${request.bookmarkId}`,
            retryable: false,
            details: null,
          } satisfies CommandError;
        }
        target.name = request.name;
        target.folderId = request.folderId;
        break;
      }
      case 'removeBookmark': {
        store.bookmarks = store.bookmarks.filter(
          (b) => b.id !== request.bookmarkId,
        );
        break;
      }
      case 'reorder': {
        if (request.bookmarkIds.length > 0) {
          const orderMap = new Map<string, number>();
          request.bookmarkIds.forEach((id, i) => orderMap.set(id, i));
          store.bookmarks.sort(
            (a, b) =>
              (orderMap.get(a.id) ?? Number.MAX_SAFE_INTEGER) -
              (orderMap.get(b.id) ?? Number.MAX_SAFE_INTEGER),
          );
          store.bookmarks.forEach((b, i) => {
            b.sortOrder = i;
          });
        }
        if (request.folderIds.length > 0) {
          const fMap = new Map<string, number>();
          request.folderIds.forEach((id, i) => fMap.set(id, i));
          store.folders.sort(
            (a, b) =>
              (fMap.get(a.id) ?? Number.MAX_SAFE_INTEGER) -
              (fMap.get(b.id) ?? Number.MAX_SAFE_INTEGER),
          );
          store.folders.forEach((f, i) => {
            f.sortOrder = i;
          });
        }
        break;
      }
    }
    return structuredClone(store);
  }

  return {
    getSnapshot: (): BookmarkStoreSnapshot => structuredClone(store),
    setSnapshot: (next: BookmarkStoreSnapshot) => {
      store = structuredClone(next);
    },
    listBookmarks: async (): Promise<BookmarkStoreSnapshot> =>
      structuredClone(store),
    mutateBookmarks: async (
      req: BookmarkMutationRequest,
    ): Promise<BookmarkStoreSnapshot> => applyMutation(req),
  };
}

afterEach(() => {
  setIpcTransportAdapter(null);
});

describe('11B.1 Bookmarks 文件夹分组、CRUD、置顶与 SSR 渲染（b01 / b02）', () => {
  it('按文件夹层级与 sortOrder 正确组织分组，支持折叠并防御父目录环路与悬空引用', () => {
    const sample = makeSampleBookmarkSnapshot();
    const expanded = groupBookmarksByFolder(sample, []);

    expect(expanded.folders.map((g) => `${g.depth}:${g.folder.id}`)).toEqual([
      '0:folder-work',
      '1:folder-work-ui',
      '0:folder-oss',
    ]);
    expect(expanded.folders[0]?.totalBookmarkCount).toBe(2);
    expect(expanded.folders[0]?.bookmarks.map((b) => b.id)).toEqual(['bm-alpha']);
    expect(expanded.folders[1]?.bookmarks.map((b) => b.id)).toEqual(['bm-beta']);
    expect(expanded.ungrouped.map((b) => b.id)).toEqual(['bm-missing']);

    // 折叠父文件夹后自动隐藏其子文件夹层级
    const collapsed = groupBookmarksByFolder(sample, ['folder-work']);
    expect(collapsed.folders.map((g) => g.folder.id)).toEqual([
      'folder-work',
      'folder-oss',
    ]);
    expect(collapsed.folders[0]?.collapsed).toBe(true);

    // 环路文件夹与悬空 folderId 绝不无限递归且不丢失书签
    const cyclicSnapshot: BookmarkStoreSnapshot = {
      schemaVersion: 1,
      folders: [
        { id: 'f-a', name: 'A', parentId: 'f-b', sortOrder: 0 },
        { id: 'f-b', name: 'B', parentId: 'f-a', sortOrder: 1 },
      ],
      bookmarks: [
        {
          id: 'bm-orphan',
          name: 'Orphan',
          worktreePath: '/tmp/turret-isolated/orphan',
          canonicalGitDirPath: '/tmp/turret-isolated/orphan/.git',
          folderId: 'nonexistent-folder',
          sortOrder: 0,
          addedAtMs: 1_730_000_000_000,
          summary: null,
        },
      ],
      recents: [],
    };
    const safeGrouped = groupBookmarksByFolder(cyclicSnapshot);
    expect(safeGrouped.folders.map((g) => g.folder.id)).toEqual(['f-a', 'f-b']);
    expect(safeGrouped.ungrouped.map((b) => b.id)).toEqual(['bm-orphan']);
  });

  it('通过控制器完成文件夹增删改、书签重命名/移动/移除与置顶排序（reorder）', async () => {
    const backend = createInMemoryBookmarkBackend();
    const ctrl = createBookmarksController({
      initialSnapshot: backend.getSnapshot(),
      listBookmarks: backend.listBookmarks,
      mutateBookmarks: backend.mutateBookmarks,
    });

    // 折叠与展开文件夹
    expect(ctrl.isFolderCollapsed('folder-work')).toBe(false);
    expect(ctrl.toggleFolderCollapsed('folder-work')).toBe(true);
    expect(ctrl.isFolderCollapsed('folder-work')).toBe(true);
    ctrl.setFolderCollapsed('folder-work', false);
    expect(ctrl.isFolderCollapsed('folder-work')).toBe(false);

    // 创建、重命名与删除文件夹
    const created = await ctrl.createFolder('Experiments', null);
    expect(created.ok).toBe(true);
    const createdFolder = ctrl
      .getState()
      .snapshot.folders.find((f) => f.name === 'Experiments');
    expect(createdFolder).toBeDefined();

    const renamed = await ctrl.renameFolder(
      createdFolder?.id ?? '',
      'Lab Projects',
    );
    expect(renamed.ok).toBe(true);
    expect(
      ctrl
        .getState()
        .snapshot.folders.some(
          (f) => f.id === createdFolder?.id && f.name === 'Lab Projects',
        ),
    ).toBe(true);

    // 移动并重命名书签到新建文件夹
    const moved = await ctrl.updateBookmark({
      bookmarkId: 'bm-beta',
      name: 'Design System Core',
      folderId: createdFolder?.id ?? null,
    });
    expect(moved.ok).toBe(true);
    const updatedBeta = ctrl
      .getState()
      .snapshot.bookmarks.find((b) => b.id === 'bm-beta');
    expect(updatedBeta?.name).toBe('Design System Core');
    expect(updatedBeta?.folderId).toBe(createdFolder?.id);

    // 置顶 bm-missing 到首位，同时保留其余书签相对顺序
    expect(
      buildPinnedBookmarkOrder(ctrl.getState().snapshot.bookmarks, 'bm-missing'),
    ).toEqual(['bm-missing', 'bm-alpha', 'bm-beta']);
    const pinned = await ctrl.pinBookmark('bm-missing');
    expect(pinned.ok).toBe(true);
    expect(ctrl.getState().snapshot.bookmarks.map((b) => b.id)).toEqual([
      'bm-missing',
      'bm-alpha',
      'bm-beta',
    ]);

    // 删除文件夹后其下书签回归未分组（parentId=null）
    const removedFolder = await ctrl.removeFolder(createdFolder?.id ?? '');
    expect(removedFolder.ok).toBe(true);
    expect(
      ctrl
        .getState()
        .snapshot.bookmarks.find((b) => b.id === 'bm-beta')?.folderId,
    ).toBeNull();

    // 移除书签
    const removedBm = await ctrl.removeBookmark('bm-missing');
    expect(removedBm.ok).toBe(true);
    expect(ctrl.getState().snapshot.bookmarks.map((b) => b.id)).toEqual([
      'bm-alpha',
      'bm-beta',
    ]);

    ctrl.dispose();
  });

  it('使用 svelte/server render 验证 Bookmarks.svelte 展示分组、摘要徽标、最近仓库、操作入口与样式 Token 纪律', () => {
    const snapshot = makeSampleBookmarkSnapshot();
    const { body } = render(Bookmarks, {
      props: {
        snapshot,
        autoLoad: false,
        openRepoIds: ['repo-alpha'],
        openWindowsByRepoId: { 'repo-alpha': 'repo-window-1' },
        initialCollapsedFolderIds: ['folder-oss'],
      },
    });

    // 工具栏入口（添加已有仓库 / Init 新仓库 / Clone 仓库 / 新建文件夹 / 刷新差值）
    expect(body).toContain('data-testid="bookmarks-toggle-add-btn"');
    expect(body).toContain('data-testid="bookmarks-toggle-init-btn"');
    expect(body).toContain('data-testid="bookmarks-clone-btn"');
    expect(body).toContain('data-testid="bookmarks-toggle-folder-btn"');
    expect(body).toContain('data-testid="bookmarks-refresh-btn"');

    // 文件夹分组与折叠状态
    expect(body).toContain('data-testid="bookmark-folder-folder-work"');
    expect(body).toContain('data-testid="bookmark-folder-folder-work-ui"');
    expect(body).toContain('data-testid="bookmark-folder-folder-oss"');
    expect(body).toContain('Work Projects');
    expect(body).toContain('Frontend Apps');
    expect(body).toContain('data-collapsed="true"');

    // 书签摘要：分支、ahead/behind、分叉、脏标记、已打开窗口聚焦徽标与不可访问提示
    expect(body).toContain('Turret Core');
    expect(body).toContain('feature/bookmarks');
    expect(body).toContain('↑2');
    expect(body).toContain('↓1');
    expect(body).toContain('分叉');
    expect(body).toContain('未提交变更');
    expect(body).toContain('已打开 · 聚焦窗口');
    expect(body).toContain('data-testid="bookmark-open-badge-bm-alpha"');
    expect(body).toContain('data-testid="bookmark-unavailable-bm-missing"');
    expect(body).toContain('仓库不可访问');
    expect(body).toContain('尚未 Fetch');

    // 最近仓库区：未入书签的 Gamma Service 呈现「加入书签」按钮，已入书签的 alpha 不重复展示
    expect(body).toContain('data-testid="bookmarks-recents-section"');
    expect(body).toContain('Gamma Service');
    expect(body).toContain('data-testid="recent-add-bookmark-1"');
    expect(body).not.toContain('data-testid="recent-add-bookmark-0"');

    // 样式 Token 与静态规范门禁自查（零硬编码 px/em、零越层导入、零非法断言与调试日志）
    for (const relPath of [
      'src/components/bookmarks/Bookmarks.svelte',
      'src/components/bookmarks/OpenQuickly.svelte',
    ]) {
      const source = fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');
      expect(source).not.toMatch(/@tauri-apps\/api/);
      expect(source).not.toMatch(/\bas\s+unknown\s+as\b/);
      expect(source).not.toMatch(/\bconsole\.(?:log|debug)\s*\(/);
      expect(source).not.toMatch(/@ts-(?:ignore|nocheck)\b/);

      const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(source);
      expect(styleMatch).not.toBeNull();
      const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
      expect(styleBody).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em)\b/);
    }
  });
});

describe('11B.1 添加已有仓库、Init 新仓库、Clone 入口与失败绝不写假书签（b01）', () => {
  it('添加已有仓库失败（非 Git 目录或磁盘错误）时绝不写入假书签且保留原状态', async () => {
    const backend = createInMemoryBookmarkBackend();
    const initialCount = backend.getSnapshot().bookmarks.length;
    const mutateSpy = vi.fn(async () => {
      const err: CommandError = {
        code: 'InvalidInput',
        message: 'Path is not a valid Git repository: /tmp/turret-isolated/not-a-repo',
        retryable: false,
        details: null,
      };
      throw err;
    });

    const ctrl = createBookmarksController({
      initialSnapshot: backend.getSnapshot(),
      mutateBookmarks: mutateSpy,
    });

    // 空路径与控制字符路径前置拦截，不发 IPC
    const emptyRes = await ctrl.addBookmark({ worktreePath: '   ' });
    expect(emptyRes.ok).toBe(false);
    expect(emptyRes.error?.code).toBe('InvalidInput');
    expect(mutateSpy).not.toHaveBeenCalled();

    const ctrlCharRes = await ctrl.addBookmark({
      worktreePath: '/tmp/turret-isolated/bad\npath',
    });
    expect(ctrlCharRes.ok).toBe(false);
    expect(mutateSpy).not.toHaveBeenCalled();

    // 后端拒绝非 Git 目录后绝不写入假书签
    const failRes = await ctrl.addBookmark({
      worktreePath: '/tmp/turret-isolated/not-a-repo',
      name: 'Fake Repo',
    });
    expect(failRes.ok).toBe(false);
    expect(failRes.error?.code).toBe('InvalidInput');
    expect(ctrl.getState().snapshot.bookmarks).toHaveLength(initialCount);
    expect(
      ctrl.getState().snapshot.bookmarks.some((b) => b.name === 'Fake Repo'),
    ).toBe(false);
    expect(ctrl.getState().lastError?.code).toBe('InvalidInput');

    ctrl.dispose();
  });

  it('Init 新仓库成功后可自动登记书签并打开窗口；Init 失败时绝不调用 bookmarksMutate 或写入假书签', async () => {
    const backend = createInMemoryBookmarkBackend();
    const mutateSpy = vi.fn(backend.mutateBookmarks);
    const focusSpy = vi.fn(
      async (req: WindowFocusRequest): Promise<WindowFocusResponse> => ({
        outcome: 'OpenedNew',
        windowLabel: 'repo-window-new',
        repoId: 'repo-inited-1',
        canonicalWorktreePath: req.path,
        canonicalGitDirPath: `${req.path}/.git`,
        snapshot: makeRepoSnapshot({
          repoId: 'repo-inited-1',
          worktreePath: req.path,
          gitDirPath: `${req.path}/.git`,
          headKind: 'Unborn',
          headOid: null,
        }),
      }),
    );

    // 1. 模拟 repoInit 失败：严禁写入假书签或尝试打开窗口
    const failingInitSpy = vi.fn(async () => {
      const err: CommandError = {
        code: 'RepoConflict',
        message: 'Target directory already contains a Git repository',
        retryable: false,
        details: null,
      };
      throw err;
    });

    const failCtrl = createBookmarksController({
      initialSnapshot: backend.getSnapshot(),
      mutateBookmarks: mutateSpy,
      focusOrOpenRepo: focusSpy,
      initRepo: failingInitSpy,
    });

    const beforeIds = failCtrl.getState().snapshot.bookmarks.map((b) => b.id);
    const failedInit = await failCtrl.initRepo({
      targetPath: '/tmp/turret-isolated/existing-dir',
      defaultBranch: 'main',
      addToBookmarks: true,
      openAfterInit: true,
    });
    expect(failedInit.ok).toBe(false);
    expect(failedInit.bookmarkAdded).toBe(false);
    expect(failedInit.openResult).toBeNull();
    expect(mutateSpy).not.toHaveBeenCalled();
    expect(focusSpy).not.toHaveBeenCalled();
    expect(failCtrl.getState().snapshot.bookmarks.map((b) => b.id)).toEqual(
      beforeIds,
    );

    // 非法分支名（以 '-' 开头）在发 IPC 前即被 validateInitRepoRequest 拦截
    const invalidBranchInit = await failCtrl.initRepo({
      targetPath: '/tmp/turret-isolated/new-repo',
      defaultBranch: '--evil-flag',
    });
    expect(invalidBranchInit.ok).toBe(false);
    expect(invalidBranchInit.error?.code).toBe('InvalidInput');
    expect(failingInitSpy).toHaveBeenCalledTimes(1);
    failCtrl.dispose();

    // 2. 模拟 repoInit 成功并登记书签 + 打开新窗口
    const initResponse: InitRepoResponse = {
      repoId: 'repo-inited-1',
      worktreePath: '/tmp/turret-isolated/brand-new',
      gitDirPath: '/tmp/turret-isolated/brand-new/.git',
      defaultBranch: 'main',
      snapshot: makeRepoSnapshot({
        repoId: 'repo-inited-1',
        worktreePath: '/tmp/turret-isolated/brand-new',
        gitDirPath: '/tmp/turret-isolated/brand-new/.git',
        headKind: 'Unborn',
        headOid: null,
      }),
    };
    const onInitialized = vi.fn();
    const onOpened = vi.fn();
    const okCtrl = createBookmarksController({
      initialSnapshot: backend.getSnapshot(),
      mutateBookmarks: mutateSpy,
      focusOrOpenRepo: focusSpy,
      initRepo: async () => initResponse,
      onRepoInitialized: onInitialized,
      onRepoOpened: onOpened,
    });

    const okInit = await okCtrl.initRepo({
      targetPath: '/tmp/turret-isolated/brand-new',
      defaultBranch: 'main',
      folderId: 'folder-work',
      addToBookmarks: true,
      openAfterInit: true,
    });
    expect(okInit.ok).toBe(true);
    expect(okInit.bookmarkAdded).toBe(true);
    expect(okInit.openResult?.openedNewWindow).toBe(true);
    expect(onInitialized).toHaveBeenCalledWith(initResponse);
    expect(onOpened).toHaveBeenCalledTimes(1);
    expect(
      okCtrl
        .getState()
        .snapshot.bookmarks.some(
          (b) =>
            b.worktreePath === '/tmp/turret-isolated/brand-new' &&
            b.name === 'brand-new' &&
            b.folderId === 'folder-work',
        ),
    ).toBe(true);

    okCtrl.dispose();
  });

  it('Clone 仓库入口仅触发 onRequestClone 回调预留 11D.1 接点，绝不提前写入假书签', () => {
    const backend = createInMemoryBookmarkBackend();
    const cloneRequests: BookmarksCloneRequest[] = [];
    const ctrl = createBookmarksController({
      initialSnapshot: backend.getSnapshot(),
      onRequestClone: (req) => cloneRequests.push(req),
    });

    const countBefore = ctrl.getState().snapshot.bookmarks.length;
    ctrl.requestClone({
      folderId: 'folder-oss',
      suggestedTargetPath: '/tmp/turret-isolated/clones',
    });

    expect(cloneRequests).toEqual([
      {
        folderId: 'folder-oss',
        suggestedTargetPath: '/tmp/turret-isolated/clones',
      },
    ]);
    expect(ctrl.getState().snapshot.bookmarks).toHaveLength(countBefore);
    ctrl.dispose();
  });
});

describe('11B.1 书签差值刷新、迟到响应拦截与单仓聚焦防重（b01 / b02）', () => {
  it('支持全量 refreshBookmarks 与按需 refreshSummaries（经 repoListRefs 更新 ahead/behind/dirty/lastFetchTimestampMs），且丢弃迟到旧刷新', async () => {
    const backend = createInMemoryBookmarkBackend();

    const updatedRefTree: RefTreeSnapshot = {
      repoId: 'repo-alpha',
      stateVersion: 9,
      headRef: 'refs/heads/release/v1.1',
      headOid: '2222222222222222222222222222222222222222',
      dirty: false,
      lastFetchTimestampMs: 1_730_000_888_000,
      localBranches: [
        {
          fullName: 'refs/heads/release/v1.1',
          shortName: 'release/v1.1',
          kind: 'LocalBranch',
          targetOid: '2222222222222222222222222222222222222222',
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/release/v1.1',
          aheadBehind: { ahead: 5, behind: 0, diverged: false },
          remoteName: 'origin',
        },
      ],
      remoteBranches: [],
      tags: [],
    };

    expect(buildBookmarkSummaryFromRefTree(updatedRefTree)).toEqual({
      repoId: 'repo-alpha',
      headRef: 'refs/heads/release/v1.1',
      ahead: 5,
      behind: 0,
      diverged: false,
      dirty: false,
      lastFetchTimestampMs: 1_730_000_888_000,
    });
    expect(formatHeadRefLabel('refs/heads/release/v1.1')).toBe('release/v1.1');
    expect(formatLastFetchTime(null)).toBe('尚未 Fetch');
    expect(formatLastFetchTime(1_000_000, 1_000_000 + 120_000)).toBe('2 分钟前');

    const listRefsSpy = vi.fn(async (req: ListRefsRequest) => {
      expect(req.repoId).toBe('repo-alpha');
      return updatedRefTree;
    });

    let resolveSlowRefresh!: (snap: BookmarkStoreSnapshot) => void;
    let callCount = 0;
    const controllableListBookmarks = vi.fn(async () => {
      callCount += 1;
      if (callCount === 2) {
        return await new Promise<BookmarkStoreSnapshot>((resolve) => {
          resolveSlowRefresh = resolve;
        });
      }
      return backend.getSnapshot();
    });

    const ctrl = createBookmarksController({
      initialSnapshot: backend.getSnapshot(),
      listBookmarks: controllableListBookmarks,
      mutateBookmarks: backend.mutateBookmarks,
      listRefs: listRefsSpy,
    });

    // 按需单书签刷新调用 repoListRefs 并精确更新差值与 Fetch 时间
    const singleRefresh = await ctrl.refreshSummaries({
      bookmarkIds: ['bm-alpha'],
      preferListRefs: true,
    });
    expect(singleRefresh.ok).toBe(true);
    expect(listRefsSpy).toHaveBeenCalledTimes(1);
    const refreshedAlpha = ctrl
      .getState()
      .snapshot.bookmarks.find((b) => b.id === 'bm-alpha');
    expect(refreshedAlpha?.summary).toEqual({
      repoId: 'repo-alpha',
      headRef: 'refs/heads/release/v1.1',
      ahead: 5,
      behind: 0,
      diverged: false,
      dirty: false,
      lastFetchTimestampMs: 1_730_000_888_000,
    });

    // 全量 refreshSummaries 经 bookmarksList 刷新最新 ahead/behind/dirty/lastFetchTimestampMs
    const updatedStore = backend.getSnapshot();
    const alphaInStore = updatedStore.bookmarks.find((b) => b.id === 'bm-alpha');
    if (alphaInStore && alphaInStore.summary) {
      alphaInStore.summary.ahead = 3;
      alphaInStore.summary.behind = 4;
      alphaInStore.summary.diverged = true;
      alphaInStore.summary.dirty = true;
      alphaInStore.summary.lastFetchTimestampMs = 1_730_000_999_000;
    }
    backend.setSnapshot(updatedStore);

    const fullRefresh = await ctrl.refreshSummaries();
    expect(fullRefresh.ok).toBe(true);
    const alphaAfterFull = ctrl
      .getState()
      .snapshot.bookmarks.find((b) => b.id === 'bm-alpha');
    expect(alphaAfterFull?.summary?.ahead).toBe(3);
    expect(alphaAfterFull?.summary?.behind).toBe(4);
    expect(alphaAfterFull?.summary?.diverged).toBe(true);
    expect(alphaAfterFull?.summary?.lastFetchTimestampMs).toBe(1_730_000_999_000);

    // 迟到旧刷新在期间发生书签变更后必须被丢弃，绝不回退新变更，且必须释放 loading / refreshingSummaries 忙碌态（6.3③ / R1-P2-01）
    const slowRefreshPromise = ctrl.refreshBookmarks();
    expect(ctrl.getState().loading).toBe(true);
    const renameRes = await ctrl.updateBookmark({
      bookmarkId: 'bm-beta',
      name: 'Renamed After Refresh Started',
      folderId: null,
    });
    expect(renameRes.ok).toBe(true);
    expect(ctrl.getState().loading).toBe(false);
    expect(ctrl.getState().refreshingSummaries).toBe(false);
    expect(ctrl.getState().mutating).toBe(false);

    // 让旧刷新返回过期快照
    resolveSlowRefresh(makeSampleBookmarkSnapshot());
    const slowOutcome = await slowRefreshPromise;
    expect(slowOutcome.stale).toBe(true);
    expect(
      ctrl
        .getState()
        .snapshot.bookmarks.find((b) => b.id === 'bm-beta')?.name,
    ).toBe('Renamed After Refresh Started');
    expect(ctrl.getState().loading).toBe(false);
    expect(ctrl.getState().refreshingSummaries).toBe(false);
    expect(ctrl.getState().mutating).toBe(false);

    // 过期丢弃后，下一次刷新必须能够正常触发并完成
    const callsBeforeNextRefresh = controllableListBookmarks.mock.calls.length;
    const nextRefresh = await ctrl.refreshSummaries();
    expect(nextRefresh.ok).toBe(true);
    expect(controllableListBookmarks.mock.calls.length).toBe(
      callsBeforeNextRefresh + 1,
    );
    expect(ctrl.getState().refreshingSummaries).toBe(false);
    expect(ctrl.getState().loading).toBe(false);

    ctrl.dispose();
  });

  it('点击书签调用 windowFocusOrOpenRepo：重开同仓仅聚焦原窗 focusedExistingWindow，并发重复点击不重复发 IPC', async () => {
    const invokedRequests: WindowFocusRequest[] = [];
    let releaseFirstOpen!: (resp: WindowFocusResponse) => void;
    let openStep = 0;

    const focusMock = vi.fn(async (req: WindowFocusRequest) => {
      invokedRequests.push(req);
      openStep += 1;
      if (openStep === 1) {
        return await new Promise<WindowFocusResponse>((resolve) => {
          releaseFirstOpen = resolve;
        });
      }
      return {
        outcome: 'FocusedExisting',
        windowLabel: 'repo-window-alpha',
        repoId: 'repo-alpha',
        canonicalWorktreePath: '/tmp/turret-isolated/alpha',
        canonicalGitDirPath: '/tmp/turret-isolated/alpha/.git',
        snapshot: makeRepoSnapshot(),
      } satisfies WindowFocusResponse;
    });

    const ctrl = createBookmarksController({
      initialSnapshot: makeSampleBookmarkSnapshot(),
      focusOrOpenRepo: focusMock,
    });

    // 并发双击同一仓库路径：第二次调用共享同一个在途 Promise，绝不提前返回空响应也不发重复 IPC（P2-01）
    const firstPromise = ctrl.openRepo('/tmp/turret-isolated/alpha');
    let duplicateSettled = false;
    const duplicatePromise = ctrl
      .openRepo('/tmp/turret-isolated/alpha')
      .then((res) => {
        duplicateSettled = true;
        return res;
      });
    await Promise.resolve();
    await Promise.resolve();
    expect(duplicateSettled).toBe(false);
    expect(focusMock).toHaveBeenCalledTimes(1);

    releaseFirstOpen({
      outcome: 'OpenedNew',
      windowLabel: 'repo-window-alpha',
      repoId: 'repo-alpha',
      canonicalWorktreePath: '/tmp/turret-isolated/alpha',
      canonicalGitDirPath: '/tmp/turret-isolated/alpha/.git',
      snapshot: makeRepoSnapshot(),
    });
    const [firstRes, duplicateClick] = await Promise.all([
      firstPromise,
      duplicatePromise,
    ]);
    expect(firstRes.ok).toBe(true);
    expect(firstRes.openedNewWindow).toBe(true);
    expect(firstRes.focusedExistingWindow).toBe(false);
    expect(duplicateClick.ok).toBe(true);
    expect(duplicateClick.openedNewWindow).toBe(true);
    expect(duplicateClick.reservedConcurrent).toBe(false);
    expect(duplicateClick.response?.windowLabel).toBe('repo-window-alpha');
    expect(focusMock).toHaveBeenCalledTimes(1);
    expect(ctrl.getState().knownWindowsByRepoId['repo-alpha']).toBe(
      'repo-window-alpha',
    );

    // 再次打开同一仓库：仅聚焦原窗（FocusedExisting），绝不重复开窗
    const focusRes = await ctrl.openRepo('/tmp/turret-isolated/alpha');
    expect(focusRes.ok).toBe(true);
    expect(focusRes.focusedExistingWindow).toBe(true);
    expect(focusRes.openedNewWindow).toBe(false);
    expect(focusRes.response?.windowLabel).toBe('repo-window-alpha');
    expect(ctrl.getState().lastNotice).toContain('repo-window-alpha');
    expect(invokedRequests).toHaveLength(2);
    expect(invokedRequests[0]?.requestId).not.toBe(invokedRequests[1]?.requestId);

    // 验证 isRepoMarkedOpen 同时支持 repoId 与宿主感知规范路径（Windows 盘符/盘根路径归一反斜杠，POSIX 不误合并单前导反斜杠，P2-R4-03）
    expect(
      isRepoMarkedOpen(
        {
          repoId: 'repo-alpha',
          worktreePath: '/tmp/turret-isolated/alpha',
        },
        {
          openWindowsByRepoId: ctrl.getState().knownWindowsByRepoId,
        },
      ),
    ).toEqual({ isOpen: true, windowLabel: 'repo-window-alpha' });
    expect(
      isRepoMarkedOpen(
        {
          repoId: null,
          worktreePath: 'C:\\tmp\\turret-isolated\\alpha\\',
        },
        {
          openRepoPaths: ['C:/tmp/turret-isolated/alpha'],
        },
      ),
    ).toEqual({ isOpen: true, windowLabel: null });
    expect(
      isRepoMarkedOpen(
        {
          repoId: null,
          worktreePath: '\\tmp\\turret-isolated\\alpha\\',
        },
        {
          openRepoPaths: ['/tmp/turret-isolated/alpha'],
        },
        'windows',
      ),
    ).toEqual({ isOpen: true, windowLabel: null });
    expect(
      isRepoMarkedOpen(
        {
          repoId: null,
          worktreePath: '\\tmp\\turret-isolated\\alpha\\',
        },
        {
          openRepoPaths: ['/tmp/turret-isolated/alpha'],
        },
        'macos',
      ),
    ).toEqual({ isOpen: false, windowLabel: null });

    ctrl.dispose();
  });

  it('通过 setIpcTransportAdapter 验证默认冻结 IPC 命令名与请求参数结构完全对齐 ipc_m11.ts', async () => {
    const calls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const sample = makeSampleBookmarkSnapshot();

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        calls.push({ command, args });
        if (
          command === IPC_COMMANDS.BOOKMARKS_LIST ||
          command === IPC_COMMANDS.BOOKMARKS_MUTATE
        ) {
          return castIpcMockResult<T>(structuredClone(sample));
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          return castIpcMockResult<T>({
            outcome: 'FocusedExisting',
            windowLabel: 'main',
            repoId: 'repo-alpha',
            canonicalWorktreePath: '/tmp/turret-isolated/alpha',
            canonicalGitDirPath: '/tmp/turret-isolated/alpha/.git',
            snapshot: makeRepoSnapshot(),
          } satisfies WindowFocusResponse);
        }
        throw new Error(`Unexpected command: ${command}`);
      },
    });

    // 不注入自定义 IPC 替身，直走默认 $lib/ipc_m11 命令辅助
    const ctrl = createBookmarksController();
    const listRes = await ctrl.refreshBookmarks();
    expect(listRes.ok).toBe(true);

    const renameRes = await ctrl.renameFolder('folder-work', 'Work Updated');
    expect(renameRes.ok).toBe(true);

    const openRes = await ctrl.openRepo('/tmp/turret-isolated/alpha');
    expect(openRes.ok).toBe(true);
    expect(openRes.focusedExistingWindow).toBe(true);

    expect(calls.map((c) => c.command)).toEqual([
      IPC_COMMANDS.BOOKMARKS_LIST,
      IPC_COMMANDS.BOOKMARKS_MUTATE,
      IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO,
    ]);
    expect(calls[1]?.args).toEqual({
      request: {
        kind: 'renameFolder',
        folderId: 'folder-work',
        name: 'Work Updated',
      },
    });

    ctrl.dispose();
  });
});

describe('11B.1 Open Quickly 模糊搜索、快捷键、键盘循环导航、焦点恢复与 SSR 渲染（b01 / b02）', () => {
  it('正确匹配 Cmd+Shift+O / Ctrl+Shift+O（及 Windows Ctrl+O），且不误劫持 macOS Cmd+O', () => {
    expect(
      isOpenQuicklyShortcut(
        { key: 'o', code: 'KeyO', metaKey: true, shiftKey: true },
        { platform: 'macos' },
      ),
    ).toBe(true);
    expect(
      isOpenQuicklyShortcut(
        { key: 'O', code: 'KeyO', ctrlKey: true, shiftKey: true },
        { platform: 'windows' },
      ),
    ).toBe(true);
    expect(
      isOpenQuicklyShortcut(
        { key: 'o', code: 'KeyO', ctrlKey: true, shiftKey: true },
        { platform: 'macos' },
      ),
    ).toBe(true);
    expect(
      isOpenQuicklyShortcut(
        { key: 'o', code: 'KeyO', ctrlKey: true, shiftKey: false },
        { platform: 'windows' },
      ),
    ).toBe(true);

    // 严禁误截 macOS Cmd+O（file.open_repo）、macOS Ctrl+O 或带 Alt 组合
    expect(
      isOpenQuicklyShortcut(
        { key: 'o', code: 'KeyO', metaKey: true, shiftKey: false },
        { platform: 'macos' },
      ),
    ).toBe(false);
    expect(
      isOpenQuicklyShortcut(
        { key: 'o', code: 'KeyO', ctrlKey: true, shiftKey: false },
        { platform: 'macos' },
      ),
    ).toBe(false);
    expect(
      isOpenQuicklyShortcut(
        { key: 'o', code: 'KeyO', metaKey: true, shiftKey: true, altKey: true },
        { platform: 'macos' },
      ),
    ).toBe(false);
    expect(
      isOpenQuicklyShortcut(
        { key: 'o', code: 'KeyO', metaKey: true, shiftKey: true, repeat: true },
        { platform: 'macos' },
      ),
    ).toBe(false);
  });

  it('实时模糊检索书签与最近仓库（去重、匹配别名/路径/分支），并支持直接输入路径打开', () => {
    const sample = makeSampleBookmarkSnapshot();

    expect(computeFuzzyMatchScore('trrt', 'Turret Core')).toBeGreaterThan(0);
    expect(computeFuzzyMatchScore('Turret Core', 'Turret Core')).toBeGreaterThan(
      computeFuzzyMatchScore('trrt', 'Turret Core'),
    );
    expect(computeFuzzyMatchScore('zzzz', 'Turret Core')).toBe(0);

    // 空搜索词合并去重书签与最近仓库（alpha 同时存在书签与最近列表时仅出现一次且保留书签摘要）
    const allCandidates = buildOpenQuicklyCandidates({
      query: '',
      bookmarks: sample.bookmarks,
      recents: sample.recents,
      folders: sample.folders,
      openRepoIds: ['repo-alpha'],
      openWindowsByRepoId: { 'repo-alpha': 'repo-window-1' },
    });
    expect(allCandidates).toHaveLength(4);
    const alphaCandidate = allCandidates.find(
      (c) => c.worktreePath === '/tmp/turret-isolated/alpha',
    );
    expect(alphaCandidate?.kind).toBe('bookmark');
    expect(alphaCandidate?.isOpen).toBe(true);
    expect(alphaCandidate?.openWindowLabel).toBe('repo-window-1');
    expect(alphaCandidate?.folderName).toBe('Work Projects');
    expect(alphaCandidate?.lastOpenedAtMs).toBe(1_730_000_200_000);

    // 按别名模糊检索
    const byAlias = buildOpenQuicklyCandidates({
      query: 'dsgn',
      bookmarks: sample.bookmarks,
      recents: sample.recents,
      folders: sample.folders,
    });
    expect(byAlias.map((c) => c.title)).toEqual(['Design Tokens']);
    expect(byAlias[0]?.matchedFields).toContain('name');

    // 按当前分支名检索
    const byBranch = buildOpenQuicklyCandidates({
      query: 'bookmarks',
      bookmarks: sample.bookmarks,
      recents: sample.recents,
      folders: sample.folders,
    });
    expect(byBranch.map((c) => c.title)).toEqual(['Turret Core']);
    expect(byBranch[0]?.matchedFields).toContain('branch');

    // 按最近仓库路径检索
    const byRecentPath = buildOpenQuicklyCandidates({
      query: 'gamma-recent',
      bookmarks: sample.bookmarks,
      recents: sample.recents,
      folders: sample.folders,
    });
    expect(byRecentPath).toHaveLength(1);
    expect(byRecentPath[0]?.kind).toBe('recent');
    expect(byRecentPath[0]?.matchedFields).toContain('path');

    // 直接输入未登记本地路径时生成 direct_path 候选项
    expect(isLikelyDirectRepoPath('/tmp/turret-isolated/direct-repo')).toBe(true);
    expect(isLikelyDirectRepoPath('C:\\Users\\dev\\repo')).toBe(true);
    expect(isLikelyDirectRepoPath('~/projects/demo')).toBe(true);
    expect(isLikelyDirectRepoPath('plain-keyword')).toBe(false);

    const directCandidates = buildOpenQuicklyCandidates({
      query: '/tmp/turret-isolated/direct-repo',
      bookmarks: sample.bookmarks,
      recents: sample.recents,
      folders: sample.folders,
    });
    expect(directCandidates).toHaveLength(1);
    expect(directCandidates[0]?.kind).toBe('direct_path');
    expect(directCandidates[0]?.worktreePath).toBe(
      '/tmp/turret-isolated/direct-repo',
    );

    // 完全匹配既有书签路径时不重复生成 direct_path
    const exactExisting = buildOpenQuicklyCandidates({
      query: '/tmp/turret-isolated/alpha',
      bookmarks: sample.bookmarks,
      recents: sample.recents,
      folders: sample.folders,
    });
    expect(exactExisting.every((c) => c.kind !== 'direct_path')).toBe(true);

    // 不存在的普通关键词返回空列表
    const noMatch = buildOpenQuicklyCandidates({
      query: 'nonexistentkeyword',
      bookmarks: sample.bookmarks,
      recents: sample.recents,
      folders: sample.folders,
    });
    expect(noMatch).toHaveLength(0);
  });

  it('支持 ArrowUp/ArrowDown 循环连选、Home/End、Enter 聚焦已有窗口与 Escape 恢复焦点', async () => {
    const sample = makeSampleBookmarkSnapshot();
    const candidates = buildOpenQuicklyCandidates({
      query: '',
      bookmarks: sample.bookmarks,
      recents: sample.recents,
      folders: sample.folders,
      openRepoIds: ['repo-alpha'],
      openWindowsByRepoId: { 'repo-alpha': 'repo-window-1' },
    });

    // 循环索引边界测试
    expect(wrapCandidateIndex(0, -1, candidates.length)).toBe(
      candidates.length - 1,
    );
    expect(
      wrapCandidateIndex(candidates.length - 1, 1, candidates.length),
    ).toBe(0);
    expect(wrapCandidateIndex(0, 1, 0)).toBe(-1);

    // 键盘裁决：ArrowDown / ArrowUp 循环、Home / End、Enter 与 Escape
    expect(
      resolveOpenQuicklyKeyAction(candidates, 0, { key: 'ArrowUp' }),
    ).toEqual({
      type: 'move',
      nextIndex: candidates.length - 1,
    });
    expect(
      resolveOpenQuicklyKeyAction(candidates, candidates.length - 1, {
        key: 'ArrowDown',
      }),
    ).toEqual({
      type: 'move',
      nextIndex: 0,
    });
    expect(resolveOpenQuicklyKeyAction(candidates, 2, { key: 'Home' })).toEqual(
      { type: 'move', nextIndex: 0 },
    );
    expect(resolveOpenQuicklyKeyAction(candidates, 0, { key: 'End' })).toEqual({
      type: 'move',
      nextIndex: candidates.length - 1,
    });
    expect(
      resolveOpenQuicklyKeyAction(candidates, 0, { key: 'Escape' }),
    ).toEqual({ type: 'close' });

    const enterAction = resolveOpenQuicklyKeyAction(candidates, 0, {
      key: 'Enter',
    });
    expect(enterAction.type).toBe('confirm');
    if (enterAction.type !== 'confirm') {
      throw new Error(`Expected Enter action to be "confirm", got "${enterAction.type}"`);
    }
    expect(enterAction.candidate).not.toBeNull();
    if (enterAction.candidate === null) {
      throw new Error('Expected Enter confirm candidate to be non-null');
    }
    const confirmedCandidate = enterAction.candidate;
    expect(confirmedCandidate.worktreePath).toBe('/tmp/turret-isolated/alpha');

    const focusMock = vi.fn(
      async (req: WindowFocusRequest): Promise<WindowFocusResponse> => ({
        outcome: 'FocusedExisting',
        windowLabel: 'repo-window-1',
        repoId: 'repo-alpha',
        canonicalWorktreePath: req.path,
        canonicalGitDirPath: `${req.path}/.git`,
        snapshot: makeRepoSnapshot(),
      }),
    );

    const openResult = await executeOpenQuicklyCandidate(confirmedCandidate, {
      focusOrOpenRepo: focusMock,
    });
    expect(openResult.ok).toBe(true);
    expect(openResult.focusedExistingWindow).toBe(true);
    expect(openResult.openedNewWindow).toBe(false);
    expect(focusMock).toHaveBeenCalledTimes(1);
    expect(focusMock).toHaveBeenCalledWith(
      expect.objectContaining({
        path: '/tmp/turret-isolated/alpha',
        preferredWindowLabel: null,
      }),
    );

    // 非法含控制字符路径在发 IPC 前即被拦截为 InvalidInput
    const badPathResult = await executeOpenQuicklyCandidate(
      {
        ...confirmedCandidate,
        id: 'direct:bad',
        kind: 'direct_path',
        worktreePath: '/tmp/turret-isolated/bad\u0000repo',
      },
      { focusOrOpenRepo: focusMock },
    );
    expect(badPathResult.ok).toBe(false);
    expect(badPathResult.error?.code).toBe('InvalidInput');
    expect(focusMock).toHaveBeenCalledTimes(1);

    // 焦点恢复辅助：捕获并准确调用先前元素的 focus()
    const focusSpy = vi.fn();
    const target = captureRestoreFocusTarget({ focus: focusSpy });
    expect(target).not.toBeNull();
    target?.focus();
    expect(focusSpy).toHaveBeenCalledTimes(1);
    expect(captureRestoreFocusTarget(null)).toBeNull();
    expect(captureRestoreFocusTarget({ noFocus: true })).toBeNull();
  });

  it('使用 svelte/server render 验证 OpenQuickly 开关态、模态语义、「已打开 · 聚焦窗口」标记与直接路径展示', () => {
    const sample = makeSampleBookmarkSnapshot();

    // open=false 时不渲染模态层
    const closedRender = render(OpenQuickly, {
      props: {
        open: false,
        snapshot: sample,
      },
    });
    expect(closedRender.body).not.toContain('data-testid="open-quickly-dialog"');

    // open=true 时渲染模态对话框、combobox、listbox、分支差值与「已打开 · 聚焦窗口」标记
    const openRender = render(OpenQuickly, {
      props: {
        open: true,
        snapshot: sample,
        openRepoIds: ['repo-alpha'],
        openWindowsByRepoId: { 'repo-alpha': 'repo-window-1' },
        platform: 'macos',
      },
    });
    expect(openRender.body).toContain('data-testid="open-quickly-dialog"');
    expect(openRender.body).toContain('role="dialog"');
    expect(openRender.body).toContain('aria-modal="true"');
    expect(openRender.body).toContain('role="combobox"');
    expect(openRender.body).toContain('role="listbox"');
    expect(openRender.body).toContain('role="option"');
    expect(openRender.body).toContain('aria-selected="true"');
    expect(openRender.body).toContain('Cmd+Shift+O');
    expect(openRender.body).toContain('Turret Core');
    expect(openRender.body).toContain('Gamma Service');
    expect(openRender.body).toContain('已打开 · 聚焦窗口');
    expect(openRender.body).toContain('data-testid="open-quickly-focused-badge"');

    // 直接路径输入时渲染「直接打开路径」候选项
    const directPathRender = render(OpenQuickly, {
      props: {
        open: true,
        snapshot: sample,
        initialQuery: '/tmp/turret-isolated/direct-open',
      },
    });
    expect(directPathRender.body).toContain('data-candidate-kind="direct_path"');
    expect(directPathRender.body).toContain('直接打开路径');
    expect(directPathRender.body).toContain('/tmp/turret-isolated/direct-open');
  });
});

describe('11B.1 R2 回归测试（R1-P1-16 / R1-P2-01 / R1-P2-02 / R1-P2-03）', () => {
  it('R1-P1-16：输入完整路径优先选中精确路径或直接路径（/tmp/repo 胜过 /tmp/repo-old），并按宿主语义保留 POSIX 反斜杠与空白字符', async () => {
    const repoOldBookmark: BookmarkEntry = {
      id: 'bm-repo-old',
      name: 'repo',
      worktreePath: '/tmp/repo-old',
      canonicalGitDirPath: '/tmp/repo-old/.git',
      folderId: null,
      sortOrder: 0,
      addedAtMs: 1_730_000_000_000,
      summary: {
        repoId: 'repo-old',
        headRef: 'refs/heads/main',
        ahead: 0,
        behind: 0,
        diverged: false,
        dirty: false,
        lastFetchTimestampMs: null,
      },
    };
    const repoExactBookmark: BookmarkEntry = {
      id: 'bm-repo-exact',
      name: 'Target Repo',
      worktreePath: '/tmp/repo',
      canonicalGitDirPath: '/tmp/repo/.git',
      folderId: null,
      sortOrder: 1,
      addedAtMs: 1_730_000_010_000,
      summary: {
        repoId: 'repo-exact',
        headRef: 'refs/heads/main',
        ahead: 0,
        behind: 0,
        diverged: false,
        dirty: false,
        lastFetchTimestampMs: null,
      },
    };

    // 1. 仅存在模糊前缀命中 /tmp/repo-old（即使已打开）时，输入 /tmp/repo 必须将直接路径 /tmp/repo 排在首位
    const directOverFuzzy = buildOpenQuicklyCandidates({
      query: '/tmp/repo',
      bookmarks: [repoOldBookmark],
      recents: [],
      openRepoIds: ['repo-old'],
      openWindowsByRepoId: { 'repo-old': 'win-old' },
      platform: 'macos',
    });
    expect(directOverFuzzy.length).toBeGreaterThanOrEqual(2);
    expect(directOverFuzzy[0]?.kind).toBe('direct_path');
    expect(directOverFuzzy[0]?.worktreePath).toBe('/tmp/repo');
    expect(directOverFuzzy[1]?.worktreePath).toBe('/tmp/repo-old');

    const enterOnDirect = resolveOpenQuicklyKeyAction(directOverFuzzy, 0, {
      key: 'Enter',
    });
    expect(enterOnDirect.type).toBe('confirm');
    if (enterOnDirect.type !== 'confirm' || enterOnDirect.candidate === null) {
      throw new Error('Expected Enter on direct path to confirm non-null candidate');
    }
    expect(enterOnDirect.candidate.worktreePath).toBe('/tmp/repo');

    const focusSpy = vi.fn(
      async (req: WindowFocusRequest): Promise<WindowFocusResponse> => ({
        outcome: 'OpenedNew',
        windowLabel: 'repo-window-target',
        repoId: 'repo-target',
        canonicalWorktreePath: req.path,
        canonicalGitDirPath: `${req.path}/.git`,
        snapshot: makeRepoSnapshot({
          repoId: 'repo-target',
          worktreePath: req.path,
          gitDirPath: `${req.path}/.git`,
        }),
      }),
    );
    const directExec = await executeOpenQuicklyCandidate(
      enterOnDirect.candidate,
      { focusOrOpenRepo: focusSpy },
    );
    expect(directExec.ok).toBe(true);
    expect(focusSpy).toHaveBeenCalledTimes(1);
    expect(focusSpy).toHaveBeenCalledWith(
      expect.objectContaining({ path: '/tmp/repo' }),
    );

    // 2. 同时存在 /tmp/repo-old（已打开且别名命中）与 /tmp/repo 时，输入 /tmp/repo 或 /tmp/repo/ 必须精确命中书签 /tmp/repo 且不重复生成 direct_path
    for (const exactQuery of ['/tmp/repo', '/tmp/repo/']) {
      const exactMatches = buildOpenQuicklyCandidates({
        query: exactQuery,
        bookmarks: [repoOldBookmark, repoExactBookmark],
        recents: [],
        openRepoIds: ['repo-old'],
        openWindowsByRepoId: { 'repo-old': 'win-old' },
        platform: 'macos',
      });
      expect(exactMatches[0]?.id).toBe('bookmark:bm-repo-exact');
      expect(exactMatches[0]?.worktreePath).toBe('/tmp/repo');
      expect(exactMatches.every((c) => c.kind !== 'direct_path')).toBe(true);
    }

    // 3. POSIX 下合法反斜杠 \ 绝不无条件替换为 /；仅明确 Windows 路径或 Windows 宿主才按反斜杠分隔符处理
    expect(normalizeOpenQuicklyPathKey('/tmp/foo\\bar', 'macos')).toBe(
      '/tmp/foo\\bar',
    );
    expect(normalizeOpenQuicklyPathKey('/tmp/foo\\bar/', 'linux')).toBe(
      '/tmp/foo\\bar',
    );
    expect(normalizeOpenQuicklyPathKey('/tmp/foo/bar', 'macos')).toBe(
      '/tmp/foo/bar',
    );
    expect(normalizeOpenQuicklyPathKey('C:\\Users\\dev\\repo\\', 'macos')).toBe(
      'C:/Users/dev/repo',
    );
    expect(normalizeOpenQuicklyPathKey('foo\\bar\\', 'windows')).toBe(
      'foo/bar',
    );

    expect(isExplicitDirectRepoPath('/tmp/foo\\bar', 'macos')).toBe(true);
    expect(isLikelyDirectRepoPath('foo\\bar', 'macos')).toBe(false);
    expect(isLikelyDirectRepoPath('foo\\bar', 'windows')).toBe(true);
    expect(isLikelyDirectRepoPath('C:\\Users\\dev\\repo', 'macos')).toBe(true);

    const posixSlashBookmark: BookmarkEntry = {
      id: 'bm-posix-slash',
      name: 'Slash Repo',
      worktreePath: '/tmp/foo/bar',
      canonicalGitDirPath: '/tmp/foo/bar/.git',
      folderId: null,
      sortOrder: 0,
      addedAtMs: 1_730_000_000_000,
      summary: null,
    };
    const posixBackslashBookmark: BookmarkEntry = {
      id: 'bm-posix-backslash',
      name: 'Backslash Repo',
      worktreePath: '/tmp/foo\\bar',
      canonicalGitDirPath: '/tmp/foo\\bar/.git',
      folderId: null,
      sortOrder: 1,
      addedAtMs: 1_730_000_001_000,
      summary: null,
    };

    // 两条 POSIX 路径 /tmp/foo/bar 与 /tmp/foo\bar 绝不被错误去重合并
    const posixBoth = buildOpenQuicklyCandidates({
      query: '',
      bookmarks: [posixSlashBookmark, posixBackslashBookmark],
      recents: [],
      platform: 'macos',
    });
    expect(posixBoth).toHaveLength(2);
    expect(posixBoth.map((c) => c.worktreePath)).toEqual([
      '/tmp/foo/bar',
      '/tmp/foo\\bar',
    ]);

    // 仅有 /tmp/foo/bar（且已打开）时输入 /tmp/foo\bar，必须生成并首推原样保留反斜杠的 direct_path 且不误标已打开
    const posixDirectBackslash = buildOpenQuicklyCandidates({
      query: '/tmp/foo\\bar',
      bookmarks: [posixSlashBookmark],
      recents: [],
      openRepoPaths: ['/tmp/foo/bar'],
      platform: 'macos',
    });
    expect(posixDirectBackslash[0]?.kind).toBe('direct_path');
    expect(posixDirectBackslash[0]?.worktreePath).toBe('/tmp/foo\\bar');
    expect(posixDirectBackslash[0]?.title).toBe('foo\\bar');
    expect(posixDirectBackslash[0]?.isOpen).toBe(false);

    // 合法尾随空格 POSIX 路径不被 trim 破坏或误合并到 /tmp/repo
    const trailingSpaceDirect = buildOpenQuicklyCandidates({
      query: '/tmp/repo ',
      bookmarks: [repoExactBookmark],
      recents: [],
      platform: 'macos',
    });
    expect(trailingSpaceDirect[0]?.kind).toBe('direct_path');
    expect(trailingSpaceDirect[0]?.worktreePath).toBe('/tmp/repo ');

    // Windows 明确盘符路径跨分隔符仍可正确去重并精确命中书签
    const winBookmark: BookmarkEntry = {
      id: 'bm-win',
      name: 'Win Repo',
      worktreePath: 'C:/Users/dev/repo',
      canonicalGitDirPath: 'C:/Users/dev/repo/.git',
      folderId: null,
      sortOrder: 0,
      addedAtMs: 1_730_000_000_000,
      summary: null,
    };
    const winMatched = buildOpenQuicklyCandidates({
      query: 'C:\\Users\\dev\\repo',
      bookmarks: [winBookmark],
      recents: [],
      platform: 'macos',
    });
    expect(winMatched[0]?.id).toBe('bookmark:bm-win');
    expect(winMatched.every((c) => c.kind !== 'direct_path')).toBe(true);
  });

  it('R1-P2-01：Bookmarks 摘要刷新后立即置顶或编辑（含过期成功/失败响应）必须可靠释放 refreshingSummaries 并允许再次刷新', async () => {
    const backend = createInMemoryBookmarkBackend();
    const slowSummaryDeferred1 = createDeferred<BookmarkStoreSnapshot>();
    const slowSummaryDeferred2 = createDeferred<RefTreeSnapshot>();
    let listCalls = 0;

    const listBookmarksSpy = vi.fn(async () => {
      listCalls += 1;
      if (listCalls === 1) {
        return await slowSummaryDeferred1.promise;
      }
      return backend.getSnapshot();
    });

    const listRefsSpy = vi.fn(async () => {
      return await slowSummaryDeferred2.promise;
    });

    const ctrl = createBookmarksController({
      initialSnapshot: backend.getSnapshot(),
      listBookmarks: listBookmarksSpy,
      mutateBookmarks: backend.mutateBookmarks,
      listRefs: listRefsSpy,
    });

    // 1. 全量 refreshSummaries 进行中立即置顶 bm-missing
    const slowFullRefresh = ctrl.refreshSummaries();
    expect(ctrl.getState().refreshingSummaries).toBe(true);

    const pinRes = await ctrl.pinBookmark('bm-missing');
    expect(pinRes.ok).toBe(true);
    expect(ctrl.getState().snapshot.bookmarks[0]?.id).toBe('bm-missing');
    // 置顶完成后，失效的旧摘要刷新忙碌态已立即释放，不可永久禁用刷新按钮
    expect(ctrl.getState().refreshingSummaries).toBe(false);
    expect(ctrl.getState().loading).toBe(false);
    expect(ctrl.getState().mutating).toBe(false);

    // 迟到的旧摘要刷新决议返回 stale，既不覆盖置顶结果也不锁死状态
    slowSummaryDeferred1.resolve(makeSampleBookmarkSnapshot());
    const staleFull = await slowFullRefresh;
    expect(staleFull.stale).toBe(true);
    expect(ctrl.getState().snapshot.bookmarks[0]?.id).toBe('bm-missing');
    expect(ctrl.getState().refreshingSummaries).toBe(false);
    expect(ctrl.getState().loading).toBe(false);

    // 2. 按需单书签 refreshSummaries（走 listRefs）进行中立即编辑书签，随后旧请求以失败结束
    const slowTargetedRefresh = ctrl.refreshSummaries({
      bookmarkIds: ['bm-alpha'],
      preferListRefs: true,
    });
    expect(ctrl.getState().refreshingSummaries).toBe(true);

    const editRes = await ctrl.updateBookmark({
      bookmarkId: 'bm-alpha',
      name: 'Turret Core Edited',
      folderId: 'folder-work',
    });
    expect(editRes.ok).toBe(true);
    expect(ctrl.getState().refreshingSummaries).toBe(false);

    slowSummaryDeferred2.reject({
      code: 'IoError',
      message: 'stale listRefs failure',
      retryable: false,
      details: null,
    } satisfies CommandError);
    const staleTargeted = await slowTargetedRefresh;
    expect(staleTargeted.stale).toBe(true);
    expect(ctrl.getState().refreshingSummaries).toBe(false);
    expect(ctrl.getState().lastError).toBeNull();
    expect(
      ctrl.getState().snapshot.bookmarks.find((b) => b.id === 'bm-alpha')?.name,
    ).toBe('Turret Core Edited');

    // 3. 随后再次执行全量刷新必须正常发出新请求并成功完成
    const callsBeforeRetry = listBookmarksSpy.mock.calls.length;
    const retryRefresh = await ctrl.refreshSummaries();
    expect(retryRefresh.ok).toBe(true);
    expect(listBookmarksSpy.mock.calls.length).toBe(callsBeforeRetry + 1);
    expect(ctrl.getState().refreshingSummaries).toBe(false);
    expect(ctrl.getState().loading).toBe(false);
    ctrl.dispose();

    // 4. 挂载真实 Bookmarks.svelte 验证点击「刷新差值」后立即点「置顶」，按钮恢复可点且二次点击能触发刷新
    const uiBackend = createInMemoryBookmarkBackend();
    const slowUiRefresh = createDeferred<BookmarkStoreSnapshot>();
    let uiListCalls = 0;
    const uiListSpy = vi.fn(async () => {
      uiListCalls += 1;
      if (uiListCalls === 1) {
        return await slowUiRefresh.promise;
      }
      return uiBackend.getSnapshot();
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientBookmarks = await compileClientSvelteComponent<{
        snapshot?: BookmarkStoreSnapshot | null;
        autoLoad?: boolean;
        listBookmarks?: () => Promise<BookmarkStoreSnapshot>;
        mutateBookmarks?: (
          request: BookmarkMutationRequest,
        ) => Promise<BookmarkStoreSnapshot>;
      }>('src/components/bookmarks/Bookmarks.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientBookmarks, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: uiBackend.getSnapshot(),
          autoLoad: false,
          listBookmarks: uiListSpy,
          mutateBookmarks: uiBackend.mutateBookmarks,
        },
      });
      flushSync();

      const refreshBtn = host.findByTestId(root, 'bookmarks-refresh-btn');
      const pinBtn = host.findByTestId(root, 'bookmark-pin-bm-missing');
      expect(refreshBtn).not.toBeNull();
      expect(pinBtn).not.toBeNull();

      // 点击刷新按钮进入刷新中禁用态
      host.dispatchEvent(refreshBtn!, 'click');
      flushSync();
      expect(refreshBtn!.disabled).toBe(true);
      expect(uiListSpy).toHaveBeenCalledTimes(1);

      // 刷新未返回时立即点击置顶
      host.dispatchEvent(pinBtn!, 'click');
      await flushMicrotasks(8);
      flushSync();

      // 置顶后刷新按钮必须立即可重新点击，绝不永久禁用
      expect(refreshBtn!.disabled).toBe(false);

      // 迟到旧刷新决议后按钮依然可点击
      slowUiRefresh.resolve(makeSampleBookmarkSnapshot());
      await flushMicrotasks(8);
      flushSync();
      expect(refreshBtn!.disabled).toBe(false);

      // 二次点击刷新按钮必须成功触发第 2 次 listBookmarks 并恢复可用态
      host.dispatchEvent(refreshBtn!, 'click');
      await flushMicrotasks(8);
      flushSync();
      expect(uiListSpy).toHaveBeenCalledTimes(2);
      expect(refreshBtn!.disabled).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('R1-P2-02：挂载 OpenQuickly.svelte 关闭并重开后，旧代次的成功与失败响应均不得关闭或污染当前新面板', async () => {
    const sample = makeSampleBookmarkSnapshot();
    const firstSuccessDeferred = createDeferred<WindowFocusResponse>();
    const secondFailureDeferred = createDeferred<WindowFocusResponse>();
    const thirdSuccessDeferred = createDeferred<WindowFocusResponse>();
    const requestedPaths: string[] = [];
    let openCallIndex = 0;

    const focusOrOpenSpy = vi.fn(async (req: WindowFocusRequest) => {
      requestedPaths.push(req.path);
      openCallIndex += 1;
      if (openCallIndex === 1) {
        return await firstSuccessDeferred.promise;
      }
      if (openCallIndex === 2) {
        return await secondFailureDeferred.promise;
      }
      return await thirdSuccessDeferred.promise;
    });

    const openStore = writable<boolean>(true);
    const openSignal = fromStore(openStore);
    const onCloseSpy = vi.fn(() => {
      openSignal.current = false;
    });
    const onOpenRepoSpy = vi.fn();

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientOpenQuickly = await compileClientSvelteComponent<{
        open?: boolean;
        snapshot?: BookmarkStoreSnapshot | null;
        autoLoadOnOpen?: boolean;
        listenGlobalShortcut?: boolean;
        focusOrOpenRepo?: (
          request: WindowFocusRequest,
        ) => Promise<WindowFocusResponse>;
        onClose?: () => void;
        onOpenRepo?: (result: OpenQuicklyOpenResult) => void;
      }>('src/components/bookmarks/OpenQuickly.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientOpenQuickly, {
        target: root,
        renderer: host.renderer,
        props: {
          get open() {
            return openSignal.current;
          },
          snapshot: sample,
          autoLoadOnOpen: false,
          listenGlobalShortcut: false,
          focusOrOpenRepo: focusOrOpenSpy,
          onClose: onCloseSpy,
          onOpenRepo: onOpenRepoSpy,
        },
      });
      flushSync();

      // 1. 代次 1：发起慢速打开请求，随后立即关闭并重新打开面板（代次 2）
      const option0 = host.findByTestId(root, 'open-quickly-option-0');
      expect(option0).not.toBeNull();
      host.dispatchEvent(option0!, 'click');
      flushSync();
      expect(focusOrOpenSpy).toHaveBeenCalledTimes(1);

      const closeBtn = host.findByTestId(root, 'open-quickly-close-btn');
      expect(closeBtn).not.toBeNull();
      host.dispatchEvent(closeBtn!, 'click');
      flushSync();
      expect(onCloseSpy).toHaveBeenCalledTimes(1);
      expect(openSignal.current).toBe(false);
      expect(host.findByTestId(root, 'open-quickly-dialog')).toBeNull();

      // 重新打开面板进入新代次，并输入新搜索词
      openSignal.current = true;
      flushSync();
      const inputGen2 = host.findByTestId(root, 'open-quickly-input');
      expect(inputGen2).not.toBeNull();
      inputGen2!.value = 'beta';
      host.dispatchEvent(inputGen2!, 'input');
      flushSync();

      // 旧代次 1 的成功响应迟到：绝不可关闭代次 2 面板、触发 onOpenRepo 或清空新搜索词
      firstSuccessDeferred.resolve({
        outcome: 'OpenedNew',
        windowLabel: 'repo-window-stale',
        repoId: 'repo-alpha',
        canonicalWorktreePath: '/tmp/turret-isolated/alpha',
        canonicalGitDirPath: '/tmp/turret-isolated/alpha/.git',
        snapshot: makeRepoSnapshot(),
      });
      await flushMicrotasks(8);
      flushSync();

      expect(openSignal.current).toBe(true);
      expect(onCloseSpy).toHaveBeenCalledTimes(1);
      expect(onOpenRepoSpy).not.toHaveBeenCalled();
      expect(host.findByTestId(root, 'open-quickly-dialog')).not.toBeNull();
      expect(host.findByTestId(root, 'open-quickly-input')?.value).toBe('beta');
      expect(host.findByTestId(root, 'open-quickly-input')?.disabled).toBe(false);
      expect(host.findByTestId(root, 'open-quickly-error')).toBeNull();

      // 2. 代次 2 发起慢速请求 #2，关闭再重开进入代次 3 并发起请求 #3；随后旧请求 #2 失败返回
      const optionGen2 = host.findByTestId(root, 'open-quickly-option-0');
      expect(optionGen2).not.toBeNull();
      host.dispatchEvent(optionGen2!, 'click');
      flushSync();
      expect(focusOrOpenSpy).toHaveBeenCalledTimes(2);

      // 外部直接关闭再重开进入代次 3
      openSignal.current = false;
      flushSync();
      openSignal.current = true;
      flushSync();

      const optionGen3 = host.findByTestId(root, 'open-quickly-option-0');
      expect(optionGen3).not.toBeNull();
      host.dispatchEvent(optionGen3!, 'click');
      flushSync();
      expect(focusOrOpenSpy).toHaveBeenCalledTimes(3);
      expect(host.findByTestId(root, 'open-quickly-input')?.disabled).toBe(true);

      // 旧请求 #2 迟到失败：绝不可向代次 3 写入错误提示，也不可提前解除代次 3 的 submitting 忙碌态
      secondFailureDeferred.reject({
        code: 'IoError',
        message: 'stale open request failed',
        retryable: false,
        details: null,
      } satisfies CommandError);
      await flushMicrotasks(8);
      flushSync();

      expect(openSignal.current).toBe(true);
      expect(host.findByTestId(root, 'open-quickly-error')).toBeNull();
      expect(host.findByTestId(root, 'open-quickly-input')?.disabled).toBe(true);
      expect(onCloseSpy).toHaveBeenCalledTimes(1);

      // 当前代次 3 的请求 #3 正常完成：应正常回调 onOpenRepo 并关闭面板
      thirdSuccessDeferred.resolve({
        outcome: 'FocusedExisting',
        windowLabel: 'repo-window-current',
        repoId: 'repo-alpha',
        canonicalWorktreePath: '/tmp/turret-isolated/alpha',
        canonicalGitDirPath: '/tmp/turret-isolated/alpha/.git',
        snapshot: makeRepoSnapshot(),
      });
      await flushMicrotasks(8);
      flushSync();

      expect(onOpenRepoSpy).toHaveBeenCalledTimes(1);
      expect(onCloseSpy).toHaveBeenCalledTimes(2);
      expect(openSignal.current).toBe(false);
      expect(requestedPaths).toEqual([
        '/tmp/turret-isolated/alpha',
        '/tmp/turret-isolated/beta',
        '/tmp/turret-isolated/alpha',
      ]);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('R1-P2-03：OpenQuickly 与 Bookmarks 每次激活刷新权威快照（忽略过期初始 snapshot），排除 ReservedConcurrent 并同步清理已关闭窗口标记', async () => {
    // 1. BookmarksController 严禁把 ReservedConcurrent 计入已打开窗口集合，并支持按外部清理同步清空
    const reservedCtrl = createBookmarksController({
      initialSnapshot: makeSampleBookmarkSnapshot(),
      focusOrOpenRepo: async (req) => ({
        outcome: 'ReservedConcurrent',
        windowLabel: 'repo-window-pending',
        repoId: 'repo-reserved',
        canonicalWorktreePath: req.path,
        canonicalGitDirPath: `${req.path}/.git`,
        snapshot: null,
      }),
    });

    const reservedRes = await reservedCtrl.openRepo('/tmp/turret-isolated/reserved');
    expect(reservedRes.ok).toBe(true);
    expect(reservedRes.reservedConcurrent).toBe(true);
    expect(reservedCtrl.getState().knownOpenRepoIds).not.toContain('repo-reserved');
    expect(reservedCtrl.getState().knownWindowsByRepoId['repo-reserved']).toBeUndefined();
    expect(reservedCtrl.getState().knownOpenPaths).not.toContain(
      '/tmp/turret-isolated/reserved',
    );

    reservedCtrl.setOpenWindowInfo({
      openRepoIds: ['repo-alpha'],
      openRepoPaths: ['/tmp/turret-isolated/alpha'],
      openWindowsByRepoId: { 'repo-alpha': 'repo-window-1' },
    });
    expect(reservedCtrl.getState().knownWindowsByRepoId['repo-alpha']).toBe(
      'repo-window-1',
    );
    // 窗口关闭后外部传入空映射，必须立即清理旧缓存
    reservedCtrl.setOpenWindowInfo({
      openRepoIds: [],
      openRepoPaths: [],
      openWindowsByRepoId: {},
    });
    expect(reservedCtrl.getState().knownOpenRepoIds).toEqual([]);
    expect(reservedCtrl.getState().knownOpenPaths).toEqual([]);
    expect(reservedCtrl.getState().knownWindowsByRepoId).toEqual({});
    reservedCtrl.dispose();

    // 2. 挂载 OpenQuickly.svelte：传入过期 snapshot 后每次打开仍强制拉取权威快照，且响应外部窗口清理并排除 ReservedConcurrent
    const staleSnap = makeSampleBookmarkSnapshot();
    const freshSnap1 = makeSampleBookmarkSnapshot();
    freshSnap1.recents.unshift({
      worktreePath: '/tmp/turret-isolated/delta-fresh',
      canonicalGitDirPath: '/tmp/turret-isolated/delta-fresh/.git',
      displayName: 'Delta Fresh Recent',
      lastOpenedAtMs: 1_730_000_500_000,
    });
    const freshSnap2 = structuredClone(freshSnap1);
    freshSnap2.recents.unshift({
      worktreePath: '/tmp/turret-isolated/epsilon-latest',
      canonicalGitDirPath: '/tmp/turret-isolated/epsilon-latest/.git',
      displayName: 'Epsilon Latest Recent',
      lastOpenedAtMs: 1_730_000_700_000,
    });

    let oqListCalls = 0;
    const oqListSpy = vi.fn(async () => {
      oqListCalls += 1;
      return oqListCalls === 1 ? structuredClone(freshSnap1) : structuredClone(freshSnap2);
    });
    const oqSnapshotSyncSpy = vi.fn();

    const oqOpenSignal = fromStore(writable<boolean>(false));
    const oqOpenIdsSignal = fromStore(writable<readonly string[]>(['repo-alpha']));
    const oqOpenPathsSignal = fromStore(
      writable<readonly string[]>(['/tmp/turret-isolated/alpha']),
    );
    const oqWindowsSignal = fromStore(
      writable<Readonly<Record<string, string>>>({ 'repo-alpha': 'repo-window-1' }),
    );

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mountedOq: Record<string, unknown> | null = null;
    let mountedStandaloneOq: Record<string, unknown> | null = null;
    let mountedBm: Record<string, unknown> | null = null;
    try {
      const ClientOpenQuickly = await compileClientSvelteComponent<{
        open?: boolean;
        snapshot?: BookmarkStoreSnapshot | null;
        openRepoIds?: readonly string[];
        openRepoPaths?: readonly string[];
        openWindowsByRepoId?: Readonly<Record<string, string>>;
        autoLoadOnOpen?: boolean;
        listenGlobalShortcut?: boolean;
        listBookmarks?: () => Promise<BookmarkStoreSnapshot>;
        focusOrOpenRepo?: (
          request: WindowFocusRequest,
        ) => Promise<WindowFocusResponse>;
        onSnapshotChange?: (snapshot: BookmarkStoreSnapshot) => void;
        onClose?: () => void;
      }>('src/components/bookmarks/OpenQuickly.svelte', host.renderer);

      const oqRoot = host.createHostRoot();
      mountedOq = mount(ClientOpenQuickly, {
        target: oqRoot,
        renderer: host.renderer,
        props: {
          get open() {
            return oqOpenSignal.current;
          },
          snapshot: staleSnap,
          get openRepoIds() {
            return oqOpenIdsSignal.current;
          },
          get openRepoPaths() {
            return oqOpenPathsSignal.current;
          },
          get openWindowsByRepoId() {
            return oqWindowsSignal.current;
          },
          autoLoadOnOpen: true,
          listenGlobalShortcut: false,
          listBookmarks: oqListSpy,
          onSnapshotChange: oqSnapshotSyncSpy,
        },
      });
      flushSync();
      expect(oqListSpy).toHaveBeenCalledTimes(0);

      // 首次打开：即使已传入非空 staleSnap，仍必须调用 listBookmarks 刷新权威快照
      oqOpenSignal.current = true;
      flushSync();
      await flushMicrotasks(8);
      flushSync();
      expect(oqListSpy).toHaveBeenCalledTimes(1);
      expect(oqSnapshotSyncSpy).toHaveBeenCalledTimes(1);
      expect(host.getTextContent(oqRoot)).toContain('Delta Fresh Recent');
      expect(
        host.findByTestId(oqRoot, 'open-quickly-focused-badge'),
      ).not.toBeNull();

      // 外部窗口关闭清理后，已打开徽标必须立即消失（对话框与候选项仍在场，断言非空过）
      oqOpenIdsSignal.current = [];
      oqOpenPathsSignal.current = [];
      oqWindowsSignal.current = {};
      flushSync();
      expect(host.findByTestId(oqRoot, 'open-quickly-dialog')).not.toBeNull();
      expect(host.findByTestId(oqRoot, 'open-quickly-option-0')).not.toBeNull();
      expect(host.findByTestId(oqRoot, 'open-quickly-focused-badge')).toBeNull();

      // 关闭再重新打开：必须再次刷新权威快照并展示最新最近记录
      oqOpenSignal.current = false;
      flushSync();
      oqOpenSignal.current = true;
      flushSync();
      await flushMicrotasks(8);
      flushSync();
      expect(oqListSpy).toHaveBeenCalledTimes(2);
      expect(host.getTextContent(oqRoot)).toContain('Epsilon Latest Recent');

      // 独立模式 OpenQuickly 收到 ReservedConcurrent 绝不标记为已打开
      const standaloneOpenSignal = fromStore(writable<boolean>(true));
      const standaloneRoot = host.createHostRoot();
      mountedStandaloneOq = mount(ClientOpenQuickly, {
        target: standaloneRoot,
        renderer: host.renderer,
        props: {
          get open() {
            return standaloneOpenSignal.current;
          },
          snapshot: staleSnap,
          autoLoadOnOpen: false,
          listenGlobalShortcut: false,
          focusOrOpenRepo: async (req) => ({
            outcome: 'ReservedConcurrent',
            windowLabel: 'repo-window-reserved',
            repoId: 'repo-alpha',
            canonicalWorktreePath: req.path,
            canonicalGitDirPath: `${req.path}/.git`,
            snapshot: null,
          }),
          onClose: () => {
            standaloneOpenSignal.current = false;
          },
        },
      });
      flushSync();
      const firstOpt = host.findByTestId(standaloneRoot, 'open-quickly-option-0');
      expect(firstOpt).not.toBeNull();
      host.dispatchEvent(firstOpt!, 'click');
      await flushMicrotasks(8);
      flushSync();
      standaloneOpenSignal.current = true;
      flushSync();
      expect(
        host.findByTestId(standaloneRoot, 'open-quickly-dialog'),
      ).not.toBeNull();
      expect(
        host.findByTestId(standaloneRoot, 'open-quickly-option-0'),
      ).not.toBeNull();
      expect(
        host.findByTestId(standaloneRoot, 'open-quickly-focused-badge'),
      ).toBeNull();

      // 3. 挂载 Bookmarks.svelte：传入初始 snapshot 后挂载及每次 active 重新激活均刷新权威快照，且响应外部窗口清理
      let bmListCalls = 0;
      const bmListSpy = vi.fn(async () => {
        bmListCalls += 1;
        return bmListCalls === 1
          ? structuredClone(freshSnap1)
          : structuredClone(freshSnap2);
      });
      const bmActiveSignal = fromStore(writable<boolean>(true));
      const bmOpenIdsSignal = fromStore(writable<readonly string[]>(['repo-alpha']));
      const bmOpenPathsSignal = fromStore(
        writable<readonly string[]>(['/tmp/turret-isolated/alpha']),
      );
      const bmWindowsSignal = fromStore(
        writable<Readonly<Record<string, string>>>({ 'repo-alpha': 'repo-window-1' }),
      );

      const ClientBookmarks = await compileClientSvelteComponent<{
        snapshot?: BookmarkStoreSnapshot | null;
        autoLoad?: boolean;
        active?: boolean;
        openRepoIds?: readonly string[];
        openRepoPaths?: readonly string[];
        openWindowsByRepoId?: Readonly<Record<string, string>>;
        listBookmarks?: () => Promise<BookmarkStoreSnapshot>;
      }>('src/components/bookmarks/Bookmarks.svelte', host.renderer);

      const bmRoot = host.createHostRoot();
      mountedBm = mount(ClientBookmarks, {
        target: bmRoot,
        renderer: host.renderer,
        props: {
          snapshot: staleSnap,
          autoLoad: true,
          get active() {
            return bmActiveSignal.current;
          },
          get openRepoIds() {
            return bmOpenIdsSignal.current;
          },
          get openRepoPaths() {
            return bmOpenPathsSignal.current;
          },
          get openWindowsByRepoId() {
            return bmWindowsSignal.current;
          },
          listBookmarks: bmListSpy,
        },
      });
      flushSync();
      await flushMicrotasks(8);
      flushSync();
      expect(bmListSpy).toHaveBeenCalledTimes(1);
      expect(host.getTextContent(bmRoot)).toContain('Delta Fresh Recent');
      expect(
        host.findByTestId(bmRoot, 'bookmark-open-badge-bm-alpha'),
      ).not.toBeNull();

      // 外部清理已关闭窗口后，「已打开 · 聚焦窗口」徽标立即消失（书签行仍在场，断言非空过）
      bmOpenIdsSignal.current = [];
      bmOpenPathsSignal.current = [];
      bmWindowsSignal.current = {};
      flushSync();
      expect(host.findByTestId(bmRoot, 'bookmark-item-bm-alpha')).not.toBeNull();
      expect(host.findByTestId(bmRoot, 'bookmark-open-badge-bm-alpha')).toBeNull();

      // 切离后再次激活 active=true，必须触发新一轮权威快照刷新
      bmActiveSignal.current = false;
      flushSync();
      bmActiveSignal.current = true;
      flushSync();
      await flushMicrotasks(8);
      flushSync();
      expect(bmListSpy).toHaveBeenCalledTimes(2);
      expect(host.getTextContent(bmRoot)).toContain('Epsilon Latest Recent');
    } finally {
      if (mountedBm !== null) {
        await unmount(mountedBm);
      }
      if (mountedStandaloneOq !== null) {
        await unmount(mountedStandaloneOq);
      }
      if (mountedOq !== null) {
        await unmount(mountedOq);
      }
      restoreGlobals();
    }
  });

  it('P2-3：Bookmarks 控制器区分通知来源分类，suppressHostHandledNotices 去重宿主已接管提示且不影响独立渲染与内部反馈', async () => {
    const initialSnap: BookmarkStoreSnapshot = {
      schemaVersion: 1,
      folders: [],
      bookmarks: [
        {
          id: 'bm-dedup',
          name: 'Dedup Repo',
          worktreePath: '/tmp/turret-isolated/dedup',
          canonicalGitDirPath: '/tmp/turret-isolated/dedup/.git',
          folderId: null,
          sortOrder: 0,
          addedAtMs: 1_766_000_000_000,
          summary: {
            repoId: 'repo-dedup',
            headRef: 'refs/heads/main',
            ahead: 0,
            behind: 0,
            diverged: false,
            dirty: false,
            lastFetchTimestampMs: null,
          },
        },
      ],
      recents: [],
    };
    const afterFolderSnap: BookmarkStoreSnapshot = {
      ...initialSnap,
      folders: [
        {
          id: 'fld-1',
          name: 'Workspace',
          parentId: null,
          sortOrder: 0,
        },
      ],
    };

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mountedStandalone: Record<string, unknown> | null = null;
    let mountedHosted: Record<string, unknown> | null = null;

    try {
      const ClientBookmarks = await compileClientSvelteComponent<{
        controller?: BookmarksController;
        autoLoad?: boolean;
        suppressHostHandledNotices?: boolean;
      }>('src/components/bookmarks/Bookmarks.svelte', host.renderer);

      // 1. 独立渲染（默认 suppressHostHandledNotices=false）：打开新窗口正常展示面板内提示横幅
      const standaloneCtrl = createBookmarksController({
        initialSnapshot: initialSnap,
        focusOrOpenRepo: async () => ({
          outcome: 'OpenedNew',
          windowLabel: 'repo-window-standalone',
          repoId: 'repo-dedup',
          canonicalWorktreePath: '/tmp/turret-isolated/dedup',
          canonicalGitDirPath: '/tmp/turret-isolated/dedup/.git',
          snapshot: makeRepoSnapshot({ repoId: 'repo-dedup' }),
        }),
      });
      const standaloneRoot = host.createHostRoot();
      mountedStandalone = mount(ClientBookmarks, {
        target: standaloneRoot,
        renderer: host.renderer,
        props: { controller: standaloneCtrl, autoLoad: false },
      });
      flushSync();

      await standaloneCtrl.openRepo('/tmp/turret-isolated/dedup');
      flushSync();
      expect(standaloneCtrl.getState().lastNoticeCategory).toBe('repo_open');
      const standaloneBanner = host.findByTestId(standaloneRoot, 'bookmarks-notice-banner');
      expect(standaloneBanner).not.toBeNull();
      expect(host.getTextContent(standaloneBanner!)).toContain('repo-window-standalone');

      // 2. 宿主托管模式（suppressHostHandledNotices=true）：打开新窗抑制面板重复横幅，但新建文件夹等内部操作仍正常显示横幅
      const hostedCtrl = createBookmarksController({
        initialSnapshot: initialSnap,
        focusOrOpenRepo: async () => ({
          outcome: 'OpenedNew',
          windowLabel: 'repo-window-hosted',
          repoId: 'repo-dedup',
          canonicalWorktreePath: '/tmp/turret-isolated/dedup',
          canonicalGitDirPath: '/tmp/turret-isolated/dedup/.git',
          snapshot: makeRepoSnapshot({ repoId: 'repo-dedup' }),
        }),
        mutateBookmarks: async () => afterFolderSnap,
      });
      const hostedRoot = host.createHostRoot();
      mountedHosted = mount(ClientBookmarks, {
        target: hostedRoot,
        renderer: host.renderer,
        props: {
          controller: hostedCtrl,
          autoLoad: false,
          suppressHostHandledNotices: true,
        },
      });
      flushSync();

      await hostedCtrl.openRepo('/tmp/turret-isolated/dedup');
      flushSync();
      expect(hostedCtrl.getState().lastNoticeCategory).toBe('repo_open');
      expect(hostedCtrl.getState().lastNotice).toContain('repo-window-hosted');
      expect(host.findByTestId(hostedRoot, 'bookmarks-notice-banner')).toBeNull();

      // 书签面板内部操作（新建文件夹）归类为 'general'，面板横幅正常展示
      await hostedCtrl.createFolder('Workspace', null);
      flushSync();
      expect(hostedCtrl.getState().lastNoticeCategory).toBe('general');
      const internalBanner = host.findByTestId(hostedRoot, 'bookmarks-notice-banner');
      expect(internalBanner).not.toBeNull();
      expect(host.getTextContent(internalBanner!)).toContain('Workspace');

      standaloneCtrl.dispose();
      hostedCtrl.dispose();
    } finally {
      if (mountedHosted !== null) {
        await unmount(mountedHosted);
      }
      if (mountedStandalone !== null) {
        await unmount(mountedStandalone);
      }
      restoreGlobals();
    }
  });

  it('P2-06 & P2-10：初始化自动开窗（含同路径前端并发去重）保留默认分支，且含「错误」「冲突」分支名绝不被误判为失败或冲突', async () => {
    const { createBookmarkCloneWorkflow } = await import(
      '../../src/app/bookmark-clone-workflow'
    );
    const { createShellViewState } = await import(
      '../../src/app/shell-view-state.svelte'
    );
    const { formatShellNoticePlainText } = await import(
      '../../src/app/branch-operation-feedback'
    );
    const { default: ShellNotices } = await import(
      '../../src/app/ShellNotices.svelte'
    );
    const baseSnap: BookmarkStoreSnapshot = {
      schemaVersion: 1,
      folders: [],
      bookmarks: [],
      recents: [],
    };
    const initTargetPath = '/tmp/turret-isolated/init-auto-open';
    const afterAddSnap: BookmarkStoreSnapshot = {
      schemaVersion: 1,
      folders: [],
      bookmarks: [
        {
          id: 'bm-init-1',
          name: 'init-auto-open',
          worktreePath: initTargetPath,
          canonicalGitDirPath: `${initTargetPath}/.git`,
          folderId: null,
          sortOrder: 0,
          addedAtMs: 1_766_000_000_000,
          summary: null,
        },
      ],
      recents: [],
    };

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mountedStandalone: Record<string, unknown> | null = null;
    let mountedHosted: Record<string, unknown> | null = null;
    let mountedNoInitHandler: Record<string, unknown> | null = null;

    try {
      const ClientBookmarks = await compileClientSvelteComponent<{
        controller?: BookmarksController;
        autoLoad?: boolean;
        suppressHostHandledNotices?: boolean;
        onRepoInitialized?: (response: InitRepoResponse) => void;
      }>('src/components/bookmarks/Bookmarks.svelte', host.renderer);

      const createWorkflowWithShellState = () => {
        const ui = createShellViewState();
        let extRegistry: {
          windowsByRepoId: Readonly<Record<string, string>>;
          pathsByRepoId: Readonly<Record<string, readonly string[]>>;
        } = {
          windowsByRepoId: {},
          pathsByRepoId: {},
        };
        const workflow = createBookmarkCloneWorkflow({
          isShellMounted: () => true,
          getWindowLabel: () => 'main',
          getActiveView: () => 'bookmarks',
          getExternalOpenWindowRegistry: () => extRegistry,
          setExternalOpenWindowRegistry: (next) => {
            extRegistry = {
              windowsByRepoId: { ...next.windowsByRepoId },
              pathsByRepoId: { ...next.pathsByRepoId },
            };
          },
          setBookmarksSnapshot: () => {},
          setExternalBookmarksSnapshot: () => {},
          getOpenQuicklyGeneration: () => 0,
          setOpenQuicklyGeneration: () => {},
          setOpenQuicklyOpen: () => {},
          getPendingCloneRequest: () => null,
          setPendingCloneRequest: () => {},
          getActiveCloneCloseCoordinator: () => null,
          setActiveCloneCloseCoordinator: () => {},
          setNotice: (notice) => {
            ui.setShellNotice(notice);
          },
          sanitizeToolbarError: (err) => err,
          nextOperationId: (prefix) => `${prefix}-1`,
          deriveDefaultBookmarkName: () => 'init-auto-open',
          switchToWorkingCopyView: () => {},
          handleIncomingSnapshot: () => {},
          getActiveRepoLabel: () => null,
        });
        return { ui, workflow };
      };

      // 1. 宿主托管模式（同时绑定 onRepoInitialized 与 onOpenRepo）：初始化后自动开窗合并默认分支与窗口信息至单条 Shell 提示，面板不重复弹双横幅
      const { ui: hostedUi, workflow } = createWorkflowWithShellState();

      const hostedCtrl = createBookmarksController({
        initialSnapshot: baseSnap,
        initRepo: async () => ({
          repoId: 'repo-init-1',
          worktreePath: initTargetPath,
          gitDirPath: `${initTargetPath}/.git`,
          defaultBranch: 'trunk',
          snapshot: makeRepoSnapshot({
            repoId: 'repo-init-1',
            worktreePath: initTargetPath,
            gitDirPath: `${initTargetPath}/.git`,
            headKind: 'Unborn',
            headBranch: 'trunk',
            headOid: null,
          }),
        }),
        mutateBookmarks: async () => afterAddSnap,
        focusOrOpenRepo: async () => ({
          outcome: 'OpenedNew',
          windowLabel: 'repo-window-init',
          repoId: 'repo-init-1',
          canonicalWorktreePath: initTargetPath,
          canonicalGitDirPath: `${initTargetPath}/.git`,
          snapshot: null,
        }),
        onRepoInitialized: (res) => workflow.handleBookmarksRepoInitialized(res),
        onRepoOpened: (res) => workflow.handleBookmarksOpenRepoResult(res),
      });

      const hostedRoot = host.createHostRoot();
      mountedHosted = mount(ClientBookmarks, {
        target: hostedRoot,
        renderer: host.renderer,
        props: {
          controller: hostedCtrl,
          autoLoad: false,
          suppressHostHandledNotices: true,
          onRepoInitialized: (res) => workflow.handleBookmarksRepoInitialized(res),
        },
      });
      flushSync();

      const initRes = await hostedCtrl.initRepo({
        targetPath: initTargetPath,
        defaultBranch: 'trunk',
        addToBookmarks: true,
        openAfterInit: true,
      });
      flushSync();

      expect(initRes.ok).toBe(true);
      expect(initRes.openResult?.initializedDefaultBranch).toBe('trunk');
      expect(hostedUi.activeShellNotice ?? '').toContain('默认分支 trunk');
      expect(hostedUi.activeShellNotice ?? '').toContain('repo-window-init');
      expect(hostedUi.activeShellNoticeMeta?.level).toBe('success');
      expect(host.findByTestId(hostedRoot, 'bookmarks-notice-banner')).toBeNull();

      // 2. P2-06 同路径前端并发开窗去重回归：已有在途 openRepo 时触发 initRepo(openAfterInit=true)，默认分支合并至在途请求且最终提示不丢失默认分支
      const { ui: concurrentUi, workflow: concurrentWorkflow } = createWorkflowWithShellState();
      let resolveInFlightOpen!: (response: WindowFocusResponse) => void;
      let openCallCount = 0;
      const concurrentCtrl = createBookmarksController({
        initialSnapshot: baseSnap,
        initRepo: async () => ({
          repoId: 'repo-init-concurrent',
          worktreePath: initTargetPath,
          gitDirPath: `${initTargetPath}/.git`,
          defaultBranch: 'trunk',
          snapshot: makeRepoSnapshot({
            repoId: 'repo-init-concurrent',
            worktreePath: initTargetPath,
            gitDirPath: `${initTargetPath}/.git`,
            headKind: 'Unborn',
            headBranch: 'trunk',
            headOid: null,
          }),
        }),
        mutateBookmarks: async () => afterAddSnap,
        focusOrOpenRepo: async () => {
          openCallCount += 1;
          if (openCallCount === 1) {
            return await new Promise<WindowFocusResponse>((resolve) => {
              resolveInFlightOpen = resolve;
            });
          }
          return {
            outcome: 'FocusedExisting',
            windowLabel: 'other-window',
            repoId: 'repo-init-concurrent',
            canonicalWorktreePath: initTargetPath,
            canonicalGitDirPath: `${initTargetPath}/.git`,
            snapshot: null,
          };
        },
        onRepoInitialized: (res) => concurrentWorkflow.handleBookmarksRepoInitialized(res),
        onRepoOpened: (res) => concurrentWorkflow.handleBookmarksOpenRepoResult(res),
      });

      // 先发起同路径普通开窗请求并保持在途
      const inFlightOpenPromise = concurrentCtrl.openRepo(initTargetPath);
      // 在途期间触发同路径初始化并自动开窗 -> 命中本地并发去重并真正等待在途共享 Promise，绝不提前返回空响应（P2-01）
      let concurrentInitSettled = false;
      const concurrentInitPromise = concurrentCtrl
        .initRepo({
          targetPath: initTargetPath,
          defaultBranch: 'trunk',
          addToBookmarks: false,
          openAfterInit: true,
        })
        .then((res) => {
          concurrentInitSettled = true;
          return res;
        });
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      expect(openCallCount).toBe(1);
      expect(concurrentInitSettled).toBe(false);

      // 放行在途开窗请求 -> 完成时双方均拿到真实结果且携带合并后的默认分支 trunk 与目标窗口 other-window
      resolveInFlightOpen({
        outcome: 'OpenedNew',
        windowLabel: 'other-window',
        repoId: 'repo-init-concurrent',
        canonicalWorktreePath: initTargetPath,
        canonicalGitDirPath: `${initTargetPath}/.git`,
        snapshot: null,
      });
      const [concurrentInitRes, completedOpenRes] = await Promise.all([
        concurrentInitPromise,
        inFlightOpenPromise,
      ]);
      expect(openCallCount).toBe(1);
      expect(concurrentInitRes.ok).toBe(true);
      expect(concurrentInitRes.openError).toBeNull();
      expect(concurrentInitRes.partialSuccess).toBe(false);
      expect(concurrentInitRes.openResult?.ok).toBe(true);
      expect(concurrentInitRes.openResult?.openedNewWindow).toBe(true);
      expect(concurrentInitRes.openResult?.reservedConcurrent).toBe(false);
      expect(concurrentInitRes.openResult?.response?.repoId).toBe(
        'repo-init-concurrent',
      );
      expect(concurrentInitRes.openResult?.initializedDefaultBranch).toBe(
        'trunk',
      );
      expect(completedOpenRes.ok).toBe(true);
      expect(completedOpenRes.initializedDefaultBranch).toBe('trunk');
      expect(concurrentCtrl.getState().lastNotice ?? '').toContain('默认分支 trunk');
      expect(concurrentCtrl.getState().lastNotice ?? '').toContain('other-window');
      expect(concurrentCtrl.getState().lastNoticeCategory).toBe('repo_init');
      expect(concurrentUi.activeShellNotice ?? '').toContain('默认分支 trunk');
      expect(concurrentUi.activeShellNotice ?? '').toContain('other-window');
      expect(concurrentUi.activeShellNoticeMeta?.level).toBe('success');

      // 随后的下一次普通 openRepo 绝不残留上一次并发合并的默认分支
      const followupOpenRes = await concurrentCtrl.openRepo(initTargetPath);
      expect(followupOpenRes.initializedDefaultBranch).toBeUndefined();
      expect(concurrentUi.activeShellNotice ?? '').not.toContain('默认分支 trunk');
      expect(concurrentUi.activeShellNoticeMeta?.level).toBe('info');
      concurrentCtrl.dispose();

      // 3. P2-10 默认分支名含「错误」与「冲突」关键词时，结构化通知级别绝不被 ShellNotices 误判为 error 或 conflict
      for (const keywordBranch of ['修复错误', '解决冲突']) {
        const { ui: kwUi, workflow: kwWorkflow } = createWorkflowWithShellState();
        const kwCtrl = createBookmarksController({
          initialSnapshot: baseSnap,
          initRepo: async () => ({
            repoId: `repo-kw-${keywordBranch}`,
            worktreePath: initTargetPath,
            gitDirPath: `${initTargetPath}/.git`,
            defaultBranch: keywordBranch,
            snapshot: makeRepoSnapshot({
              repoId: `repo-kw-${keywordBranch}`,
              worktreePath: initTargetPath,
              gitDirPath: `${initTargetPath}/.git`,
              headKind: 'Unborn',
              headBranch: keywordBranch,
              headOid: null,
            }),
          }),
          focusOrOpenRepo: async () => ({
            outcome: 'OpenedNew',
            windowLabel: 'repo-window-kw',
            repoId: `repo-kw-${keywordBranch}`,
            canonicalWorktreePath: initTargetPath,
            canonicalGitDirPath: `${initTargetPath}/.git`,
            snapshot: null,
          }),
          onRepoInitialized: (res) => kwWorkflow.handleBookmarksRepoInitialized(res),
          onRepoOpened: (res) => kwWorkflow.handleBookmarksOpenRepoResult(res),
        });

        await kwCtrl.initRepo({
          targetPath: initTargetPath,
          defaultBranch: keywordBranch,
          addToBookmarks: false,
          openAfterInit: true,
        });

        expect(kwUi.activeShellNoticeMeta).not.toBeNull();
        expect(kwUi.activeShellNoticeMeta?.level).toBe('success');
        expect(kwUi.activeShellNoticeMeta?.category).toBe('success');
        expect(formatShellNoticePlainText(kwUi.activeShellNoticeMeta!)).toContain(
          `默认分支 ${keywordBranch}`,
        );

        const renderedNoticeHtml = render(ShellNotices, {
          props: {
            showRecovery: false,
            recoveryReason: null,
            notice: kwUi.activeShellNotice,
            noticeMeta: kwUi.activeShellNoticeMeta,
            onRecover: () => {},
            onDismissNotice: () => {},
          },
        }).body;
        expect(renderedNoticeHtml).toContain('data-notice-level="success"');
        expect(renderedNoticeHtml).not.toContain('data-notice-level="error"');
        expect(renderedNoticeHtml).not.toContain('data-notice-category="conflict"');
        expect(renderedNoticeHtml).not.toContain('>失败</span>');
        expect(renderedNoticeHtml).not.toContain('>冲突待处理</span>');
        expect(renderedNoticeHtml).toContain(`默认分支 ${keywordBranch}`);

        // ReservedConcurrent 场景下同样绝不被关键词误判为错误或冲突
        kwWorkflow.applyWindowFocusRepoResult(
          {
            outcome: 'ReservedConcurrent',
            windowLabel: 'repo-window-kw',
            repoId: `repo-kw-${keywordBranch}`,
            canonicalWorktreePath: initTargetPath,
            canonicalGitDirPath: `${initTargetPath}/.git`,
            snapshot: null,
          },
          {
            focusedExistingWindow: false,
            openedNewWindow: false,
            reservedConcurrent: true,
            initializedDefaultBranch: keywordBranch,
          },
        );
        expect(kwUi.activeShellNoticeMeta?.level).toBe('info');
        expect(kwUi.activeShellNoticeMeta?.category).toBeUndefined();
        const reservedHtml = render(ShellNotices, {
          props: {
            showRecovery: false,
            recoveryReason: null,
            notice: kwUi.activeShellNotice,
            noticeMeta: kwUi.activeShellNoticeMeta,
            onRecover: () => {},
            onDismissNotice: () => {},
          },
        }).body;
        expect(reservedHtml).toContain('data-notice-level="info"');
        expect(reservedHtml).not.toContain('data-notice-level="error"');
        expect(reservedHtml).not.toContain('data-notice-category="conflict"');
        kwCtrl.dispose();
      }

      // 4. 独立渲染模式（suppressHostHandledNotices=false）：面板内横幅同样合并默认分支与窗口名
      const standaloneCtrl = createBookmarksController({
        initialSnapshot: baseSnap,
        initRepo: async () => ({
          repoId: 'repo-init-2',
          worktreePath: initTargetPath,
          gitDirPath: `${initTargetPath}/.git`,
          defaultBranch: 'develop',
          snapshot: makeRepoSnapshot({
            repoId: 'repo-init-2',
            worktreePath: initTargetPath,
            gitDirPath: `${initTargetPath}/.git`,
            headKind: 'Unborn',
            headBranch: 'develop',
            headOid: null,
          }),
        }),
        mutateBookmarks: async () => afterAddSnap,
        focusOrOpenRepo: async () => ({
          outcome: 'OpenedNew',
          windowLabel: 'repo-window-standalone-init',
          repoId: 'repo-init-2',
          canonicalWorktreePath: initTargetPath,
          canonicalGitDirPath: `${initTargetPath}/.git`,
          snapshot: null,
        }),
      });
      const standaloneRoot = host.createHostRoot();
      mountedStandalone = mount(ClientBookmarks, {
        target: standaloneRoot,
        renderer: host.renderer,
        props: {
          controller: standaloneCtrl,
          autoLoad: false,
          suppressHostHandledNotices: false,
        },
      });
      flushSync();

      await standaloneCtrl.initRepo({
        targetPath: initTargetPath,
        defaultBranch: 'develop',
        addToBookmarks: false,
        openAfterInit: true,
      });
      flushSync();
      const standaloneNotice = host.findByTestId(standaloneRoot, 'bookmarks-notice-banner');
      expect(standaloneNotice).not.toBeNull();
      expect(host.getTextContent(standaloneNotice!)).toContain('默认分支 develop');
      expect(host.getTextContent(standaloneNotice!)).toContain('repo-window-standalone-init');

      // 5. 宿主仅开启 suppressHostHandledNotices=true 但未传入 onRepoInitialized 时，绝不误吞面板内初始化默认分支提示
      const noInitHandlerCtrl = createBookmarksController({
        initialSnapshot: baseSnap,
        initRepo: async () => ({
          repoId: 'repo-init-3',
          worktreePath: initTargetPath,
          gitDirPath: `${initTargetPath}/.git`,
          defaultBranch: 'release',
          snapshot: makeRepoSnapshot({
            repoId: 'repo-init-3',
            worktreePath: initTargetPath,
            gitDirPath: `${initTargetPath}/.git`,
            headKind: 'Unborn',
            headBranch: 'release',
            headOid: null,
          }),
        }),
      });
      const noInitRoot = host.createHostRoot();
      mountedNoInitHandler = mount(ClientBookmarks, {
        target: noInitRoot,
        renderer: host.renderer,
        props: {
          controller: noInitHandlerCtrl,
          autoLoad: false,
          suppressHostHandledNotices: true,
        },
      });
      flushSync();

      await noInitHandlerCtrl.initRepo({
        targetPath: initTargetPath,
        defaultBranch: 'release',
        addToBookmarks: false,
        openAfterInit: false,
      });
      flushSync();
      const preservedBanner = host.findByTestId(noInitRoot, 'bookmarks-notice-banner');
      expect(preservedBanner).not.toBeNull();
      expect(host.getTextContent(preservedBanner!)).toContain('默认分支 release');

      hostedCtrl.dispose();
      standaloneCtrl.dispose();
      noInitHandlerCtrl.dispose();
    } finally {
      if (mountedNoInitHandler !== null) {
        await unmount(mountedNoInitHandler);
      }
      if (mountedHosted !== null) {
        await unmount(mountedHosted);
      }
      if (mountedStandalone !== null) {
        await unmount(mountedStandalone);
      }
      restoreGlobals();
    }
  });

  it('P2-06 / P2-10 / P2-12：等价路径并发保留默认分支、macOS 反斜杠路径隔离、尾随空格路径通知不误判、书签失败不被开窗成功清除', async () => {
    const { default: ShellNotices } = await import(
      '../../src/app/ShellNotices.svelte'
    );
    const {
      formatShellNoticePlainText,
      resolveShellNoticeViewModel,
    } = await import('../../src/app/branch-operation-feedback');
    const { createBookmarkCloneWorkflow } = await import(
      '../../src/app/bookmark-clone-workflow'
    );
    const { createShellViewState } = await import(
      '../../src/app/shell-view-state.svelte'
    );
    const { normalizeBookmarkPathKey } = await import(
      '../../src/components/bookmarks/Bookmarks.helpers'
    );
    const {
      compileClientSvelteComponent,
      createInMemorySvelteRenderer,
      flushSync,
      mount,
      unmount,
    } = await import('../ui/a-shared');

    const createWorkflowWithShellState = () => {
      const ui = createShellViewState();
      const workflow = createBookmarkCloneWorkflow({
        isShellMounted: () => true,
        getWindowLabel: () => 'main',
        getActiveView: () => 'bookmarks',
        getExternalOpenWindowRegistry: () => ui.externalOpenWindowRegistry,
        setExternalOpenWindowRegistry: (next) => {
          ui.externalOpenWindowRegistry = next;
        },
        setBookmarksSnapshot: (next) => {
          ui.bookmarksSnapshot = next;
        },
        setExternalBookmarksSnapshot: (next) => {
          ui.externalBookmarksSnapshot = next;
        },
        getOpenQuicklyGeneration: () => ui.openQuicklyGeneration,
        setOpenQuicklyGeneration: (next) => {
          ui.openQuicklyGeneration = next;
        },
        setOpenQuicklyOpen: (open) => {
          ui.openQuicklyOpen = open;
        },
        getPendingCloneRequest: () => ui.pendingCloneRequest,
        setPendingCloneRequest: (next) => {
          ui.pendingCloneRequest = next;
        },
        getActiveCloneCloseCoordinator: () => ui.activeCloneCloseCoordinator,
        setActiveCloneCloseCoordinator: (next) => {
          ui.activeCloneCloseCoordinator = next;
        },
        setNotice: (notice) => {
          ui.setShellNotice(notice);
        },
        sanitizeToolbarError: (err) => err,
        nextOperationId: (prefix) => `${prefix}-op-1`,
        deriveDefaultBookmarkName: () => 'init-repo',
        switchToWorkingCopyView: () => {},
        handleIncomingSnapshot: () => {},
        getActiveRepoLabel: () => null,
      });
      return { ui, workflow };
    };

    const baseSnap: BookmarkStoreSnapshot = {
      schemaVersion: 1,
      folders: [],
      bookmarks: [],
      recents: [],
    };

    // 1. P2-06a：等价路径并发复现——初始化 /tmp/repo 返回 /private/tmp/repo -> 暂停添加书签 -> 普通开窗以 /tmp/repo 进入在途 -> 恢复后自动开窗 -> 最终通知保留默认分支
    {
      const { ui, workflow } = createWorkflowWithShellState();
      let resolveAddBookmark!: (snap: BookmarkStoreSnapshot) => void;
      let addBookmarkStarted!: () => void;
      const addBookmarkStartedPromise = new Promise<void>((resolve) => {
        addBookmarkStarted = resolve;
      });
      let resolveOrdinaryOpen!: (res: WindowFocusResponse) => void;
      let focusCallCount = 0;

      const ctrl = createBookmarksController({
        platform: 'macos',
        initialSnapshot: baseSnap,
        initRepo: async () => ({
          repoId: 'repo-symlink-canonical',
          worktreePath: '/private/tmp/repo',
          gitDirPath: '/private/tmp/repo/.git',
          defaultBranch: 'trunk',
          snapshot: makeRepoSnapshot({
            repoId: 'repo-symlink-canonical',
            worktreePath: '/private/tmp/repo',
            gitDirPath: '/private/tmp/repo/.git',
            headKind: 'Unborn',
            headBranch: 'trunk',
            headOid: null,
          }),
        }),
        mutateBookmarks: async () => {
          addBookmarkStarted();
          return await new Promise<BookmarkStoreSnapshot>((resolve) => {
            resolveAddBookmark = resolve;
          });
        },
        focusOrOpenRepo: async () => {
          focusCallCount += 1;
          return await new Promise<WindowFocusResponse>((resolve) => {
            resolveOrdinaryOpen = resolve;
          });
        },
        onRepoInitialized: (res, meta) =>
          workflow.handleBookmarksRepoInitialized(res, meta),
        onRepoOpened: (res) => workflow.handleBookmarksOpenRepoResult(res),
      });

      let initSettled = false;
      const initPromise = ctrl
        .initRepo({
          targetPath: '/tmp/repo',
          defaultBranch: 'trunk',
          addToBookmarks: true,
          openAfterInit: true,
        })
        .then((res) => {
          initSettled = true;
          return res;
        });
      await addBookmarkStartedPromise;

      // 添加书签暂停期间，普通开窗以等价路径 /tmp/repo 进入在途状态
      const ordinaryOpenPromise = ctrl.openRepo('/tmp/repo');

      // 恢复添加书签，初始化流程以规范路径 /private/tmp/repo 自动开窗，必须真正等待唯一在途 Promise 而非提前完成（P2-01）
      resolveAddBookmark({
        ...baseSnap,
        bookmarks: [
          {
            id: 'bm-symlink-1',
            name: 'repo',
            worktreePath: '/private/tmp/repo',
            canonicalGitDirPath: '/private/tmp/repo/.git',
            folderId: null,
            sortOrder: 0,
            addedAtMs: 1_766_000_000_000,
            summary: null,
          },
        ],
      });
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      expect(initSettled).toBe(false);
      expect(focusCallCount).toBe(1);

      // 放行普通开窗请求，后端返回规范路径与相同 repoId
      resolveOrdinaryOpen({
        outcome: 'OpenedNew',
        windowLabel: 'other',
        repoId: 'repo-symlink-canonical',
        canonicalWorktreePath: '/private/tmp/repo',
        canonicalGitDirPath: '/private/tmp/repo/.git',
        snapshot: null,
      });
      const [initRes, openRes] = await Promise.all([
        initPromise,
        ordinaryOpenPromise,
      ]);
      expect(initRes.ok).toBe(true);
      expect(initRes.bookmarkAdded).toBe(true);
      expect(initRes.openError).toBeNull();
      expect(initRes.partialSuccess).toBe(false);
      expect(initRes.openResult?.ok).toBe(true);
      expect(initRes.openResult?.openedNewWindow).toBe(true);
      expect(initRes.openResult?.reservedConcurrent).toBe(false);
      expect(initRes.openResult?.response?.repoId).toBe(
        'repo-symlink-canonical',
      );
      expect(focusCallCount).toBe(1);
      expect(openRes.ok).toBe(true);
      expect(openRes.initializedDefaultBranch).toBe('trunk');
      expect(ctrl.getState().lastNotice ?? '').toContain('默认分支 trunk');
      expect(ctrl.getState().lastNotice ?? '').toContain('other');
      expect(ui.activeShellNotice ?? '').toContain('默认分支 trunk');
      expect(ui.activeShellNotice ?? '').toContain('other');
      expect(ui.activeShellNoticeMeta?.level).toBe('success');
      ctrl.dispose();
    }

    // 2. P2-06b & P2-04：POSIX/macOS 反斜杠合法目录名隔离与按 repoId 校验防误串默认分支（显式指定平台，避免受运行宿主影响）
    {
      expect(normalizeBookmarkPathKey('/tmp/dir\\repo', 'macos')).toBe(
        '/tmp/dir\\repo',
      );
      expect(normalizeBookmarkPathKey('/tmp/dir/repo', 'macos')).toBe(
        '/tmp/dir/repo',
      );
      expect(normalizeBookmarkPathKey('/tmp/dir\\repo', 'macos')).not.toBe(
        normalizeBookmarkPathKey('/tmp/dir/repo', 'macos'),
      );
      // Windows 宿主下盘符路径正常归一分隔符
      expect(normalizeBookmarkPathKey('C:\\work\\repo\\', 'windows')).toBe(
        'C:/work/repo',
      );

      const { ui, workflow } = createWorkflowWithShellState();
      let resolveSlashOpen!: (res: WindowFocusResponse) => void;
      let resolveBackslashOpen!: (res: WindowFocusResponse) => void;
      const requestedPaths: string[] = [];

      const ctrl = createBookmarksController({
        platform: 'macos',
        initialSnapshot: baseSnap,
        initRepo: async () => ({
          repoId: 'repo-backslash-dir',
          worktreePath: '/tmp/dir\\repo',
          gitDirPath: '/tmp/dir\\repo/.git',
          defaultBranch: 'bs-main',
          snapshot: makeRepoSnapshot({
            repoId: 'repo-backslash-dir',
            worktreePath: '/tmp/dir\\repo',
            gitDirPath: '/tmp/dir\\repo/.git',
            headKind: 'Unborn',
            headBranch: 'bs-main',
            headOid: null,
          }),
        }),
        focusOrOpenRepo: async (req) => {
          requestedPaths.push(req.path);
          if (req.path === '/tmp/dir/repo') {
            return await new Promise<WindowFocusResponse>((resolve) => {
              resolveSlashOpen = resolve;
            });
          }
          return await new Promise<WindowFocusResponse>((resolve) => {
            resolveBackslashOpen = resolve;
          });
        },
        onRepoInitialized: (res, meta) =>
          workflow.handleBookmarksRepoInitialized(res, meta),
        onRepoOpened: (res) => workflow.handleBookmarksOpenRepoResult(res),
      });

      const slashOpenPromise = ctrl.openRepo('/tmp/dir/repo');
      const initBackslashPromise = ctrl.initRepo({
        targetPath: '/tmp/dir\\repo',
        defaultBranch: 'bs-main',
        addToBookmarks: false,
        openAfterInit: true,
      });

      // 两个不同目录均发起真实开窗，绝不因错误替换反斜杠而合并去重
      await Promise.resolve();
      await Promise.resolve();
      expect(requestedPaths).toEqual(['/tmp/dir/repo', '/tmp/dir\\repo']);

      resolveBackslashOpen({
        outcome: 'OpenedNew',
        windowLabel: 'win-backslash',
        repoId: 'repo-backslash-dir',
        canonicalWorktreePath: '/tmp/dir\\repo',
        canonicalGitDirPath: '/tmp/dir\\repo/.git',
        snapshot: null,
      });
      const initBackslashRes = await initBackslashPromise;
      expect(initBackslashRes.openResult?.initializedDefaultBranch).toBe('bs-main');

      // /tmp/dir/repo 返回不同 repoId，绝不继承 /tmp/dir\repo 的初始化默认分支
      resolveSlashOpen({
        outcome: 'OpenedNew',
        windowLabel: 'win-slash',
        repoId: 'repo-slash-dir',
        canonicalWorktreePath: '/tmp/dir/repo',
        canonicalGitDirPath: '/tmp/dir/repo/.git',
        snapshot: null,
      });
      const slashOpenRes = await slashOpenPromise;
      expect(slashOpenRes.initializedDefaultBranch).toBeUndefined();
      expect(ui.activeShellNotice ?? '').not.toContain('bs-main');
      expect(ui.activeShellNoticeMeta?.level).toBe('info');
      ctrl.dispose();
    }

    // 3. P2-10：默认分支「修复错误」「解决冲突」且仓库路径带尾随空格 "/tmp/repo " 时，结构化通知与兼容路径均保持 success 不退回关键词推断
    for (const branchName of ['修复错误', '解决冲突']) {
      const trailingSpacePath = '/tmp/repo ';
      const { ui, workflow } = createWorkflowWithShellState();
      const ctrl = createBookmarksController({
        initialSnapshot: baseSnap,
        initRepo: async () => ({
          repoId: `repo-space-${branchName}`,
          worktreePath: trailingSpacePath,
          gitDirPath: `${trailingSpacePath}/.git`,
          defaultBranch: branchName,
          snapshot: makeRepoSnapshot({
            repoId: `repo-space-${branchName}`,
            worktreePath: trailingSpacePath,
            gitDirPath: `${trailingSpacePath}/.git`,
            headKind: 'Unborn',
            headBranch: branchName,
            headOid: null,
          }),
        }),
        focusOrOpenRepo: async () => ({
          outcome: 'OpenedNew',
          windowLabel: 'win-space',
          repoId: `repo-space-${branchName}`,
          canonicalWorktreePath: trailingSpacePath,
          canonicalGitDirPath: `${trailingSpacePath}/.git`,
          snapshot: null,
        }),
        onRepoInitialized: (res, meta) =>
          workflow.handleBookmarksRepoInitialized(res, meta),
        onRepoOpened: (res) => workflow.handleBookmarksOpenRepoResult(res),
      });

      await ctrl.initRepo({
        targetPath: trailingSpacePath,
        defaultBranch: branchName,
        addToBookmarks: false,
        openAfterInit: true,
      });

      expect(ui.activeShellNoticeMeta).not.toBeNull();
      expect(ui.activeShellNoticeMeta?.id).toBeGreaterThan(0);
      expect(ui.activeShellNoticeMeta?.level).toBe('success');
      expect(ui.activeShellNoticeMeta?.category).toBe('success');
      expect(ui.activeShellNotice).toBe(
        formatShellNoticePlainText(ui.activeShellNoticeMeta!),
      );
      expect(ui.activeShellNotice?.endsWith(trailingSpacePath)).toBe(true);

      // 兼容模式（传入 string + noticeMeta）与直传结构化对象模式均保持 success，绝不误判为 error 或 conflict
      const resolvedFromString = resolveShellNoticeViewModel(
        ui.activeShellNotice,
        ui.activeShellNoticeMeta,
      );
      expect(resolvedFromString?.level).toBe('success');
      expect(resolvedFromString?.category).toBe('success');
      expect(resolvedFromString?.message.endsWith(trailingSpacePath)).toBe(true);

      for (const noticeProp of [ui.activeShellNoticeMeta, ui.activeShellNotice]) {
        const html = render(ShellNotices, {
          props: {
            showRecovery: false,
            recoveryReason: null,
            notice: noticeProp,
            noticeMeta: ui.activeShellNoticeMeta,
            onRecover: () => {},
            onDismissNotice: () => {},
          },
        }).body;
        expect(html).toContain('data-notice-level="success"');
        expect(html).toContain('data-notice-category="success"');
        expect(html).not.toContain('data-notice-level="error"');
        expect(html).not.toContain('data-notice-category="conflict"');
      }
      ctrl.dispose();
    }

    // 4. P2-12：初始化成功 + 添加书签返回「书签分组不存在」+ 自动开窗成功 -> 控制器与界面完整保留并呈现书签未保存告警/错误，绝不被开窗成功清除
    {
      const host = createInMemorySvelteRenderer();
      const restoreGlobals = host.installDomGlobals();
      let mountedPanel: Record<string, unknown> | null = null;
      try {
        const ClientBookmarks = await compileClientSvelteComponent<{
          controller?: BookmarksController;
          autoLoad?: boolean;
          suppressHostHandledNotices?: boolean;
          onRepoInitialized?: (
            response: InitRepoResponse,
            meta?: { bookmarkAdded: boolean; bookmarkError: CommandError | null },
          ) => void;
          onOpenRepo?: (result: BookmarksOpenRepoResult) => void;
        }>('src/components/bookmarks/Bookmarks.svelte', host.renderer);

        const { ui, workflow } = createWorkflowWithShellState();
        const ctrl = createBookmarksController({
          initialSnapshot: baseSnap,
          initRepo: async () => ({
            repoId: 'repo-init-partial-p212',
            worktreePath: '/tmp/turret-isolated/init-partial-p212',
            gitDirPath: '/tmp/turret-isolated/init-partial-p212/.git',
            defaultBranch: 'main',
            snapshot: makeRepoSnapshot({
              repoId: 'repo-init-partial-p212',
              worktreePath: '/tmp/turret-isolated/init-partial-p212',
              gitDirPath: '/tmp/turret-isolated/init-partial-p212/.git',
              headKind: 'Unborn',
              headBranch: 'main',
              headOid: null,
            }),
          }),
          mutateBookmarks: async () => {
            throw {
              code: 'InvalidInput',
              message: '书签分组不存在',
              retryable: false,
              details: { field: 'folderId' },
            };
          },
          focusOrOpenRepo: async () => ({
            outcome: 'OpenedNew',
            windowLabel: 'repo-window-p212',
            repoId: 'repo-init-partial-p212',
            canonicalWorktreePath: '/tmp/turret-isolated/init-partial-p212',
            canonicalGitDirPath: '/tmp/turret-isolated/init-partial-p212/.git',
            snapshot: null,
          }),
          onRepoInitialized: (res, meta) =>
            workflow.handleBookmarksRepoInitialized(res, meta),
          onRepoOpened: (res) => workflow.handleBookmarksOpenRepoResult(res),
        });

        const panelRoot = host.createHostRoot();
        mountedPanel = mount(ClientBookmarks, {
          target: panelRoot,
          renderer: host.renderer,
          props: {
            controller: ctrl,
            autoLoad: false,
            suppressHostHandledNotices: true,
            onRepoInitialized: (res, meta) =>
              workflow.handleBookmarksRepoInitialized(res, meta),
            onOpenRepo: (res) => workflow.handleBookmarksOpenRepoResult(res),
          },
        });
        flushSync();

        const initRes = await ctrl.initRepo({
          targetPath: '/tmp/turret-isolated/init-partial-p212',
          defaultBranch: 'main',
          folderId: 'missing-folder-id',
          addToBookmarks: true,
          openAfterInit: true,
        });
        flushSync();

        // 三步结果分别保留，控制器 lastError 完整保留不被开窗成功清除
        expect(initRes.ok).toBe(true);
        expect(initRes.initResponse?.repoId).toBe('repo-init-partial-p212');
        expect(initRes.bookmarkAdded).toBe(false);
        expect(initRes.bookmarkError?.message).toBe('书签分组不存在');
        expect(initRes.openResult?.ok).toBe(true);
        expect(initRes.openResult?.openedNewWindow).toBe(true);
        expect(initRes.openResult?.initBookmarkError?.message).toBe('书签分组不存在');
        expect(initRes.partialSuccess).toBe(true);
        expect(initRes.error?.message).toBe('书签分组不存在');

        const ctrlState = ctrl.getState();
        expect(ctrlState.lastError).not.toBeNull();
        expect(ctrlState.lastError?.code).toBe('InvalidInput');
        expect(ctrlState.lastError?.message).toContain('已初始化新仓库');
        expect(ctrlState.lastError?.message).toContain('repo-window-p212');
        expect(ctrlState.lastError?.message).toContain('添加到书签失败');
        expect(ctrlState.lastError?.message).toContain('书签分组不存在');
        expect(ctrlState.lastNotice).toBeNull();

        // Bookmarks 面板内清晰呈现错误横幅
        const errorBanner = host.findByTestId(panelRoot, 'bookmarks-error-banner');
        expect(errorBanner).not.toBeNull();
        expect(host.getTextContent(errorBanner!)).toContain('书签分组不存在');
        expect(host.getTextContent(errorBanner!)).toContain('添加到书签失败');
        expect(host.findByTestId(panelRoot, 'bookmarks-notice-banner')).toBeNull();

        // 宿主 ShellNotices 渲染为 warning / partial 告警而非绿色「已完成」
        expect(ui.activeShellNoticeMeta?.level).toBe('warning');
        expect(ui.activeShellNoticeMeta?.category).toBe('partial');
        expect(ui.activeShellNotice ?? '').toContain('repo-window-p212');
        expect(ui.activeShellNotice ?? '').toContain('书签分组不存在');

        const shellHtml = render(ShellNotices, {
          props: {
            showRecovery: false,
            recoveryReason: null,
            notice: ui.activeShellNoticeMeta,
            noticeMeta: ui.activeShellNoticeMeta,
            onRecover: () => {},
            onDismissNotice: () => {},
          },
        }).body;
        expect(shellHtml).toContain('data-notice-level="warning"');
        expect(shellHtml).toContain('data-notice-category="partial"');
        expect(shellHtml).not.toContain('data-notice-level="success"');
        expect(shellHtml).toContain('书签分组不存在');
        ctrl.dispose();
      } finally {
        if (mountedPanel !== null) {
          await unmount(mountedPanel);
        }
        restoreGlobals();
      }
    }
  });

  it('P2-R4-01 / P2-R4-02 / P2-R4-03：自动开窗身份不匹配拒绝误报、初始化别名共享唯一开窗且防迟到倒退、POSIX 宿主不误归一前导反斜杠', async () => {
    const { createShellViewState } = await import(
      '../../src/app/shell-view-state.svelte'
    );
    const { createBookmarkCloneWorkflow } = await import(
      '../../src/app/bookmark-clone-workflow'
    );
    const { normalizeBookmarkPathKey } = await import(
      '../../src/components/bookmarks/Bookmarks.helpers'
    );

    const createWorkflowWithShellState = () => {
      const ui = createShellViewState();
      let extRegistry: {
        windowsByRepoId: Readonly<Record<string, string>>;
        pathsByRepoId: Readonly<Record<string, readonly string[]>>;
      } = {
        windowsByRepoId: {},
        pathsByRepoId: {},
      };
      const workflow = createBookmarkCloneWorkflow({
        isShellMounted: () => true,
        getWindowLabel: () => 'main',
        getActiveView: () => 'bookmarks',
        getExternalOpenWindowRegistry: () => extRegistry,
        setExternalOpenWindowRegistry: (next) => {
          extRegistry = {
            windowsByRepoId: { ...next.windowsByRepoId },
            pathsByRepoId: { ...next.pathsByRepoId },
          };
        },
        setBookmarksSnapshot: () => {},
        setExternalBookmarksSnapshot: () => {},
        getOpenQuicklyGeneration: () => 1,
        setOpenQuicklyGeneration: () => {},
        setOpenQuicklyOpen: () => {},
        getPendingCloneRequest: () => null,
        setPendingCloneRequest: () => {},
        getActiveCloneCloseCoordinator: () => null,
        setActiveCloneCloseCoordinator: () => {},
        setNotice: (notice) => {
          ui.setShellNotice(notice);
        },
        sanitizeToolbarError: (err) => err,
        nextOperationId: (prefix) => `${prefix}-r4-test`,
        deriveDefaultBookmarkName: () => 'r4-repo',
        switchToWorkingCopyView: () => {},
        handleIncomingSnapshot: () => {},
        getActiveRepoLabel: () => null,
      });
      return {
        ui,
        workflow,
        getExtRegistry: () => extRegistry,
        setExtRegistry: (next: {
          windowsByRepoId: Readonly<Record<string, string>>;
          pathsByRepoId: Readonly<Record<string, readonly string[]>>;
        }) => {
          extRegistry = {
            windowsByRepoId: { ...next.windowsByRepoId },
            pathsByRepoId: { ...next.pathsByRepoId },
          };
        },
      };
    };

    const baseSnap: BookmarkStoreSnapshot = {
      schemaVersion: 1,
      folders: [],
      bookmarks: [],
      recents: [],
    };

    // 1. P2-R4-01a：自动开窗返回不同 repoId（repo-B != repo-A）时，保留初始化成功事实但将开窗阶段标记为失败，绝不拼出已在对方窗口打开的成功通知
    {
      const { ui, workflow } = createWorkflowWithShellState();
      const ctrl = createBookmarksController({
        initialSnapshot: baseSnap,
        initRepo: async () => ({
          repoId: 'repo-A',
          worktreePath: '/tmp/turret-r4/repo-a',
          gitDirPath: '/tmp/turret-r4/repo-a/.git',
          defaultBranch: 'trunk',
          snapshot: makeRepoSnapshot({
            repoId: 'repo-A',
            worktreePath: '/tmp/turret-r4/repo-a',
            gitDirPath: '/tmp/turret-r4/repo-a/.git',
            headKind: 'Unborn',
            headBranch: 'trunk',
            headOid: null,
          }),
        }),
        focusOrOpenRepo: async () => ({
          outcome: 'OpenedNew',
          windowLabel: 'win-B',
          repoId: 'repo-B',
          canonicalWorktreePath: '/tmp/turret-r4/repo-b',
          canonicalGitDirPath: '/tmp/turret-r4/repo-b/.git',
          snapshot: null,
        }),
        onRepoInitialized: (res, meta) =>
          workflow.handleBookmarksRepoInitialized(res, meta),
        onRepoOpened: (res) => workflow.handleBookmarksOpenRepoResult(res),
      });

      const initRes = await ctrl.initRepo({
        targetPath: '/tmp/turret-r4/repo-a',
        defaultBranch: 'trunk',
        addToBookmarks: false,
        openAfterInit: true,
      });

      expect(initRes.ok).toBe(true);
      expect(initRes.initResponse?.repoId).toBe('repo-A');
      expect(initRes.partialSuccess).toBe(true);
      expect(initRes.openError).not.toBeNull();
      expect(initRes.openError?.code).toBe('RepoConflict');
      expect(initRes.openError?.message).toContain('repo-A');
      expect(initRes.openError?.message).toContain('repo-B');
      expect(initRes.openResult?.ok).toBe(false);
      expect(initRes.error).toEqual(initRes.openError);

      const state = ctrl.getState();
      expect(state.lastNotice).toBeNull();
      expect(state.lastError).not.toBeNull();
      expect(state.lastError?.message).not.toContain('并在新窗口（win-B）打开');
      expect(ui.activeShellNotice ?? '').not.toContain('win-B');
      ctrl.dispose();
    }

    // 2. P2-R4-01b：自动开窗身份不匹配 + 同时书签添加失败 -> 保留书签失败告警与开窗失败，绝不被普通开窗通知覆盖，也不声称已在对方窗口打开
    {
      const { ui, workflow } = createWorkflowWithShellState();
      const ctrl = createBookmarksController({
        initialSnapshot: baseSnap,
        initRepo: async () => ({
          repoId: 'repo-A-bm-fail',
          worktreePath: '/tmp/turret-r4/repo-a-bm-fail',
          gitDirPath: '/tmp/turret-r4/repo-a-bm-fail/.git',
          defaultBranch: 'trunk',
          snapshot: makeRepoSnapshot({
            repoId: 'repo-A-bm-fail',
            worktreePath: '/tmp/turret-r4/repo-a-bm-fail',
            gitDirPath: '/tmp/turret-r4/repo-a-bm-fail/.git',
            headKind: 'Unborn',
            headBranch: 'trunk',
            headOid: null,
          }),
        }),
        mutateBookmarks: async () => {
          throw {
            code: 'InvalidInput',
            message: '书签分组不存在',
            retryable: false,
            details: { field: 'folderId' },
          };
        },
        focusOrOpenRepo: async () => ({
          outcome: 'OpenedNew',
          windowLabel: 'win-B-wrong',
          repoId: 'repo-B-wrong',
          canonicalWorktreePath: '/tmp/turret-r4/repo-b-wrong',
          canonicalGitDirPath: '/tmp/turret-r4/repo-b-wrong/.git',
          snapshot: null,
        }),
        onRepoInitialized: (res, meta) =>
          workflow.handleBookmarksRepoInitialized(res, meta),
        onRepoOpened: (res) => workflow.handleBookmarksOpenRepoResult(res),
      });

      const initRes = await ctrl.initRepo({
        targetPath: '/tmp/turret-r4/repo-a-bm-fail',
        defaultBranch: 'trunk',
        folderId: 'missing-folder',
        addToBookmarks: true,
        openAfterInit: true,
      });

      expect(initRes.ok).toBe(true);
      expect(initRes.bookmarkAdded).toBe(false);
      expect(initRes.bookmarkError?.message).toBe('书签分组不存在');
      expect(initRes.partialSuccess).toBe(true);
      expect(initRes.openError).not.toBeNull();
      expect(initRes.openError?.code).toBe('RepoConflict');
      expect(initRes.openResult?.ok).toBe(false);

      const state = ctrl.getState();
      expect(state.lastNotice).toBeNull();
      expect(state.lastError?.message).toContain('添加到书签失败');
      expect(state.lastError?.message).toContain('书签分组不存在');
      expect(state.lastError?.message).toContain('打开仓库失败');
      expect(state.lastError?.message).not.toContain('win-B-wrong');

      // 主壳告警必须完整保留书签保存失败提示，绝不被普通开窗 info 通知覆盖
      expect(ui.activeShellNoticeMeta?.level).toBe('warning');
      expect(ui.activeShellNoticeMeta?.category).toBe('partial');
      expect(ui.activeShellNotice ?? '').toContain('书签分组不存在');
      expect(ui.activeShellNotice ?? '').not.toContain('win-B-wrong');
      ctrl.dispose();
    }

    // 3. P2-01（第五轮复现全套矩阵）：初始化 /tmp/repo 返回仓库 A 与 /private/tmp/repo -> 暂停添加书签 ->
    //    分别普通开窗原始路径、规范路径、/tmp/repo/.、尾斜杠路径与规范 gitdir -> 恢复添加书签且保持首个 IPC 未完成 ->
    //    明确断言初始化与其余 4 个普通请求均尚未完成 -> 分别返回同仓 A、异仓 B（含书签成功与书签失败）及开窗拒绝（含书签失败）
    for (const scenario of [
      { name: '同仓成功', bookmarkFails: false, openMode: 'same' as const },
      { name: '异仓失败', bookmarkFails: false, openMode: 'wrong' as const },
      { name: '异仓且书签失败', bookmarkFails: true, openMode: 'wrong' as const },
      { name: '开窗拒绝且书签失败', bookmarkFails: true, openMode: 'reject' as const },
    ]) {
      const { ui, workflow } = createWorkflowWithShellState();
      let notifyAddBookmarkStarted!: () => void;
      const addBookmarkStartedPromise = new Promise<void>((resolve) => {
        notifyAddBookmarkStarted = resolve;
      });
      let resolveAddBookmark!: (snap: BookmarkStoreSnapshot) => void;
      let rejectAddBookmark!: (err: unknown) => void;
      let resolveOnlyOpen!: (res: WindowFocusResponse) => void;
      let rejectOnlyOpen!: (err: unknown) => void;
      let focusCallCount = 0;
      let openedCallbackCount = 0;

      const ctrl = createBookmarksController({
        platform: 'macos',
        initialSnapshot: baseSnap,
        initRepo: async () => ({
          repoId: 'repo-A-alias-r6',
          worktreePath: '/private/tmp/repo',
          gitDirPath: '/private/tmp/repo/.git',
          defaultBranch: 'trunk',
          snapshot: makeRepoSnapshot({
            repoId: 'repo-A-alias-r6',
            worktreePath: '/private/tmp/repo',
            gitDirPath: '/private/tmp/repo/.git',
            headKind: 'Unborn',
            headBranch: 'trunk',
            headOid: null,
          }),
        }),
        mutateBookmarks: async () => {
          notifyAddBookmarkStarted();
          return await new Promise<BookmarkStoreSnapshot>((resolve, reject) => {
            resolveAddBookmark = resolve;
            rejectAddBookmark = reject;
          });
        },
        focusOrOpenRepo: async () => {
          focusCallCount += 1;
          return await new Promise<WindowFocusResponse>((resolve, reject) => {
            resolveOnlyOpen = resolve;
            rejectOnlyOpen = reject;
          });
        },
        onRepoInitialized: (res, meta) =>
          workflow.handleBookmarksRepoInitialized(res, meta),
        onRepoOpened: (res) => {
          openedCallbackCount += 1;
          workflow.handleBookmarksOpenRepoResult(res);
        },
      });

      let initSettled = false;
      const initPromise = ctrl
        .initRepo({
          targetPath: '/tmp/repo',
          defaultBranch: 'trunk',
          folderId: scenario.bookmarkFails ? 'missing-folder-r6' : null,
          addToBookmarks: true,
          openAfterInit: true,
        })
        .then((res) => {
          initSettled = true;
          return res;
        });
      await addBookmarkStartedPromise;

      // 五种等价路径/别名依次发起普通开窗，全部合流到同一个在途共享 Promise，仅发 1 次 IPC
      let followerSettledCount = 0;
      const trackFollower = (p: Promise<BookmarksOpenRepoResult>) =>
        p.then((res) => {
          followerSettledCount += 1;
          return res;
        });
      const openOriginalPromise = ctrl.openRepo('/tmp/repo');
      const openCanonicalPromise = trackFollower(
        ctrl.openRepo('/private/tmp/repo'),
      );
      const openDotAliasPromise = trackFollower(ctrl.openRepo('/tmp/repo/.'));
      const openTrailingSlashPromise = trackFollower(
        ctrl.openRepo('/private/tmp/repo/'),
      );
      const openGitDirPromise = trackFollower(
        ctrl.openRepo('/private/tmp/repo/.git'),
      );
      expect(focusCallCount, `${scenario.name}：应仅发 1 次开窗 IPC`).toBe(1);

      // 恢复添加书签（成功或失败），但保持首个开窗 IPC 仍未完成
      if (scenario.bookmarkFails) {
        rejectAddBookmark({
          code: 'InvalidInput',
          message: '书签分组不存在',
          retryable: false,
          details: { field: 'folderId' },
        });
      } else {
        resolveAddBookmark({
          ...baseSnap,
          bookmarks: [
            {
              id: 'bm-r6-alias',
              name: 'repo',
              worktreePath: '/private/tmp/repo',
              canonicalGitDirPath: '/private/tmp/repo/.git',
              folderId: null,
              sortOrder: 0,
              addedAtMs: 1_766_000_000_000,
              summary: null,
            },
          ],
        });
      }
      // 推进多轮微任务，明确断言释放首个 IPC 前初始化与其余 4 个别名普通请求均尚未完成（绝不提前返回）
      for (let i = 0; i < 6; i += 1) {
        await Promise.resolve();
      }
      expect(initSettled, `${scenario.name}：释放 IPC 前初始化绝不能提前完成`).toBe(
        false,
      );
      expect(
        followerSettledCount,
        `${scenario.name}：释放 IPC 前合流别名普通请求绝不能提前返回`,
      ).toBe(0);
      expect(focusCallCount).toBe(1);

      // 释放首个开窗 IPC
      if (scenario.openMode === 'same') {
        resolveOnlyOpen({
          outcome: 'OpenedNew',
          windowLabel: 'win-A',
          repoId: 'repo-A-alias-r6',
          canonicalWorktreePath: '/private/tmp/repo',
          canonicalGitDirPath: '/private/tmp/repo/.git',
          snapshot: null,
        });
      } else if (scenario.openMode === 'wrong') {
        resolveOnlyOpen({
          outcome: 'OpenedNew',
          windowLabel: 'win-B-wrong',
          repoId: 'repo-B-wrong-r6',
          canonicalWorktreePath: '/private/tmp/other-repo',
          canonicalGitDirPath: '/private/tmp/other-repo/.git',
          snapshot: null,
        });
      } else {
        rejectOnlyOpen({
          code: 'IoError',
          message: '无法打开目标窗口：句柄不可用',
          retryable: true,
          details: null,
        });
      }

      const [initRes, resOrig, resCanon, resDot, resSlash, resGitDir] =
        await Promise.all([
          initPromise,
          openOriginalPromise,
          openCanonicalPromise,
          openDotAliasPromise,
          openTrailingSlashPromise,
          openGitDirPromise,
        ]);

      expect(focusCallCount, `${scenario.name}：全程仅 1 次 IPC`).toBe(1);
      expect(initRes.ok).toBe(true);
      expect(initRes.initResponse?.repoId).toBe('repo-A-alias-r6');

      if (scenario.openMode === 'same') {
        expect(openedCallbackCount).toBe(1);
        expect(initRes.bookmarkAdded).toBe(true);
        expect(initRes.openError).toBeNull();
        expect(initRes.partialSuccess).toBe(false);
        for (const r of [
          initRes.openResult!,
          resOrig,
          resCanon,
          resDot,
          resSlash,
          resGitDir,
        ]) {
          expect(r.ok).toBe(true);
          expect(r.openedNewWindow).toBe(true);
          expect(r.reservedConcurrent).toBe(false);
          expect(r.response?.repoId).toBe('repo-A-alias-r6');
          expect(r.response?.windowLabel).toBe('win-A');
          expect(r.initializedDefaultBranch).toBe('trunk');
        }
        expect(ctrl.getState().lastNotice ?? '').toContain('默认分支 trunk');
        expect(ctrl.getState().lastNotice ?? '').toContain('win-A');
        expect(ctrl.getState().lastNotice ?? '').not.toContain('正在窗口');
        expect(ui.activeShellNotice ?? '').toContain('默认分支 trunk');
        expect(ui.activeShellNotice ?? '').toContain('win-A');
        expect(ui.activeShellNotice ?? '').not.toContain('请稍候');
        expect(ui.activeShellNoticeMeta?.level).toBe('success');
      } else if (scenario.openMode === 'wrong') {
        // 异仓 B：强制校验失败，绝不触发 B 的普通通知覆盖主壳告警
        expect(openedCallbackCount).toBe(0);
        expect(initRes.openError).not.toBeNull();
        expect(initRes.openError?.code).toBe('RepoConflict');
        expect(initRes.partialSuccess).toBe(true);
        expect(initRes.openResult?.ok).toBe(false);
        expect(initRes.openResult?.response).toBeNull();
        for (const r of [resOrig, resCanon, resDot, resSlash, resGitDir]) {
          expect(r.ok).toBe(false);
          expect(r.error?.code).toBe('RepoConflict');
        }
        expect(ctrl.getState().lastNotice).toBeNull();
        expect(ctrl.getState().lastError).not.toBeNull();
        expect(ctrl.getState().lastError?.message).not.toContain('win-B-wrong');
        if (scenario.bookmarkFails) {
          expect(initRes.bookmarkAdded).toBe(false);
          expect(initRes.bookmarkError?.message).toBe('书签分组不存在');
          expect(ctrl.getState().lastError?.message).toContain('添加到书签失败');
          expect(ctrl.getState().lastError?.message).toContain('书签分组不存在');
          expect(ctrl.getState().lastError?.message).toContain('打开仓库失败');
          // 主壳 warning/partial 告警完好保留，绝不被 B 的普通 info 通知覆盖
          expect(ui.activeShellNoticeMeta?.level).toBe('warning');
          expect(ui.activeShellNoticeMeta?.category).toBe('partial');
          expect(ui.activeShellNotice ?? '').toContain('书签分组不存在');
          expect(ui.activeShellNotice ?? '').not.toContain('win-B-wrong');
        } else {
          expect(ui.activeShellNotice ?? '').not.toContain('win-B-wrong');
        }
      } else {
        // 开窗拒绝 + 书签失败：初始化可靠拿到开窗错误，控制器同时保留书签失败与打开失败
        expect(openedCallbackCount).toBe(0);
        expect(initRes.bookmarkAdded).toBe(false);
        expect(initRes.bookmarkError?.message).toBe('书签分组不存在');
        expect(initRes.openError).not.toBeNull();
        expect(initRes.openError?.code).toBe('IoError');
        expect(initRes.openError?.message).toContain('无法打开目标窗口');
        expect(initRes.partialSuccess).toBe(true);
        expect(initRes.openResult?.ok).toBe(false);
        for (const r of [resOrig, resCanon, resDot, resSlash, resGitDir]) {
          expect(r.ok).toBe(false);
          expect(r.error?.code).toBe('IoError');
        }
        expect(ctrl.getState().lastNotice).toBeNull();
        expect(ctrl.getState().lastError?.message).toContain('添加到书签失败');
        expect(ctrl.getState().lastError?.message).toContain('书签分组不存在');
        expect(ctrl.getState().lastError?.message).toContain('打开仓库失败');
        expect(ctrl.getState().lastError?.message).toContain('无法打开目标窗口');
        expect(ui.activeShellNoticeMeta?.level).toBe('warning');
        expect(ui.activeShellNoticeMeta?.category).toBe('partial');
      }
      ctrl.dispose();
    }

    // 3b. P2-01（普通开窗在书签恢复前已完成）：活跃初始化上下文保留并复核先期结果，随后的自动开窗绝不再发第 2 次 IPC、不重复触发已打开回调
    {
      const { workflow } = createWorkflowWithShellState();
      let notifyAddBookmarkStarted!: () => void;
      const addBookmarkStartedPromise = new Promise<void>((resolve) => {
        notifyAddBookmarkStarted = resolve;
      });
      let resolveAddBookmark!: (snap: BookmarkStoreSnapshot) => void;
      let focusCallCount = 0;
      let openedCallbackCount = 0;

      const ctrl = createBookmarksController({
        platform: 'macos',
        initialSnapshot: baseSnap,
        initRepo: async () => ({
          repoId: 'repo-A-early-open',
          worktreePath: '/private/tmp/early-repo',
          gitDirPath: '/private/tmp/early-repo/.git',
          defaultBranch: 'trunk',
          snapshot: makeRepoSnapshot({
            repoId: 'repo-A-early-open',
            worktreePath: '/private/tmp/early-repo',
            gitDirPath: '/private/tmp/early-repo/.git',
            headKind: 'Unborn',
            headBranch: 'trunk',
            headOid: null,
          }),
        }),
        mutateBookmarks: async () => {
          notifyAddBookmarkStarted();
          return await new Promise<BookmarkStoreSnapshot>((resolve) => {
            resolveAddBookmark = resolve;
          });
        },
        focusOrOpenRepo: async () => {
          focusCallCount += 1;
          return {
            outcome: 'OpenedNew',
            windowLabel: 'win-early-A',
            repoId: 'repo-A-early-open',
            canonicalWorktreePath: '/private/tmp/early-repo',
            canonicalGitDirPath: '/private/tmp/early-repo/.git',
            snapshot: null,
          };
        },
        onRepoInitialized: (res, meta) =>
          workflow.handleBookmarksRepoInitialized(res, meta),
        onRepoOpened: (res) => {
          openedCallbackCount += 1;
          workflow.handleBookmarksOpenRepoResult(res);
        },
      });

      const initPromise = ctrl.initRepo({
        targetPath: '/tmp/early-repo',
        defaultBranch: 'trunk',
        addToBookmarks: true,
        openAfterInit: true,
      });
      await addBookmarkStartedPromise;

      // 普通开窗在 addBookmark 暂停期间发起并立即完成（此时在途记录已被删除）
      const earlyOpenRes = await ctrl.openRepo('/tmp/early-repo/.');
      expect(earlyOpenRes.ok).toBe(true);
      expect(earlyOpenRes.openedNewWindow).toBe(true);
      expect(earlyOpenRes.response?.windowLabel).toBe('win-early-A');
      expect(focusCallCount).toBe(1);
      expect(openedCallbackCount).toBe(1);

      // 恢复添加书签，随后的自动开窗直接复核活跃初始化上下文中保留的结果
      resolveAddBookmark({
        ...baseSnap,
        bookmarks: [
          {
            id: 'bm-early-open',
            name: 'early-repo',
            worktreePath: '/private/tmp/early-repo',
            canonicalGitDirPath: '/private/tmp/early-repo/.git',
            folderId: null,
            sortOrder: 0,
            addedAtMs: 1_766_000_000_000,
            summary: null,
          },
        ],
      });
      const initRes = await initPromise;
      expect(initRes.ok).toBe(true);
      expect(initRes.bookmarkAdded).toBe(true);
      expect(initRes.openError).toBeNull();
      expect(initRes.partialSuccess).toBe(false);
      expect(initRes.openResult?.ok).toBe(true);
      expect(initRes.openResult?.response?.repoId).toBe('repo-A-early-open');
      expect(initRes.openResult?.response?.windowLabel).toBe('win-early-A');
      expect(focusCallCount).toBe(1);
      expect(openedCallbackCount).toBe(1);
      expect(ctrl.getState().lastNotice ?? '').toContain('默认分支 trunk');
      expect(ctrl.getState().lastNotice ?? '').toContain('win-early-A');
      ctrl.dispose();
    }

    // 4. P2-R4-02b：同仓库已确认 OpenedNew / FocusedExisting 后，迟到的 ReservedConcurrent 绝不允许将通知倒退覆盖为「正在打开中，请稍候」
    {
      const { ui, workflow } = createWorkflowWithShellState();
      let resolveFirst!: (res: WindowFocusResponse) => void;
      let resolveLate!: (res: WindowFocusResponse) => void;
      let openSeq = 0;

      const ctrl = createBookmarksController({
        platform: 'macos',
        initialSnapshot: baseSnap,
        focusOrOpenRepo: async () => {
          openSeq += 1;
          if (openSeq === 1) {
            return await new Promise<WindowFocusResponse>((resolve) => {
              resolveFirst = resolve;
            });
          }
          return await new Promise<WindowFocusResponse>((resolve) => {
            resolveLate = resolve;
          });
        },
        onRepoOpened: (res) => workflow.handleBookmarksOpenRepoResult(res),
      });

      // 两条尚未预先建立别名映射的不同软链接路径并发开窗，指向同一 repoId
      const p1 = ctrl.openRepo('/tmp/unknown-link-1');
      const p2 = ctrl.openRepo('/tmp/unknown-link-2');

      // 请求 1 先确认 OpenedNew @ win-A
      resolveFirst({
        outcome: 'OpenedNew',
        windowLabel: 'win-A',
        repoId: 'repo-late-reserved',
        canonicalWorktreePath: '/private/tmp/real-repo',
        canonicalGitDirPath: '/private/tmp/real-repo/.git',
        snapshot: null,
      });
      await p1;
      const noticeAfterConfirm = ctrl.getState().lastNotice ?? '';
      const shellNoticeAfterConfirm = ui.activeShellNotice ?? '';
      expect(noticeAfterConfirm).toContain('win-A');
      expect(shellNoticeAfterConfirm).toContain('已在窗口 win-A 打开仓库');

      // 请求 2 随后迟到返回 ReservedConcurrent -> 严禁倒退为「正在打开中，请稍候」
      resolveLate({
        outcome: 'ReservedConcurrent',
        windowLabel: 'win-A',
        repoId: 'repo-late-reserved',
        canonicalWorktreePath: '/private/tmp/real-repo',
        canonicalGitDirPath: '/private/tmp/real-repo/.git',
        snapshot: null,
      });
      await p2;

      expect(ctrl.getState().lastNotice).toBe(noticeAfterConfirm);
      expect(ctrl.getState().lastNotice ?? '').not.toContain('正在窗口');
      expect(ui.activeShellNotice).toBe(shellNoticeAfterConfirm);
      expect(ui.activeShellNotice ?? '').not.toContain('请稍候');
      ctrl.dispose();
    }

    // 4b. P2-02：已确认窗口缓存按窗口身份与请求代次隔离——首次开窗 OpenedNew@win-A -> 外部权威窗口更新为 win-B ->
    //     后续开窗真实响应 ReservedConcurrent@win-B，断言主壳回调与最终主壳映射均为 win-B，与控制器完全一致，绝不复用历史 win-A
    {
      const { ui, workflow, getExtRegistry, setExtRegistry } =
        createWorkflowWithShellState();
      const shellCallbacks: BookmarksOpenRepoResult[] = [];
      let callIndex = 0;

      const ctrl = createBookmarksController({
        platform: 'macos',
        initialSnapshot: baseSnap,
        initRepo: async () => ({
          repoId: 'repo-window-migrate',
          worktreePath: '/tmp/turret-p202/repo-a',
          gitDirPath: '/tmp/turret-p202/repo-a/.git',
          defaultBranch: 'main',
          snapshot: makeRepoSnapshot({
            repoId: 'repo-window-migrate',
            worktreePath: '/tmp/turret-p202/repo-a',
            gitDirPath: '/tmp/turret-p202/repo-a/.git',
            headKind: 'Unborn',
            headBranch: 'main',
            headOid: null,
          }),
        }),
        focusOrOpenRepo: async () => {
          callIndex += 1;
          if (callIndex === 1) {
            return {
              outcome: 'OpenedNew',
              windowLabel: 'win-A',
              repoId: 'repo-window-migrate',
              canonicalWorktreePath: '/tmp/turret-p202/repo-a',
              canonicalGitDirPath: '/tmp/turret-p202/repo-a/.git',
              snapshot: null,
            };
          }
          return {
            outcome: 'ReservedConcurrent',
            windowLabel: 'win-B',
            repoId: 'repo-window-migrate',
            canonicalWorktreePath: '/tmp/turret-p202/repo-a',
            canonicalGitDirPath: '/tmp/turret-p202/repo-a/.git',
            snapshot: null,
          };
        },
        onRepoInitialized: (res, meta) =>
          workflow.handleBookmarksRepoInitialized(res, meta),
        onRepoOpened: (res) => {
          shellCallbacks.push(res);
          workflow.handleBookmarksOpenRepoResult(res);
        },
      });

      // 阶段 1：首次开窗 OpenedNew@win-A
      const firstRes = await ctrl.openRepo('/tmp/turret-p202/repo-a');
      expect(firstRes.ok).toBe(true);
      expect(firstRes.openedNewWindow).toBe(true);
      expect(firstRes.response?.windowLabel).toBe('win-A');
      expect(ctrl.getState().knownWindowsByRepoId['repo-window-migrate']).toBe(
        'win-A',
      );
      expect(getExtRegistry().windowsByRepoId['repo-window-migrate']).toBe(
        'win-A',
      );

      // 阶段 2：外部权威窗口映射迁移为 win-B（同步主壳与控制器）
      setExtRegistry({
        windowsByRepoId: { 'repo-window-migrate': 'win-B' },
        pathsByRepoId: {
          'repo-window-migrate': [
            '/tmp/turret-p202/repo-a',
            '/tmp/turret-p202/repo-a/.git',
          ],
        },
      });
      ctrl.setOpenWindowInfo({
        openRepoIds: ['repo-window-migrate'],
        openRepoPaths: ['/tmp/turret-p202/repo-a'],
        openWindowsByRepoId: { 'repo-window-migrate': 'win-B' },
      });
      expect(ctrl.getState().knownWindowsByRepoId['repo-window-migrate']).toBe(
        'win-B',
      );

      // 阶段 3a：后续普通开窗收到真实响应 ReservedConcurrent@win-B -> 绝不复用旧 win-A
      const secondRes = await ctrl.openRepo('/tmp/turret-p202/repo-a');
      expect(secondRes.ok).toBe(true);
      expect(secondRes.reservedConcurrent).toBe(true);
      expect(secondRes.response?.outcome).toBe('ReservedConcurrent');
      expect(secondRes.response?.windowLabel).toBe('win-B');
      expect(shellCallbacks).toHaveLength(2);
      expect(shellCallbacks[1]?.response?.outcome).toBe('ReservedConcurrent');
      expect(shellCallbacks[1]?.response?.windowLabel).toBe('win-B');
      expect(ctrl.getState().knownWindowsByRepoId['repo-window-migrate']).toBe(
        'win-B',
      );
      expect(getExtRegistry().windowsByRepoId['repo-window-migrate']).toBe(
        'win-B',
      );
      expect(ui.activeShellNotice ?? '').toContain('win-B');
      expect(ui.activeShellNotice ?? '').not.toContain('win-A');

      // 阶段 3b：后续 initRepo 自动开窗收到真实响应 ReservedConcurrent@win-B -> 同样绝不复用旧 OpenedNew@win-A 重写回调与主壳映射
      const initAfterMigrate = await ctrl.initRepo({
        targetPath: '/tmp/turret-p202/repo-a',
        defaultBranch: 'main',
        addToBookmarks: false,
        openAfterInit: true,
      });
      expect(initAfterMigrate.ok).toBe(true);
      expect(initAfterMigrate.openResult?.reservedConcurrent).toBe(true);
      expect(initAfterMigrate.openResult?.response?.windowLabel).toBe('win-B');
      expect(shellCallbacks).toHaveLength(3);
      expect(shellCallbacks[2]?.response?.outcome).toBe('ReservedConcurrent');
      expect(shellCallbacks[2]?.response?.windowLabel).toBe('win-B');
      expect(ctrl.getState().knownWindowsByRepoId['repo-window-migrate']).toBe(
        'win-B',
      );
      expect(getExtRegistry().windowsByRepoId['repo-window-migrate']).toBe(
        'win-B',
      );
      expect(ui.activeShellNotice ?? '').toContain('win-B');
      expect(ui.activeShellNotice ?? '').not.toContain('win-A');
      ctrl.dispose();
    }

    // 5. P2-R4-03：POSIX 与 Windows 宿主路径归一化语义测试，及 POSIX 宿主下 \tmp\repo 与 /tmp/repo 并发开窗隔离测试
    {
      // POSIX（macOS / Linux）下单个前导反斜杠与中间反斜杠均为合法文件名字符，绝不误归一为斜杠
      expect(normalizeBookmarkPathKey('\\tmp\\repo', 'macos')).toBe('\\tmp\\repo');
      expect(normalizeBookmarkPathKey('\\tmp\\repo', 'linux')).toBe('\\tmp\\repo');
      expect(normalizeBookmarkPathKey('/tmp/repo', 'macos')).toBe('/tmp/repo');
      expect(normalizeBookmarkPathKey('\\tmp\\repo', 'macos')).not.toBe(
        normalizeBookmarkPathKey('/tmp/repo', 'macos'),
      );
      expect(normalizeBookmarkPathKey('/tmp/dir\\repo', 'macos')).toBe('/tmp/dir\\repo');
      // 词法规范化 . 与冗余斜杠，同时严格保留尾随空格
      expect(normalizeBookmarkPathKey('/tmp/repo/.', 'macos')).toBe('/tmp/repo');
      expect(normalizeBookmarkPathKey('/tmp/repo/./', 'macos')).toBe('/tmp/repo');
      expect(normalizeBookmarkPathKey('/tmp/./repo//', 'macos')).toBe('/tmp/repo');
      expect(normalizeBookmarkPathKey('/tmp/repo ', 'macos')).toBe('/tmp/repo ');
      // 跨平台显式盘符与 UNC 路径仍正常按 Windows 语义归一
      expect(normalizeBookmarkPathKey('c:\\work\\./repo\\', 'macos')).toBe('C:/work/repo');
      expect(normalizeBookmarkPathKey('\\\\server\\share\\./repo\\', 'macos')).toBe(
        '//server/share/repo',
      );

      // Windows 宿主下支持盘符、UNC 与单前导反斜杠的盘根相对路径
      expect(normalizeBookmarkPathKey('\\tmp\\repo', 'windows')).toBe('/tmp/repo');
      expect(normalizeBookmarkPathKey('\\tmp\\repo\\.', 'windows')).toBe('/tmp/repo');
      expect(normalizeBookmarkPathKey('c:\\work\\./repo\\', 'windows')).toBe('C:/work/repo');
      expect(normalizeBookmarkPathKey('C:\\', 'windows')).toBe('C:/');
      expect(normalizeBookmarkPathKey('\\\\server\\share\\repo\\.', 'windows')).toBe(
        '//server/share/repo',
      );

      // P2-03：POSIX 下仅 Windows 宿主解析盘符相对路径；macOS/Linux 保留 C:./repo 与 C:repo 为不同路径键，且并发打开各自独立发 IPC
      expect(normalizeBookmarkPathKey('C:./repo', 'macos')).toBe('C:./repo');
      expect(normalizeBookmarkPathKey('C:repo', 'macos')).toBe('C:repo');
      expect(normalizeBookmarkPathKey('C:./repo', 'macos')).not.toBe(
        normalizeBookmarkPathKey('C:repo', 'macos'),
      );
      expect(normalizeBookmarkPathKey('C:./repo', 'linux')).toBe('C:./repo');
      expect(normalizeBookmarkPathKey('C:repo', 'linux')).toBe('C:repo');
      expect(normalizeBookmarkPathKey('C:./repo', 'linux')).not.toBe(
        normalizeBookmarkPathKey('C:repo', 'linux'),
      );
      // Windows 宿主下盘符相对路径仍按 Windows 语义归一
      expect(normalizeBookmarkPathKey('C:./repo', 'windows')).toBe('C:repo');
      expect(normalizeBookmarkPathKey('C:repo', 'windows')).toBe('C:repo');
      expect(normalizeBookmarkPathKey('c:.\\repo\\', 'windows')).toBe('C:repo');

      {
        const posixColonPaths: string[] = [];
        let resolveColonDot!: (res: WindowFocusResponse) => void;
        let resolveColonPlain!: (res: WindowFocusResponse) => void;
        const posixColonCtrl = createBookmarksController({
          platform: 'macos',
          initialSnapshot: baseSnap,
          focusOrOpenRepo: async (req) => {
            posixColonPaths.push(req.path);
            if (req.path === 'C:./repo') {
              return await new Promise<WindowFocusResponse>((resolve) => {
                resolveColonDot = resolve;
              });
            }
            return await new Promise<WindowFocusResponse>((resolve) => {
              resolveColonPlain = resolve;
            });
          },
        });

        const colonDotPromise = posixColonCtrl.openRepo('C:./repo');
        const colonPlainPromise = posixColonCtrl.openRepo('C:repo');
        expect(posixColonPaths).toEqual(['C:./repo', 'C:repo']);

        resolveColonDot({
          outcome: 'OpenedNew',
          windowLabel: 'win-colon-dot',
          repoId: 'repo-colon-dot',
          canonicalWorktreePath: '/tmp/cwd/C:./repo',
          canonicalGitDirPath: '/tmp/cwd/C:./repo/.git',
          snapshot: null,
        });
        resolveColonPlain({
          outcome: 'OpenedNew',
          windowLabel: 'win-colon-plain',
          repoId: 'repo-colon-plain',
          canonicalWorktreePath: '/tmp/cwd/C:repo',
          canonicalGitDirPath: '/tmp/cwd/C:repo/.git',
          snapshot: null,
        });
        const [colonDotRes, colonPlainRes] = await Promise.all([
          colonDotPromise,
          colonPlainPromise,
        ]);
        expect(colonDotRes.ok).toBe(true);
        expect(colonDotRes.response?.repoId).toBe('repo-colon-dot');
        expect(colonPlainRes.ok).toBe(true);
        expect(colonPlainRes.response?.repoId).toBe('repo-colon-plain');
        posixColonCtrl.dispose();
      }

      // POSIX 宿主下并发隔离：在途普通开窗 /tmp/repo 绝不会错误合并初始化目标 \tmp\repo 的自动开窗
      const { ui, workflow } = createWorkflowWithShellState();
      const requestedPaths: string[] = [];
      let resolveSlash!: (res: WindowFocusResponse) => void;
      let resolveLeadingBackslash!: (res: WindowFocusResponse) => void;

      const ctrl = createBookmarksController({
        platform: 'macos',
        initialSnapshot: baseSnap,
        initRepo: async () => ({
          repoId: 'repo-leading-backslash',
          worktreePath: '\\tmp\\repo',
          gitDirPath: '\\tmp\\repo/.git',
          defaultBranch: 'posix-bs',
          snapshot: makeRepoSnapshot({
            repoId: 'repo-leading-backslash',
            worktreePath: '\\tmp\\repo',
            gitDirPath: '\\tmp\\repo/.git',
            headKind: 'Unborn',
            headBranch: 'posix-bs',
            headOid: null,
          }),
        }),
        focusOrOpenRepo: async (req) => {
          requestedPaths.push(req.path);
          if (req.path === '/tmp/repo') {
            return await new Promise<WindowFocusResponse>((resolve) => {
              resolveSlash = resolve;
            });
          }
          return await new Promise<WindowFocusResponse>((resolve) => {
            resolveLeadingBackslash = resolve;
          });
        },
        onRepoInitialized: (res, meta) =>
          workflow.handleBookmarksRepoInitialized(res, meta),
        onRepoOpened: (res) => workflow.handleBookmarksOpenRepoResult(res),
      });

      const slashOpenPromise = ctrl.openRepo('/tmp/repo');
      const initBsPromise = ctrl.initRepo({
        targetPath: '\\tmp\\repo',
        defaultBranch: 'posix-bs',
        addToBookmarks: false,
        openAfterInit: true,
      });

      await Promise.resolve();
      await Promise.resolve();
      expect(requestedPaths).toEqual(['/tmp/repo', '\\tmp\\repo']);

      resolveLeadingBackslash({
        outcome: 'OpenedNew',
        windowLabel: 'win-bs',
        repoId: 'repo-leading-backslash',
        canonicalWorktreePath: '\\tmp\\repo',
        canonicalGitDirPath: '\\tmp\\repo/.git',
        snapshot: null,
      });
      const initBsRes = await initBsPromise;
      expect(initBsRes.ok).toBe(true);
      expect(initBsRes.partialSuccess).toBe(false);
      expect(initBsRes.openResult?.initializedDefaultBranch).toBe('posix-bs');

      resolveSlash({
        outcome: 'OpenedNew',
        windowLabel: 'win-slash-only',
        repoId: 'repo-posix-slash',
        canonicalWorktreePath: '/tmp/repo',
        canonicalGitDirPath: '/tmp/repo/.git',
        snapshot: null,
      });
      const slashRes = await slashOpenPromise;
      expect(slashRes.initializedDefaultBranch).toBeUndefined();
      expect(ui.activeShellNotice ?? '').not.toContain('posix-bs');
      expect(ui.activeShellNoticeMeta?.level).toBe('info');
      ctrl.dispose();
    }
  });
});
