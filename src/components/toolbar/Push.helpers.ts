import type { CommandError, RepoSnapshot } from '$lib/ipc';
import type { RefEntry, RefTreeSnapshot, SyncAuthMode, SyncStreamFrame } from '$lib/ipc_m11';
import { redactActivityText, redactCommandError } from './Activity.redact';
import type {
  PushProgressState,
  PushUpstreamStatus,
  PushUpstreamInfo,
  PushTriggerPayload,
} from './Push.types';

/** 判断阶段名称是否表示前台系统认证等待（兼容 AuthWaiting / authWaiting / auth_waiting） */
export function isPushAuthWaitingPhase(
  phase: string | null | undefined,
): boolean {
  if (typeof phase !== 'string') {
    return false;
  }
  const normalized = phase.trim().toLowerCase().replace(/[\s_-]+/g, '');
  return normalized === 'authwaiting';
}

/** 将后端 SyncStreamFrame 归约到 PushProgressState（含敏感信息脱敏） */
export function applyPushStreamFrame(
  current: PushProgressState,
  frame: SyncStreamFrame,
): PushProgressState {
  if (
    current.operationId !== null &&
    frame.operationId !== current.operationId
  ) {
    return current;
  }
  switch (frame.kind) {
    case 'progress': {
      const waiting = isPushAuthWaitingPhase(frame.phase);
      const safeMsg =
        frame.message !== null ? redactActivityText(frame.message) : null;
      return {
        ...current,
        active: true,
        operationId: frame.operationId,
        kind: 'push',
        phase: frame.phase,
        percent: frame.percent,
        message: safeMsg,
        authWaiting: waiting,
        authPromptHint: waiting
          ? (safeMsg ?? '正在等待系统凭据助手或 SSH 交互认证完成…')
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
        kind: 'push',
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

/**
 * 核对 RefTreeSnapshot 与 RepoSnapshot 的事务一致性（修复 C-R1-P1-13）：
 * - 必须同仓（repoId 相等）且版本一致（stateVersion 相等）；
 * - snapshot.headOid 与 refs.headOid 均非空时必须相等；
 * - Normal HEAD 下 refs.headRef 必须精确匹配 refs/heads/<headBranch>，
 *   查找当前分支条目时优先并严格匹配 snapshot.headBranch 且校验非空 targetOid === snapshot.headOid，
 *   绝不盲信旧 refs 上另一个分支的 isHead: true。
 */
function resolveTransactionalHeadBranchEntry(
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
 * 严格按三态推导当前仓库推送上游状态（修复 11B 残余 R2-P1-01 与 C-R1-P1-13）：
 * - 无匹配同仓同版本且 HEAD 一致的 refs，或在 refs 中找不到当前 HEAD 本地分支时一律判定 `'unknown'`，绝不伪造 `'none'`；
 * - 仅当明确确认 `'none'` 且处于正常分支（`headKind === 'Normal'`）时 `isPublishMode` 才为 `true`。
 */
export function derivePushUpstreamInfo(
  snapshot: RepoSnapshot | null,
  refs: RefTreeSnapshot | null,
  explicitUpstreamStatus?: PushUpstreamStatus,
): PushUpstreamInfo {
  if (snapshot === null) {
    return {
      hasRepo: false,
      repoId: null,
      headKind: null,
      branchName: null,
      upstreamStatus: 'unknown',
      upstreamFullName: null,
      remoteName: null,
      ahead: 0,
      behind: 0,
      diverged: false,
      isPublishMode: false,
    };
  }

  const branchName =
    snapshot.headKind === 'Normal' &&
    snapshot.headBranch !== null &&
    snapshot.headBranch.trim().length > 0
      ? snapshot.headBranch.trim()
      : null;

  const { consistent, headEntry } = resolveTransactionalHeadBranchEntry(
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

  let upstreamStatus: PushUpstreamStatus;
  if (explicitUpstreamStatus !== undefined) {
    // C-R1-P1-13：当同时提供了与当前 Normal 快照事务不一致的 refs 时，拒绝按 'none' 放行 Publish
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

  const remoteName =
    consistent &&
    headEntry?.remoteName &&
    headEntry.remoteName.trim().length > 0
      ? headEntry.remoteName.trim()
      : rawUpstream !== null && rawUpstream.startsWith('refs/remotes/')
        ? rawUpstream.slice('refs/remotes/'.length).split('/')[0] ?? null
        : null;

  const ab = consistent ? (headEntry?.aheadBehind ?? null) : null;
  const ahead = ab !== null ? Math.max(0, ab.ahead) : 0;
  const behind = ab !== null ? Math.max(0, ab.behind) : 0;
  const diverged = ab !== null ? ab.diverged || (ahead > 0 && behind > 0) : false;

  // R2-P1-01 / C-R1-P1-13 核心守卫：仅当明确确认无上游 ('none') 且当前为正常分支时才进入显式 Publish 模式
  const isPublishMode =
    upstreamStatus === 'none' &&
    snapshot.headKind === 'Normal' &&
    branchName !== null;

  return {
    hasRepo: true,
    repoId: snapshot.repoId,
    headKind: snapshot.headKind,
    branchName,
    upstreamStatus,
    upstreamFullName: rawUpstream,
    remoteName,
    ahead,
    behind,
    diverged,
    isPublishMode,
  };
}

/**
 * 构造 Push / Publish 触发载荷（修复 C-R1-P0-03 与 R2-P1-01）：
 * - 未经用户明确指定远端时，`remoteName` 一律输出 `null`，绝不把跟踪上游远端 `upstreamInfo.remoteName` 写入载荷，
 *   由后端按 `branch.<name>.pushRemote -> remote.pushDefault -> branch.<name>.remote -> origin` 解析；
 * - `upstreamInfo.isPublishMode === true`（明确 `'none'` 且正常分支）时，经用户显式点击 Publish 才输出 `publish: true, setUpstream: true`；
 * - `'unknown'` 或 `'configured'` 或非正常分支一律输出 `publish: false, setUpstream: false`，绝不隐式升级为 Publish。
 */
export function buildPushTriggerPayload(params: {
  snapshot: RepoSnapshot;
  upstreamInfo: PushUpstreamInfo;
  explicitRemoteName?: string | null;
  authMode?: SyncAuthMode;
}): PushTriggerPayload {
  const publish = params.upstreamInfo.isPublishMode;
  const setUpstream = publish;
  // publish=true 必须使用 foregroundInteractive（严格遵守 ipc_m11.ts validatePushRequest 契约）
  const authMode: SyncAuthMode = publish
    ? 'foregroundInteractive'
    : (params.authMode ?? 'foregroundInteractive');
  const explicitRemoteName =
    typeof params.explicitRemoteName === 'string' &&
    params.explicitRemoteName.trim().length > 0
      ? params.explicitRemoteName.trim()
      : null;

  return {
    repoId: params.snapshot.repoId,
    remoteName: explicitRemoteName,
    branchName: publish ? params.upstreamInfo.branchName : null,
    setUpstream,
    publish,
    authMode,
    expectedStateVersion: params.snapshot.stateVersion,
  };
}

/** 格式化推送阶段中文标签 */
export function formatPushPhaseLabel(phase: string | null): string {
  if (isPushAuthWaitingPhase(phase)) {
    return '等待系统认证';
  }
  const raw = phase?.trim() ?? '';
  if (raw.length === 0 || raw.toLowerCase() === 'pushing') {
    return '正在 Push';
  }
  if (raw.toLowerCase() === 'cancelling') {
    return '正在取消';
  }
  return redactActivityText(raw);
}

/** 将推送结构化错误格式化为脱敏可读中文说明 */
export function formatPushErrorMessage(error: CommandError): string {
  const sanitized = redactCommandError(error);
  const prefixMap: Readonly<Record<CommandError['code'], string>> = {
    AuthFailed: '远端认证失败',
    Cancelled: '推送已取消',
    ExternalLock: '仓库正被外部进程锁定',
    StaleState: '仓库状态已变化，请刷新后重试',
    RepoConflict: '仓库存在未解决冲突',
    HookFailed: 'Git Hook 拒绝推送',
    GitCliFailed: 'Git 推送失败',
    InvalidInput: '推送参数无效',
    IoError: '网络或本地 I/O 失败',
    SerializationError: '推送响应解析失败',
    NotImplemented: '推送功能尚未接入',
    Internal: '推送过程发生内部错误',
  };
  const label = prefixMap[sanitized.code];
  const detail = sanitized.message.trim();
  return detail.length > 0 ? `${label}：${detail}` : label;
}
