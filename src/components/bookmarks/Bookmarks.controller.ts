// 书签与多仓管理无头控制器入口：维护状态内核、订阅派发、折叠与打开窗口态，并组合刷新/变更/仓库动作子模块
import type { CommandError } from '$lib/ipc';
import {
  bookmarksList,
  bookmarksMutate,
  repoInit,
  repoListRefs,
  windowFocusOrOpenRepo,
  type BookmarkStoreSnapshot,
} from '$lib/ipc_m11';
import {
  cloneBookmarkStoreSnapshot,
  normalizeBookmarkPathKey,
} from './Bookmarks.helpers';
import { createBookmarksMutationActions } from './Bookmarks.mutations';
import { createBookmarksRefreshActions } from './Bookmarks.refresh';
import { createBookmarksRepoActions } from './Bookmarks.repo-actions';
import {
  EMPTY_BOOKMARK_STORE_SNAPSHOT,
  type BookmarksConfirmedOpenOutcome,
  type BookmarksController,
  type BookmarksControllerKernel,
  type BookmarksControllerOptions,
  type BookmarksControllerState,
  type BookmarksInFlightInitContext,
  type BookmarksNoticeCategory,
  type BookmarksOpenRepoResult,
  type OpenWindowMatchState,
} from './Bookmarks.types';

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
  const hostPlatform = options.platform;
  const normalizePathKey = (rawPath: string): string =>
    normalizeBookmarkPathKey(rawPath, hostPlatform);

  let snapshot: BookmarkStoreSnapshot = options.initialSnapshot
    ? cloneBookmarkStoreSnapshot(options.initialSnapshot)
    : cloneBookmarkStoreSnapshot(EMPTY_BOOKMARK_STORE_SNAPSHOT);
  let loaded =
    options.initialSnapshot !== undefined && options.initialSnapshot !== null;
  let loading = false;
  let refreshingSummaries = false;
  let mutating = false;
  let openingPath: string | null = null;
  let initializing = false;
  let lastError: CommandError | null = null;
  let lastNotice: string | null = null;
  let lastNoticeCategory: BookmarksNoticeCategory | null = null;
  let lastFocusedResult: BookmarksOpenRepoResult | null = null;
  let disposed = false;

  const collapsedFolderIds = new Set<string>(
    options.initialCollapsedFolderIds ?? [],
  );
  const knownOpenRepoIds = new Set<string>(options.openRepoIds ?? []);
  const knownOpenPaths = new Set<string>();
  for (const p of options.openRepoPaths ?? []) {
    if (p.trim().length > 0) {
      knownOpenPaths.add(normalizePathKey(p));
    }
  }
  const knownWindowsByRepoId = new Map<string, string>(
    Object.entries(options.openWindowsByRepoId ?? {}),
  );
  /** 已确认打开（OpenedNew / FocusedExisting）的仓库状态，按窗口身份与并发请求代次严格隔离（P2-R4-02 / P2-02） */
  const confirmedOpenOutcomes = new Map<string, BookmarksConfirmedOpenOutcome>();
  /** 外部权威窗口状态代次：窗口移除或迁移时递增，立即隔离历史窗口确认缓存（P2-02） */
  let windowStateEpoch = 0;
  /** 真实发起开窗 IPC 请求的单调序号：仅同批并发请求受防倒退保护（P2-02） */
  let openLaunchSeq = 0;

  interface InFlightOpenEntry {
    keys: Set<string>;
    /** 真实在途开窗共享 Promise：所有命中等价路径/别名的请求均 await 此 Promise 获取真实结果（P2-01） */
    promise: Promise<BookmarksOpenRepoResult>;
    /** 强绑定到本次在途开窗的活跃初始化令牌集合（别名命中或 initRepo 显式附着时加入，强制校验 repoId 一致） */
    boundInitTokens: Set<number>;
    /** 未带活跃令牌时通过 initRepo 显式附着的强绑定初始化上下文（兜底支持） */
    explicitBoundInitContexts: Map<string, BookmarksInFlightInitContext>;
    /** 按目标 repoId 索引的弱候选初始化上下文（用于未知软链接按 repoId 事后合并默认分支，绝不误报无关路径错仓） */
    candidateInitContextsByRepoId: Map<string, BookmarksInFlightInitContext>;
  }

  interface ActiveInitEntry {
    context: BookmarksInFlightInitContext;
    /** 若别名普通开窗在 addBookmark 暂停期间已先完成，保留其结果供随后的自动开窗直接复核，绝不重发第 2 次 IPC（P2-01） */
    settledOpenResult: BookmarksOpenRepoResult | null;
    openCallbackDispatched: boolean;
  }

  let inFlightOpenSeq = 0;
  let activeInitSeq = 0;
  const inFlightOpens = new Map<number, InFlightOpenEntry>();
  /** 当前仍在执行 addBookmark / openAfterInit 阶段的初始化上下文（含已登记路径别名键与先期完成的别名开窗结果，结束立即清理） */
  const activeInitContexts = new Map<number, ActiveInitEntry>();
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
      lastNoticeCategory,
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
    const prevOpenRepoIds = new Set<string>(knownOpenRepoIds);
    const prevWindowsByRepoId = new Map<string, string>(knownWindowsByRepoId);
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
          knownOpenPaths.add(normalizePathKey(p));
        }
      }
    }
    if (info.activeWorktreePath && info.activeWorktreePath.trim().length > 0) {
      knownOpenPaths.add(normalizePathKey(info.activeWorktreePath));
    }
    if (hasExternalIds || hasExternalWindows) {
      let authorityChanged = false;
      for (const prevId of prevOpenRepoIds) {
        if (!knownOpenRepoIds.has(prevId)) {
          authorityChanged = true;
          break;
        }
      }
      if (!authorityChanged && hasExternalWindows) {
        for (const [prevRepoId, prevLabel] of prevWindowsByRepoId.entries()) {
          if (knownWindowsByRepoId.get(prevRepoId) !== prevLabel) {
            authorityChanged = true;
            break;
          }
        }
        if (!authorityChanged) {
          for (const [nextRepoId, nextLabel] of knownWindowsByRepoId.entries()) {
            if (prevWindowsByRepoId.get(nextRepoId) !== nextLabel) {
              authorityChanged = true;
              break;
            }
          }
        }
      }
      // 外部权威窗口迁移（如 win-A -> win-B）或关闭时，立即废弃旧窗口确认缓存并推进代次（P2-02）
      for (const [confirmedRepoId, confirmed] of Array.from(
        confirmedOpenOutcomes.entries(),
      )) {
        const repoClosed = !knownOpenRepoIds.has(confirmedRepoId);
        const windowMoved =
          hasExternalWindows &&
          (knownWindowsByRepoId.get(confirmedRepoId) ?? '') !==
            confirmed.windowLabel;
        if (repoClosed || windowMoved) {
          confirmedOpenOutcomes.delete(confirmedRepoId);
          authorityChanged = true;
        }
      }
      if (authorityChanged) {
        windowStateEpoch += 1;
      }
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

  function clearFeedback(): void {
    if (disposed) {
      return;
    }
    lastError = null;
    lastNotice = null;
    lastNoticeCategory = null;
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
    inFlightOpens.clear();
    activeInitContexts.clear();
    confirmedOpenOutcomes.clear();
  }

  const kernel: BookmarksControllerKernel = {
    isDisposed: () => disposed,
    getSnapshot: () => snapshot,
    getMutationVersion: () => mutationVersion,
    bumpMutationVersion: () => {
      mutationVersion += 1;
      return mutationVersion;
    },
    nextReadOrderSeq: () => {
      readOrderSeq += 1;
      return readOrderSeq;
    },
    getLastCommittedReadSeq: () => lastCommittedReadSeq,
    setLastCommittedReadSeq: (seq) => {
      lastCommittedReadSeq = seq;
    },
    nextLoadBookmarksToken: () => {
      loadBookmarksSeq += 1;
      return loadBookmarksSeq;
    },
    isActiveLoadBookmarksToken: (token) => activeLoadBookmarksToken === token,
    setActiveLoadBookmarksToken: (token) => {
      activeLoadBookmarksToken = token;
    },
    nextSummaryRefreshToken: () => {
      summaryRefreshSeq += 1;
      return summaryRefreshSeq;
    },
    isActiveSummaryRefreshToken: (token) => activeSummaryRefreshToken === token,
    setActiveSummaryRefreshToken: (token) => {
      activeSummaryRefreshToken = token;
    },
    setLoading: (value) => {
      loading = value;
    },
    setRefreshingSummaries: (value) => {
      refreshingSummaries = value;
    },
    beginMutationCount: () => {
      inFlightMutations += 1;
      mutating = true;
    },
    endMutationCount: () => {
      inFlightMutations = Math.max(0, inFlightMutations - 1);
      mutating = inFlightMutations > 0;
    },
    setOpeningPath: (path) => {
      openingPath = path;
    },
    getOpeningPath: () => openingPath,
    setInitializing: (value) => {
      initializing = value;
    },
    setLastError: (error) => {
      lastError = error;
    },
    getLastError: () => lastError,
    setLastNotice: (notice, category = 'general') => {
      lastNotice = notice;
      lastNoticeCategory = notice === null ? null : category;
    },
    getLastNotice: () => lastNotice,
    setLastFocusedResult: (result) => {
      lastFocusedResult = result;
    },
    normalizePathKey,
    expandKnownAliasKeys: (keys) => {
      const expanded = new Set<string>();
      for (const key of keys) {
        if (key.length > 0) {
          expanded.add(key);
        }
      }
      if (expanded.size === 0) {
        return [];
      }
      // 在活跃初始化别名组与当前在途开窗键组上做固定点扩散，确保原始路径、规范路径与 gitdir 全部合流到同一去重集合（P2-R4-02）
      let grew = true;
      while (grew) {
        grew = false;
        for (const activeEntry of activeInitContexts.values()) {
          const ctxAliases = activeEntry.context.aliasKeys ?? [];
          if (ctxAliases.some((alias) => expanded.has(alias))) {
            for (const alias of ctxAliases) {
              if (alias.length > 0 && !expanded.has(alias)) {
                expanded.add(alias);
                grew = true;
              }
            }
          }
        }
        for (const entry of inFlightOpens.values()) {
          let intersects = false;
          for (const key of entry.keys) {
            if (expanded.has(key)) {
              intersects = true;
              break;
            }
          }
          if (intersects) {
            for (const key of entry.keys) {
              if (key.length > 0 && !expanded.has(key)) {
                expanded.add(key);
                grew = true;
              }
            }
          }
        }
      }
      return Array.from(expanded);
    },
    nextOpenLaunchSeq: () => {
      openLaunchSeq += 1;
      return openLaunchSeq;
    },
    getWindowStateEpoch: () => windowStateEpoch,
    recordConfirmedOpenWindow: (info) => {
      const trimmedRepoId = info.repoId.trim();
      const trimmedWindowLabel = info.windowLabel.trim();
      if (trimmedRepoId.length > 0) {
        knownOpenRepoIds.add(trimmedRepoId);
        if (trimmedWindowLabel.length > 0) {
          knownWindowsByRepoId.set(trimmedRepoId, trimmedWindowLabel);
        }
        const prev = confirmedOpenOutcomes.get(trimmedRepoId);
        const sameWindowAndEpoch =
          prev !== undefined &&
          prev.windowLabel === trimmedWindowLabel &&
          prev.windowStateEpoch === windowStateEpoch;
        confirmedOpenOutcomes.set(trimmedRepoId, {
          repoId: trimmedRepoId,
          outcome: info.outcome,
          windowLabel: trimmedWindowLabel,
          canonicalWorktreePath: info.canonicalWorktreePath,
          canonicalGitDirPath: info.canonicalGitDirPath,
          includesInitNotice:
            info.includesInitNotice === true ||
            (sameWindowAndEpoch && prev.includesInitNotice === true),
          windowStateEpoch,
          confirmedAtLaunchSeq: openLaunchSeq,
        });
      }
      if (info.canonicalWorktreePath.trim().length > 0) {
        knownOpenPaths.add(normalizePathKey(info.canonicalWorktreePath));
      }
      if (info.canonicalGitDirPath.trim().length > 0) {
        knownOpenPaths.add(normalizePathKey(info.canonicalGitDirPath));
      }
    },
    getMatchingConfirmedOpenOutcome: (params) => {
      const trimmedRepoId = params.repoId.trim();
      const trimmedWindowLabel = params.windowLabel.trim();
      if (trimmedRepoId.length === 0 || trimmedWindowLabel.length === 0) {
        return null;
      }
      const existing = confirmedOpenOutcomes.get(trimmedRepoId);
      if (!existing) {
        return null;
      }
      // 权威窗口代次变化或窗口身份已迁移时立即废弃旧确认记录，绝不用旧窗口重写新响应（P2-02）
      if (
        existing.windowStateEpoch !== windowStateEpoch ||
        params.requestWindowEpoch !== windowStateEpoch ||
        existing.windowLabel !== trimmedWindowLabel
      ) {
        if (
          existing.windowStateEpoch !== windowStateEpoch ||
          existing.windowLabel !== trimmedWindowLabel
        ) {
          confirmedOpenOutcomes.delete(trimmedRepoId);
        }
        return null;
      }
      // 仅对在本次确认之前即已发出的同批并发迟到请求启用防倒退保护（P2-02）
      if (params.requestLaunchSeq > existing.confirmedAtLaunchSeq) {
        return null;
      }
      return { ...existing };
    },
    markConfirmedOpenIncludesInitNotice: (repoId, windowLabel) => {
      const trimmed = repoId.trim();
      const existing = confirmedOpenOutcomes.get(trimmed);
      if (
        existing &&
        existing.windowStateEpoch === windowStateEpoch &&
        (windowLabel === undefined || existing.windowLabel === windowLabel.trim())
      ) {
        confirmedOpenOutcomes.set(trimmed, {
          ...existing,
          includesInitNotice: true,
        });
      }
    },
    findInFlightOpenByKeys: (keys) => {
      for (const [token, entry] of inFlightOpens.entries()) {
        for (const key of keys) {
          if (key.length > 0 && entry.keys.has(key)) {
            return { token, promise: entry.promise };
          }
        }
      }
      return null;
    },
    beginInFlightOpen: (keys, promise, initContext = null) => {
      inFlightOpenSeq += 1;
      const token = inFlightOpenSeq;
      const keySet = new Set<string>();
      for (const key of keys) {
        if (key.length > 0) {
          keySet.add(key);
        }
      }
      const boundInitTokens = new Set<number>();
      const explicitBoundInitContexts = new Map<
        string,
        BookmarksInFlightInitContext
      >();
      const candidateInitContextsByRepoId = new Map<
        string,
        BookmarksInFlightInitContext
      >();

      // 检查当前全部活跃初始化上下文：
      // 1. 弱候选表按 repoId 继承（支持未知软链接事后按 repoId 合并默认分支）；
      // 2. 路径别名键与本开窗键集相交者建立强绑定，强制校验响应 repoId 并回写先期完成结果（P2-01）。
      for (const [initToken, activeEntry] of activeInitContexts.entries()) {
        const activeCtx = activeEntry.context;
        if (activeCtx.repoId.trim().length > 0) {
          candidateInitContextsByRepoId.set(activeCtx.repoId.trim(), {
            ...activeCtx,
          });
        }
        const aliases = activeCtx.aliasKeys ?? [];
        if (aliases.some((alias) => keySet.has(alias))) {
          boundInitTokens.add(initToken);
          for (const alias of aliases) {
            if (alias.length > 0) {
              keySet.add(alias);
            }
          }
        }
      }

      if (initContext && initContext.repoId.trim().length > 0) {
        const normalizedCtx: BookmarksInFlightInitContext = {
          ...initContext,
          repoId: initContext.repoId.trim(),
          defaultBranch: initContext.defaultBranch.trim(),
        };
        candidateInitContextsByRepoId.set(normalizedCtx.repoId, normalizedCtx);
        if (
          normalizedCtx.initToken !== undefined &&
          activeInitContexts.has(normalizedCtx.initToken)
        ) {
          boundInitTokens.add(normalizedCtx.initToken);
        } else {
          explicitBoundInitContexts.set(normalizedCtx.repoId, normalizedCtx);
        }
      }

      inFlightOpens.set(token, {
        keys: keySet,
        promise,
        boundInitTokens,
        explicitBoundInitContexts,
        candidateInitContextsByRepoId,
      });
      return token;
    },
    attachInFlightOpenInitContext: (openToken, keys, context) => {
      const entry = inFlightOpens.get(openToken);
      if (!entry) {
        return;
      }
      for (const key of keys) {
        if (key.length > 0) {
          entry.keys.add(key);
        }
      }
      const repoId = context.repoId.trim();
      const defaultBranch = context.defaultBranch.trim();
      if (repoId.length > 0 && defaultBranch.length > 0) {
        const normalizedCtx: BookmarksInFlightInitContext = {
          initToken: context.initToken,
          repoId,
          defaultBranch,
          worktreePath: context.worktreePath,
          bookmarkError: context.bookmarkError,
          aliasKeys: context.aliasKeys ? [...context.aliasKeys] : undefined,
        };
        entry.candidateInitContextsByRepoId.set(repoId, normalizedCtx);
        if (
          context.initToken !== undefined &&
          activeInitContexts.has(context.initToken)
        ) {
          entry.boundInitTokens.add(context.initToken);
        } else {
          entry.explicitBoundInitContexts.set(repoId, normalizedCtx);
        }
      }
    },
    getBoundInitContexts: (openToken) => {
      const entry = inFlightOpens.get(openToken);
      if (!entry) {
        return [];
      }
      const result: BookmarksInFlightInitContext[] = [];
      const seenRepoIds = new Set<string>();
      for (const initToken of entry.boundInitTokens) {
        const activeEntry = activeInitContexts.get(initToken);
        if (activeEntry) {
          seenRepoIds.add(activeEntry.context.repoId);
          result.push({ ...activeEntry.context });
        }
      }
      for (const [repoId, ctx] of entry.explicitBoundInitContexts.entries()) {
        if (!seenRepoIds.has(repoId)) {
          seenRepoIds.add(repoId);
          result.push({ ...ctx });
        }
      }
      return result;
    },
    resolveInFlightOpenInitContext: (openToken, actualRepoId) => {
      const entry = inFlightOpens.get(openToken);
      const repoId = actualRepoId.trim();
      if (!entry || repoId.length === 0) {
        return null;
      }
      // 优先读取强绑定活跃初始化上下文的最新快照（实时包含最新 bookmarkError）
      for (const initToken of entry.boundInitTokens) {
        const activeEntry = activeInitContexts.get(initToken);
        if (activeEntry && activeEntry.context.repoId === repoId) {
          return { ...activeEntry.context };
        }
      }
      const explicit = entry.explicitBoundInitContexts.get(repoId);
      if (explicit) {
        return { ...explicit };
      }
      for (const activeEntry of activeInitContexts.values()) {
        if (activeEntry.context.repoId === repoId) {
          return { ...activeEntry.context };
        }
      }
      const matched = entry.candidateInitContextsByRepoId.get(repoId);
      return matched ? { ...matched } : null;
    },
    recordSettledInitOpenResult: (openToken, result, callbackDispatched) => {
      const entry = inFlightOpens.get(openToken);
      if (!entry) {
        return;
      }
      for (const initToken of entry.boundInitTokens) {
        const activeEntry = activeInitContexts.get(initToken);
        if (activeEntry) {
          activeEntry.settledOpenResult = { ...result };
          activeEntry.openCallbackDispatched =
            activeEntry.openCallbackDispatched || callbackDispatched;
        }
      }
    },
    getActiveInitSettledOpenResult: (initToken) => {
      const activeEntry = activeInitContexts.get(initToken);
      if (!activeEntry || activeEntry.settledOpenResult === null) {
        return null;
      }
      return {
        result: { ...activeEntry.settledOpenResult },
        callbackDispatched: activeEntry.openCallbackDispatched,
      };
    },
    finishInFlightOpen: (openToken) => {
      inFlightOpens.delete(openToken);
    },
    beginActiveInitContext: (context) => {
      activeInitSeq += 1;
      const initToken = activeInitSeq;
      const dedupAliases: string[] = [];
      const seenAlias = new Set<string>();
      for (const alias of context.aliasKeys ?? []) {
        if (alias.length > 0 && !seenAlias.has(alias)) {
          seenAlias.add(alias);
          dedupAliases.push(alias);
        }
      }
      const normalized: BookmarksInFlightInitContext = {
        initToken,
        repoId: context.repoId.trim(),
        defaultBranch: context.defaultBranch.trim(),
        worktreePath: context.worktreePath,
        bookmarkError: context.bookmarkError,
        aliasKeys: dedupAliases,
      };
      if (normalized.repoId.length > 0 && normalized.defaultBranch.length > 0) {
        activeInitContexts.set(initToken, {
          context: normalized,
          settledOpenResult: null,
          openCallbackDispatched: false,
        });
        // 同步广播给此刻已在途的开窗请求（弱候选按 repoId 匹配；命中任一已知别名的在途条目立即补齐别名键并建立强绑定，P2-R4-02 / P2-01）
        for (const entry of inFlightOpens.values()) {
          entry.candidateInitContextsByRepoId.set(normalized.repoId, {
            ...normalized,
          });
          if (dedupAliases.some((alias) => entry.keys.has(alias))) {
            entry.boundInitTokens.add(initToken);
            for (const alias of dedupAliases) {
              entry.keys.add(alias);
            }
          }
        }
      }
      return initToken;
    },
    updateActiveInitContextBookmarkError: (initToken, bookmarkError) => {
      const currentEntry = activeInitContexts.get(initToken);
      if (!currentEntry) {
        return;
      }
      const updated: BookmarksInFlightInitContext = {
        ...currentEntry.context,
        bookmarkError,
      };
      currentEntry.context = updated;
      for (const entry of inFlightOpens.values()) {
        if (entry.candidateInitContextsByRepoId.has(updated.repoId)) {
          entry.candidateInitContextsByRepoId.set(updated.repoId, {
            ...updated,
          });
        }
        if (entry.explicitBoundInitContexts.has(updated.repoId)) {
          entry.explicitBoundInitContexts.set(updated.repoId, { ...updated });
        }
      }
    },
    finishActiveInitContext: (initToken) => {
      activeInitContexts.delete(initToken);
    },
    hasActiveInitBookmarkError: () => {
      for (const activeEntry of activeInitContexts.values()) {
        if (activeEntry.context.bookmarkError !== null) {
          return true;
        }
      }
      return false;
    },
    invalidateInFlightRefreshes,
    nextRequestId,
    commitSnapshot,
    emit,
  };

  const refreshActions = createBookmarksRefreshActions(kernel, {
    listBookmarks: listBookmarksFn,
    listRefs: listRefsFn,
  });

  const mutationActions = createBookmarksMutationActions(kernel, {
    mutateBookmarks: mutateBookmarksFn,
  });

  const repoActions = createBookmarksRepoActions(kernel, {
    focusOrOpenRepo: focusOrOpenRepoFn,
    initRepo: initRepoFn,
    getDefaultPreferredWindowLabel: () =>
      options.getPreferredWindowLabel !== undefined
        ? options.getPreferredWindowLabel()
        : defaultPreferredWindowLabel,
    addBookmark: mutationActions.addBookmark,
    onRepoOpened: options.onRepoOpened,
    onRepoInitialized: options.onRepoInitialized,
    onRequestClone: options.onRequestClone,
  });

  return {
    getState,
    subscribe,
    setExternalSnapshot,
    setOpenWindowInfo,
    isFolderCollapsed,
    toggleFolderCollapsed,
    setFolderCollapsed,
    ...refreshActions,
    ...mutationActions,
    ...repoActions,
    clearFeedback,
    dispose,
  };
}
