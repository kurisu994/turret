import type { CommandError, RepoSnapshot } from '$lib/ipc';
import type {
  PullStrategy,
  RefEntry,
  RefTreeSnapshot,
  SyncAuthMode,
  SyncStreamFrame,
} from '$lib/ipc_m11';
import { redactActivityText, redactCommandError } from './Activity.redact';
import type {
  SyncProgressState,
  SyncUpstreamStatus,
  SyncBranchTrackingInfo,
  SyncFetchTriggerPayload,
  SyncPullTriggerPayload,
  SyncOperationKind,
} from './Sync.types';

/** 创建初始空闲同步状态快照 */
export function createIdleSyncProgressState(): SyncProgressState {
  return {
    active: false,
    operationId: null,
    repoId: null,
    kind: null,
    phase: null,
    percent: null,
    message: null,
    authWaiting: false,
    authPromptHint: null,
    cancelling: false,
    refreshFailed: false,
    refreshError: null,
    lastError: null,
    lastNotice: null,
  };
}

/** 判断阶段名称是否表示前台系统认证等待（兼容 AuthWaiting / authWaiting / auth_waiting） */
export function isSyncAuthWaitingPhase(phase: string | null | undefined): boolean {
  if (typeof phase !== 'string') {
    return false;
  }
  const normalized = phase.trim().toLowerCase().replace(/[\s_-]+/g, '');
  return normalized === 'authwaiting';
}

/** 将后端 SyncStreamFrame 归约到 SyncProgressState（含敏感信息脱敏） */
export function applySyncStreamFrame(
  current: SyncProgressState,
  frame: SyncStreamFrame,
): SyncProgressState {
  if (
    current.operationId !== null &&
    frame.operationId !== current.operationId
  ) {
    return current;
  }
  switch (frame.kind) {
    case 'progress': {
      const waiting = isSyncAuthWaitingPhase(frame.phase);
      const safeMessage =
        frame.message !== null ? redactActivityText(frame.message) : null;
      return {
        ...current,
        active: true,
        operationId: frame.operationId,
        phase: frame.phase,
        percent: frame.percent,
        message: safeMessage,
        authWaiting: waiting,
        authPromptHint: waiting
          ? (safeMessage ?? '正在等待系统凭据助手或 SSH 交互认证完成…')
          : null,
        lastError: null,
      };
    }
    case 'authWaiting': {
      const safeHint = redactActivityText(
        frame.promptHint && frame.promptHint.trim().length > 0
          ? frame.promptHint
          : '正在等待系统凭据助手或 SSH 交互认证完成…',
      );
      return {
        ...current,
        active: true,
        operationId: frame.operationId,
        phase: 'AuthWaiting',
        authWaiting: true,
        authPromptHint: safeHint,
        message: safeHint,
        lastError: null,
      };
    }
    case 'completed':
      return {
        ...current,
        active: false,
        phase: 'Completed',
        percent: 100,
        authWaiting: false,
        authPromptHint: null,
        cancelling: false,
      };
    case 'failed':
      return {
        ...current,
        active: false,
        authWaiting: false,
        authPromptHint: null,
        cancelling: false,
        lastError: redactCommandError(frame.error),
      };
    case 'cancelled':
      return {
        ...current,
        active: false,
        phase: 'Cancelled',
        authWaiting: false,
        authPromptHint: null,
        cancelling: false,
      };
  }
}

/** 将远端引用全名格式化为可读短名（如 refs/remotes/origin/main -> origin/main） */
export function formatUpstreamDisplayName(
  upstreamFullName: string | null,
): string | null {
  if (upstreamFullName === null) {
    return null;
  }
  const trimmed = upstreamFullName.trim();
  if (trimmed.length === 0) {
    return null;
  }
  if (trimmed.startsWith('refs/remotes/')) {
    return trimmed.slice('refs/remotes/'.length);
  }
  if (trimmed.startsWith('refs/heads/')) {
    return trimmed.slice('refs/heads/'.length);
  }
  return trimmed;
}

