import { normalizeCommandError, type CommandError } from '$lib/ipc';
import { windowFocusOrOpenRepo, type RecentRepoEntry } from '$lib/ipc_m11';
import type {
  OpenQuicklySearchInput,
  OpenQuicklyCandidate,
  OpenQuicklyMatchField,
  OpenQuicklyCandidateKind,
  OpenQuicklyExecutorOptions,
  OpenQuicklyOpenResult,
} from './OpenQuickly.types';
import {
  normalizeOpenQuicklyPathKey,
  detectOpenQuicklyPlatform,
  containsControlChar,
  isLikelyDirectRepoPath,
  isExplicitDirectRepoPath,
  formatBranchShortName,
  computeFuzzyMatchScore,
  derivePathTitle,
  sanitizeOpenQuicklyError,
} from './OpenQuickly.search';

function resolveCandidateOpenWindow(
  target: {
    repoId: string | null;
    worktreePath: string;
    canonicalGitDirPath: string | null;
  },
  input: OpenQuicklySearchInput,
  resolvedPlatform: 'macos' | 'windows' | 'linux',
): { isOpen: boolean; windowLabel: string | null } {
  const repoId = target.repoId?.trim() ?? '';
  const winMap = input.openWindowsByRepoId;

  if (repoId.length > 0) {
    if (winMap && Object.prototype.hasOwnProperty.call(winMap, repoId)) {
      const label = winMap[repoId];
      return {
        isOpen: true,
        windowLabel:
          typeof label === 'string' && label.trim().length > 0 ? label : null,
      };
    }
    if (input.activeRepoId && input.activeRepoId === repoId) {
      return { isOpen: true, windowLabel: null };
    }
    if (input.openRepoIds) {
      const idSet =
        input.openRepoIds instanceof Set
          ? input.openRepoIds
          : new Set<string>(input.openRepoIds);
      if (idSet.has(repoId)) {
        return { isOpen: true, windowLabel: null };
      }
    }
  }

  const keys = [
    normalizeOpenQuicklyPathKey(target.worktreePath, resolvedPlatform),
  ];
  if (target.canonicalGitDirPath && target.canonicalGitDirPath.trim().length > 0) {
    keys.push(
      normalizeOpenQuicklyPathKey(target.canonicalGitDirPath, resolvedPlatform),
    );
  }

  if (input.activeWorktreePath && input.activeWorktreePath.trim().length > 0) {
    const activeKey = normalizeOpenQuicklyPathKey(
      input.activeWorktreePath,
      resolvedPlatform,
    );
    if (keys.includes(activeKey)) {
      return { isOpen: true, windowLabel: null };
    }
  }

  if (input.openRepoPaths) {
    const openKeys = new Set<string>();
    for (const p of input.openRepoPaths) {
      if (p.trim().length > 0) {
        openKeys.add(normalizeOpenQuicklyPathKey(p, resolvedPlatform));
      }
    }
    for (const key of keys) {
      if (openKeys.has(key)) {
        return { isOpen: true, windowLabel: null };
      }
    }
  }

  return { isOpen: false, windowLabel: null };
}

/**
 * 合并书签与最近仓库并按检索词执行实时模糊检索（匹配别名、路径、分支），
 * 按宿主路径语义去重并确保精确路径或明确直接路径候选优先于模糊匹配结果（R1-P1-16）。
 */
