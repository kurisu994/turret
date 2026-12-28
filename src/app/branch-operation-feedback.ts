// 分支操作与冲突恢复结果反馈分类纯逻辑：
// 严格区分 success / warning（取消、未变更或进入冲突恢复）/ error（拒绝或失败），绝不将拒绝、错误或取消冒充为成功，并提供可执行下一步指引。
import type {
  CommandError,
  CommandErrorCode,
  RefTreeSnapshot,
  RepoOperationExitActionKind,
  RepoOperationKind,
  RepoSnapshot,
} from '$lib/ipc';
import {
  isBranchTargetOidChangedError,
  normalizeOptionalCommitOid,
} from './branch-input';
import {
  appendNeedsRecoveryHint,
  classifyRepoConflictError,
  extractPrimaryCommandErrorDetails,
  extractRecoveryDetailsFromError,
  formatProtectiveRejectionDisplayMessage,
  isSnapshotWithActiveOperation,
  isSnapshotWithUnresolvedConflicts,
  matchesExplicitExecutionFailureDiagnostic,
  matchesStrictGitConflictDiagnosticText,
} from './sync-outcome';

/** 主壳通知与操作反馈的语义级别 */
export type ShellNoticeLevel = 'info' | 'success' | 'warning' | 'error';

/** 操作结果的细粒度业务分类 */
export type BranchOutcomeCategory =
  | 'success'
  | 'already_up_to_date'
  | 'conflict'
  | 'cancelled'
  | 'rejected'
  | 'partial'
  | 'error';

/** 可产生反馈的分支及恢复操作类型 */
export type BranchFeedbackOperation =
  | 'create'
  | 'checkout'
  | 'rename'
  | 'delete'
  | 'merge'
  | 'rebase'
  | 'operation_exit';

/** 主壳通知来源归属元信息（用于精准清理同仓/同会话的旧同步通知，绝不误清其他业务通知） */
export interface ShellNoticeOrigin {
  domain: 'sync';
  repoId: string;
  selectionGeneration: number;
  operationKind: 'fetch' | 'pull' | 'push';
  operationId: string;
}

/** 结构化主壳通知载荷 */
export interface ShellNoticePayload {
  /** 可选单调递增唯一标识，用于直接传递结构化通知而免于依赖文本反查（P2-10） */
  id?: number;
  level: ShellNoticeLevel;
  title: string | null;
  message: string;
  nextStep: string | null;
  category?: BranchOutcomeCategory;
  errorCode?: CommandErrorCode | null;
  /** 可选来源归属元信息（仅需要按会话定向覆盖/清理的通知附加） */
  origin?: ShellNoticeOrigin | null;
}

/** ShellNotices 对外兼容入参（同时兼容既有 string | null 与结构化通知对象） */
export type ShellNoticeInput = string | ShellNoticePayload | null;

/** Merge 真实结果判定类型 */
export type MergeResultKind =
  | 'fast_forward'
  | 'merge_commit'
  | 'already_up_to_date'
  | 'conflict'
  | 'pending_continue'
  | 'completed';

/** 格式化结构化通知为可读纯文本（供兼容只接收 string 的测试/回调使用） */
export function formatShellNoticePlainText(payload: ShellNoticePayload): string {
  const parts: string[] = [];
  if (payload.title && !payload.message.startsWith(payload.title)) {
    parts.push(`${payload.title}：${payload.message}`);
  } else {
    parts.push(payload.message);
  }
  if (payload.nextStep) {
    parts.push(`下一步：${payload.nextStep}`);
  }
  return parts.join(' ');
}

/** 构造操作被用户或后端取消后的警告反馈（绝不冒充成功） */
export function buildBranchCancelledNotice(params: {
  actionLabel: string;
  stateVersion?: number | null;
}): ShellNoticePayload {
  const versionSuffix =
    typeof params.stateVersion === 'number'
      ? `（当前仓库 state v${params.stateVersion}）`
      : '';
  return {
    level: 'warning',
    category: 'cancelled',
    title: '操作已取消',
    message: `${params.actionLabel}已取消，已重扫并回读仓库真实状态${versionSuffix}。`,
    nextStep: '未冒充操作成功；如需继续，请核对当前分支与工作区状态后重新发起。',
    errorCode: 'Cancelled',
  };
}

/** 分支操作错误与已结合权威快照算出的结构化反馈弱引用关联表（避免弹窗脱离快照二次误判，绝不改动冻结 CommandError 契约） */
const branchCommandErrorFeedbackRegistry = new WeakMap<
  CommandError,
  ShellNoticePayload
