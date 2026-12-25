import { normalizeCommandError, type CommandError } from '$lib/ipc';
import {
  bookmarksList,
  bookmarksMutate,
  repoInit,
  repoListRefs,
  validateBookmarkMutationRequest,
  validateInitRepoRequest,
  windowFocusOrOpenRepo,
  type BookmarkMutationRequest,
  type BookmarkRepoSummary,
  type BookmarkStoreSnapshot,
  type InitRepoRequest,
  type InitRepoResponse,
} from '$lib/ipc_m11';
import {
  type BookmarksControllerOptions,
  type BookmarksController,
  EMPTY_BOOKMARK_STORE_SNAPSHOT,
  type BookmarksOpenRepoResult,
  type BookmarksControllerState,
  type OpenWindowMatchState,
  type BookmarksActionResult,
  type BookmarksRefreshSummaryOptions,
  type BookmarksInitRepoInput,
  type BookmarksInitRepoResult,
  type BookmarksCloneRequest,
} from './Bookmarks.types';
import {
  cloneBookmarkStoreSnapshot,
  normalizeBookmarkPathKey,
  sanitizeBookmarkError,
  buildBookmarkSummaryFromRefTree,
  containsControlChar,
  deriveDefaultBookmarkName,
  buildPinnedBookmarkOrder,
} from './Bookmarks.helpers';

/**
 * 创建书签与多仓管理无头控制器：
 * - 全部书签/文件夹 CRUD 仅在后端 `bookmarksMutate` 成功后落定状态，失败绝不写入假书签；
 * - 维护单调刷新与变更版本号，自动丢弃迟到旧刷新响应，防止覆盖更新后的书签列表；
 * - 点击打开仓库经 `windowFocusOrOpenRepo` 聚焦已有原窗或新开窗口，并发点击同路径自动合并防重；
 * - 支持全量 `refreshBookmarks()` 与按需 `refreshSummaries()`（可针对已打开仓库经 `repoListRefs` 刷新差值与脏状态）。
 */