export function buildOpenQuicklyCandidates(
  input: OpenQuicklySearchInput,
): OpenQuicklyCandidate[] {
  const resolvedPlatform = input.platform ?? detectOpenQuicklyPlatform();
  const rawQuery = input.query;
  const trimmedQuery = rawQuery.trim();
  const hasQuery = trimmedQuery.length > 0;
  const queryIsLikelyPath =
    hasQuery &&
    !containsControlChar(rawQuery) &&
    isLikelyDirectRepoPath(rawQuery, resolvedPlatform);
  const queryIsExplicitPath =
    queryIsLikelyPath &&
    isExplicitDirectRepoPath(rawQuery, resolvedPlatform);
  const normalizedRawQueryPath = queryIsLikelyPath
    ? normalizeOpenQuicklyPathKey(rawQuery, resolvedPlatform)
    : null;

  const folderNameById = new Map<string, string>();
  for (const folder of input.folders ?? []) {
    folderNameById.set(folder.id, folder.name);
  }

  const recentByCanonicalKey = new Map<string, RecentRepoEntry>();
  for (const recent of input.recents) {
    const key = normalizeOpenQuicklyPathKey(
      recent.canonicalGitDirPath || recent.worktreePath,
      resolvedPlatform,
    );
    const existing = recentByCanonicalKey.get(key);
    if (!existing || recent.lastOpenedAtMs > existing.lastOpenedAtMs) {
      recentByCanonicalKey.set(key, recent);
    }
  }

  const seenKeys = new Set<string>();
  const results: OpenQuicklyCandidate[] = [];

  const sortedBookmarks = [...input.bookmarks].sort(
    (a, b) => a.sortOrder - b.sortOrder,
  );

  for (const bm of sortedBookmarks) {
    const key = normalizeOpenQuicklyPathKey(
      bm.canonicalGitDirPath || bm.worktreePath,
      resolvedPlatform,
    );
    if (seenKeys.has(key)) {
      continue;
    }
    seenKeys.add(key);

    const branchLabel = formatBranchShortName(bm.summary?.headRef ?? null);
    const rawHeadRef = bm.summary?.headRef ?? null;
    const recentMatch = recentByCanonicalKey.get(key) ?? null;
    const openStatus = resolveCandidateOpenWindow(
      {
        repoId: bm.summary?.repoId ?? null,
        worktreePath: bm.worktreePath,
        canonicalGitDirPath: bm.canonicalGitDirPath,
      },
      input,
      resolvedPlatform,
    );

    const bmWorktreeKey = normalizeOpenQuicklyPathKey(
      bm.worktreePath,
      resolvedPlatform,
    );
    const bmGitDirKey =
      bm.canonicalGitDirPath.length > 0
        ? normalizeOpenQuicklyPathKey(bm.canonicalGitDirPath, resolvedPlatform)
        : null;
    const isExactPathMatch =
      normalizedRawQueryPath !== null &&
      (bmWorktreeKey === normalizedRawQueryPath ||
        (bmGitDirKey !== null && bmGitDirKey === normalizedRawQueryPath));

    let score = 0;
    const matchedFields: OpenQuicklyMatchField[] = [];
    if (!hasQuery) {
      // 无搜索词时优先展示已打开窗口与书签（按 sortOrder 稳定排布）
      score = (openStatus.isOpen ? 400 : 200) - Math.min(150, bm.sortOrder);
    } else {
      const nameScore = computeFuzzyMatchScore(trimmedQuery, bm.name);
      const pathScore = computeFuzzyMatchScore(trimmedQuery, bm.worktreePath);
      const branchScoreShort = branchLabel
        ? computeFuzzyMatchScore(trimmedQuery, branchLabel)
        : 0;
      const branchScoreFull = rawHeadRef
        ? computeFuzzyMatchScore(trimmedQuery, rawHeadRef)
        : 0;
      const branchScore = Math.max(branchScoreShort, branchScoreFull);

      if (nameScore > 0) {
        matchedFields.push('name');
      }
      if (isExactPathMatch || pathScore > 0) {
        matchedFields.push('path');
      }
      if (branchScore > 0) {
        matchedFields.push('branch');
      }

      if (isExactPathMatch) {
        // 精确路径匹配严格高于任意模糊匹配与直接路径候选
        score = 3000 + (openStatus.isOpen ? 25 : 0);
      } else {
        const weighted = Math.max(
          nameScore > 0 ? nameScore + 120 : 0,
          branchScore > 0 ? branchScore + 60 : 0,
          pathScore,
        );
        if (weighted === 0) {
          continue;
        }
        score = weighted + (openStatus.isOpen ? 25 : 0);
      }
    }

    results.push({
      id: `bookmark:${bm.id}`,
      kind: 'bookmark',
      title: bm.name,
      worktreePath: bm.worktreePath,
      canonicalGitDirPath: bm.canonicalGitDirPath,
      repoId: bm.summary?.repoId ?? null,
      branchLabel,
      folderName:
        bm.folderId !== null ? (folderNameById.get(bm.folderId) ?? null) : null,
      dirty: bm.summary?.dirty ?? false,
      ahead: bm.summary?.ahead ?? 0,
      behind: bm.summary?.behind ?? 0,
      diverged: bm.summary?.diverged ?? false,
      isOpen: openStatus.isOpen,
      openWindowLabel: openStatus.windowLabel,
      lastOpenedAtMs: recentMatch?.lastOpenedAtMs ?? null,
      score,
      matchedFields,
    });
  }

  const sortedRecents = [...input.recents].sort(
    (a, b) => b.lastOpenedAtMs - a.lastOpenedAtMs,
  );

  for (let idx = 0; idx < sortedRecents.length; idx += 1) {
    const recent = sortedRecents[idx];
    const key = normalizeOpenQuicklyPathKey(
      recent.canonicalGitDirPath || recent.worktreePath,
      resolvedPlatform,
    );
    if (seenKeys.has(key)) {
      continue;
    }
    seenKeys.add(key);

    const openStatus = resolveCandidateOpenWindow(
      {
        repoId: null,
        worktreePath: recent.worktreePath,
        canonicalGitDirPath: recent.canonicalGitDirPath,
      },
      input,
      resolvedPlatform,
    );

    const recentWorktreeKey = normalizeOpenQuicklyPathKey(
      recent.worktreePath,
      resolvedPlatform,
    );
    const recentGitDirKey =
      recent.canonicalGitDirPath.length > 0
        ? normalizeOpenQuicklyPathKey(
            recent.canonicalGitDirPath,
            resolvedPlatform,
          )
        : null;
    const isExactPathMatch =
      normalizedRawQueryPath !== null &&
      (recentWorktreeKey === normalizedRawQueryPath ||
        (recentGitDirKey !== null &&
          recentGitDirKey === normalizedRawQueryPath));

    let score = 0;
    const matchedFields: OpenQuicklyMatchField[] = [];
    if (!hasQuery) {
      score = (openStatus.isOpen ? 350 : 120) - Math.min(100, idx);
    } else {
      const nameScore = computeFuzzyMatchScore(trimmedQuery, recent.displayName);
      const pathScore = computeFuzzyMatchScore(trimmedQuery, recent.worktreePath);
      if (nameScore > 0) {
        matchedFields.push('name');
      }
      if (isExactPathMatch || pathScore > 0) {
        matchedFields.push('path');
      }
      if (isExactPathMatch) {
        score = 2800 + (openStatus.isOpen ? 20 : 0);
      } else {
        const weighted = Math.max(
          nameScore > 0 ? nameScore + 90 : 0,
          pathScore,
        );
        if (weighted === 0) {
          continue;
        }
        score = weighted + (openStatus.isOpen ? 20 : 0);
      }
    }

    results.push({
      id: `recent:${key}`,
      kind: 'recent',
      title: recent.displayName,
      worktreePath: recent.worktreePath,
      canonicalGitDirPath: recent.canonicalGitDirPath,
      repoId: null,
      branchLabel: null,
      folderName: null,
      dirty: false,
      ahead: 0,
      behind: 0,
      diverged: false,
      isOpen: openStatus.isOpen,
      openWindowLabel: openStatus.windowLabel,
      lastOpenedAtMs: recent.lastOpenedAtMs,
      score,
      matchedFields,
    });
  }

  // 支持直接输入路径打开：排序前按宿主语义校验是否已有精确同路径候选，明确直接路径优先于模糊匹配结果（R1-P1-16）
  if (queryIsLikelyPath && normalizedRawQueryPath !== null) {
    const exactPathExists = results.some(
      (item) =>
        normalizeOpenQuicklyPathKey(item.worktreePath, resolvedPlatform) ===
          normalizedRawQueryPath ||
        (item.canonicalGitDirPath !== null &&
          item.canonicalGitDirPath.length > 0 &&
          normalizeOpenQuicklyPathKey(
            item.canonicalGitDirPath,
            resolvedPlatform,
          ) === normalizedRawQueryPath),
    );
    if (!exactPathExists) {
      const directOpenStatus = resolveCandidateOpenWindow(
        {
          repoId: null,
          worktreePath: rawQuery,
          canonicalGitDirPath: null,
        },
        input,
        resolvedPlatform,
      );
      results.push({
        id: `direct:${normalizedRawQueryPath}`,
        kind: 'direct_path',
        title: derivePathTitle(rawQuery, resolvedPlatform),
        worktreePath: rawQuery,
        canonicalGitDirPath: null,
        repoId: null,
        branchLabel: null,
        folderName: null,
        dirty: false,
        ahead: 0,
        behind: 0,
        diverged: false,
        isOpen: directOpenStatus.isOpen,
        openWindowLabel: directOpenStatus.windowLabel,
        lastOpenedAtMs: null,
        score: queryIsExplicitPath ? 2000 : 1,
        matchedFields: ['direct'],
      });
    }
  }

  const kindRank = (kind: OpenQuicklyCandidateKind): number =>
    kind === 'bookmark' ? 0 : kind === 'recent' ? 1 : 2;

  results.sort((a, b) => {
    if (b.score !== a.score) {
      return b.score - a.score;
    }
    if (a.isOpen !== b.isOpen) {
      return a.isOpen ? -1 : 1;
    }
    if (a.kind !== b.kind) {
      return kindRank(a.kind) - kindRank(b.kind);
    }
    const aTime = a.lastOpenedAtMs ?? 0;
    const bTime = b.lastOpenedAtMs ?? 0;
    if (bTime !== aTime) {
      return bTime - aTime;
    }
    return a.title.localeCompare(b.title);
  });

  return results;
}