>();

/** 将结合权威快照得出的结构化错误反馈关联至指定命令错误实例，供分支对话框与主壳保持一致分类与清洗后正文（R3-P2-07） */
export function tagBranchCommandErrorFeedback(
  error: CommandError,
  feedback: ShellNoticePayload,
): void {
  branchCommandErrorFeedbackRegistry.set(error, feedback);
}

/** 读取命令错误实例已绑定的结构化分支操作反馈（未绑定时返回 null） */
export function readBranchCommandErrorFeedback(
  error: unknown,
): ShellNoticePayload | null {
  if (error === null || typeof error !== 'object') {
    return null;
  }
  return branchCommandErrorFeedbackRegistry.get(error as CommandError) ?? null;
}

/** 在错误脱敏克隆时透传已绑定的结构化分支反馈，避免 redactCommandError 后丢失权威快照分类结果 */
export function inheritBranchCommandErrorFeedback(
  source: unknown,
  target: CommandError,
): void {
  const feedback = readBranchCommandErrorFeedback(source);
  if (feedback !== null) {
    branchCommandErrorFeedbackRegistry.set(target, feedback);
  }
}

/** 若双重错误携带顶层 needsRecovery 标记（即使 writeSucceeded: false），在通知正文与下一步指引中统一保留刷新恢复提示（R4-P2-03） */
function enhanceBranchNoticeWithRecoveryRequirement(
  payload: ShellNoticePayload,
  error: CommandError,
): ShellNoticePayload {
  const recovery = extractRecoveryDetailsFromError(error);
  if (!recovery.needsRecovery || payload.category === 'cancelled') {
    return payload;
  }
  const message = appendNeedsRecoveryHint(payload.message, recovery);
  const existingNextStep = payload.nextStep?.trim() ?? '';
  const recoveryStep =
    '写后状态重扫失败，请先点击顶部恢复横幅中的「刷新恢复」同步最新仓库状态。';
  const nextStep = /刷新恢复/.test(existingNextStep)
    ? existingNextStep
    : existingNextStep.length > 0
      ? `${recoveryStep} ${existingNextStep}`
      : recoveryStep;
  return {
    ...payload,
    message,
    nextStep,
  };
}

/** 分类分支或恢复操作遇到的命令错误/拒绝，并生成具体原因与可执行下一步指引（支持结合权威快照统一判定零冲突被拒） */
export function classifyBranchCommandError(
  operation: BranchFeedbackOperation,
  error: CommandError,
  actionLabel?: string,
  snapshot?: RepoSnapshot | null,
): ShellNoticePayload {
  const basePayload = classifyBaseBranchCommandError(
    operation,
    error,
    actionLabel,
    snapshot,
  );
  return enhanceBranchNoticeWithRecoveryRequirement(basePayload, error);
}

