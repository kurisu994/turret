import type { CommandError, RepoSnapshot, SyncOperationResponse } from '$lib/ipc';
import type { ShellNoticePayload } from './branch-operation-feedback';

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

  /** 同步业务终态分类（修复 R2-P1-03 & R2-P2-02：严格区分非快进拒推、真实冲突、无冲突待继续、失败与成功） */
  export type SyncBusinessOutcomeKind =
    | 'rejected_non_fast_forward'
    | 'conflict'
    | 'operation_pending'
    | 'failed'
    | 'success';

  /** 同步终态裁决结果（同时携带结构化主壳通知，避免由自然语言重新推断业务状态） */
  export interface SyncOutcomeResolution {
    businessOutcome: SyncBusinessOutcomeKind;
    hasRefreshFailure: boolean;
    /** 当写后重扫失败且后端表明整合未完成（hasConflicts: true）但缺少有效写后快照时，需在收口任务前等待补偿重扫结果 */
    needsPostWriteRescanConfirmation?: boolean;
    /** 已按业务终态清洗后的刷新失败原因（非成功终态绝不含「同步写入已成功」等矛盾表述） */
    safeRefreshErrorDisplay?: string | null;
    shouldSwitchToWorkingCopy: boolean;
    noticeText: string;
    notice: ShellNoticePayload;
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

  /** 判断快照是否处于进行中操作（Merging/Rebasing/CherryPicking/Reverting，不含无进行中操作的独立冲突） */
  export function isSnapshotWithActiveOperation(snapshot: RepoSnapshot): boolean {
    if (snapshot.operationKind !== 'None') {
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

  /** 判断快照是否处于进行中操作或冲突态（同时兼容标准 operationKind/conflictCount 与防御性 operationState） */
  export function isSnapshotInConflictOrOperation(snapshot: RepoSnapshot): boolean {
    return (
      isSnapshotWithActiveOperation(snapshot) ||
      isSnapshotWithUnresolvedConflicts(snapshot)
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

  /** 后端结构化 details.reason 中明确标识真实合并/变基/拣选/回退冲突的值集合（不含宽泛兜底 "conflict"，避免无明细无快照时误接管恢复流程） */
  const REAL_CONFLICT_ERROR_REASONS: ReadonlySet<string> = new Set([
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

  /** 递归解包 Rust 双重错误包装（details.primaryDetails）后的原始主错误与外层恢复明细 */
  export interface ExtractedPrimaryErrorDetails {
    reason: string | null;
    explicitConflictCount: number | null;
    explicitConflictedPathsLength: number | null;
    hasPositiveConflictDetails: boolean;
    hasExplicitZeroConflictDetails: boolean;
    diagnostic: string | null;
    stderr: string | null;
    exitCode: number | null;
    primaryMessage: string;
    rawGitDiagnosticText: string;
    /** 顶层恢复标记：即使主写入失败（writeSucceeded: false），只要写后重扫失败仍需刷新恢复 */
    needsRecovery: boolean;
    /** 顶层写入是否已成功（与 needsRecovery 独立解耦） */
    writeSucceeded: boolean;
    /** 顶层写后重扫失败原因（来自双重错误包装 details.rescanError） */
    rescanError: string | null;
  }

  /** 提取结构化命令错误顶层的恢复状态与重扫失败信息（将 needsRecovery 与 writeSucceeded 独立解耦） */
  export function extractRecoveryDetailsFromError(error: CommandError): {
    needsRecovery: boolean;
    writeSucceeded: boolean;
    rescanError: string | null;
  } {
    if (error.details === null || typeof error.details !== 'object') {
      return {
        needsRecovery: false,
        writeSucceeded: false,
        rescanError: null,
      };
    }
    const needsRecovery = Reflect.get(error.details, 'needsRecovery') === true;
    const writeSucceeded = Reflect.get(error.details, 'writeSucceeded') === true;
    const rawRescanError: unknown = Reflect.get(error.details, 'rescanError');
    const rescanError =
      typeof rawRescanError === 'string' && rawRescanError.trim().length > 0
        ? rawRescanError.trim()
        : null;
    return {
      needsRecovery,
      writeSucceeded,
      rescanError,
    };
  }

  /** 安全收集 CommandError.details 沿 primaryDetails 展开的对象链（从外层到最内层，带防循环与最大深度保护） */
  function collectCommandErrorDetailChain(
    details: unknown,
  ): ReadonlyArray<Record<string, unknown>> {
    const chain: Record<string, unknown>[] = [];
    const visited = new Set<object>();
    let current: unknown = details;
    let depth = 0;

    while (
      current !== null &&
      typeof current === 'object' &&
      !Array.isArray(current) &&
      !visited.has(current) &&
      depth < 8
    ) {
      visited.add(current);
      chain.push(current as Record<string, unknown>);
      current = Reflect.get(current, 'primaryDetails');
      depth += 1;
    }

    return chain;
  }

  /** 从详情对象链中按“最内层主错误优先、外层回退”读取非空字符串字段 */
  function readInnermostDetailString(
    chain: ReadonlyArray<Record<string, unknown>>,
    key: string,
  ): string | null {
    for (let i = chain.length - 1; i >= 0; i -= 1) {
      const raw: unknown = Reflect.get(chain[i], key);
      if (typeof raw === 'string' && raw.trim().length > 0) {
        return raw;
      }
    }
    return null;
  }

  /**
   * 统一解包 CommandError 的原始错误明细（兼容 Rust 双重错误包装 details.primaryDetails，
   * 同时保持顶层 needsRecovery / writeSucceeded 等恢复信息不被破坏）。
   */
  export function extractPrimaryCommandErrorDetails(
    error: CommandError,
  ): ExtractedPrimaryErrorDetails {
    const chain = collectCommandErrorDetailChain(error.details);
    const reason = readInnermostDetailString(chain, 'reason');
    const diagnostic = readInnermostDetailString(chain, 'diagnostic');
    const stderr = readInnermostDetailString(chain, 'stderr');
    const primaryError = readInnermostDetailString(chain, 'primaryError');

    let explicitConflictCount: number | null = null;
    let explicitConflictedPathsLength: number | null = null;
    let exitCode: number | null = null;

    for (let i = chain.length - 1; i >= 0; i -= 1) {
      const layer = chain[i];
      if (explicitConflictCount === null) {
        const rawConflictCount: unknown = Reflect.get(layer, 'conflictCount');
        if (
          typeof rawConflictCount === 'number' &&
          Number.isFinite(rawConflictCount) &&
          rawConflictCount >= 0
        ) {
          explicitConflictCount = rawConflictCount;
        }
      }
      if (explicitConflictedPathsLength === null) {
        const rawConflictedPaths: unknown = Reflect.get(layer, 'conflictedPaths');
        if (Array.isArray(rawConflictedPaths)) {
          explicitConflictedPathsLength = rawConflictedPaths.length;
        }
      }
      if (exitCode === null) {
        const rawExitCode: unknown = Reflect.get(layer, 'exitCode');
        if (typeof rawExitCode === 'number' && Number.isFinite(rawExitCode)) {
          exitCode = rawExitCode;
        }
      }
    }

    const hasPositiveConflictDetails =
      (explicitConflictCount !== null && explicitConflictCount > 0) ||
      (explicitConflictedPathsLength !== null &&
        explicitConflictedPathsLength > 0);
    const hasExplicitZeroConflictDetails =
      (explicitConflictCount !== null ||
        explicitConflictedPathsLength !== null) &&
      !hasPositiveConflictDetails;

    const recovery = extractRecoveryDetailsFromError(error);
    const primaryMessage = primaryError ?? error.message;
    const rawGitDiagnosticText =
      diagnostic !== null || stderr !== null
        ? [diagnostic ?? '', stderr ?? '']
            .filter((part) => part.trim().length > 0)
            .join('\n')
        : stripBackendConflictWrapperPrefix(primaryMessage);

    return {
      reason,
      explicitConflictCount,
      explicitConflictedPathsLength,
      hasPositiveConflictDetails,
      hasExplicitZeroConflictDetails,
      diagnostic,
      stderr,
      exitCode,
      primaryMessage,
      rawGitDiagnosticText,
      needsRecovery: recovery.needsRecovery,
      writeSucceeded: recovery.writeSucceeded,
      rescanError: recovery.rescanError,
    };
  }

  /** 判断冲突错误是否为「本地未提交改动将被覆盖」（兼容双重错误包装，原字节已保留且未进入冲突现场） */
  export function isLocalChangesOverwrittenConflict(error: CommandError): boolean {
    return (
      extractPrimaryCommandErrorDetails(error).reason ===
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

  /** 剥离 Rust 分支错误包装前缀（如「git checkout 发生冲突：」「git merge 进入冲突状态：」），仅保留底层原始 Git 诊断正文 */
  export function stripBackendConflictWrapperPrefix(rawText: string): string {
    return rawText
      .replace(/^\s*[^\n]*?(?:进入冲突状态|发生冲突)[：:]\s*/i, '')
      .trim();
  }

  /**
   * 识别明确指向非冲突执行失败（权限不足、无法删除/重置索引、文件系统锁或 I/O 失败）的 Git 原始诊断：
   * 用于防止 Skip/Continue 或分支操作自身执行失败时被原有冲突或宽泛错误码误判为新冲突推进。
   */
  export function matchesExplicitExecutionFailureDiagnostic(
    rawText: string,
  ): boolean {
    const cleaned = stripOverwrittenFilePathsForConflictCheck(rawText);
    if (cleaned.trim().length === 0) {
      return false;
    }
    return (
      /\bunable to unlink\b/i.test(cleaned) ||
      /\bunlink of file\b[^\n]*\bfailed\b/i.test(cleaned) ||
      /\bpermission denied\b/i.test(cleaned) ||
      /\bcould not reset index file\b/i.test(cleaned) ||
      /\bunable to write new index file\b/i.test(cleaned) ||
      /\bunable to create\b[^\n]*\.lock\b/i.test(cleaned) ||
      /\bcannot lock ref\b/i.test(cleaned) ||
      /\bread-only file system\b/i.test(cleaned) ||
      /\bdevice or resource busy\b/i.test(cleaned) ||
      /\bno space left on device\b/i.test(cleaned) ||
      /\binput\/output error\b/i.test(cleaned)
    );
  }

  /** 为需要刷新恢复的双重错误拼接简洁一致的写后重扫失败与恢复提示（避免重复拼接） */
  export function appendNeedsRecoveryHint(
    baseMessage: string,
    recovery: { needsRecovery: boolean; rescanError: string | null },
  ): string {
    if (!recovery.needsRecovery) {
      return baseMessage;
    }
    const trimmed = baseMessage.trim();
    if (/刷新恢复|需要恢复|recovery is required/i.test(trimmed)) {
      return trimmed;
    }
    const suffix =
      recovery.rescanError !== null
        ? `（同时写后状态重扫失败：${recovery.rescanError}，需要刷新恢复仓库状态）`
        : '（同时写后状态重扫失败，需要刷新恢复仓库状态）';
    return trimmed.length > 0 ? `${trimmed}${suffix}` : suffix.slice(1, -1);
  }

  /** 提取供错误详情区展示的底层原始诊断文本（已剥离后端误导性「发生冲突：/进入冲突状态：」中文前缀，并保留外层重扫失败原因） */
  export function formatRawDiagnosticDetailForDisplay(
    error: CommandError,
  ): string | null {
    const details = extractPrimaryCommandErrorDetails(error);
    const baseRaw =
      details.rawGitDiagnosticText.trim().length > 0
        ? stripBackendConflictWrapperPrefix(details.rawGitDiagnosticText)
        : stripBackendConflictWrapperPrefix(details.primaryMessage);
    const withRecovery = appendNeedsRecoveryHint(baseRaw, {
      needsRecovery: details.needsRecovery,
      rescanError: details.rescanError,
    });
    return withRecovery.trim().length > 0 ? withRecovery.trim() : null;
  }

  /**
   * 为已确认的覆盖保护拒绝、写前保护性拒绝或非真实冲突错误生成展示正文：
   * 移除 Rust 包装中误导性的「发生冲突：」「进入冲突状态：」前缀，保留原始 Git 诊断；
   * 若存在顶层 needsRecovery 标记（即使 writeSucceeded: false），完整保留写后重扫失败与刷新恢复提示。
   */
  export function formatProtectiveRejectionDisplayMessage(
    error: CommandError,
  ): string {
    const details = extractPrimaryCommandErrorDetails(error);
    const hasMisleadingPrefix = /(?:进入冲突状态|发生冲突)[：:]/.test(
      details.primaryMessage,
    );

    let baseMessage: string;
    if (hasMisleadingPrefix) {
      if (details.rawGitDiagnosticText.trim().length > 0) {
        baseMessage = stripBackendConflictWrapperPrefix(
          details.rawGitDiagnosticText,
        );
      } else {
        const stripped = stripBackendConflictWrapperPrefix(
          details.primaryMessage,
        );
        if (stripped.length > 0) {
          baseMessage = stripped;
        } else {
          const kind = classifyRepoConflictError(error);
          if (kind === 'dirty_worktree_overwrite') {
            baseMessage =
              '工作区存在会被覆盖的本地改动，操作已安全中止且原有改动已保留。';
          } else if (kind === 'protective_rejection') {
            baseMessage =
              '为保护工作区本地改动或被忽略文件，操作已保守中止且未修改仓库状态。';
          } else {
            baseMessage = '操作被拒绝或未能完成，请核对当前仓库状态后重试。';
          }
        }
      }
    } else if (details.needsRecovery && details.rawGitDiagnosticText.trim().length > 0) {
      baseMessage = stripBackendConflictWrapperPrefix(details.rawGitDiagnosticText);
    } else {
      baseMessage = error.message;
    }

    return appendNeedsRecoveryHint(baseMessage, {
      needsRecovery: details.needsRecovery,
      rescanError: details.rescanError,
    });
  }

  /** 判断原始输出行是否为 Git diffstat 文件变更统计行（如 ` Merge conflict in README.md | 1 +`） */
  function isGitDiffstatSummaryLine(rawLine: string): boolean {
    return /^\s+.+\s+\|\s+(?:\d+(?:\s+[+-]+)?|Bin\s+\d+\s+->\s+\d+\s+bytes)\s*$/i.test(
      rawLine,
    );
  }

  /**
   * 匹配严格的原生 Git 冲突诊断行（逐行锚定标准 Git 诊断上下文，不匹配后端中文包装前缀，
   * 排除 Git diffstat 缩进文件名行及被覆盖保护文件路径列表，避免文件名含 Merge conflict in / Unresolved conflict / unmerged files 误导分类）。
   */
  export function matchesStrictGitConflictDiagnosticText(rawText: string): boolean {
    const cleaned = stripOverwrittenFilePathsForConflictCheck(rawText);
    if (cleaned.trim().length === 0) {
      return false;
    }
    const lines = cleaned.replace(/\r\n/g, '\n').replace(/\r/g, '\n').split('\n');
    for (const rawLine of lines) {
      // 显式排除 Git diffstat 文件统计行（如 Fast-forward Pull 输出 ` Merge conflict in README.md | 1 +`）
      if (isGitDiffstatSummaryLine(rawLine)) {
        continue;
      }
      const hasLeadingIndent = /^[ \t]+/.test(rawLine);
      // 仅剥离后端拼接在首行的 `git <subcommand> <flag>:` 上下文前缀，保留 Git 自身 `error:` / `fatal:` / `hint:` 语义锚点
      const line = rawLine
        .trim()
        .replace(/^(?:git\s+[a-z-]+(?:\s+--?[a-z0-9-]+)*\s*:\s*)+/i, '')
        .trim();
      if (line.length === 0) {
        continue;
      }
      // 带前导缩进的非标准前缀行（如缩进文件列表或 diffstat 路径行）绝不命中裸 `Merge conflict in ...`
      if (
        /^conflict\s*\([^)]+\)\s*:/i.test(line) ||
        (!hasLeadingIndent && /^merge conflict in\s+\S+/i.test(line)) ||
        /^automatic merge failed\b/i.test(line) ||
        /^(?:hint\s*:\s*)?fix conflicts and then (?:commit|run)\b/i.test(line) ||
        /^(?:hint\s*:\s*)?resolve all conflicts manually\b/i.test(line) ||
        /^(?:(?:error|fatal)\s*:\s*)?(?:committing|merging|merge|pulling|reverting|cherry-picking) is not possible because you have unmerged files\b/i.test(
          line,
        ) ||
        /^(?:(?:error|fatal)\s*:\s*)?you need to resolve your current index first\b/i.test(
          line,
        ) ||
        /^(?:(?:error|fatal)\s*:\s*)?exiting because of an unresolved conflict\b/i.test(
          line,
        ) ||
        /^(?:(?:error|fatal|hint)\s*:\s*)?(?:you have|working tree has)\s+unmerged\s+(?:files|paths)\b/i.test(
          line,
        ) ||
        /^(?:(?:error|fatal)\s*:\s*)?could not apply\s+[0-9a-f]{4,64}\b/i.test(
          line,
        ) ||
        /^(?:hint\s*:\s*)?after resolving the conflicts\b/i.test(line) ||
        /^(?:cannot commit (?:due to|while)\s+)?(?:unresolved conflicts(?:\s+remain|\s+exist)?|unmerged (?:files|paths)(?:\s+exist)?)\b/i.test(
          line,
        )
      ) {
        return true;
      }
    }
    return false;
  }

  /** 匹配标准 Git 冲突诊断行（含纯中文冲突陈述兜底，已剥离后端包装前缀与覆盖拒绝文件路径，绝不被「发生冲突：/进入冲突状态：」包装前缀误导） */
  function matchesStandardRealConflictDiagnosticText(rawText: string): boolean {
    if (matchesStrictGitConflictDiagnosticText(rawText)) {
      return true;
    }
    const cleaned = stripOverwrittenFilePathsForConflictCheck(
      stripBackendConflictWrapperPrefix(rawText),
    );
    return /(?:存在|仍存在)未解决冲突/.test(cleaned);
  }

  /**
   * 独立裁决单次 RepoConflict 错误的业务语义（统一处理 R2-P2-02 / R2-P2-04 / R3-P2-02 / R3-P2-07）：
   * 1. 递归解包 Rust 双重错误包装（details.primaryDetails），不丢弃嵌套的 conflictCount: 0 / conflictedPaths: [] 证据；
   * 2. 结构化 local_changes_would_be_overwritten 与写前保护性拒绝优先；
   * 3. 无真实冲突文件证据时，标准覆盖拒绝与写前保护诊断优先于宽泛 reason: "conflict"，排除特殊文件名干扰；
   * 4. 正向结构化冲突计数/路径证据明确指向可恢复冲突；
   * 5. 当后端 details（含 primaryDetails）或权威快照携带明确零冲突证据时，仅在底层 Git 诊断确实命中严格冲突行才判为可恢复冲突；
   * 6. 其余场景按真实冲突 reason 与标准冲突诊断兜底。
   */
  export function classifyRepoConflictError(
    error: CommandError,
    snapshot?: RepoSnapshot | null,
  ): RepoConflictErrorKind {
    if (error.code !== 'RepoConflict') {
      return 'other_failure';
    }

    const details = extractPrimaryCommandErrorDetails(error);
    const {
      reason,
      hasPositiveConflictDetails,
      hasExplicitZeroConflictDetails,
      diagnostic,
      stderr,
      primaryMessage,
      rawGitDiagnosticText,
    } = details;

    if (reason === 'local_changes_would_be_overwritten') {
      return 'dirty_worktree_overwrite';
    }
    if (reason !== null && PROTECTIVE_REJECTION_REASONS.has(reason)) {
      return 'protective_rejection';
    }

    const combined = [primaryMessage, error.message, diagnostic ?? '', stderr ?? '']
      .filter((part) => part.trim().length > 0)
      .join('\n');

    // 无真实冲突文件证据时，标准覆盖拒绝与写前保护诊断优先于宽泛 reason: "conflict"
    if (!hasPositiveConflictDetails) {
      if (
        matchesStandardOverwriteRejectionText(combined) &&
        !matchesStrictGitConflictDiagnosticText(rawGitDiagnosticText)
      ) {
        return 'dirty_worktree_overwrite';
      }
      if (matchesStandardProtectiveRejectionText(combined)) {
        return 'protective_rejection';
      }
    }

    // 明确正向冲突文件证据直接归为可恢复冲突
    if (hasPositiveConflictDetails) {
      return 'recoverable_conflict';
    }

    // 明确属于权限/锁/索引重置等非冲突执行失败，且底层诊断无严格冲突行时，直接归为普通失败
    if (
      matchesExplicitExecutionFailureDiagnostic(rawGitDiagnosticText) &&
      !matchesStrictGitConflictDiagnosticText(rawGitDiagnosticText)
    ) {
      return 'other_failure';
    }

    const snapshotHasExplicitZeroConflicts =
      snapshot !== null &&
      snapshot !== undefined &&
      !isSnapshotWithUnresolvedConflicts(snapshot);

    // 后端（含双重包装 primaryDetails）明确返回零冲突，或权威快照证实零冲突时，
    // 仅在底层 Git 诊断命中严格冲突行时才判为可恢复冲突，防止合并提交被拒或 Hook 文件名报错误导
    if (hasExplicitZeroConflictDetails || snapshotHasExplicitZeroConflicts) {
      if (matchesStrictGitConflictDiagnosticText(rawGitDiagnosticText)) {
        return 'recoverable_conflict';
      }
      return 'other_failure';
    }

    // 具体明确冲突原因码（merge_conflict / rebase_conflict 等；不含宽泛通用 "conflict"）
    if (reason !== null && REAL_CONFLICT_ERROR_REASONS.has(reason)) {
      return 'recoverable_conflict';
    }

    // 缺少有效快照且后端仅给出通用 reason: "conflict" 时，仅检查剥离包装前缀后的底层诊断，不凭包装前缀误判
    if (matchesStandardRealConflictDiagnosticText(rawGitDiagnosticText)) {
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

  /** 检测 Pull 等同步诊断正文是否携带明确 Git 失败或提交被拒特征 */
  function hasExplicitSyncFailureDiagnostic(rawText: string): boolean {
    const trimmed = rawText.trim();
    if (trimmed.length === 0) {
      return false;
    }
    return (
      /\b(?:fatal|error)\s*:/i.test(trimmed) ||
      /\b(?:rejected|aborting|failed|cannot conclude merge)\b/i.test(trimmed) ||
      /被拒绝|执行失败|无法完成/.test(trimmed)
    );
  }

  /**
   * 清洗写后刷新失败提示文案，消除非成功终态下「未能完成整合」与「同步写入已成功」互相矛盾的表述（R4-P2-02）：
   * - 仅在业务终态确认成功（success）时保留原样；
   * - 非成功终态剥离后端固定拼接的「同步写入已成功，但」「写入已成功，但」等前缀，保留真实刷新失败原因。
   */
  export function formatRefreshErrorForSyncOutcome(
    safeRefreshError: string | null,
    businessOutcome: SyncBusinessOutcomeKind,
  ): string | null {
    if (safeRefreshError === null) {
      return null;
    }
    const trimmed = safeRefreshError.trim();
    if (trimmed.length === 0) {
      return null;
    }
    if (businessOutcome === 'success') {
      return trimmed;
    }
    const strippedZh = trimmed
      .replace(/^(?:同步)?写入已成功[，,]\s*(?:但|但是)\s*/u, '')
      .replace(/^Write operation\s+'[^']*'\s+succeeded,\s*but\s+/i, '')
      .replace(/^[^，,。;；]*同步写入已成功[，,。;；\s]*(?:但|但是)?\s*/u, '')
      .trim();
    return strippedZh.length > 0 ? strippedZh : '后续仓库状态刷新失败';
  }

  /** 未实际调度补偿刷新时的明确跳过原因（P2-03） */
  export type CompensatingRefreshSkipReason =
    | 'head_changed'
    | 'session_changed'
    | 'stale_snapshot';

  /** 格式化未调度补偿刷新时的跳过原因文案（P2-03） */
  export function formatCompensatingRefreshSkipClause(
    reason: CompensatingRefreshSkipReason | null | undefined,
  ): string {
    switch (reason) {
      case 'head_changed':
        return '因当前分支或 HEAD 已变更，已跳过补偿刷新';
      case 'session_changed':
        return '因仓库会话或选择代次已变更，已跳过补偿刷新';
      case 'stale_snapshot':
        return '因响应快照已过期，已跳过补偿刷新';
      default:
        return '未触发补偿刷新';
    }
  }

  function buildSyncRefreshSuffix(
    hasRefreshFailure: boolean,
    safeRefreshError: string | null,
    businessOutcome: SyncBusinessOutcomeKind,
    compensatingRefreshScheduled: boolean,
    compensatingRefreshSkipReason?: CompensatingRefreshSkipReason | null,
  ): {
    suffix: string;
    displayError: string | null;
    activityRefreshClause: string;
  } {
    if (!hasRefreshFailure) {
      return { suffix: '', displayError: null, activityRefreshClause: '' };
    }
    const displayError = formatRefreshErrorForSyncOutcome(
      safeRefreshError,
      businessOutcome,
    );
    if (!compensatingRefreshScheduled) {
      const skipClause = formatCompensatingRefreshSkipClause(
        compensatingRefreshSkipReason,
      );
      const suffix =
        displayError !== null
          ? `（同时写后状态刷新失败：${displayError}；${skipClause}。）`
          : `（同时写后状态刷新失败；${skipClause}。）`;
      return {
        suffix,
        displayError,
        activityRefreshClause: `且写后状态刷新失败；${skipClause}`,
      };
    }
    const suffix =
      displayError !== null
        ? `（同时写后状态刷新失败：${displayError}，正在尝试补偿刷新。）`
        : '（同时写后状态刷新失败，正在尝试补偿刷新。）';
    return {
      suffix,
      displayError,
      activityRefreshClause: '且写后状态刷新失败，已触发补偿刷新',
    };
  }

  export function classifySyncOperationOutcome(params: {
    kind: SyncOperationKind;
    title: string;
    response: SyncOperationResponse;
    safeRefreshError: string | null;
    /** 仅当控制器实际调度补偿刷新时才为 true；未调度时如实记录跳过原因，绝不声称已触发补偿（P2-03） */
    compensatingRefreshScheduled?: boolean;
    /** 未调度补偿刷新时的明确原因（P2-03） */
    compensatingRefreshSkipReason?: CompensatingRefreshSkipReason | null;
  }): SyncOutcomeResolution {
    const {
      kind,
      title,
      response,
      safeRefreshError,
      compensatingRefreshScheduled = true,
      compensatingRefreshSkipReason = null,
    } = params;
    const hasRefreshFailure = response.refreshFailed === true;

    if (response.rejectedNonFastForward) {
      const {
        suffix: refreshSuffix,
        displayError,
        activityRefreshClause,
      } = buildSyncRefreshSuffix(
        hasRefreshFailure,
        safeRefreshError,
        'rejected_non_fast_forward',
        compensatingRefreshScheduled,
        compensatingRefreshSkipReason,
      );
      const baseNotice =
        '推送被远端拒绝（非快进，远端包含本地尚未同步的新提交）。已按安全策略中止且绝不自动强推，请先执行 Pull 整合后再推送。';
      const noticeText = `${baseNotice}${refreshSuffix}`;
      return {
        businessOutcome: 'rejected_non_fast_forward',
        hasRefreshFailure,
        safeRefreshErrorDisplay: displayError,
        shouldSwitchToWorkingCopy: false,
        noticeText,
        notice: {
          level: 'error',
          category: 'rejected',
          title: null,
          message: noticeText,
          nextStep: null,
        },
        activityMessage: hasRefreshFailure
          ? `${title} 被远端非快进拒绝（${activityRefreshClause}）`
          : `${title} 被远端非快进拒绝`,
        markActivityAsFailed: true,
      };
    }

    const snapshotHasRealConflicts = isSnapshotWithUnresolvedConflicts(
      response.snapshot,
    );
    const snapshotHasActiveOp = isSnapshotWithActiveOperation(response.snapshot);
    const diagText = response.diagnosticOutput ?? '';
    const diagHasRealConflict = matchesStrictGitConflictDiagnosticText(diagText);
    const diagHasExplicitFailure = hasExplicitSyncFailureDiagnostic(diagText);

    // R4-P2-01：后端已通过退出码与写后快照双重确认成功（hasConflicts: false、无刷新失败、快照干净且无进行中操作）时，
    // 优先采用结构化证据，严禁被普通 Git diffstat 输出中的文件名（如 ` Merge conflict in README.md | 1 +`）翻判为冲突。
    const confirmedCleanSuccess =
      response.hasConflicts !== true &&
      !hasRefreshFailure &&
      !snapshotHasRealConflicts &&
      !snapshotHasActiveOp;

    // R3-P2-03：区分「仓库状态快照可信/已有明确非冲突失败诊断」与「仅引用刷新失败（refreshFailed）」：
    // - 当快照已真实反映写后进行中零冲突态（如 Merging 且 conflictCount === 0）或诊断明确指向非冲突失败时，
    //   绝不因仅引用树刷新失败（refreshFailed: true）把零冲突结果翻判为 conflict；
    // - 仅在既无有效进行中快照又无明确非冲突失败诊断、且写后刷新失败伴随 hasConflicts 时，保守保留待补扫状态。
    const hasTrustworthyZeroConflictEvidence =
      !snapshotHasRealConflicts &&
      !diagHasRealConflict &&
      (snapshotHasActiveOp || diagHasExplicitFailure);

    const causedConflict = confirmedCleanSuccess
      ? false
      : kind === 'pull'
        ? snapshotHasRealConflicts ||
          ((response.hasConflicts === true || snapshotHasActiveOp) &&
            diagHasRealConflict)
        : response.hasConflicts === true &&
          (snapshotHasRealConflicts || diagHasRealConflict);

    if (causedConflict) {
      const {
        suffix: refreshSuffix,
        displayError,
        activityRefreshClause,
      } = buildSyncRefreshSuffix(
        hasRefreshFailure,
        safeRefreshError,
        'conflict',
        compensatingRefreshScheduled,
        compensatingRefreshSkipReason,
      );
      const conflictCount = Math.max(
        response.snapshot.conflictCount,
        response.snapshot.conflictedPaths.length,
      );
      const baseNotice =
        conflictCount > 0
          ? `${title} 检测到 ${conflictCount} 处冲突，已切回 Working Copy 并交由状态横幅接管，请解决冲突后继续或中止操作。`
          : `${title} 检测到合并/变基冲突，已切回 Working Copy 并交由状态横幅接管，请核对并解决冲突后继续或中止操作。`;
      const noticeText = `${baseNotice}${refreshSuffix}`;
      return {
        businessOutcome: 'conflict',
        hasRefreshFailure,
        safeRefreshErrorDisplay: displayError,
        shouldSwitchToWorkingCopy: true,
        noticeText,
        notice: {
          level: 'warning',
          category: 'conflict',
          title: null,
          message: noticeText,
          nextStep: null,
          errorCode: 'RepoConflict',
        },
        activityMessage: hasRefreshFailure
          ? `${title} 触发合并/变基冲突（${activityRefreshClause}）`
          : `${title} 触发合并/变基冲突，已交由状态横幅接管`,
        markActivityAsFailed: true,
      };
    }

    // R2-P2-02 & R3-P2-01 & R3-P2-03：Pull 返回零冲突但仓库仍停留在进行中状态（如合并提交被拒停在零冲突 Merging，或无冲突待继续）：
    // 绝不误判为未解决冲突，且无论 refreshFailed 为真或假均按失败证据一致区分 failed 与 operation_pending，并透传结构化通知类别
    if (kind === 'pull' && snapshotHasActiveOp) {
      const opKind = response.snapshot.operationKind;
      if (response.hasConflicts === true || diagHasExplicitFailure) {
        const {
          suffix: refreshSuffix,
          displayError,
          activityRefreshClause,
        } = buildSyncRefreshSuffix(
          hasRefreshFailure,
          safeRefreshError,
          'failed',
          compensatingRefreshScheduled,
          compensatingRefreshSkipReason,
        );
        const baseNotice = `${title} 未能完成整合（当前处于 ${opKind} 状态且无未解决冲突文件），请前往 Working Copy 核对诊断信息后继续或中止操作。`;
        const noticeText = `${baseNotice}${refreshSuffix}`;
        return {
          businessOutcome: 'failed',
          hasRefreshFailure,
          safeRefreshErrorDisplay: displayError,
          shouldSwitchToWorkingCopy: true,
          noticeText,
          notice: {
            level: 'error',
            category: 'error',
            title: null,
            message: noticeText,
            nextStep: null,
          },
          activityMessage: hasRefreshFailure
            ? `${title} 未能完成整合（${opKind} 零冲突，${activityRefreshClause}）`
            : `${title} 未能完成整合（${opKind} 零冲突，请核对诊断后继续或中止）`,
          markActivityAsFailed: true,
        };
      }
      const {
        suffix: refreshSuffix,
        displayError,
        activityRefreshClause,
      } = buildSyncRefreshSuffix(
        hasRefreshFailure,
        safeRefreshError,
        'operation_pending',
        compensatingRefreshScheduled,
        compensatingRefreshSkipReason,
      );
      const baseNotice = `${title} 已进入 ${opKind} 状态（当前无未解决冲突文件），已切回 Working Copy 等待继续或中止操作。`;
      const noticeText = `${baseNotice}${refreshSuffix}`;
      return {
        businessOutcome: 'operation_pending',
        hasRefreshFailure,
        safeRefreshErrorDisplay: displayError,
        shouldSwitchToWorkingCopy: true,
        noticeText,
        notice: {
          level: 'warning',
          category: 'partial',
          title: null,
          message: noticeText,
          nextStep: null,
        },
        activityMessage: hasRefreshFailure
          ? `${title} 进入 ${opKind} 待继续状态（${activityRefreshClause}）`
          : `${title} 进入 ${opKind} 待继续状态`,
        markActivityAsFailed: false,
      };
    }

    // R3-P2-03 & R4-P2-02：缺少有效写后快照且无明确非冲突失败诊断时（refreshFailed && hasConflicts），
    // 整合命令本身已未成功且写后状态未知：保守保留待补扫提示，且绝不标记为成功（markActivityAsFailed: true），
    // 并交由 sync-operations 在终态前等待补偿重扫结果再决定升级为冲突或按失败收尾。
    if (
      hasRefreshFailure &&
      response.hasConflicts === true &&
      !hasTrustworthyZeroConflictEvidence
    ) {
      const { suffix: refreshSuffix, displayError } = buildSyncRefreshSuffix(
        true,
        safeRefreshError,
        'operation_pending',
        compensatingRefreshScheduled,
        compensatingRefreshSkipReason,
      );
      const skipClause = formatCompensatingRefreshSkipClause(
        compensatingRefreshSkipReason,
      );
      const baseNotice = compensatingRefreshScheduled
        ? `${title} 整合未完成且写后状态刷新失败，尚待补偿扫描以确认仓库操作状态。`
        : `${title} 整合未完成且写后状态刷新失败（${skipClause}）。`;
      const noticeText = `${baseNotice}${refreshSuffix}`;
      return {
        businessOutcome: 'operation_pending',
        hasRefreshFailure: true,
        needsPostWriteRescanConfirmation: true,
        safeRefreshErrorDisplay: displayError,
        shouldSwitchToWorkingCopy: true,
        noticeText,
        notice: {
          level: 'warning',
          category: 'partial',
          title: null,
          message: noticeText,
          nextStep: null,
        },
        activityMessage: compensatingRefreshScheduled
          ? `${title} 整合未完成且写后状态刷新失败（待补偿扫描确认操作状态）`
          : `${title} 整合未完成且写后状态刷新失败（${skipClause}）`,
        markActivityAsFailed: true,
      };
    }

    // Pull 零冲突且非进行中状态，但后端带有明确失败诊断或误设 hasConflicts 时，记为失败而不冒充成功或冲突
    if (
      kind === 'pull' &&
      response.hasConflicts === true &&
      !snapshotHasRealConflicts
    ) {
      const {
        suffix: refreshSuffix,
        displayError,
        activityRefreshClause,
      } = buildSyncRefreshSuffix(
        hasRefreshFailure,
        safeRefreshError,
        'failed',
        compensatingRefreshScheduled,
        compensatingRefreshSkipReason,
      );
      const baseNotice = `${title} 未能完成（当前无未解决冲突文件），请核对详细诊断输出后重试。`;
      const noticeText = `${baseNotice}${refreshSuffix}`;
      return {
        businessOutcome: 'failed',
        hasRefreshFailure,
        safeRefreshErrorDisplay: displayError,
        shouldSwitchToWorkingCopy: false,
        noticeText,
        notice: {
          level: 'error',
          category: 'error',
          title: null,
          message: noticeText,
          nextStep: null,
        },
        activityMessage: hasRefreshFailure
          ? `${title} 未能完成（无未解决冲突文件，${activityRefreshClause}）`
          : `${title} 未能完成（无未解决冲突文件）`,
        markActivityAsFailed: true,
      };
    }

    if (hasRefreshFailure) {
      if (!compensatingRefreshScheduled) {
        const skipClause = formatCompensatingRefreshSkipClause(
          compensatingRefreshSkipReason,
        );
        const refreshNotice =
          safeRefreshError !== null
            ? `${title} 写入已成功，但状态刷新失败（${safeRefreshError}）；${skipClause}。`
            : `${title} 写入已成功，但状态刷新失败；${skipClause}。`;
        return {
          businessOutcome: 'success',
          hasRefreshFailure: true,
          safeRefreshErrorDisplay: safeRefreshError,
          shouldSwitchToWorkingCopy: false,
          noticeText: refreshNotice,
          notice: {
            level: 'warning',
            category: 'partial',
            title: null,
            message: refreshNotice,
            nextStep: null,
          },
          activityMessage: `${title} 已写入成功（写后刷新失败；${skipClause}）`,
          markActivityAsFailed: false,
        };
      }
      const refreshNotice =
        safeRefreshError !== null
          ? `${title} 写入已成功，但状态刷新失败（${safeRefreshError}），正在尝试补偿刷新。`
          : `${title} 写入已成功，但状态刷新失败，正在尝试补偿刷新。`;
      return {
        businessOutcome: 'success',
        hasRefreshFailure: true,
        safeRefreshErrorDisplay: safeRefreshError,
        shouldSwitchToWorkingCopy: false,
        noticeText: refreshNotice,
        notice: {
          level: 'warning',
          category: 'partial',
          title: null,
          message: refreshNotice,
          nextStep: null,
        },
        activityMessage: `${title} 已写入成功（写后刷新失败，已触发补偿刷新）`,
        markActivityAsFailed: false,
      };
    }

    const successNotice = `${title} 完成 (state v${response.snapshot.stateVersion})。`;
    return {
      businessOutcome: 'success',
      hasRefreshFailure: false,
      safeRefreshErrorDisplay: null,
      shouldSwitchToWorkingCopy: false,
      noticeText: successNotice,
      notice: {
        level: 'success',
        category: 'success',
        title: null,
        message: successNotice,
        nextStep: null,
      },
      activityMessage: `${title} 完成 (state v${response.snapshot.stateVersion})`,
      markActivityAsFailed: false,
    };
  }
