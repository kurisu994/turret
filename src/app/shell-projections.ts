// 主壳纯投影函数：窗口打开映射、侧边栏分区输入、历史标签、选中文件/Diff 目标与状态栏健康度。
import type { FileStatusEntry, RepoSnapshot, RefTreeSnapshot } from '$lib/ipc';
import type {
  SidebarBranchInput,
  SidebarRemoteInput,
  SidebarSelectionItem,
  SidebarTagInput,
} from '$stores/focus.svelte';
import type { ExternalOpenWindowRegistry } from './window-registry';

type ShellActiveView = 'working_copy' | 'history' | 'bookmarks';

/** 合并本窗口与外部窗口的仓库打开映射 */
export function mergeOpenWindowsByRepoId(
  registry: ExternalOpenWindowRegistry,
  activeRepoId: string | null,
  currentWindowLabel: string,
): Readonly<Record<string, string>> {
  const merged: Record<string, string> = {
    ...registry.windowsByRepoId,
  };
  if (activeRepoId !== null && activeRepoId.trim().length > 0) {
    merged[activeRepoId] = currentWindowLabel;
  }
  return merged;
}

/** 汇总当前窗口与外部已打开仓库的工作区路径（去重） */
export function collectOpenRepoPaths(
  registry: ExternalOpenWindowRegistry,
  activeWorktreePath: string | undefined,
): readonly string[] {
  const seen = new Set<string>();
  const paths: string[] = [];
  if (activeWorktreePath && activeWorktreePath.trim().length > 0) {
    seen.add(activeWorktreePath);
    paths.push(activeWorktreePath);
  }
  for (const repoPaths of Object.values(registry.pathsByRepoId)) {
    for (const p of repoPaths) {
      if (p.trim().length > 0 && !seen.has(p)) {
        seen.add(p);
        paths.push(p);
      }
    }
  }
  return paths;
}

/** 构建侧边栏分支分区输入 */
export function buildSidebarBranches(
  activeRepoRefs: RefTreeSnapshot | null,
  snapshot: RepoSnapshot | null,
): SidebarBranchInput[] {
  if (activeRepoRefs !== null && activeRepoRefs.localBranches.length > 0) {
    return activeRepoRefs.localBranches.map((branch) => ({
      name: branch.shortName,
      isHead: branch.isHead,
      ahead: branch.aheadBehind?.ahead,
      behind: branch.aheadBehind?.behind,
    }));
  }
  if (!snapshot || !snapshot.headBranch) {
    return [];
  }
  return [{ name: snapshot.headBranch, isHead: true }];
}

/** 构建侧边栏远端分区输入（按远端名分组） */
export function buildSidebarRemotes(
  activeRepoRefs: RefTreeSnapshot | null,
): SidebarRemoteInput[] {
  if (activeRepoRefs === null || activeRepoRefs.remoteBranches.length === 0) {
    return [];
  }
  const grouped = new Map<string, string[]>();
  for (const entry of activeRepoRefs.remoteBranches) {
    const inferredRemote =
      entry.remoteName && entry.remoteName.trim().length > 0
        ? entry.remoteName.trim()
        : entry.shortName.includes('/')
          ? entry.shortName.split('/')[0]
          : 'origin';
    const existing = grouped.get(inferredRemote) ?? [];
    existing.push(entry.shortName);
    grouped.set(inferredRemote, existing);
  }
  return Array.from(grouped.entries()).map(([name, branches]) => ({
    name,
    branches,
  }));
}

/** 构建侧边栏标签分区输入 */
export function buildSidebarTags(
  activeRepoRefs: RefTreeSnapshot | null,
): SidebarTagInput[] {
  if (activeRepoRefs === null || activeRepoRefs.tags.length === 0) {
    return [];
  }
  return activeRepoRefs.tags.map((tag) => ({
    name: tag.shortName,
    targetOid: tag.targetOid,
  }));
}