/** 分支或恢复命令错误的基础分类纯逻辑（外层统一叠加 needsRecovery 恢复提示） */
function classifyBaseBranchCommandError(
  operation: BranchFeedbackOperation,
  error: CommandError,
  actionLabel?: string,
  snapshot?: RepoSnapshot | null,
): ShellNoticePayload {
  const prefix = actionLabel ? `${actionLabel}：` : '';
  const msg = error.message || '';
  const lowerMsg = msg.toLowerCase();
  const primaryDetails = extractPrimaryCommandErrorDetails(error);
  const recovery = extractRecoveryDetailsFromError(error);

  if (error.code === 'Cancelled') {
    return buildBranchCancelledNotice({
      actionLabel: actionLabel ?? '当前操作',
      stateVersion: error.latestStateVersion ?? null,
    });
  }

  // 1. 删除分支锁定目标 OID 已漂移
  if (isBranchTargetOidChangedError(error)) {
    return {
      level: 'error',
      category: 'rejected',
      title: '删除已中止（目标提交已变化）',
      message: `${prefix}${msg}`,
      nextStep: '分支指向已在确认后更新并已自动刷新状态，请核对最新提交后重新打开对话框确认删除。',
      errorCode: error.code,
    };
  }

  // 1b. Continue / Skip 等操作出口遇到权限不足、无法删除文件或索引重置失败等明确执行失败（R4-P2-04）：
  // 即使仓库快照仍保留原有冲突，也不得误报为冲突待解决或已推进到后续冲突
  if (
    operation === 'operation_exit' &&
    matchesExplicitExecutionFailureDiagnostic(primaryDetails.rawGitDiagnosticText) &&
    !matchesStrictGitConflictDiagnosticText(primaryDetails.rawGitDiagnosticText)
  ) {
    const cleanMsg = formatProtectiveRejectionDisplayMessage(error);
    return {
      level: 'error',
      category: 'error',
      title: '操作执行失败（原冲突状态已保留）',
      message: `${prefix}${cleanMsg}`,
      nextStep:
        '操作本身执行失败，未推进到后续步骤，原有未解决冲突状态已保留；请检查文件权限、进程占用或详细诊断后重试。',
      errorCode: error.code,
    };
  }

  // 2. 脏工作区覆盖保护与写前保守保护性拒绝（优先按结构化与标准拒绝诊断识别，不被文件名误导）
  const repoConflictKind =
    error.code === 'RepoConflict'
      ? classifyRepoConflictError(error, snapshot)
      : null;

  if (
    repoConflictKind === 'dirty_worktree_overwrite' ||
    /your local changes to the following files would be overwritten|the following untracked working tree files would be overwritten|please commit your changes or stash them|uncommitted changes|会被覆盖|未提交改动/.test(
      lowerMsg,
    )
  ) {
    return {
      level: 'error',
      category: 'rejected',
      title: '工作区改动保护（操作被拒绝）',
      message: `${prefix}工作区存在会被覆盖的未提交改动，操作已安全中止且原有改动已完整保留。`,
      nextStep:
        '前往 Working Copy 查看未提交改动，请先提交相关改动，或将改动安全保存到其他位置后重试。',
      errorCode: error.code,
    };
  }

  if (repoConflictKind === 'protective_rejection') {
    const cleanMsg = formatProtectiveRejectionDisplayMessage(error);
    return {
      level: 'error',
      category: 'rejected',
      title: '写前安全保护（操作已中止）',
      message: `${prefix}${cleanMsg}`,
      nextStep:
        '为保护工作区本地改动或被忽略文件，操作已保守中止且未修改仓库状态；请核对详细信息并妥善处理相关文件后重试。',
      errorCode: error.code,
    };
  }

  // 3. 普通删除未合并分支被 Git 安全拒绝
  if (
    operation === 'delete' &&
    /not fully merged|not merged|未完全合并|未合并|branch -d/.test(lowerMsg)
  ) {
    return {
      level: 'error',
      category: 'rejected',
      title: '普通删除被安全拒绝（分支尚未合并）',
      message: `${prefix}${msg}`,
      nextStep: '该分支包含尚未合并的提交；请先核对分支提交历史，确认不再需要后勾选「强制删除（-D）」再确认。',
      errorCode: error.code,
    };
  }

  // 4. 分支被其他 worktree 占用
  if (/used by worktree|checked out at|工作区占用/.test(lowerMsg)) {
    return {
      level: 'error',
      category: 'rejected',
      title: '分支正被其他工作区占用（已拒绝）',
      message: `${prefix}${msg}`,
      nextStep: '请先在对应 linked worktree 切换至其他分支或清理该工作区，再执行删除或检出。',
      errorCode: error.code,
    };
  }

  // 5. 同名分支已存在
  if (
    (operation === 'create' || operation === 'rename') &&
    /already exists|已存在/.test(lowerMsg)
  ) {
    return {
      level: 'error',
      category: 'rejected',
      title: '同名分支已存在（已拒绝）',
      message: `${prefix}${msg}`,
      nextStep: '请更换尚未使用的本地分支名称，或直接检出/重命名已有分支。',
      errorCode: error.code,
    };
  }

  // 6. 非快进被拒绝（--ff-only / 拒推）
  if (
    /not possible to fast-forward|non-fast-forward|ff-only|无法快进|非快进/.test(
      lowerMsg,
    )
  ) {
    return {
      level: 'error',
      category: 'rejected',
      title: '非快进操作被拒绝',
      message: `${prefix}${msg}`,
      nextStep:
        operation === 'merge'
          ? '当前分支与目标存在分叉，无法仅快进；如需保留合并节点请勾选「强制创建合并提交（--no-ff）」或改用 Rebase。'
          : '请先 Pull 整合远端提交后再重试，客户端绝不会自动强推。',
      errorCode: error.code,
    };
  }

  // 7. 冲突（RepoConflict：仅明确属于真实可恢复冲突时才提示未解决冲突，避免普通失败或保护拒绝误导）
  if (error.code === 'RepoConflict') {
    if (repoConflictKind === 'recoverable_conflict') {
      return {
        level: 'error',
        category: 'conflict',
        title: '存在未解决冲突（无法直接完成）',
        message: `${prefix}${msg}`,
        nextStep: '请前往 Working Copy 状态横幅打开冲突文件解决冲突标记并暂存，随后点击 Continue 或随时 Abort 中止。',
        errorCode: error.code,
      };
    }
    const cleanMsg = formatProtectiveRejectionDisplayMessage(error);
    return {
      level: 'error',
      category: 'rejected',
      title: '操作被拒绝（仓库状态受限）',
      message: `${prefix}${cleanMsg}`,
      nextStep: '请核对详细错误信息与当前仓库状态后再重试。',
      errorCode: error.code,
    };
  }

  // 8. 外部锁文件
  if (error.code === 'ExternalLock') {
    return {
      level: 'error',
      category: 'error',
      title: '检测到外部 Git 锁文件',
      message: `${prefix}${msg}`,
      nextStep: '检测到外部进程持有 index.lock（客户端绝不强行删除外部锁），请等待外部 Git 进程结束后重试。',
      errorCode: error.code,
    };
  }

  // 9. 状态过期
  if (error.code === 'StaleState') {
    return {
      level: 'error',
      category: 'rejected',
      title: '仓库状态已变化（已拒绝）',
      message: `${prefix}${msg}`,
      nextStep: '仓库在外部已更新，已触发重新扫描；请核对最新分支和工作区状态后再执行。',
      errorCode: error.code,
    };
  }

  // 10. Hook 拒绝
  if (error.code === 'HookFailed') {
    const displayMsg = recovery.needsRecovery
      ? formatProtectiveRejectionDisplayMessage(error)
      : msg;
    return {
      level: 'error',
      category: 'rejected',
      title: 'Git Hook 拒绝了本次操作',
      message: `${prefix}${displayMsg}`,
      nextStep: '请查看 Hook 输出并修复校验问题后重试。',
      errorCode: error.code,
    };
  }

  // 11. 认证失败
  if (error.code === 'AuthFailed') {
    return {
      level: 'error',
      category: 'error',
      title: '身份认证失败',
      message: `${prefix}${msg}`,
      nextStep: '请检查 SSH Agent、系统凭据或远端权限后重试。',
      errorCode: error.code,
    };
  }

  // 12. 参数或前置条件拒绝
  if (error.code === 'InvalidInput') {
    return {
      level: 'error',
      category: 'rejected',
      title: '操作条件不满足（已拒绝）',
      message: `${prefix}${msg}`,
      nextStep: '请核对分支名、目标引用及当前仓库状态后重试。',
      errorCode: error.code,
    };
  }

  // 兜底：GitCliFailed / IoError / Internal / SerializationError / NotImplemented
  const fallbackMsg = recovery.needsRecovery
    ? formatProtectiveRejectionDisplayMessage(error)
    : msg;
  return {
    level: 'error',
    category: 'error',
    title: '操作执行失败',
    message: `${prefix}[${error.code}] ${fallbackMsg}`,
    nextStep: '请核对详细错误信息与活动抽屉输出，排除问题后再重试。',
    errorCode: error.code,
  };
}

