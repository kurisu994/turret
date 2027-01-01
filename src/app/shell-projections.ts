// 主壳纯投影函数：窗口打开映射、侧边栏分区输入、历史标签、选中文件/Diff 目标与状态栏健康度。
import type { FileStatusEntry, RepoSnapshot, RefTreeSnapshot } from '$lib/ipc';
import type {
  SidebarBranchInput,
  SidebarRemoteInput,
  SidebarSelectionItem,
  SidebarTagInput,
} from '$stores/focus.svelte';
import { redactActivityText } from '../components/toolbar/Activity.redact';
import type { ShellActiveView } from './shell-constants';
import type { ExternalOpenWindowRegistry } from './window-registry';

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

/** 构建侧边栏分支分区输入（分离头态、Unborn 空仓及权威 refTree 为空时严禁捏造虚假 HEAD 本地分支） */
export function buildSidebarBranches(
  activeRepoRefs: RefTreeSnapshot | null,
  snapshot: RepoSnapshot | null,
): SidebarBranchInput[] {
  const isDetached = snapshot?.headKind === 'Detached';
  const isUnborn = snapshot?.headKind === 'Unborn';
  if (activeRepoRefs !== null) {
    if (activeRepoRefs.localBranches.length === 0) {
      return [];
    }
    return activeRepoRefs.localBranches.map((branch) => ({
      name: branch.shortName,
      isHead: !isDetached && branch.isHead,
      ahead: branch.aheadBehind?.ahead,
      behind: branch.aheadBehind?.behind,
    }));
  }
  if (!snapshot || isDetached || isUnborn || !snapshot.headBranch) {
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
  if (activeView === 'stashes') {
    return 'workspace:stashes';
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

/** 推导历史视图当前引用短标签（分离头态明确显示 detached @ <shortOid>） */
export function deriveActiveHistoryRefLabel(
  historyRefName: string | null,
  snapshot: RepoSnapshot | null,
): string {
  if (historyRefName === null || historyRefName === 'HEAD') {
    if (snapshot?.headKind === 'Detached') {
      const shortOid = snapshot.headOid?.trim().slice(0, 7) ?? '';
      return shortOid.length > 0 ? `HEAD (detached @ ${shortOid})` : 'HEAD (detached)';
    }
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

/** 底部状态栏面向用户的精简状态摘要 */
export interface ShellStatusBarSummary {
  tone: 'idle' | 'ready' | 'running' | 'warning' | 'error';
  prefix: string;
  text: string;
  tooltip: string;
  /** 当前展示的是否为可由用户直接关闭的错误提示（与冲突/运行/就绪态区分） */
  dismissibleError: boolean;
}

/** 推导底部状态栏环境就绪文案（面向用户，不暴露内部 IPC 与调试标识，并对错误信息做凭据脱敏） */
export function deriveBootstrapHealthText(
  lastError: { code: string; message: string } | null,
  bootstrap: {
    platform: string;
    arch: string;
    gitAvailable?: boolean;
    gitVersion?: string | null;
  } | null,
  isNonTauriFallback: boolean,
): string {
  if (lastError) {
    return `状态异常：${redactActivityText(lastError.message)}`;
  }
  if (bootstrap) {
    if (bootstrap.gitAvailable === false) {
      return '未检测到可用的 Git 环境';
    }
    return '环境已就绪，请打开本地仓库';
  }
  if (isNonTauriFallback) {
    return '预览模式 · 等待打开本地仓库';
  }
  return '正在准备本地工作环境…';
}

/**
 * 推导底部状态栏面向用户的状态摘要（覆盖在途进度、在途取消错误、历史错误、冲突/进行中操作、就绪与空仓引导）：
 * - 当 `syncRunning` 或 `activityRunningCount > 0` 为真时优先展示实时进度，禁止历史残留 `lastError` 遮蔽当前进度；
 * - 仅当前在途同步自身刚产生的 `inFlightSyncError`（如取消失败/流式失败帧）允许在运行态提示；
 * - 所有面向用户的错误/进度/提示文本均经 `redactActivityText` 脱敏兜底。
 */
export function deriveStatusBarSummary(params: {
  snapshot: RepoSnapshot | null;
  repoLabel: string | null;
  lastError: { code: string; message: string } | null;
  inFlightSyncError?: { code: string; message: string } | null;
  bootstrapHealthText: string;
  syncRunning: boolean;
  syncOperationLabel: string | null;
  activityRunningCount: number;
  activityFailedCount: number;
}): ShellStatusBarSummary {
  const {
    snapshot,
    repoLabel,
    lastError,
    inFlightSyncError = null,
    bootstrapHealthText,
    syncRunning,
    syncOperationLabel,
    activityRunningCount,
  } = params;

  if (syncRunning) {
    if (inFlightSyncError) {
      const safeErrorText = `操作失败：${redactActivityText(inFlightSyncError.message)}`;
      return {
        tone: 'error',
        prefix: '错误',
        text: safeErrorText,
        tooltip: safeErrorText,
        dismissibleError: true,
      };
    }
    const label = redactActivityText(syncOperationLabel ?? '正在同步远端仓库…');
    return {
      tone: 'running',
      prefix: '同步中',
      text: label,
      tooltip: label,
      dismissibleError: false,
    };
  }

  if (activityRunningCount > 0) {
    const text = `正在执行 ${activityRunningCount} 项后台任务`;
    return {
      tone: 'running',
      prefix: '运行中',
      text,
      tooltip: text,
      dismissibleError: false,
    };
  }

  if (lastError) {
    const text = `操作失败：${redactActivityText(lastError.message)}`;
    return {
      tone: 'error',
      prefix: '错误',
      text,
      tooltip: text,
      dismissibleError: true,
    };
  }

  if (snapshot !== null) {
    const displayRepo = repoLabel ?? snapshot.repoId;
    const headText =
      snapshot.headKind === 'Detached'
        ? `分离头 ${snapshot.headOid ? snapshot.headOid.slice(0, 7) : 'HEAD'}`
        : snapshot.headKind === 'Unborn'
          ? `初始分支 ${snapshot.headBranch ?? 'main'}`
          : (snapshot.headBranch ?? 'HEAD');

    if (snapshot.conflictCount > 0) {
      const text = `${displayRepo} · ${headText} · 存在 ${snapshot.conflictCount} 个冲突文件`;
      return {
        tone: 'error',
        prefix: '冲突',
        text,
        tooltip: text,
        dismissibleError: false,
      };
    }

    if (snapshot.operationKind !== 'None') {
      const text = `${displayRepo} · ${headText} · 进行中：${snapshot.operationKind}`;
      return {
        tone: 'warning',
        prefix: '进行中',
        text,
        tooltip: text,
        dismissibleError: false,
      };
    }

    const changeSummary =
      snapshot.files.length > 0
        ? `${snapshot.files.length} 项未提交改动`
        : '工作区干净';
    const text = `${displayRepo} · ${headText} · ${changeSummary}`;
    return {
      tone: 'ready',
      prefix: '就绪',
      text,
      tooltip: text,
      dismissibleError: false,
    };
  }

  const safeBootstrapText = redactActivityText(bootstrapHealthText);
  return {
    tone: 'idle',
    prefix: '空仓',
    text: safeBootstrapText,
    tooltip: safeBootstrapText,
    dismissibleError: false,
  };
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
