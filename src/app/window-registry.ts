import type { BookmarkStoreSnapshot, WindowFocusResponse } from '$lib/ipc';

// 运行期外部已打开仓库窗口映射表治理（R1-P2-03）。

  /** 运行期外部已打开仓库窗口映射表（R1-P2-03：排除 ReservedConcurrent，支持按关闭/失败/切仓清理） */
  export interface ExternalOpenWindowRegistry {
    windowsByRepoId: Readonly<Record<string, string>>;
    pathsByRepoId: Readonly<Record<string, readonly string[]>>;
  }

  /** 从外部已打开窗口映射中移除指定仓库 ID（用于关仓、打开失败或归属切入当前窗口时清理） */
  export function removeRepoFromExternalWindowRegistry(
    registry: ExternalOpenWindowRegistry,
    repoId: string,
  ): ExternalOpenWindowRegistry {
    const trimmed = repoId.trim();
    if (
      trimmed.length === 0 ||
      (!(trimmed in registry.windowsByRepoId) && !(trimmed in registry.pathsByRepoId))
    ) {
      return registry;
    }
    const nextWindows = { ...registry.windowsByRepoId };
    const nextPaths = { ...registry.pathsByRepoId };
    delete nextWindows[trimmed];
    delete nextPaths[trimmed];
    return { windowsByRepoId: nextWindows, pathsByRepoId: nextPaths };
  }

  /** 从外部已打开窗口映射中移除指定已关闭窗口标签关联的全部仓库（R1-P2-03） */
  export function removeWindowFromExternalWindowRegistry(
    registry: ExternalOpenWindowRegistry,
    windowLabel: string,
  ): ExternalOpenWindowRegistry {
    const trimmedLabel = windowLabel.trim();
    if (trimmedLabel.length === 0) {
      return registry;
    }
    let changed = false;
    const nextWindows = { ...registry.windowsByRepoId };
    const nextPaths = { ...registry.pathsByRepoId };
    for (const [repoId, ownerLabel] of Object.entries(nextWindows)) {
      if (ownerLabel.trim() === trimmedLabel) {
        delete nextWindows[repoId];
        delete nextPaths[repoId];
        changed = true;
      }
    }
    return changed ? { windowsByRepoId: nextWindows, pathsByRepoId: nextPaths } : registry;
  }

  /**
   * 依据 `WindowFocusResponse` 同步外部已打开窗口映射（R1-P2-03）：
   * - `ReservedConcurrent` 绝不计入已打开集合（若存在同名过期占位记录不会误记为已打开）；
   * - 归属当前窗口的仓库从外部映射剔除（由 `repoStore` 实时派生）；
   * - 归属其他窗口（`FocusedExisting` / `OpenedNew`）时先清除该窗口标签原先绑定的旧仓库，再写入新映射。
   */
  export function applyWindowFocusToExternalRegistry(
    registry: ExternalOpenWindowRegistry,
    response: WindowFocusResponse,
    currentWindowLabel: string,
  ): ExternalOpenWindowRegistry {
    const targetRepoId = response.repoId.trim();
    const targetLabel = response.windowLabel.trim();
    if (targetRepoId.length === 0 || targetLabel.length === 0) {
      return registry;
    }

    // 并发保留位尚未完成真实开窗提交，严禁新增写入已打开窗口集合；
    // 若权威映射已精确指向同一窗口则保留，仅当原映射指向过期旧窗口时清理（R1-P2-03 / P2-02）
    if (response.outcome === 'ReservedConcurrent') {
      const existingOwner = registry.windowsByRepoId[targetRepoId]?.trim();
      if (existingOwner && existingOwner === targetLabel) {
        return registry;
      }
      return removeRepoFromExternalWindowRegistry(registry, targetRepoId);
    }

    if (targetLabel === currentWindowLabel.trim()) {
      return removeRepoFromExternalWindowRegistry(registry, targetRepoId);
    }

    // 同一外部窗口同一时刻只绑定一个仓库，先移除该窗口标签下可能遗留的旧仓映射
    const pruned = removeWindowFromExternalWindowRegistry(registry, targetLabel);
    const nextWindows: Record<string, string> = {
      ...pruned.windowsByRepoId,
      [targetRepoId]: targetLabel,
    };
    const nextPaths: Record<string, readonly string[]> = {
      ...pruned.pathsByRepoId,
    };
    const collectedPaths: string[] = [];
    if (response.canonicalWorktreePath.trim().length > 0) {
      collectedPaths.push(response.canonicalWorktreePath.trim());
    }
    if (
      response.canonicalGitDirPath.trim().length > 0 &&
      !collectedPaths.includes(response.canonicalGitDirPath.trim())
    ) {
      collectedPaths.push(response.canonicalGitDirPath.trim());
    }
    if (collectedPaths.length > 0) {
      nextPaths[targetRepoId] = collectedPaths;
    }
    return { windowsByRepoId: nextWindows, pathsByRepoId: nextPaths };
  }

  /** 依据权威书签存储快照清理外部窗口映射中已明确不可访问的失效仓库记录（R1-P2-03） */
  export function pruneExternalRegistryWithBookmarks(
    registry: ExternalOpenWindowRegistry,
    snapshot: BookmarkStoreSnapshot,
  ): ExternalOpenWindowRegistry {
    const unavailablePathKeys = new Set<string>();
    for (const entry of snapshot.bookmarks) {
      if (entry.summary === null || entry.summary.repoId === null) {
        if (entry.worktreePath.trim().length > 0) {
          unavailablePathKeys.add(entry.worktreePath.trim());
        }
        if (entry.canonicalGitDirPath.trim().length > 0) {
          unavailablePathKeys.add(entry.canonicalGitDirPath.trim());
        }
      }
    }
    if (unavailablePathKeys.size === 0) {
      return registry;
    }
    let next = registry;
    for (const [repoId, paths] of Object.entries(registry.pathsByRepoId)) {
      if (paths.some((p) => unavailablePathKeys.has(p))) {
        next = removeRepoFromExternalWindowRegistry(next, repoId);
      }
    }
    return next;
  }