/**
 * 从写后返回的最新引用树中按目标引用解析最新提交 OID（P2-3）：
 * - 优先精确匹配完整引用名 `fullName`（覆盖本地分支、远端分支与标签）；
 * - 兼容短名或带命名空间前缀按对应分组短名查找；
 * - 未命中时回退到打开弹窗时记录的 `fallbackOid`，避免源分支外部推进导致快进被误判为合并提交。
 */
export function resolveLatestRefTargetOid(
  refs: RefTreeSnapshot | null | undefined,
  refArg: string | null | undefined,
  fallbackOid: string | null = null,
): string | null {
  const trimmed = refArg?.trim() ?? '';
  if (refs && trimmed.length > 0) {
    const allEntries = [
      ...refs.localBranches,
      ...refs.remoteBranches,
      ...refs.tags,
    ];
    const exact = allEntries.find((entry) => entry.fullName === trimmed);
    if (exact) {
      const normalized = normalizeOptionalCommitOid(exact.targetOid);
      if (normalized !== null) {
        return normalized;
      }
    }

    const findByShortName = (
      entries: readonly { shortName: string; targetOid: string }[],
      shortName: string,
    ): string | null => {
      const hit = entries.find((entry) => entry.shortName === shortName);
      return hit ? normalizeOptionalCommitOid(hit.targetOid) : null;
    };

    if (trimmed.startsWith('refs/heads/')) {
      const resolved = findByShortName(
        refs.localBranches,
        trimmed.slice('refs/heads/'.length),
      );
      if (resolved !== null) {
        return resolved;
      }
    } else if (trimmed.startsWith('refs/remotes/')) {
      const resolved = findByShortName(
        refs.remoteBranches,
        trimmed.slice('refs/remotes/'.length),
      );
      if (resolved !== null) {
        return resolved;
      }
    } else if (trimmed.startsWith('refs/tags/')) {
      const resolved = findByShortName(
        refs.tags,
        trimmed.slice('refs/tags/'.length),
      );
      if (resolved !== null) {
        return resolved;
      }
    } else {
      const resolved =
        findByShortName(refs.localBranches, trimmed) ??
        findByShortName(refs.remoteBranches, trimmed) ??
        findByShortName(refs.tags, trimmed);
      if (resolved !== null) {
        return resolved;
      }
    }
  }
  return normalizeOptionalCommitOid(fallbackOid) ?? fallbackOid ?? null;
}