export function createBookmarksController(
  options: BookmarksControllerOptions = {},
): BookmarksController {
  const listBookmarksFn = options.listBookmarks ?? bookmarksList;
  const mutateBookmarksFn = options.mutateBookmarks ?? bookmarksMutate;
  const focusOrOpenRepoFn = options.focusOrOpenRepo ?? windowFocusOrOpenRepo;
  const initRepoFn = options.initRepo ?? repoInit;
  const listRefsFn = options.listRefs ?? repoListRefs;
  const nowFn = options.now ?? (() => Date.now());
  const defaultPreferredWindowLabel = options.preferredWindowLabel ?? null;

  let snapshot: BookmarkStoreSnapshot = options.initialSnapshot
    ? cloneBookmarkStoreSnapshot(options.initialSnapshot)
    : cloneBookmarkStoreSnapshot(EMPTY_BOOKMARK_STORE_SNAPSHOT);
  let loaded = options.initialSnapshot !== undefined && options.initialSnapshot !== null;
  let loading = false;
  let refreshingSummaries = false;
  let mutating = false;
  let openingPath: string | null = null;
  let initializing = false;
  let lastError: CommandError | null = null;
  let lastNotice: string | null = null;
  let lastFocusedResult: BookmarksOpenRepoResult | null = null;
  let disposed = false;

  const collapsedFolderIds = new Set<string>(
    options.initialCollapsedFolderIds ?? [],
  );
  const knownOpenRepoIds = new Set<string>(options.openRepoIds ?? []);
  const knownOpenPaths = new Set<string>();
  for (const p of options.openRepoPaths ?? []) {
    if (p.trim().length > 0) {
      knownOpenPaths.add(normalizeBookmarkPathKey(p));
    }
  }
  const knownWindowsByRepoId = new Map<string, string>(
    Object.entries(options.openWindowsByRepoId ?? {}),
  );

  const inFlightOpenKeys = new Set<string>();
  const listeners = new Set<(state: BookmarksControllerState) => void>();

  let mutationVersion = 0;
  let readOrderSeq = 0;
  let lastCommittedReadSeq = 0;
  let loadBookmarksSeq = 0;
  let activeLoadBookmarksToken: number | null = null;
  let summaryRefreshSeq = 0;
  let activeSummaryRefreshToken: number | null = null;
  let inFlightMutations = 0;
  let requestCounter = 0;

  /** 作废此前在途的列表加载与摘要刷新并立即释放忙碌态，防止刷新后立刻置顶/编辑导致按钮永久禁用（R1-P2-01） */
  function invalidateInFlightRefreshes(): void {
    activeLoadBookmarksToken = null;
    activeSummaryRefreshToken = null;
    loading = false;
    refreshingSummaries = false;
  }

  function nextRequestId(prefix: string): string {
    requestCounter += 1;
    return `${prefix}-${nowFn()}-${requestCounter}`;
  }

  function getState(): BookmarksControllerState {
    const windowsRecord: Record<string, string> = {};
    for (const [repoId, label] of knownWindowsByRepoId.entries()) {
      windowsRecord[repoId] = label;
    }
    return {
      snapshot: cloneBookmarkStoreSnapshot(snapshot),
      loaded,
      loading,
      refreshingSummaries,
      mutating,
      openingPath,
      initializing,
      collapsedFolderIds: Array.from(collapsedFolderIds),
      lastError,
      lastNotice,
      lastFocusedResult,
      knownOpenRepoIds: Array.from(knownOpenRepoIds),
      knownOpenPaths: Array.from(knownOpenPaths),
      knownWindowsByRepoId: windowsRecord,
      disposed,
    };
  }

  function emit(): void {
    if (disposed) {
      return;
    }
    const current = getState();
    for (const listener of listeners) {
      listener(current);
    }
  }

  function commitSnapshot(next: BookmarkStoreSnapshot): void {
    snapshot = cloneBookmarkStoreSnapshot(next);
    loaded = true;
    // 自动清理已不存在文件夹的折叠记录
    const validFolderIds = new Set(snapshot.folders.map((f) => f.id));
    for (const id of Array.from(collapsedFolderIds)) {
      if (!validFolderIds.has(id)) {
        collapsedFolderIds.delete(id);
      }
    }
    options.onSnapshotChange?.(cloneBookmarkStoreSnapshot(snapshot));
  }

  function subscribe(
    listener: (state: BookmarksControllerState) => void,
  ): () => void {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  }

  function setExternalSnapshot(next: BookmarkStoreSnapshot): void {
    if (disposed) {
      return;
    }
    mutationVersion += 1;
    readOrderSeq += 1;
    lastCommittedReadSeq = readOrderSeq;
    invalidateInFlightRefreshes();
    snapshot = cloneBookmarkStoreSnapshot(next);
    loaded = true;
    emit();
  }

  function setOpenWindowInfo(info: OpenWindowMatchState): void {
    if (disposed) {
      return;
    }
    const hasExternalIds = info.openRepoIds !== undefined;
    const hasExternalWindows = info.openWindowsByRepoId !== undefined;
    if (hasExternalIds || hasExternalWindows) {
      knownOpenRepoIds.clear();
    }
    if (info.openRepoIds !== undefined) {
      for (const id of info.openRepoIds) {
        if (id.trim().length > 0) {
          knownOpenRepoIds.add(id.trim());
        }
      }
    }
    if (info.openWindowsByRepoId !== undefined) {
      knownWindowsByRepoId.clear();
      for (const [repoId, label] of Object.entries(info.openWindowsByRepoId)) {
        if (repoId.trim().length > 0 && label.trim().length > 0) {
          knownWindowsByRepoId.set(repoId.trim(), label.trim());
          knownOpenRepoIds.add(repoId.trim());
        }
      }
    }
    if (info.activeRepoId && info.activeRepoId.trim().length > 0) {
      knownOpenRepoIds.add(info.activeRepoId.trim());
    }
    if (info.openRepoPaths !== undefined) {
      knownOpenPaths.clear();
      for (const p of info.openRepoPaths) {
        if (p.trim().length > 0) {
          knownOpenPaths.add(normalizeBookmarkPathKey(p));
        }
      }
    }
    if (info.activeWorktreePath && info.activeWorktreePath.trim().length > 0) {
      knownOpenPaths.add(normalizeBookmarkPathKey(info.activeWorktreePath));
    }
    emit();
  }

  function isFolderCollapsed(folderId: string): boolean {
    return collapsedFolderIds.has(folderId);
  }

  function setFolderCollapsed(folderId: string, collapsed: boolean): void {
    if (disposed) {
      return;
    }
    if (collapsed) {
      collapsedFolderIds.add(folderId);
    } else {
      collapsedFolderIds.delete(folderId);
    }
    emit();
  }

  function toggleFolderCollapsed(folderId: string): boolean {
    const next = !collapsedFolderIds.has(folderId);
    setFolderCollapsed(folderId, next);
    return next;
  }

  async function refreshBookmarks(): Promise<
    BookmarksActionResult<BookmarkStoreSnapshot>
  > {
    if (disposed) {
      return { ok: false, data: null, error: null, stale: true };
    }
    const myLoadToken = ++loadBookmarksSeq;
    const myReadSeq = ++readOrderSeq;
    const startMutationVer = mutationVersion;
    activeLoadBookmarksToken = myLoadToken;
    loading = true;
    lastError = null;
    emit();

    const releaseLoadOwnership = (): boolean => {
      if (activeLoadBookmarksToken === myLoadToken) {
        activeLoadBookmarksToken = null;
        loading = false;
        return true;
      }
      return false;
    };

    const isLoadStale = (): boolean =>
      activeLoadBookmarksToken !== myLoadToken ||
      mutationVersion !== startMutationVer ||
      myReadSeq < lastCommittedReadSeq;

    try {
      const fresh = await listBookmarksFn();
      if (disposed) {
        releaseLoadOwnership();
        return { ok: false, data: null, error: null, stale: true };
      }
      if (isLoadStale()) {
        if (releaseLoadOwnership()) {
          emit();
        }
        return { ok: false, data: null, error: null, stale: true };
      }
      lastCommittedReadSeq = myReadSeq;
      releaseLoadOwnership();
      commitSnapshot(fresh);
      emit();
      return {
        ok: true,
        data: cloneBookmarkStoreSnapshot(snapshot),
        error: null,
      };
    } catch (err) {
      if (disposed) {
        releaseLoadOwnership();
        return { ok: false, data: null, error: null, stale: true };
      }
      if (isLoadStale()) {
        if (releaseLoadOwnership()) {
          emit();
        }
        return { ok: false, data: null, error: null, stale: true };
      }
      const normalized = sanitizeBookmarkError(normalizeCommandError(err));
      releaseLoadOwnership();
      lastError = normalized;
      emit();
      return { ok: false, data: null, error: normalized };
    }
  }

  async function refreshSummaries(
    refreshOptions?: BookmarksRefreshSummaryOptions,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    if (disposed) {
      return { ok: false, data: null, error: null, stale: true };
    }
    const mySummaryToken = ++summaryRefreshSeq;
    const myReadSeq = ++readOrderSeq;
    const startMutationVer = mutationVersion;
    const targetIds =
      refreshOptions?.bookmarkIds && refreshOptions.bookmarkIds.length > 0
        ? Array.from(new Set(refreshOptions.bookmarkIds))
        : null;
    const preferListRefs = refreshOptions?.preferListRefs ?? true;

    activeSummaryRefreshToken = mySummaryToken;
    refreshingSummaries = true;
    lastError = null;
    emit();

    const releaseSummaryOwnership = (): boolean => {
      if (activeSummaryRefreshToken === mySummaryToken) {
        activeSummaryRefreshToken = null;
        refreshingSummaries = false;
        return true;
      }
      return false;
    };

    const isSummaryStale = (): boolean =>
      activeSummaryRefreshToken !== mySummaryToken ||
      mutationVersion !== startMutationVer ||
      myReadSeq < lastCommittedReadSeq;

    try {
      // 针对特定书签按需刷新：优先使用 repoListRefs（存在 repoId 时），缺省或未打开时回退 bookmarksList
      if (targetIds !== null && preferListRefs) {
        const targetSet = new Set(targetIds);
        const targetedEntries = snapshot.bookmarks.filter((entry) =>
          targetSet.has(entry.id),
        );
        if (targetedEntries.length === 0) {
          releaseSummaryOwnership();
          emit();
          return {
            ok: true,
            data: cloneBookmarkStoreSnapshot(snapshot),
            error: null,
          };
        }

        const updatedSummaryByBookmarkId = new Map<
          string,
          BookmarkRepoSummary | null
        >();
        const needsFallbackIds = new Set<string>();
        let firstRefError: CommandError | null = null;

        const refQueries: Array<
          Promise<{
            bookmarkId: string;
            summary: BookmarkRepoSummary | null;
            error: CommandError | null;
          }>
        > = [];

        for (const entry of targetedEntries) {
          const repoId = entry.summary?.repoId ?? null;
          if (repoId !== null && repoId.trim().length > 0) {
            refQueries.push(
              listRefsFn({ repoId })
                .then((refTree) => ({
                  bookmarkId: entry.id,
                  summary: buildBookmarkSummaryFromRefTree(refTree),
                  error: null,
                }))
                .catch((err) => ({
                  bookmarkId: entry.id,
                  summary: null,
                  error: sanitizeBookmarkError(normalizeCommandError(err)),
                })),
            );
          } else {
            needsFallbackIds.add(entry.id);
          }
        }

        if (refQueries.length > 0) {
          const refResults = await Promise.all(refQueries);
          for (const item of refResults) {
            if (item.error === null && item.summary !== null) {
              updatedSummaryByBookmarkId.set(item.bookmarkId, item.summary);
            } else {
              if (firstRefError === null && item.error !== null) {
                firstRefError = item.error;
              }
              needsFallbackIds.add(item.bookmarkId);
            }
          }
        }

        let fallbackError: CommandError | null = null;
        if (needsFallbackIds.size > 0) {
          try {
            const fresh = await listBookmarksFn();
            for (const freshBm of fresh.bookmarks) {
              if (needsFallbackIds.has(freshBm.id)) {
                updatedSummaryByBookmarkId.set(
                  freshBm.id,
                  freshBm.summary ? { ...freshBm.summary } : null,
                );
              }
            }
          } catch (err) {
            fallbackError = sanitizeBookmarkError(normalizeCommandError(err));
          }
        }

        if (disposed) {
          releaseSummaryOwnership();
          return { ok: false, data: null, error: null, stale: true };
        }

        if (isSummaryStale()) {
          if (releaseSummaryOwnership()) {
            emit();
          }
          return { ok: false, data: null, error: null, stale: true };
        }

        if (updatedSummaryByBookmarkId.size === 0) {
          const finalErr = fallbackError ?? firstRefError;
          releaseSummaryOwnership();
          lastError = finalErr;
          emit();
          return { ok: false, data: null, error: finalErr };
        }

        // 仅更新既有书签的 summary，绝不凭空写入假书签
        const nextSnapshot: BookmarkStoreSnapshot = {
          ...cloneBookmarkStoreSnapshot(snapshot),
          bookmarks: snapshot.bookmarks.map((entry) => {
            if (!updatedSummaryByBookmarkId.has(entry.id)) {
              return {
                ...entry,
                summary: entry.summary ? { ...entry.summary } : null,
              };
            }
            const nextSummary = updatedSummaryByBookmarkId.get(entry.id) ?? null;
            return {
              ...entry,
              summary: nextSummary ? { ...nextSummary } : null,
            };
          }),
        };

        lastCommittedReadSeq = myReadSeq;
        releaseSummaryOwnership();
        commitSnapshot(nextSnapshot);
        lastError = fallbackError;
        lastNotice = '书签工作区摘要与差值已刷新。';
        emit();
        return {
          ok: fallbackError === null,
          data: cloneBookmarkStoreSnapshot(snapshot),
          error: fallbackError,
        };
      }

      // 全量刷新：经 bookmarksList 统一重算全部书签的分支、差值、脏状态与上次 Fetch 时间
      const fresh = await listBookmarksFn();
      if (disposed) {
        releaseSummaryOwnership();
        return { ok: false, data: null, error: null, stale: true };
      }
      if (isSummaryStale()) {
        if (releaseSummaryOwnership()) {
          emit();
        }
        return { ok: false, data: null, error: null, stale: true };
      }
      lastCommittedReadSeq = myReadSeq;
      releaseSummaryOwnership();
      commitSnapshot(fresh);
      lastNotice = '全部书签差值与状态摘要已刷新。';
      emit();
      return {
        ok: true,
        data: cloneBookmarkStoreSnapshot(snapshot),
        error: null,
      };
    } catch (err) {
      if (disposed) {
        releaseSummaryOwnership();
        return { ok: false, data: null, error: null, stale: true };
      }
      if (isSummaryStale()) {
        if (releaseSummaryOwnership()) {
          emit();
        }
        return { ok: false, data: null, error: null, stale: true };
      }
      const normalized = sanitizeBookmarkError(normalizeCommandError(err));
      releaseSummaryOwnership();
      lastError = normalized;
      emit();
      return { ok: false, data: null, error: normalized };
    }
  }

  async function runMutation(
    request: BookmarkMutationRequest,
    successNotice?: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    if (disposed) {
      return { ok: false, data: null, error: null, stale: true };
    }
    const validation = validateBookmarkMutationRequest(request);
    if (!validation.ok) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: validation.errors.join('；'),
        retryable: false,
        details: { errors: validation.errors, kind: request.kind },
      };
      lastError = err;
      emit();
      return { ok: false, data: null, error: err };
    }

    // 写前绝不做乐观插入假书签，严格等待后端持久化成功返回权威快照；
    // 立即作废并释放此前在途的列表加载与摘要刷新忙碌态（R1-P2-01）
    mutationVersion += 1;
    invalidateInFlightRefreshes();
    inFlightMutations += 1;
    mutating = true;
    lastError = null;
    emit();

    let mutationSettled = false;
    const settleMutation = (): void => {
      if (mutationSettled) {
        return;
      }
      mutationSettled = true;
      inFlightMutations = Math.max(0, inFlightMutations - 1);
      mutating = inFlightMutations > 0;
    };

    try {
      const next = await mutateBookmarksFn(request);
      if (disposed) {
        settleMutation();
        return { ok: false, data: null, error: null, stale: true };
      }
      mutationVersion += 1;
      readOrderSeq += 1;
      lastCommittedReadSeq = readOrderSeq;
      invalidateInFlightRefreshes();
      settleMutation();
      commitSnapshot(next);
      if (successNotice) {
        lastNotice = successNotice;
      }
      emit();
      return {
        ok: true,
        data: cloneBookmarkStoreSnapshot(snapshot),
        error: null,
      };
    } catch (err) {
      if (disposed) {
        settleMutation();
        return { ok: false, data: null, error: null, stale: true };
      }
      const normalized = sanitizeBookmarkError(normalizeCommandError(err));
      settleMutation();
      lastError = normalized;
      emit();
      return { ok: false, data: null, error: normalized };
    } finally {
      settleMutation();
    }
  }

  async function createFolder(
    name: string,
    parentId: string | null = null,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    return await runMutation(
      {
        kind: 'createFolder',
        name: name.trim(),
        parentId: parentId && parentId.trim().length > 0 ? parentId.trim() : null,
      },
      `已创建书签文件夹「${name.trim()}」。`,
    );
  }

  async function renameFolder(
    folderId: string,
    name: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    return await runMutation(
      {
        kind: 'renameFolder',
        folderId: folderId.trim(),
        name: name.trim(),
      },
      `已重命名文件夹为「${name.trim()}」。`,
    );
  }

  async function removeFolder(
    folderId: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    return await runMutation(
      {
        kind: 'removeFolder',
        folderId: folderId.trim(),
      },
      '已删除书签文件夹（原有子书签已自动移至上级）。',
    );
  }

  async function addBookmark(input: {
    name?: string;
    worktreePath: string;
    folderId?: string | null;
  }): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    const rawPath = input.worktreePath;
    if (rawPath.trim().length === 0 || containsControlChar(rawPath)) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: '请输入有效的本地 Git 仓库路径（非空且不含控制字符）。',
        retryable: false,
        details: { field: 'worktreePath' },
      };
      lastError = err;
      emit();
      return { ok: false, data: null, error: err };
    }

    const resolvedName =
      input.name !== undefined && input.name.trim().length > 0
        ? input.name.trim()
        : deriveDefaultBookmarkName(rawPath);

    return await runMutation(
      {
        kind: 'addBookmark',
        name: resolvedName,
        worktreePath: rawPath,
        folderId:
          input.folderId && input.folderId.trim().length > 0
            ? input.folderId.trim()
            : null,
      },
      `已添加书签「${resolvedName}」。`,
    );
  }

  async function updateBookmark(input: {
    bookmarkId: string;
    name: string;
    folderId: string | null;
  }): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    return await runMutation(
      {
        kind: 'updateBookmark',
        bookmarkId: input.bookmarkId.trim(),
        name: input.name.trim(),
        folderId:
          input.folderId && input.folderId.trim().length > 0
            ? input.folderId.trim()
            : null,
      },
      `已更新书签「${input.name.trim()}」。`,
    );
  }

  async function removeBookmark(
    bookmarkId: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    return await runMutation(
      {
        kind: 'removeBookmark',
        bookmarkId: bookmarkId.trim(),
      },
      '已移除书签。',
    );
  }

  async function pinBookmark(
    bookmarkId: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    const nextOrder = buildPinnedBookmarkOrder(snapshot.bookmarks, bookmarkId);
    if (nextOrder === null) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: `未找到需要置顶的书签：${bookmarkId}`,
        retryable: false,
        details: { bookmarkId },
      };
      lastError = err;
      emit();
      return { ok: false, data: null, error: err };
    }
    return await runMutation(
      {
        kind: 'reorder',
        folderIds: [],
        bookmarkIds: nextOrder,
      },
      '已将书签置顶。',
    );
  }

  async function reorderBookmarks(
    folderIds: string[],
    bookmarkIds: string[],
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    return await runMutation({
      kind: 'reorder',
      folderIds,
      bookmarkIds,
    });
  }

  async function openRepo(
    path: string,
    preferredWindowLabel: string | null = defaultPreferredWindowLabel,
  ): Promise<BookmarksOpenRepoResult> {
    if (disposed) {
      return {
        ok: false,
        response: null,
        focusedExistingWindow: false,
        openedNewWindow: false,
        reservedConcurrent: false,
        error: null,
      };
    }
    if (path.trim().length === 0 || containsControlChar(path)) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: '仓库路径无效：路径不能为空且不得包含控制字符。',
        retryable: false,
        details: { field: 'path' },
      };
      lastError = err;
      emit();
      return {
        ok: false,
        response: null,
        focusedExistingWindow: false,
        openedNewWindow: false,
        reservedConcurrent: false,
        error: err,
      };
    }

    const dedupKey = normalizeBookmarkPathKey(path);
    if (inFlightOpenKeys.has(dedupKey)) {
      return {
        ok: true,
        response: null,
        focusedExistingWindow: false,
        openedNewWindow: false,
        reservedConcurrent: true,
        error: null,
      };
    }

    inFlightOpenKeys.add(dedupKey);
    openingPath = path;
    lastError = null;
    emit();

    try {
      const response = await focusOrOpenRepoFn({
        path,
        preferredWindowLabel,
        requestId: nextRequestId('bookmarks-open'),
      });
      if (disposed) {
        return {
          ok: false,
          response: null,
          focusedExistingWindow: false,
          openedNewWindow: false,
          reservedConcurrent: false,
          error: null,
        };
      }

      const focusedExistingWindow = response.outcome === 'FocusedExisting';
      const openedNewWindow = response.outcome === 'OpenedNew';
      const reservedConcurrent = response.outcome === 'ReservedConcurrent';

      // 仅确认已打开或聚焦既有窗口时记录本地打开映射，严格排除 ReservedConcurrent（R1-P2-03）
      if (focusedExistingWindow || openedNewWindow) {
        if (response.repoId.trim().length > 0) {
          knownOpenRepoIds.add(response.repoId.trim());
          if (response.windowLabel.trim().length > 0) {
            knownWindowsByRepoId.set(
              response.repoId.trim(),
              response.windowLabel.trim(),
            );
          }
        }
        if (response.canonicalWorktreePath.trim().length > 0) {
          knownOpenPaths.add(
            normalizeBookmarkPathKey(response.canonicalWorktreePath),
          );
        }
        if (response.canonicalGitDirPath.trim().length > 0) {
          knownOpenPaths.add(
            normalizeBookmarkPathKey(response.canonicalGitDirPath),
          );
        }
      }

      const result: BookmarksOpenRepoResult = {
        ok: true,
        response,
        focusedExistingWindow,
        openedNewWindow,
        reservedConcurrent,
        error: null,
      };
      lastFocusedResult = result;
      if (focusedExistingWindow) {
        lastNotice = `已聚焦已有仓库窗口（${response.windowLabel}）：${response.canonicalWorktreePath}`;
      } else if (openedNewWindow) {
        lastNotice = `已在新窗口（${response.windowLabel}）打开仓库：${response.canonicalWorktreePath}`;
      } else {
        lastNotice = `仓库正在窗口（${response.windowLabel}）打开中，已合并本次请求。`;
      }
      emit();
      options.onRepoOpened?.(result);
      return result;
    } catch (err) {
      if (disposed) {
        return {
          ok: false,
          response: null,
          focusedExistingWindow: false,
          openedNewWindow: false,
          reservedConcurrent: false,
          error: null,
        };
      }
      const normalized = sanitizeBookmarkError(normalizeCommandError(err));
      lastError = normalized;
      emit();
      return {
        ok: false,
        response: null,
        focusedExistingWindow: false,
        openedNewWindow: false,
        reservedConcurrent: false,
        error: normalized,
      };
    } finally {
      inFlightOpenKeys.delete(dedupKey);
      if (openingPath === path) {
        openingPath = null;
      }
      emit();
    }
  }

  async function initRepo(
    input: BookmarksInitRepoInput,
  ): Promise<BookmarksInitRepoResult> {
    if (disposed) {
      return {
        ok: false,
        initResponse: null,
        bookmarkAdded: false,
        openResult: null,
        snapshot: null,
        error: null,
      };
    }

    const normalizedBranch =
      input.defaultBranch !== undefined &&
      input.defaultBranch !== null &&
      input.defaultBranch.trim().length > 0
        ? input.defaultBranch.trim()
        : null;

    const initRequest: InitRepoRequest = {
      targetPath: input.targetPath,
      defaultBranch: normalizedBranch,
      operationId: nextRequestId('bookmarks-init'),
    };

    const validation = validateInitRepoRequest(initRequest);
    if (!validation.ok) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: validation.errors.join('；'),
        retryable: false,
        details: { errors: validation.errors },
      };
      lastError = err;
      emit();
      return {
        ok: false,
        initResponse: null,
        bookmarkAdded: false,
        openResult: null,
        snapshot: null,
        error: err,
      };
    }

    initializing = true;
    lastError = null;
    emit();

    let initResponse: InitRepoResponse;
    try {
      initResponse = await initRepoFn(initRequest);
    } catch (err) {
      // Init 失败时严禁登记假书签或尝试打开仓库
      if (disposed) {
        return {
          ok: false,
          initResponse: null,
          bookmarkAdded: false,
          openResult: null,
          snapshot: null,
          error: null,
        };
      }
      const normalized = sanitizeBookmarkError(normalizeCommandError(err));
      initializing = false;
      lastError = normalized;
      emit();
      return {
        ok: false,
        initResponse: null,
        bookmarkAdded: false,
        openResult: null,
        snapshot: null,
        error: normalized,
      };
    }

    if (disposed) {
      return {
        ok: false,
        initResponse: null,
        bookmarkAdded: false,
        openResult: null,
        snapshot: null,
        error: null,
      };
    }

    initializing = false;
    options.onRepoInitialized?.(initResponse);

    let bookmarkAdded = false;
    let secondaryError: CommandError | null = null;
    const shouldAddBookmark = input.addToBookmarks ?? true;
    if (shouldAddBookmark) {
      const addRes = await addBookmark({
        name:
          input.bookmarkName && input.bookmarkName.trim().length > 0
            ? input.bookmarkName.trim()
            : deriveDefaultBookmarkName(initResponse.worktreePath),
        worktreePath: initResponse.worktreePath,
        folderId: input.folderId ?? null,
      });
      bookmarkAdded = addRes.ok;
      if (!addRes.ok) {
        secondaryError = addRes.error;
      }
    }

    let openResult: BookmarksOpenRepoResult | null = null;
    if (input.openAfterInit === true) {
      openResult = await openRepo(initResponse.worktreePath);
      if (!openResult.ok && secondaryError === null) {
        secondaryError = openResult.error;
      }
    }

    if (secondaryError === null) {
      lastNotice = `已初始化新仓库（默认分支 ${initResponse.defaultBranch}）：${initResponse.worktreePath}`;
    }
    emit();

    return {
      ok: true,
      initResponse,
      bookmarkAdded,
      openResult,
      snapshot: cloneBookmarkStoreSnapshot(snapshot),
      error: secondaryError,
    };
  }

  function requestClone(request?: Partial<BookmarksCloneRequest>): void {
    if (disposed) {
      return;
    }
    options.onRequestClone?.({
      folderId: request?.folderId ?? null,
      suggestedTargetPath: request?.suggestedTargetPath ?? null,
    });
  }

  function clearFeedback(): void {
    if (disposed) {
      return;
    }
    lastError = null;
    lastNotice = null;
    emit();
  }

  function dispose(): void {
    disposed = true;
    invalidateInFlightRefreshes();
    inFlightMutations = 0;
    mutating = false;
    initializing = false;
    openingPath = null;
    listeners.clear();
    inFlightOpenKeys.clear();
  }

  return {
    getState,
    subscribe,
    setExternalSnapshot,
    setOpenWindowInfo,
    isFolderCollapsed,
    toggleFolderCollapsed,
    setFolderCollapsed,
    refreshBookmarks,
    refreshSummaries,
    createFolder,
    renameFolder,
    removeFolder,
    addBookmark,
    updateBookmark,
    removeBookmark,
    pinBookmark,
    reorderBookmarks,
    openRepo,
    initRepo,
    requestClone,
    clearFeedback,
    dispose,
  };
}