/** 解析侧边栏当前选中项 ID */
export function resolveSidebarSelectedId(
  activeView: ShellActiveView,
  historyRefName: string | null,
): string | null {
  if (activeView === 'working_copy') {
    return 'workspace:working_copy';
  }
  if (activeView === 'bookmarks') {
    return null;
  }
  if (historyRefName !== null) {
    if (historyRefName.startsWith('refs/heads/')) {
      return `branch:${historyRefName.slice('refs/heads/'.length)}`;
    }
    if (historyRefName.startsWith('refs/remotes/')) {
      return `remote-branch:${historyRefName.slice('refs/remotes/'.length)}`;
    }
    if (historyRefName.startsWith('refs/tags/')) {
      return `tag:${historyRefName.slice('refs/tags/'.length)}`;
    }
  }
  return 'workspace:history';
}

/** 推导历史视图当前引用短标签 */
export function deriveActiveHistoryRefLabel(
  historyRefName: string | null,
  snapshot: RepoSnapshot | null,
): string {
  if (historyRefName === null) {
    return snapshot?.headBranch ?? 'HEAD';
  }
  if (historyRefName.startsWith('refs/heads/')) {
    return historyRefName.slice('refs/heads/'.length);
  }
  if (historyRefName.startsWith('refs/remotes/')) {
    return historyRefName.slice('refs/remotes/'.length);
  }
  if (historyRefName.startsWith('refs/tags/')) {
    return historyRefName.slice('refs/tags/'.length);
  }
  return historyRefName;
}

/** 在当前快照中查找选中文件条目 */
export function findSelectedFileEntry(
  snapshot: RepoSnapshot | null,
  selectedFilePath: string | null,
): FileStatusEntry | null {
  if (!snapshot || selectedFilePath === null) {
    return null;
  }
  return snapshot.files.find((entry) => entry.repoPath === selectedFilePath) ?? null;
}

/** 构建 Diff 目标（与 DiffViewer 公开 target 契约结构一致） */
export function buildDiffTarget(
  snapshot: RepoSnapshot | null,
  entry: FileStatusEntry | null,
): {
  repoId: string;
  repoPath: string;
  displayPath: string;
  stateVersion: number;
  indexVersion: number;
} | null {
  if (!snapshot || !entry) {
    return null;
  }
  return {
    repoId: snapshot.repoId,
    repoPath: entry.repoPath,
    displayPath: entry.displayPath,
    stateVersion: snapshot.stateVersion,
    indexVersion: snapshot.indexVersion,
  };
}

/** 推导底部状态栏健康度文案 */
export function deriveBootstrapHealthText(
  lastError: { code: string; message: string } | null,
  bootstrap: { platform: string; arch: string } | null,
  isNonTauriFallback: boolean,
): string {
  if (lastError) {
    return `IPC Error (${lastError.code}): ${lastError.message}`;
  }
  if (bootstrap) {
    return `IPC Ready · ${bootstrap.platform}/${bootstrap.arch}`;
  }
  if (isNonTauriFallback) {
    return 'Browser Preview Mode (Non-Tauri Fallback)';
  }
  return 'Initializing IPC...';
}

/** 将侧边栏选中项解析为后端可筛选的完整 Git 引用名 */
export function resolveSidebarItemRefName(
  item: SidebarSelectionItem,
  refs: RefTreeSnapshot | null,
): string | null {
  const rawName = item.fullName.trim();
  if (rawName.length === 0) {
    return null;
  }
  if (item.kind === 'branch') {
    const matched = refs?.localBranches.find(
      (entry) => entry.shortName === rawName || entry.fullName === rawName,
    );
    return matched?.fullName ?? (rawName.startsWith('refs/') ? rawName : `refs/heads/${rawName}`);
  }
  if (item.kind === 'remote_branch') {
    const matched = refs?.remoteBranches.find(
      (entry) => entry.shortName === rawName || entry.fullName === rawName,
    );
    return matched?.fullName ?? (rawName.startsWith('refs/') ? rawName : `refs/remotes/${rawName}`);
  }
  if (item.kind === 'tag') {
    const matched = refs?.tags.find(
      (entry) => entry.shortName === rawName || entry.fullName === rawName,
    );
    return matched?.fullName ?? (rawName.startsWith('refs/') ? rawName : `refs/tags/${rawName}`);
  }
  return null;
}