/** 精确判定 Merge 执行完成后的真实结果类型（快进完成 / 合并提交完成 / 已是最新 / 存在冲突） */
export function classifyMergeOutcome(params: {
  sourceDisplayRef: string;
  targetHeadLabel: string;
  beforeHeadOid: string | null;
  sourceTargetOid: string | null;
  noFastForward: boolean;
  afterSnapshot: RepoSnapshot;
}): {
  resultKind: MergeResultKind;
  notice: ShellNoticePayload;
  activityMessage: string;
} {
  const {
    sourceDisplayRef,
    targetHeadLabel,
    beforeHeadOid,
    sourceTargetOid,
    noFastForward,
    afterSnapshot,
  } = params;
  const v = afterSnapshot.stateVersion;

  if (isSnapshotWithUnresolvedConflicts(afterSnapshot)) {
    const count = Math.max(
      afterSnapshot.conflictCount,
      afterSnapshot.conflictedPaths.length,
    );
    const msg =
      count > 0
        ? `合并 ${sourceDisplayRef} 到 ${targetHeadLabel} 存在 ${count} 处冲突，已进入合并恢复流程并切回 Working Copy。`
        : `合并 ${sourceDisplayRef} 到 ${targetHeadLabel} 存在冲突，已进入合并恢复流程并切回 Working Copy。`;
    return {
      resultKind: 'conflict',
      notice: {
        level: 'warning',
        category: 'conflict',
        title: '合并存在冲突，已进入恢复流程',
        message: msg,
        nextStep:
          '请在状态横幅中点击「用外部编辑器打开」解决冲突并在工作区暂存，全部暂存后点击 Continue，或随时点击 Abort 安全中止。',
        errorCode: 'RepoConflict',
      },
      activityMessage: msg,
    };
  }

  if (isSnapshotWithActiveOperation(afterSnapshot)) {
    const msg = `合并 ${sourceDisplayRef} 到 ${targetHeadLabel} 已进入合并待继续状态（当前无未解决冲突文件），请前往 Working Copy 继续或中止。`;
    return {
      resultKind: 'pending_continue',
      notice: {
        level: 'warning',
        category: 'partial',
        title: '合并尚未最终提交（待继续）',
        message: msg,
        nextStep:
          '当前工作区无未解决冲突文件，请前往 Working Copy 核对状态后点击 Continue 完成合并或点击 Abort 中止。',
      },
      activityMessage: msg,
    };
  }

  const prevOid = normalizeOptionalCommitOid(beforeHeadOid);
  const srcOid = normalizeOptionalCommitOid(sourceTargetOid);
  const nextOid = normalizeOptionalCommitOid(afterSnapshot.headOid);
  const shortNext = nextOid ? nextOid.slice(0, 7) : null;

  if (prevOid !== null && nextOid !== null && prevOid === nextOid) {
    const msg = `${targetHeadLabel} 已包含 ${sourceDisplayRef} 的全部提交，已是最新，未产生新的提交变更 (state v${v})。`;
    return {
      resultKind: 'already_up_to_date',
      notice: {
        level: 'warning',
        category: 'already_up_to_date',
        title: '合并结果：已是最新',
        message: msg,
        nextStep: '无需额外操作；如需查看分支历史可切换至 History 视图核对。',
      },
      activityMessage: `合并分支 ${sourceDisplayRef}：已是最新 (state v${v})`,
    };
  }

  if (
    !noFastForward &&
    srcOid !== null &&
    nextOid !== null &&
    nextOid === srcOid &&
    prevOid !== nextOid
  ) {
    const msg = `已将 ${sourceDisplayRef} 快进合并到 ${targetHeadLabel}（Fast-forward → ${shortNext}，state v${v}）。`;
    return {
      resultKind: 'fast_forward',
      notice: {
        level: 'success',
        category: 'success',
        title: '快进完成',
        message: msg,
        nextStep: null,
      },
      activityMessage: `合并分支 ${sourceDisplayRef} 快进完成 (state v${v})`,
    };
  }

  if (
    noFastForward ||
    (prevOid !== null &&
      srcOid !== null &&
      nextOid !== null &&
      nextOid !== prevOid &&
      nextOid !== srcOid)
  ) {
    const oidPart = shortNext ? `新合并提交 ${shortNext}，` : '';
    const msg = `已将 ${sourceDisplayRef} 合并到 ${targetHeadLabel} 并创建合并提交（${oidPart}state v${v}）。`;
    return {
      resultKind: 'merge_commit',
      notice: {
        level: 'success',
        category: 'success',
        title: '合并提交完成',
        message: msg,
        nextStep: null,
      },
      activityMessage: `合并分支 ${sourceDisplayRef} 合并提交完成 (state v${v})`,
    };
  }

  const msg = `已将 ${sourceDisplayRef} 合并到 ${targetHeadLabel} (state v${v})。`;
  return {
    resultKind: 'completed',
    notice: {
      level: 'success',
      category: 'success',
      title: '合并完成',
      message: msg,
      nextStep: null,
    },
    activityMessage: `合并分支 ${sourceDisplayRef} 完成 (state v${v})`,
  };
}