let openQuicklyRequestSeq = 0;

/**
 * 通过冻结 `windowFocusOrOpenRepo` 命令打开或聚焦选定候选项：
 * - 同仓已打开时仅聚焦已有原窗（`focusedExistingWindow: true`），不重复开窗、不写入假书签；
 * - 路径非法或控制字符输入在发 IPC 前即返回结构化 `InvalidInput` 错误。
 */
export async function executeOpenQuicklyCandidate(
  candidate: OpenQuicklyCandidate,
  options: OpenQuicklyExecutorOptions = {},
): Promise<OpenQuicklyOpenResult> {
  const rawPath = candidate.worktreePath;
  if (rawPath.trim().length === 0 || containsControlChar(rawPath)) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: '请输入有效的本地 Git 仓库路径（非空且不含控制字符）。',
      retryable: false,
      details: { field: 'path' },
    };
    return {
      ok: false,
      candidate,
      response: null,
      focusedExistingWindow: false,
      openedNewWindow: false,
      reservedConcurrent: false,
      error: err,
    };
  }

  const focusOrOpenFn = options.focusOrOpenRepo ?? windowFocusOrOpenRepo;
  const nowFn = options.now ?? (() => Date.now());
  openQuicklyRequestSeq += 1;
  const requestId = `open-quickly-${nowFn()}-${openQuicklyRequestSeq}`;

  try {
    const response = await focusOrOpenFn({
      path: rawPath,
      preferredWindowLabel: options.preferredWindowLabel ?? null,
      requestId,
    });
    return {
      ok: true,
      candidate,
      response,
      focusedExistingWindow: response.outcome === 'FocusedExisting',
      openedNewWindow: response.outcome === 'OpenedNew',
      reservedConcurrent: response.outcome === 'ReservedConcurrent',
      error: null,
    };
  } catch (err) {
    return {
      ok: false,
      candidate,
      response: null,
      focusedExistingWindow: false,
      openedNewWindow: false,
      reservedConcurrent: false,
      error: sanitizeOpenQuicklyError(normalizeCommandError(err)),
    };
  }
}