/**
 * 核对 RefTreeSnapshot 与 RepoSnapshot 的事务一致性（修复 C-R1-P1-13）：
 * - 必须同仓（repoId 相等）且版本一致（stateVersion 相等）；
 * - snapshot.headOid 与 refs.headOid 均非空时必须相等；
 * - Normal HEAD 下 refs.headRef 必须精确匹配 refs/heads/<headBranch>，
 *   查找分支条目时必须精确匹配 snapshot.headBranch 并校验非空 targetOid === snapshot.headOid，
 *   绝不盲信旧 refs 上另一个分支的 isHead: true。
 */
function resolveTransactionalHeadLocalBranchEntry(
  snapshot: RepoSnapshot,
  refs: RefTreeSnapshot | null,
): { consistent: boolean; headEntry: RefEntry | null } {
  if (refs === null) {
    return { consistent: false, headEntry: null };
  }
  if (
    refs.repoId !== snapshot.repoId ||
    refs.stateVersion !== snapshot.stateVersion
  ) {
    return { consistent: false, headEntry: null };
  }

  const snapHeadOid =
    snapshot.headOid !== null && snapshot.headOid.trim().length > 0
      ? snapshot.headOid.trim().toLowerCase()
      : null;
  const refsHeadOid =
    refs.headOid !== null && refs.headOid.trim().length > 0
      ? refs.headOid.trim().toLowerCase()
      : null;
  if (
    snapHeadOid !== null &&
    refsHeadOid !== null &&
    refsHeadOid !== snapHeadOid
  ) {
    return { consistent: false, headEntry: null };
  }

  if (snapshot.headKind !== 'Normal') {
    return { consistent: true, headEntry: null };
  }

  if (snapshot.headBranch === null || snapshot.headBranch.trim().length === 0) {
    return { consistent: false, headEntry: null };
  }

  const rawBranch = snapshot.headBranch.trim();
  const expectedShort = rawBranch.startsWith('refs/heads/')
    ? rawBranch.slice('refs/heads/'.length)
    : rawBranch;
  const expectedFull = rawBranch.startsWith('refs/heads/')
    ? rawBranch
    : `refs/heads/${rawBranch}`;

  const refsHeadRef =
    refs.headRef !== null && refs.headRef.trim().length > 0
      ? refs.headRef.trim()
      : null;
  if (refsHeadRef !== expectedFull) {
    return { consistent: false, headEntry: null };
  }

  const matched =
    refs.localBranches.find(
      (entry) =>
        entry.fullName === expectedFull || entry.shortName === expectedShort,
    ) ?? null;
  if (matched === null) {
    return { consistent: false, headEntry: null };
  }

  // 拒绝旧 refs 将其他分支标为 HEAD 的不一致树
  const anotherBranchMarkedHead = refs.localBranches.some(
    (entry) => entry.isHead && entry !== matched,
  );
  if (anotherBranchMarkedHead) {
    return { consistent: false, headEntry: null };
  }

  const entryTargetOid = matched.targetOid.trim().toLowerCase();
  if (
    snapHeadOid !== null &&
    entryTargetOid.length > 0 &&
    entryTargetOid !== snapHeadOid
  ) {
    return { consistent: false, headEntry: null };
  }

  return { consistent: true, headEntry: matched };
}

/**
 * 将紧凑工具栏同步差值计数格式化为固定宽度上限的紧凑文本：
 * - 0..999 原样返回；
 * - 超过 999 折叠为 `999+`，防止 4 位及以上差值撑破紧凑工具栏并侵入相邻 Fetch 按钮（完整精确数值保留在 title 与 aria-label 中）。
 */
export function formatCompactSyncDeltaCount(count: number): string {
  if (typeof count !== 'number' || !Number.isFinite(count) || count <= 0) {
    return '0';
  }
  const normalized = Math.floor(count);
  return normalized > 999 ? '999+' : String(normalized);
}