/** 精确判定 Rebase 执行完成后的真实结果类型（变基完成 / 已是最新 / 存在冲突 / 待继续） */
export function classifyRebaseOutcome(params: {
  ontoDisplayRef: string;
  targetHeadLabel: string;
  beforeHeadOid: string | null;
  afterSnapshot: RepoSnapshot;
}): {
  resultKind: 'rebased' | 'already_up_to_date' | 'conflict' | 'pending_continue';
  notice: ShellNoticePayload;
  activityMessage: string;
} {
  const { ontoDisplayRef, targetHeadLabel, beforeHeadOid, afterSnapshot } = params;
  const v = afterSnapshot.stateVersion;

  if (isSnapshotWithUnresolvedConflicts(afterSnapshot)) {
    const count = Math.max(
      afterSnapshot.conflictCount,
      afterSnapshot.conflictedPaths.length,
    );
    const msg =
      count > 0
        ? `将 ${targetHeadLabel} 变基至 ${ontoDisplayRef} 遇到 ${count} 处冲突，已进入变基恢复流程并切回 Working Copy。`
        : `将 ${targetHeadLabel} 变基至 ${ontoDisplayRef} 遇到冲突，已进入变基恢复流程并切回 Working Copy。`;
    return {
      resultKind: 'conflict',
      notice: {
        level: 'warning',
        category: 'conflict',
        title: '变基存在冲突，已进入恢复流程',
        message: msg,
        nextStep:
          '请在状态横幅解决冲突文件并暂存后点击 Continue；如需跳过当前提交可点击 Skip，或随时点击 Abort 恢复至变基前状态。',
        errorCode: 'RepoConflict',
      },
      activityMessage: msg,
    };
  }

  if (isSnapshotWithActiveOperation(afterSnapshot)) {
    const msg = `将 ${targetHeadLabel} 变基至 ${ontoDisplayRef} 已暂停在待继续步骤（当前无未解决冲突文件），请前往 Working Copy 继续或中止。`;
    return {
      resultKind: 'pending_continue',
      notice: {
        level: 'warning',
        category: 'partial',
        title: '变基尚未全部结束（待继续）',
        message: msg,
        nextStep:
          '当前工作区无未解决冲突文件，请前往 Working Copy 核对进度后点击 Continue、Skip 或 Abort。',
      },
      activityMessage: msg,
    };
  }

  const prevOid = normalizeOptionalCommitOid(beforeHeadOid);
  const nextOid = normalizeOptionalCommitOid(afterSnapshot.headOid);
  if (prevOid !== null && nextOid !== null && prevOid === nextOid) {
    const msg = `${targetHeadLabel} 已位于 ${ontoDisplayRef} 之上，已是最新，无需重放提交 (state v${v})。`;
    return {
      resultKind: 'already_up_to_date',
      notice: {
        level: 'warning',
        category: 'already_up_to_date',
        title: '变基结果：已是最新',
        message: msg,
        nextStep: '未改写任何提交历史。',
      },
      activityMessage: `变基至 ${ontoDisplayRef}：已是最新 (state v${v})`,
    };
  }

  const shortNext = nextOid ? nextOid.slice(0, 7) : null;
  const oidPart = shortNext ? `最新提交 ${shortNext}，` : '';
  const msg = `已将 ${targetHeadLabel} 的提交重放到 ${ontoDisplayRef} 之上（${oidPart}state v${v}）。`;
  return {
    resultKind: 'rebased',
    notice: {
      level: 'success',
      category: 'success',
      title: '变基完成',
      message: msg,
      nextStep: null,
    },
    activityMessage: `将当前分支变基至 ${ontoDisplayRef} 完成 (state v${v})`,
  };
}

