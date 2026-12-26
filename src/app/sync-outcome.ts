import type { CommandError, RepoSnapshot, SyncOperationResponse } from '$lib/ipc';

// 远端同步活动状态、认证等待识别、冲突语义与同步终态裁决纯逻辑（11B/11C）。

  /** 生产同步操作类型（11B.4 / R1-P1-03） */
  export type SyncOperationKind = 'fetch' | 'pull' | 'push';

  /** 主壳实时同步活动状态（含进行中操作 ID、阶段、进度、前台认证提示、取消态与写后刷新失败标记） */
  export interface SyncActivityState {
    active: boolean;
    operationId: string | null;
    /** 最近一次关联的前端同步操作唯一标识（终态后仍保留，用于错误身份与跨仓/跨操作校验） */
    lastOperationId?: string | null;
    repoId: string | null;
    /** 发起本次同步操作时的仓库选择代次（用于切仓/回切同名仓后拦截旧代次迟到进度、取消与错误反馈） */
    selectionGeneration?: number | null;
    kind: SyncOperationKind | null;
    phase: string | null;
    percent: number | null;
    message: string | null;
    authWaiting: boolean;
    authPromptHint: string | null;
    cancelling: boolean;
    refreshFailed: boolean;
    refreshError: string | null;
    lastError: CommandError | null;
    /** 当前 lastError 对应的前端唯一错误实例令牌（区分同 code+message 且无后端 operationId 的不同错误） */
    lastErrorToken?: string | null;
    lastNotice: string | null;
  }

  /** 前端内部同步错误身份元数据（经 WeakMap 关联，绝不修改冻结的 CommandError IPC 契约） */
  export interface SyncErrorIdentity {
    repoId: string;
    selectionGeneration: number;
    operationId: string;
    errorToken: string;
    kind: SyncOperationKind;
  }

  const syncErrorIdentityRegistry = new WeakMap<CommandError, SyncErrorIdentity>();

  /** 为同步失败产生的 CommandError 实例登记前端唯一身份令牌，供反馈条与关闭守卫精确核验归属 */
  export function tagSyncErrorIdentity(
    error: CommandError,
    identity: SyncErrorIdentity,
  ): void {
    syncErrorIdentityRegistry.set(error, identity);
  }

  /** 读取同步错误实例登记的前端唯一身份元数据（非同步管线产生或未登记时返回 null） */
  export function readSyncErrorIdentity(
    error: unknown,
  ): SyncErrorIdentity | null {
    if (error === null || typeof error !== 'object') {
      return null;
    }
    return syncErrorIdentityRegistry.get(error as CommandError) ?? null;
  }

  /** 将源错误对象的同步身份元数据透传至脱敏副本，避免 redactCommandError 克隆后丢失错误实例令牌 */
  export function inheritSyncErrorIdentity(
    source: unknown,
    target: CommandError,
  ): void {
    const identity = readSyncErrorIdentity(source);
    if (identity !== null) {
      syncErrorIdentityRegistry.set(target, identity);
    }
  }

  /** 创建初始空闲同步活动状态 */
  export function createIdleSyncActivityState(): SyncActivityState {
    return {
      active: false,
      operationId: null,
      lastOperationId: null,
      repoId: null,
      selectionGeneration: null,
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
      lastErrorToken: null,
      lastNotice: null,
    };
  }

  /**
   * 共享同步活动状态作用域过滤：
   * 按当前活跃仓库 ID 与选择代次统一过滤过期同步投影（含 A→B→A 回切同名仓但代次已变场景），
   * 过期代次的进度、取消能力与错误绝不得进入底栏 ShellStatusBar 或工具栏外置反馈区。
   */
  export function deriveScopedSyncActivity(
    activity: SyncActivityState,
    activeRepoId: string | null,
    activeSelectionGeneration: number,
  ): SyncActivityState {
    if (activeRepoId === null) {
      return createIdleSyncActivityState();
    }
    if (activity.repoId !== null && activity.repoId !== activeRepoId) {
      return createIdleSyncActivityState();
    }
    if (
      typeof activity.selectionGeneration === 'number' &&
      activity.selectionGeneration !== activeSelectionGeneration
    ) {
      return createIdleSyncActivityState();
    }
    return activity;
  }

  /** 同步业务终态分类（修复 R2-P1-03：先裁定业务终态，再叠加刷新失败告警） */
  export type SyncBusinessOutcomeKind =
    | 'rejected_non_fast_forward'
    | 'conflict'
    | 'success';

  /** 同步终态裁决结果 */
  export interface SyncOutcomeResolution {
    businessOutcome: SyncBusinessOutcomeKind;
    hasRefreshFailure: boolean;
    shouldSwitchToWorkingCopy: boolean;
    noticeText: string;
    activityMessage: string;
    markActivityAsFailed: boolean;
  }

  /** 判断同步阶段名是否表示前台认证等待（兼容 AuthWaiting / authWaiting / auth_waiting） */
  export function isSyncAuthWaitingPhaseName(
    phase: string | null | undefined,
  ): boolean {
    if (typeof phase !== 'string') {
      return false;
    }
    const normalized = phase.trim().toLowerCase().replace(/[\s_-]+/g, '');
    return normalized === 'authwaiting';
  }

  /** 判断快照是否处于进行中操作或冲突态（同时兼容标准 operationKind/conflictCount 与防御性 operationState） */
  export function isSnapshotInConflictOrOperation(snapshot: RepoSnapshot): boolean {
    if (
      snapshot.operationKind !== 'None' ||
      snapshot.conflictCount > 0 ||
      snapshot.conflictedPaths.length > 0
    ) {
      return true;
    }
    const rawOpState: unknown = Reflect.get(snapshot, 'operationState');
    return (
      typeof rawOpState === 'string' &&
      rawOpState.trim().length > 0 &&
      rawOpState !== 'Normal' &&
      rawOpState !== 'None'
    );
  }

  /** 判断快照当前是否实际存在未解决冲突文件（严格区别于仅处于 Merging/Rebasing 但冲突已清零的状态） */
  export function isSnapshotWithUnresolvedConflicts(snapshot: RepoSnapshot): boolean {
    if (snapshot.conflictCount > 0 || snapshot.conflictedPaths.length > 0) {
      return true;
    }
    return snapshot.files.some(
      (file) =>
        file.isConflicted ||
        file.indexStatus === 'Conflicted' ||
        file.worktreeStatus === 'Conflicted',
    );
  }

  /** 判断分支写操作错误是否表示冲突或脏工作区冲突（兼容后端标准 RepoConflict 与模拟 Conflict 码） */
  export function isBranchConflictError(
    rawError: unknown,
    normalized: CommandError,
  ): boolean {
    if (normalized.code === 'RepoConflict') {
      return true;
    }
    if (rawError !== null && typeof rawError === 'object') {
      const rawCode: unknown = Reflect.get(rawError, 'code');
      if (rawCode === 'RepoConflict' || rawCode === 'Conflict') {
        return true;
      }
    }
    return false;
  }

  /** RepoConflict 错误的独立语义分类：严格区分脏工作区覆盖保护、其他写前保护性拒绝、真实可恢复冲突与常规失败 */
  export type RepoConflictErrorKind =
    | 'dirty_worktree_overwrite'
    | 'protective_rejection'
    | 'recoverable_conflict'
    | 'other_failure';

  /** 后端结构化 details.reason 中明确标识真实合并/变基/拣选/回退冲突的值集合 */
  const REAL_CONFLICT_ERROR_REASONS: ReadonlySet<string> = new Set([
    'conflict',
    'merge_conflict',
    'rebase_conflict',
    'cherry_pick_conflict',
    'revert_conflict',
    'unresolved_conflicts',
  ]);

  /** 后端结构化 details.reason 中明确标识写前保护性拒绝（未开始整合、绝非可恢复冲突）的值集合 */
  const PROTECTIVE_REJECTION_REASONS: ReadonlySet<string> = new Set([
    'ignored_protection_output_paths_unverifiable',
    'file_directory_ancestor_conflict',
  ]);

  /** 安全读取 CommandError.details 中的非空字符串字段 */
  function readCommandErrorDetailString(
    error: CommandError,
    key: string,
  ): string | null {
    if (error.details === null || typeof error.details !== 'object') {
      return null;
    }
    const raw: unknown = Reflect.get(error.details, key);
    return typeof raw === 'string' && raw.trim().length > 0 ? raw : null;
  }

  /** 判断冲突错误是否为「本地未提交改动将被覆盖」（原字节已保留，未进入 Merge/Rebase 冲突现场） */
  export function isLocalChangesOverwrittenConflict(error: CommandError): boolean {
    return (
      readCommandErrorDetailString(error, 'reason') ===
      'local_changes_would_be_overwritten'
    );
  }

  /**
   * 从原始 Git 诊断文本中剥离被拒绝的文件路径行，避免路径中含 merge_head / Merge Conflict / 冲突文件 等词误导冲突判定：
   * - 跳过缩进列表行（Git 在 "would be overwritten by ...:" 之后以 Tab/空格缩进输出文件路径）；
   * - 移除 "would be overwritten by <op>:" 同行紧随其后的内联文件路径片段。
   */
  function stripOverwrittenFilePathsForConflictCheck(rawText: string): string {
    const lines = rawText.replace(/\r\n/g, '\n').replace(/\r/g, '\n').split('\n');
    const keptLines: string[] = [];
    let skippingIndentedPaths = false;

    for (const line of lines) {
      const lower = line.toLowerCase();
      if (
        /(?:your local changes to the following files|the following untracked working tree files)\s+would be overwritten by (?:checkout|merge|switch|rebase)\s*:/i.test(
          line,
        )
      ) {
        // 截断冒号后的内联文件路径（保留后续独立提示句，如 "Please commit your changes..."）
        const pleaseIdx = lower.indexOf('please commit your changes');
        const moveIdx = lower.indexOf('please move or remove them');
        const tailIdx =
          pleaseIdx >= 0
            ? pleaseIdx
            : moveIdx >= 0
              ? moveIdx
              : -1;
        if (tailIdx >= 0) {
          keptLines.push(line.slice(tailIdx));
        }
        skippingIndentedPaths = true;
        continue;
      }

      if (skippingIndentedPaths) {
        if (/^(?:\t|\s{2,})\S/.test(line)) {
          continue;
        }
        skippingIndentedPaths = false;
      }

      keptLines.push(line);
    }

    return keptLines.join('\n');
  }

  /** 匹配标准 Git 脏工作区/未跟踪文件覆盖拒绝诊断句式（优先级高于宽泛关键词，避免被文件名误导） */
  function matchesStandardOverwriteRejectionText(text: string): boolean {
    return (
      /your local changes to the following files would be overwritten by (?:checkout|merge|switch|rebase)/i.test(
        text,
      ) ||
      /the following untracked working tree files would be overwritten by (?:checkout|merge|switch|rebase)/i.test(
        text,
      ) ||
      /local changes to [^\n]* would be overwritten by (?:checkout|merge|switch|rebase)/i.test(
        text,
      ) ||
      /please commit your changes or stash them before you (?:switch branches|merge|rebase)/i.test(
        text,
      ) ||
      /please move or remove them before you (?:switch branches|merge|checkout)/i.test(
        text,
      ) ||
      /因工作区或暂存区存在会被覆盖的本地改动而拒绝执行/.test(text) ||
      /将覆盖本地被忽略的未跟踪文件或目录/.test(text) ||
      /存在会被覆盖的(?:本地改动|未提交改动)/.test(text) ||
      /(?:本地改动|未提交改动)[^\n]*会被覆盖/.test(text)
    );
  }

  /** 匹配后端写前保守保护性拒绝的标准中文诊断（未开始合并/变基，绝非可恢复冲突） */
  function matchesStandardProtectiveRejectionText(text: string): boolean {
    return (
      /无法可靠判定[^\n]*最终写入工作树的全部输出路径/.test(text) ||
      /已保守中止以保护本地改动/.test(text)
    );
  }

  /** 匹配真正的标准 Git 冲突诊断行（不匹配仅在文件名中常见的 merge_head / Merge Conflict.md / 冲突文件） */
  function matchesStandardRealConflictDiagnosticText(rawText: string): boolean {
    const cleaned = stripOverwrittenFilePathsForConflictCheck(rawText);
    return (
      /\bconflict\s*\([^)]+\)\s*:/i.test(cleaned) ||
      /\bmerge conflict in\s+\S+/i.test(cleaned) ||
      /\bautomatic merge failed\b/i.test(cleaned) ||
      /\bfix conflicts and then (?:commit|run)\b/i.test(cleaned) ||
      /\bresolve all conflicts manually\b/i.test(cleaned) ||
      /\b(?:committing|merge|pulling|reverting|cherry-picking) is not possible because you have unmerged files\b/i.test(
        cleaned,
      ) ||
      /\byou need to resolve your current index first\b/i.test(cleaned) ||
      /\bexiting because of an unresolved conflict\b/i.test(cleaned) ||
      /\bunresolved conflicts?\b/i.test(cleaned) ||
      /\bunmerged (?:files|paths)\b/i.test(cleaned) ||
      /\bcould not apply\s+[0-9a-f]{7,64}\b/i.test(cleaned) ||
      /(?:git\s+(?:merge|rebase|cherry-pick|revert)\s+)?进入冲突状态|发生冲突：|(?:存在|仍存在)未解决冲突/.test(
        cleaned,
      )
    );
  }

  /**
   * 独立裁决单次 RepoConflict 错误的业务语义（严格基于本次错误自身证据，不混入仓库背景状态）：
   * 1. 结构化 details.reason 优先：明确区分 local_changes_would_be_overwritten、写前保护性拒绝与真实冲突；
   * 2. 结构化冲突计数/路径次之：仅 conflictCount > 0 或 conflictedPaths 非空视为真实冲突；
   * 3. 纯消息兜底：优先识别标准 Git 覆盖保护与保守保护诊断行，再在排除文件路径干扰后匹配标准冲突诊断行。
   */
  export function classifyRepoConflictError(
    error: CommandError,
  ): RepoConflictErrorKind {
    if (error.code !== 'RepoConflict') {
      return 'other_failure';
    }

    const reason = readCommandErrorDetailString(error, 'reason');
    if (reason !== null) {
      if (reason === 'local_changes_would_be_overwritten') {
        return 'dirty_worktree_overwrite';
      }
      if (PROTECTIVE_REJECTION_REASONS.has(reason)) {
        return 'protective_rejection';
      }
      if (REAL_CONFLICT_ERROR_REASONS.has(reason)) {
        return 'recoverable_conflict';
      }
    }

    if (error.details !== null && typeof error.details === 'object') {
      const rawConflictCount: unknown = Reflect.get(error.details, 'conflictCount');
      if (
        typeof rawConflictCount === 'number' &&
        Number.isFinite(rawConflictCount) &&
        rawConflictCount > 0
      ) {
        return 'recoverable_conflict';
      }
      const rawConflictedPaths: unknown = Reflect.get(
        error.details,
        'conflictedPaths',
      );
      if (Array.isArray(rawConflictedPaths) && rawConflictedPaths.length > 0) {
        return 'recoverable_conflict';
      }
    }

    const diagnostic = readCommandErrorDetailString(error, 'diagnostic') ?? '';
    const stderr = readCommandErrorDetailString(error, 'stderr') ?? '';
    const combined = [error.message, diagnostic, stderr]
      .filter((part) => part.trim().length > 0)
      .join('\n');

    // 先识别明确的标准覆盖保护与保守写前保护诊断，避免被被拒绝的文件路径名误导
    if (matchesStandardOverwriteRejectionText(combined)) {
      return 'dirty_worktree_overwrite';
    }
    if (matchesStandardProtectiveRejectionText(combined)) {
      return 'protective_rejection';
    }
    if (matchesStandardRealConflictDiagnosticText(combined)) {
      return 'recoverable_conflict';
    }

    return 'other_failure';
  }

  /** 判断错误是否为明确的写前保护性拒绝（脏工作区覆盖保护或保守路径保护，绝非可恢复冲突） */
  export function isProtectiveRejectionError(error: CommandError): boolean {
    const kind = classifyRepoConflictError(error);
    return (
      kind === 'dirty_worktree_overwrite' || kind === 'protective_rejection'
    );
  }

  /**
   * 严格判定本次错误是否为「脏工作区/未提交改动将被覆盖导致的保护性拒绝」：
   * - 独立基于本次操作错误自身裁决，不再因仓库快照存在其他冲突或进行中操作而误判为真实冲突；
   * - 兼容可选 snapshot 参数签名以保持调用方接口稳定。
   */
  export function isDirtyWorktreeOverwriteError(
    error: CommandError,
    _snapshot?: RepoSnapshot | null,
  ): boolean {
    return classifyRepoConflictError(error) === 'dirty_worktree_overwrite';
  }

  export function classifySyncOperationOutcome(params: {
    kind: SyncOperationKind;
    title: string;
    response: SyncOperationResponse;
    safeRefreshError: string | null;
  }): SyncOutcomeResolution {
    const { kind, title, response, safeRefreshError } = params;
    const hasRefreshFailure = response.refreshFailed === true;
    const refreshSuffix = hasRefreshFailure
      ? safeRefreshError !== null
        ? `（同时写后状态刷新失败：${safeRefreshError}，正在尝试补偿刷新。）`
        : '（同时写后状态刷新失败，正在尝试补偿刷新。）'
      : '';

    if (response.rejectedNonFastForward) {
      const baseNotice =
        '推送被远端拒绝（非快进，远端包含本地尚未同步的新提交）。已按安全策略中止且绝不自动强推，请先执行 Pull 整合后再推送。';
      return {
        businessOutcome: 'rejected_non_fast_forward',
        hasRefreshFailure,
        shouldSwitchToWorkingCopy: false,
        noticeText: `${baseNotice}${refreshSuffix}`,
        activityMessage: hasRefreshFailure
          ? `${title} 被远端非快进拒绝（且写后状态刷新失败，已触发补偿刷新）`
          : `${title} 被远端非快进拒绝`,
        markActivityAsFailed: true,
      };
    }

    // C-R1-P1-15：Fetch / Push 不会制造工作区冲突，绝不将仓库既有 Merging/Rebasing 状态混算为本次同步冲突；
    // 仅以 response.hasConflicts（以及 Pull 写前已排除既有冲突态后的快照冲突兜底）判定本次同步冲突。
    const causedConflict =
      kind === 'pull'
        ? response.hasConflicts === true ||
          isSnapshotInConflictOrOperation(response.snapshot)
        : response.hasConflicts === true;

    if (causedConflict) {
      const conflictCount = Math.max(
        response.snapshot.conflictCount,
        response.snapshot.conflictedPaths.length,
      );
      const baseNotice =
        conflictCount > 0
          ? `${title} 检测到 ${conflictCount} 处冲突，已切回 Working Copy 并交由状态横幅接管，请解决冲突后继续或中止操作。`
          : `${title} 进入 ${response.snapshot.operationKind} 状态，已切回 Working Copy 并交由状态横幅接管。`;
      return {
        businessOutcome: 'conflict',
        hasRefreshFailure,
        shouldSwitchToWorkingCopy: true,
        noticeText: `${baseNotice}${refreshSuffix}`,
        activityMessage: hasRefreshFailure
          ? `${title} 触发合并/变基冲突（且写后状态刷新失败，已触发补偿刷新）`
          : `${title} 触发合并/变基冲突，已交由状态横幅接管`,
        markActivityAsFailed: true,
      };
    }

    if (hasRefreshFailure) {
      const refreshNotice =
        safeRefreshError !== null
          ? `${title} 写入已成功，但状态刷新失败（${safeRefreshError}），正在尝试补偿刷新。`
          : `${title} 写入已成功，但状态刷新失败，正在尝试补偿刷新。`;
      return {
        businessOutcome: 'success',
        hasRefreshFailure: true,
        shouldSwitchToWorkingCopy: false,
        noticeText: refreshNotice,
        activityMessage: `${title} 已写入成功（写后刷新失败，已触发补偿刷新）`,
        markActivityAsFailed: false,
      };
    }

    return {
      businessOutcome: 'success',
      hasRefreshFailure: false,
      shouldSwitchToWorkingCopy: false,
      noticeText: `${title} 完成 (state v${response.snapshot.stateVersion})。`,
      activityMessage: `${title} 完成 (state v${response.snapshot.stateVersion})`,
      markActivityAsFailed: false,
    };
  }