/** 从 RepoSnapshot 与 RefTreeSnapshot 派生当前分支、上游三态与 ahead/behind 差值 */
export function deriveSyncBranchTrackingInfo(
  snapshot: RepoSnapshot | null,
  refs: RefTreeSnapshot | null,
  explicitUpstreamStatus?: SyncUpstreamStatus,
): SyncBranchTrackingInfo {
  if (snapshot === null) {
    return {
      hasRepo: false,
      repoId: null,
      headKind: null,
      branchName: null,
      headDisplayLabel: '未打开仓库',
      upstreamStatus: 'unknown',
      upstreamFullName: null,
      upstreamDisplayName: null,
      remoteName: null,
      ahead: 0,
      behind: 0,
      diverged: false,
      hasAheadBehind: false,
      lastFetchTimestampMs: null,
    };
  }

  const shortOid =
    snapshot.headOid && snapshot.headOid.trim().length > 0
      ? snapshot.headOid.trim().slice(0, 7)
      : null;
  const branchName =
    snapshot.headKind === 'Normal' &&
    snapshot.headBranch !== null &&
    snapshot.headBranch.trim().length > 0
      ? snapshot.headBranch.trim()
      : null;

  let headDisplayLabel: string;
  switch (snapshot.headKind) {
    case 'Normal':
      headDisplayLabel = branchName ?? shortOid ?? 'HEAD';
      break;
    case 'Unborn':
      headDisplayLabel = `Unborn (${snapshot.headBranch ?? 'main'})`;
      break;
    case 'Detached':
      headDisplayLabel = shortOid ? `Detached @ ${shortOid}` : 'Detached HEAD';
      break;
  }

  const { consistent, headEntry } = resolveTransactionalHeadLocalBranchEntry(
    snapshot,
    refs,
  );

  const rawUpstream =
    consistent &&
    headEntry !== null &&
    headEntry.upstreamFullName !== null &&
    headEntry.upstreamFullName.trim().length > 0
      ? headEntry.upstreamFullName.trim()
      : null;

  let upstreamStatus: SyncUpstreamStatus;
  if (explicitUpstreamStatus !== undefined) {
    // 若外部传入的 refs 与当前 Normal 快照事务不一致，拒绝降级为 'none'
    if (
      snapshot.headKind === 'Normal' &&
      refs !== null &&
      !consistent &&
      explicitUpstreamStatus === 'none'
    ) {
      upstreamStatus = 'unknown';
    } else {
      upstreamStatus = explicitUpstreamStatus;
    }
  } else if (snapshot.headKind !== 'Normal') {
    upstreamStatus = 'none';
  } else if (!consistent || headEntry === null) {
    upstreamStatus = 'unknown';
  } else {
    upstreamStatus = rawUpstream !== null ? 'configured' : 'none';
  }

  const upstreamDisplayName = formatUpstreamDisplayName(rawUpstream);
  const inferredRemote =
    consistent &&
    headEntry?.remoteName &&
    headEntry.remoteName.trim().length > 0
      ? headEntry.remoteName.trim()
      : upstreamDisplayName !== null && upstreamDisplayName.includes('/')
        ? upstreamDisplayName.split('/')[0]
        : null;

  const ab = consistent ? (headEntry?.aheadBehind ?? null) : null;
  const ahead = ab !== null ? Math.max(0, ab.ahead) : 0;
  const behind = ab !== null ? Math.max(0, ab.behind) : 0;
  const diverged = ab !== null ? ab.diverged || (ahead > 0 && behind > 0) : false;

  return {
    hasRepo: true,
    repoId: snapshot.repoId,
    headKind: snapshot.headKind,
    branchName,
    headDisplayLabel,
    upstreamStatus,
    upstreamFullName: rawUpstream,
    upstreamDisplayName,
    remoteName: inferredRemote,
    ahead,
    behind,
    diverged,
    hasAheadBehind: ab !== null,
    lastFetchTimestampMs: consistent && refs !== null ? refs.lastFetchTimestampMs : null,
  };
}