/** 获取进行中操作中文短名（用于结果反馈） */
function getOperationShortZhName(kind: RepoOperationKind): string {
  switch (kind) {
    case 'Merging':
      return '合并';
    case 'Rebasing':
      return '变基';
    case 'CherryPicking':
      return '拣选';
    case 'Reverting':
      return '回退';
    case 'None':
      return '仓库操作';
  }
}

/**
 * 分类进行中仓库操作出口（Continue / Skip / Abort）执行后的真实结果：
 * - 若 Continue / Skip 后仓库仍存在冲突或仍处于进行中流程，绝不冒充全部完成，而是明确告知剩余冲突与进度；
 * - 若操作彻底结束（operationKind === 'None' && conflictCount === 0），按具体操作类型给出清晰独立完成反馈。
 */
export function classifyOperationExitOutcome(params: {
  previousOperationKind: RepoOperationKind;
  action: RepoOperationExitActionKind;
  afterSnapshot: RepoSnapshot;
}): {
  completed: boolean;
  hasRemainingConflicts: boolean;
  notice: ShellNoticePayload;
  activityMessage: string;
} {
  const { previousOperationKind, action, afterSnapshot } = params;
  const opName = getOperationShortZhName(previousOperationKind);
  const v = afterSnapshot.stateVersion;
  const remainingConflicts = Math.max(
    afterSnapshot.conflictCount,
    afterSnapshot.conflictedPaths.length,
  );
  const stepText =
    afterSnapshot.operationStep !== null &&
    afterSnapshot.operationTotal !== null &&
    afterSnapshot.operationTotal > 0
      ? `（第 ${afterSnapshot.operationStep} / ${afterSnapshot.operationTotal} 步）`
      : afterSnapshot.operationStep !== null && afterSnapshot.operationStep > 0
        ? `（第 ${afterSnapshot.operationStep} 步）`
        : '';

  // 1. 仍有冲突：绝不冒充完成
  if (remainingConflicts > 0) {
    const actionZh =
      action === 'continue' ? '继续' : action === 'skip' ? '跳过当前提交' : '中止';
    const msg = `已执行${actionZh}${opName}，但后续提交仍存在 ${remainingConflicts} 处未解决冲突${stepText}，流程尚未完成。`;
    return {
      completed: false,
      hasRemainingConflicts: true,
      notice: {
        level: 'warning',
        category: 'conflict',
        title: `${opName}仍存在剩余冲突`,
        message: msg,
        nextStep:
          '请继续在状态横幅中打开剩余冲突文件解决并暂存，随后再次点击 Continue，或点击 Abort 中止整个流程。',
        errorCode: 'RepoConflict',
      },
      activityMessage: msg,
    };
  }

  // 2. 无冲突但流程仍未结束（例如多步变基停在下一步待继续）
  if (afterSnapshot.operationKind !== 'None') {
    const nextOpName = getOperationShortZhName(afterSnapshot.operationKind);
    const msg =
      action === 'skip'
        ? `已跳过当前提交，${nextOpName}推进至下一步${stepText}，尚未全部完成 (state v${v})。`
        : action === 'continue'
          ? `已推进${nextOpName}${stepText}，但流程尚未完全结束 (state v${v})。`
          : `已执行中止，但仓库仍处于${nextOpName}状态${stepText} (state v${v})。`;
    return {
      completed: false,
      hasRemainingConflicts: false,
      notice: {
        level: 'warning',
        category: 'partial',
        title: `${nextOpName}尚未完全结束`,
        message: msg,
        nextStep: '请核对状态横幅中的当前步骤与工作区变更，继续执行 Continue 或按需 Abort。',
      },
      activityMessage: msg,
    };
  }

  // 3. 操作彻底结束：清晰独立反馈
  if (action === 'abort') {
    const msg = `已中止${opName}，仓库已恢复至操作前状态 (state v${v})。`;
    return {
      completed: true,
      hasRemainingConflicts: false,
      notice: {
        level: 'success',
        category: 'success',
        title: `已中止${opName}`,
        message: msg,
        nextStep: null,
      },
      activityMessage: msg,
    };
  }

  if (action === 'skip') {
    const msg = `已跳过当前提交并完成${opName} (state v${v})。`;
    return {
      completed: true,
      hasRemainingConflicts: false,
      notice: {
        level: 'success',
        category: 'success',
        title: `已跳过提交并完成${opName}`,
        message: msg,
        nextStep: null,
      },
      activityMessage: msg,
    };
  }

  const msg = `已继续并完成${opName} (state v${v})。`;
  return {
    completed: true,
    hasRemainingConflicts: false,
    notice: {
      level: 'success',
      category: 'success',
      title: `已继续并完成${opName}`,
      message: msg,
      nextStep: null,
    },
    activityMessage: msg,
  };
}