/**
 * 构造普通 Fetch 请求载荷（修复 11B 残余 R2-P0-01）：
 * 除非调用方显式指定 `prune: true`，默认严格输出 `prune: false`，遵循用户 Git 配置。
 */
export function buildFetchTriggerPayload(params: {
  repoId: string;
  remoteName?: string | null;
  prune?: boolean;
  authMode?: SyncAuthMode;
  expectedStateVersion: number;
}): SyncFetchTriggerPayload {
  return {
    repoId: params.repoId,
    remoteName: params.remoteName ?? null,
    prune: params.prune === true,
    authMode: params.authMode ?? 'foregroundInteractive',
    expectedStateVersion: params.expectedStateVersion,
  };
}

/**
 * 构造 Pull 请求载荷（严格对齐冻结 PullStrategy 枚举，修复 C-R1-P1-01）：
 * - 默认输出 `remoteName: null, branchName: null`，让 Git 完整尊重当前分支的上游跟踪配置（含异名上游如本地 work 跟踪 upstream/main）；
 * - 仅当调用方显式传入用户选定的远端或分支目标时才传递非空值，普通 Pull 绝不拼接本地分支短名。
 */
export function buildPullTriggerPayload(params: {
  repoId: string;
  remoteName?: string | null;
  branchName?: string | null;
  strategy: PullStrategy;
  authMode?: SyncAuthMode;
  expectedStateVersion: number;
}): SyncPullTriggerPayload {
  const explicitRemoteName =
    typeof params.remoteName === 'string' && params.remoteName.trim().length > 0
      ? params.remoteName.trim()
      : null;
  const explicitBranchName =
    typeof params.branchName === 'string' && params.branchName.trim().length > 0
      ? params.branchName.trim()
      : null;
  return {
    repoId: params.repoId,
    remoteName: explicitRemoteName,
    branchName: explicitBranchName,
    strategy: params.strategy,
    authMode: params.authMode ?? 'foregroundInteractive',
    expectedStateVersion: params.expectedStateVersion,
  };
}

/** 将同步结构化错误格式化为脱敏、可读的中文错误说明 */
export function formatSyncErrorMessage(error: CommandError): string {
  const sanitized = redactCommandError(error);
  const prefixMap: Readonly<Record<CommandError['code'], string>> = {
    AuthFailed: '远端认证失败',
    Cancelled: '同步已取消',
    ExternalLock: '仓库正被外部进程锁定',
    StaleState: '仓库状态已变化，请刷新后重试',
    RepoConflict: '检测到合并或变基冲突',
    HookFailed: 'Git Hook 执行拒绝',
    GitCliFailed: 'Git 同步执行失败',
    InvalidInput: '同步参数无效',
    IoError: '本地文件或网络 I/O 失败',
    SerializationError: '同步响应解析失败',
    NotImplemented: '功能尚未接入',
    Internal: '同步过程发生内部错误',
  };
  const label = prefixMap[sanitized.code];
  const detail = sanitized.message.trim();
  return detail.length > 0 ? `${label}：${detail}` : label;
}

/** 将阶段名格式化为中文可读标签 */
export function formatSyncPhaseLabel(
  phase: string | null,
  kind: SyncOperationKind | null,
): string {
  if (isSyncAuthWaitingPhase(phase)) {
    return '等待系统认证';
  }
  const raw = phase?.trim() ?? '';
  if (raw.length === 0) {
    if (kind === 'pull') {
      return '正在 Pull';
    }
    if (kind === 'push') {
      return '正在 Push';
    }
    return '正在 Fetch';
  }
  const lower = raw.toLowerCase();
  if (lower === 'fetching') {
    return '正在 Fetch';
  }
  if (lower === 'pulling') {
    return '正在 Pull';
  }
  if (lower === 'pushing') {
    return '正在 Push';
  }
  if (lower === 'cancelling') {
    return '正在取消';
  }
  return redactActivityText(raw);
}