/** 从纯文本通知中安全推断语义级别（兼容未升级为结构化对象的既有调用方，完整保留原始仓库路径中的尾随空格，并排除否定语境误判冲突） */
export function inferShellNoticeFromText(text: string): ShellNoticePayload {
  const trimmed = text.trim();
  // 先剔除「无未解决冲突文件」「零冲突」「无冲突」等否定冲突表达，避免把零冲突失败或待继续误判为 conflict
  const withoutNegatedConflict = trimmed.replace(
    /(?:无|没有|零|不存在|非)(?:未解决)?冲突(?:文件)?/g,
    '',
  );
  if (
    /失败|未能完成|被拒绝|无法|错误|冲突保护|被安全拒绝|拒绝/.test(trimmed)
  ) {
    return {
      level: 'error',
      title: null,
      message: text,
      nextStep: null,
      category: 'error',
    };
  }
  const hasPositiveConflictWord = /冲突/.test(withoutNegatedConflict);
  if (
    hasPositiveConflictWord ||
    /已取消|已是最新|尚未同步|等待继续|待继续|请先|手动刷新|部分写入|Hook 执行失败/.test(
      trimmed,
    )
  ) {
    return {
      level: 'warning',
      title: null,
      message: text,
      nextStep: null,
      category: /已取消/.test(trimmed)
        ? 'cancelled'
        : hasPositiveConflictWord
          ? 'conflict'
          : /已是最新/.test(trimmed)
            ? 'already_up_to_date'
            : 'partial',
    };
  }
  if (/已完成|完成|已创建|已检出|已删除|已将分支|已恢复|已继续|已中止|已跳过/.test(trimmed)) {
    return {
      level: 'success',
      title: null,
      message: text,
      nextStep: null,
      category: 'success',
    };
  }
  return {
    level: 'info',
    title: null,
    message: text,
    nextStep: null,
  };
}

/** 解析 ShellNotices 最终渲染模型（优先消费结构化对象；兼容字符串入参时统一原始与 trim 比较规则并完整保留带尾随空格的仓库路径，P2-10） */
export function resolveShellNoticeViewModel(
  notice: ShellNoticeInput,
  noticeMeta?: ShellNoticePayload | null,
): ShellNoticePayload | null {
  if (notice === null) {
    return null;
  }
  if (typeof notice === 'object') {
    if (notice.message.trim().length === 0) {
      return null;
    }
    return notice;
  }
  const trimmed = notice.trim();
  if (trimmed.length === 0) {
    return null;
  }
  if (noticeMeta !== null && noticeMeta !== undefined) {
    const metaPlainText = formatShellNoticePlainText(noticeMeta);
    if (
      noticeMeta.message === notice ||
      metaPlainText === notice ||
      noticeMeta.message.trim() === trimmed ||
      metaPlainText.trim() === trimmed
    ) {
      return noticeMeta;
    }
  }
  return inferShellNoticeFromText(notice);
}
