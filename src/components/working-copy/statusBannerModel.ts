import type { CommandError, RepoOperationKind, RepoSnapshot } from '$lib/ipc';
import { normalizeOptionalCommitOid } from '../../app/branch-input';
import {
  classifyRepoConflictError,
  extractPrimaryCommandErrorDetails,
  extractRecoveryDetailsFromError,
  formatProtectiveRejectionDisplayMessage,
  isSnapshotWithUnresolvedConflicts,
  matchesExplicitExecutionFailureDiagnostic,
  matchesStrictGitConflictDiagnosticText,
} from '../../app/sync-outcome';
import { redactActivityText } from '../toolbar/Activity.redact';
import type {
  StatusBannerTone,
  OperationButtonDescriptor,
  ConflictRecoveryGuide,
  ConflictRecoveryKind,
  UnbornBannerModel,
  DetachedBannerModel,
  ActiveOperationBannerModel,
  StandaloneConflictBannerModel,
  BannerErrorKind,
  BannerErrorModel,
  StatusBannerHandlerAvailability,
  StatusBannerModel,
  StatusBannerOperationContext,
  StatusBannerRetryTarget,
  StatusBannerRetryHandlers,
  StatusBannerRetryEligibility,
} from './statusBannerTypes';

/** 安全截取短提交 OID，处理 null 或空字符串绝不崩溃 */
export function formatShortOid(oid: string | null, length = 7): string | null {
  if (oid === null) {
    return null;
  }
  const trimmed = oid.trim();
  if (trimmed.length === 0) {
    return null;
  }
  const safeLength = Math.max(1, Math.floor(length));
  return trimmed.slice(0, safeLength);
}

/** 获取进行中仓库操作的中文标题 */
export function getOperationDisplayTitle(kind: RepoOperationKind): string {
  switch (kind) {
    case 'Merging':
      return '正在合并 (Merge)';
    case 'Rebasing':
      return '正在变基 (Rebase)';
    case 'CherryPicking':
      return '正在拣选提交 (Cherry-pick)';
    case 'Reverting':
      return '正在回退提交 (Revert)';
    case 'None':
      return '';
  }
}

/** 格式化多步操作进度文本 */
export function formatOperationProgress(
  step: number | null,
  total: number | null,
): string | null {
  if (step !== null && total !== null && total > 0) {
    return `第 ${step} / ${total} 步`;
  }
  if (step !== null && step > 0) {
    return `第 ${step} 步`;
  }
  return null;
}

/** 提取并去重当前快照中的冲突文件路径列表 */
export function collectConflictedPaths(snapshot: RepoSnapshot): string[] {
  const seen = new Set<string>();
  const paths: string[] = [];

  for (const rawPath of snapshot.conflictedPaths) {
    if (rawPath.length > 0 && !seen.has(rawPath)) {
      seen.add(rawPath);
      paths.push(rawPath);
    }
  }

  for (const file of snapshot.files) {
    if (
      (file.isConflicted ||
        file.indexStatus === 'Conflicted' ||
        file.worktreeStatus === 'Conflicted') &&
      file.repoPath.length > 0 &&
      !seen.has(file.repoPath)
    ) {
      seen.add(file.repoPath);
      paths.push(file.repoPath);
    }
  }

  return paths;
}

/** 从仓库快照派生强绑定的操作上下文（包含仓库 ID、操作类型、操作令牌、版本与 HEAD OID） */
export function buildOperationContextFromSnapshot(
  snapshot: RepoSnapshot | null,
  operationToken?: string | null,
): StatusBannerOperationContext {
  if (snapshot === null) {
    return {
      repoId: null,
      operationKind: 'None',
      operationToken: operationToken ?? null,
      stateVersion: null,
      indexVersion: null,
      headOid: null,
    };
  }

  const derivedToken = `${snapshot.repoId}:${snapshot.operationKind}:${snapshot.operationStep ?? '-'}/${snapshot.operationTotal ?? '-'}:${snapshot.headOid ?? 'unborn'}:sv${snapshot.stateVersion}:iv${snapshot.indexVersion}`;

  return {
    repoId: snapshot.repoId,
    operationKind: snapshot.operationKind,
    operationToken: operationToken ?? derivedToken,
    stateVersion: snapshot.stateVersion,
    indexVersion: snapshot.indexVersion,
    headOid: snapshot.headOid,
  };
}

/** 判断历史重试目标与当前操作上下文是否完全一致 */
export function isRetryTargetMatchingContext(
  target: StatusBannerRetryTarget | null,
  current: StatusBannerOperationContext | null,
): boolean {
  if (target === null || current === null || !target.retryable) {
    return false;
  }
  return (
    target.repoId === current.repoId &&
    target.operationKind === current.operationKind &&
    target.operationToken === current.operationToken &&
    target.stateVersion === current.stateVersion &&
    target.indexVersion === current.indexVersion &&
    target.headOid === current.headOid
  );
}

/** 在重试触发前校验操作上下文一致性、当前快照动作能力与处理器存在性 */
export function evaluateRetryTargetEligibility(
  target: StatusBannerRetryTarget | null,
  snapshot: RepoSnapshot | null,
  currentContext: StatusBannerOperationContext | null,
  isBusy = false,
  handlers?: StatusBannerRetryHandlers,
): StatusBannerRetryEligibility {
  if (isBusy) {
    return { allowed: false, reason: '当前正在执行仓库操作，请稍候' };
  }
  if (target === null) {
    return { allowed: false, reason: '当前没有可重试的失败操作' };
  }
  if (!target.retryable) {
    return { allowed: false, reason: '当前错误不支持重试' };
  }
  if (!isRetryTargetMatchingContext(target, currentContext)) {
    return { allowed: false, reason: '仓库操作上下文已变化，旧重试目标已失效' };
  }
  if (snapshot === null) {
    return { allowed: false, reason: '当前无活动仓库，无法执行重试' };
  }

  const hasCustomRetryHandler = Boolean(handlers?.onRetryError);

  switch (target.action) {
    case 'continue': {
      const hasConflicts =
        snapshot.conflictCount > 0 || collectConflictedPaths(snapshot).length > 0;
      if (snapshot.operationKind === 'None') {
        return { allowed: false, reason: '当前已无进行中的仓库操作，无法继续' };
      }
      if (hasConflicts) {
        return { allowed: false, reason: '工作区仍存在未解决冲突，无法继续操作' };
      }
      if (!snapshot.allowedActions.canContinueOperation) {
        return { allowed: false, reason: '当前状态不允许继续操作' };
      }
      if (handlers && !hasCustomRetryHandler && !handlers.onContinueOperation) {
        return { allowed: false, reason: '未绑定继续操作处理器' };
      }
      return { allowed: true, reason: null };
    }

    case 'skip': {
      if (snapshot.operationKind === 'None') {
        return { allowed: false, reason: '当前已无进行中的仓库操作，无法跳过' };
      }
      if (
        snapshot.operationKind === 'Merging' ||
        !snapshot.allowedActions.canSkipOperation
      ) {
        return { allowed: false, reason: '当前操作不允许跳过步骤' };
      }
      if (handlers && !hasCustomRetryHandler && !handlers.onSkipOperation) {
        return { allowed: false, reason: '未绑定跳过步骤处理器' };
      }
      return { allowed: true, reason: null };
    }

    case 'abort': {
      if (snapshot.operationKind === 'None') {
        return { allowed: false, reason: '当前已无进行中的仓库操作，无法中止' };
      }
      if (!snapshot.allowedActions.canAbortOperation) {
        return { allowed: false, reason: '当前状态不允许中止操作' };
      }
      if (handlers && !hasCustomRetryHandler && !handlers.onAbortOperation) {
        return { allowed: false, reason: '未绑定中止操作处理器' };
      }
      return { allowed: true, reason: null };
    }

    case 'create_branch': {
      const normalizedHeadOid = normalizeOptionalCommitOid(snapshot.headOid);
      if (
        snapshot.headKind !== 'Detached' ||
        !snapshot.allowedActions.canCreateBranchAtHead ||
        normalizedHeadOid === null ||
        snapshot.headOid !== target.headOid
      ) {
        return { allowed: false, reason: '当前 HEAD 状态已变化，不允许原地创建分支' };
      }
      if (handlers && !hasCustomRetryHandler && !handlers.onCreateBranchAtHead) {
        return { allowed: false, reason: '未绑定创建分支处理器' };
      }
      return { allowed: true, reason: null };
    }

    case 'open_editor': {
      const conflictedPaths = collectConflictedPaths(snapshot);
      if (
        target.targetPath === null ||
        target.targetPath.length === 0 ||
        !conflictedPaths.includes(target.targetPath)
      ) {
        return { allowed: false, reason: '目标冲突文件已不存在，无需重试打开' };
      }
      if (handlers && !handlers.onOpenInEditor) {
        return { allowed: false, reason: '未绑定外部编辑器处理器' };
      }
      return { allowed: true, reason: null };
    }

    case 'retry': {
      if (handlers && !hasCustomRetryHandler) {
        return { allowed: false, reason: '未绑定错误重试处理器' };
      }
      return { allowed: true, reason: null };
    }
  }
}

/** 构建五类冲突恢复状态（Merging / Rebasing / CherryPicking / Reverting / StandaloneConflict）的步骤指引与出口说明 */
export function buildConflictRecoveryGuide(params: {
  kind: ConflictRecoveryKind;
  conflictCount: number;
  canSkip?: boolean;
}): ConflictRecoveryGuide {
  const { kind, conflictCount, canSkip = false } = params;
  const hasConflicts = conflictCount > 0;

  if (kind === 'StandaloneConflict') {
    return {
      kind,
      kindLabel: '独立冲突（如 Stash Apply）',
      readyToContinue: false,
      summaryText: `当前工作区存在 ${conflictCount} 个独立冲突文件（无进行中的 Merge/Rebase 流程），解决并暂存全部冲突文件后即可继续常规工作与提交。`,
      abortImpactNote:
        '当前无进行中的 Git 流程标记，不提供 Continue/Abort 流程出口；解决冲突标记并暂存文件即可清除冲突态。',
      skipHint: null,
      steps: [
        {
          index: 1,
          label: '用外部编辑器解决冲突',
          detail: '点击冲突文件的「用外部编辑器打开」，清理冲突标记并保存文件。',
          status: 'current',
        },
        {
          index: 2,
          label: '在工作区暂存已解决文件',
          detail: '回到下方文件列表勾选暂存，将已解决的冲突文件标记为已合并。',
          status: 'pending',
        },
        {
          index: 3,
          label: '核对 Diff 后正常提交',
          detail: '冲突清零后核对已暂存与未暂存差异，再按需提交改动。',
          status: 'pending',
        },
      ],
    };
  }

  const kindLabel = getOperationDisplayTitle(kind);
  const shortNameMap: Record<Exclude<RepoOperationKind, 'None'>, string> = {
    Merging: '合并',
    Rebasing: '变基',
    CherryPicking: '拣选',
    Reverting: '回退',
  };
  const shortName = shortNameMap[kind];

  const abortImpactMap: Record<Exclude<RepoOperationKind, 'None'>, string> = {
    Merging: '点击「中止 (Abort)」会安全中止当前合并，并将分支指针与工作区恢复至合并前状态。',
    Rebasing: '点击「中止 (Abort)」会安全中止当前变基，并把原分支 HEAD 与工作区恢复至变基前状态。',
    CherryPicking: '点击「中止 (Abort)」会安全中止当前拣选，并将仓库恢复至拣选前状态。',
    Reverting: '点击「中止 (Abort)」会安全中止当前回退，并将仓库恢复至回退前状态。',
  };

  // Merge 永不支持 Skip；其余仅在支持跳过时给出清晰说明
  const skipHint =
    kind !== 'Merging' && canSkip
      ? `如当前提交改动已无需保留，可点击「跳过当前步 (Skip)」略过本步并继续${shortName}。`
      : null;

  if (hasConflicts) {
    return {
      kind,
      kindLabel,
      readyToContinue: false,
      summaryText: `剩余 ${conflictCount} 个未解决冲突文件。请先用外部编辑器解决冲突并在工作区暂存，冲突清零后才可点击 Continue；也可随时点击 Abort 安全中止。`,
      abortImpactNote: abortImpactMap[kind],
      skipHint,
      steps: [
        {
          index: 1,
          label: '用外部编辑器解决冲突标记',
          detail: '逐个点击下方冲突文件的「用外部编辑器打开」解决冲突并保存。',
          status: 'current',
        },
        {
          index: 2,
          label: '在工作区暂存已解决文件',
          detail: '保存后在下方文件列表勾选暂存，以标记冲突已解决。',
          status: 'pending',
        },
        {
          index: 3,
          label: `全部暂存后点击 Continue`,
          detail:
            kind === 'Merging'
              ? '全部冲突清零后点击 Continue 完成合并，或随时点击 Abort 安全中止。'
              : `全部冲突清零后点击 Continue 继续${shortName}，或按需 Skip / Abort。`,
          status: 'pending',
        },
      ],
    };
  }

  return {
    kind,
    kindLabel,
    readyToContinue: true,
    summaryText: `所有冲突均已解决并清零，已就绪：点击「继续 (Continue)」完成${shortName}，或点击「中止 (Abort)」安全恢复至操作前状态。`,
    abortImpactNote: abortImpactMap[kind],
    skipHint,
    steps: [
      {
        index: 1,
        label: '冲突标记已处理',
        detail: '工作区已无剩余冲突标记文件。',
        status: 'done',
      },
      {
        index: 2,
        label: '已解决文件已暂存',
        detail: '所有冲突条目均已完成暂存清零。',
        status: 'done',
      },
      {
        index: 3,
        label: `点击 Continue 完成${shortName}`,
        detail: `现在可点击「继续 (Continue)」完成${shortName}，或随时点击「中止 (Abort)」还原。`,
        status: 'current',
      },
    ],
  };
}

/** 按快照 allowedActions、操作类型与处理器可用性计算合法出口按钮（Merging 绝不展示或启用 Skip） */
export function getAllowedOperationButtons(
  snapshot: RepoSnapshot | null,
  isBusy = false,
  handlers?: Pick<
    StatusBannerHandlerAvailability,
    'canContinueOperation' | 'canSkipOperation' | 'canAbortOperation'
  >,
): OperationButtonDescriptor[] {
  if (snapshot === null || snapshot.operationKind === 'None') {
    return [];
  }

  const { allowedActions, operationKind, conflictCount } = snapshot;
  const hasConflicts = conflictCount > 0 || collectConflictedPaths(snapshot).length > 0;
  const hasContinueHandler = handlers?.canContinueOperation ?? true;
  const hasSkipHandler = handlers?.canSkipOperation ?? true;
  const hasAbortHandler = handlers?.canAbortOperation ?? true;
  const buttons: OperationButtonDescriptor[] = [];

  const continueEnabled =
    !isBusy &&
    hasContinueHandler &&
    allowedActions.canContinueOperation &&
    !hasConflicts;
  let continueDisabledReason: string | null = null;
  if (isBusy) {
    continueDisabledReason = '当前正在执行仓库操作，请稍候';
  } else if (hasConflicts) {
    continueDisabledReason = '请先解决全部冲突并暂存后，再执行继续';
  } else if (!allowedActions.canContinueOperation) {
    continueDisabledReason = '当前状态暂不允许继续操作';
  } else if (!hasContinueHandler) {
    continueDisabledReason = '未绑定继续操作处理器';
  }

  buttons.push({
    action: 'continue',
    label: '继续 (Continue)',
    enabled: continueEnabled,
    visible: true,
    disabledReason: continueDisabledReason,
    tooltip: '冲突已全部暂存清零，继续推进并完成当前流程',
  });

  // Git Merge 永不支持 Skip；仅在非 Merge 且后端显式允许 canSkipOperation 时展示 Skip
  if (operationKind !== 'Merging' && allowedActions.canSkipOperation) {
    const skipEnabled = !isBusy && hasSkipHandler;
    let skipDisabledReason: string | null = null;
    if (isBusy) {
      skipDisabledReason = '当前正在执行仓库操作，请稍候';
    } else if (!hasSkipHandler) {
      skipDisabledReason = '未绑定跳过步骤处理器';
    }

    buttons.push({
      action: 'skip',
      label: '跳过当前步 (Skip)',
      enabled: skipEnabled,
      visible: true,
      disabledReason: skipDisabledReason,
      tooltip: '跳过当前冲突提交并继续后续步骤',
    });
  }

  const abortEnabled =
    !isBusy && hasAbortHandler && allowedActions.canAbortOperation;
  let abortDisabledReason: string | null = null;
  if (isBusy) {
    abortDisabledReason = '当前正在执行仓库操作，请稍候';
  } else if (!allowedActions.canAbortOperation) {
    abortDisabledReason = '当前状态暂不允许中止操作';
  } else if (!hasAbortHandler) {
    abortDisabledReason = '未绑定中止操作处理器';
  }

  buttons.push({
    action: 'abort',
    label: '中止 (Abort)',
    enabled: abortEnabled,
    visible: true,
    disabledReason: abortDisabledReason,
    tooltip: '安全中止当前进行中流程并恢复至操作前状态',
  });

  return buttons;
}

/**
 * 判定工作区错误卡片的语义类别：
 * - 独立裁决本次错误自身与仓库状态：明确保护性拒绝（脏工作区覆盖 / ignored_protection_output_paths_unverifiable 等）
 *   即使快照里存在其他冲突也绝不误判为真实冲突；
 * - 仅当错误本身属于真实冲突，或无保护性拒绝证据且快照实际存在未解决冲突文件时才归类为 conflict；
 * - 合并提交被拒且快照冲突文件为 0（即便处于 Merging）或普通未知 RepoConflict 均按 error 处理，不得提示「未解决冲突」。
 */
export function classifyBannerErrorKind(
  error: CommandError,
  snapshot?: RepoSnapshot | null,
): BannerErrorKind {
  if (error.code === 'RepoConflict') {
    const conflictKind = classifyRepoConflictError(error, snapshot);
    if (conflictKind === 'dirty_worktree_overwrite') {
      return 'local_changes_overwritten';
    }
    if (conflictKind === 'protective_rejection') {
      return 'protective_rejection';
    }
    if (conflictKind === 'recoverable_conflict') {
      return 'conflict';
    }
    // R2-P2-02 & R3-P2-02 & R4-P2-04：递归解包 primaryDetails 核对明确零冲突证据与非冲突执行失败诊断，
    // 若错误自身已证实零冲突或明确属于权限/锁/索引重置失败则不被滞后或既有冲突快照误导；
    // 仅当错误无零冲突/执行失败反证且快照确实存在未解决冲突文件时回退 conflict
    const primaryDetails = extractPrimaryCommandErrorDetails(error);
    if (primaryDetails.hasExplicitZeroConflictDetails) {
      return 'error';
    }
    if (
      matchesExplicitExecutionFailureDiagnostic(
        primaryDetails.rawGitDiagnosticText,
      ) &&
      !matchesStrictGitConflictDiagnosticText(
        primaryDetails.rawGitDiagnosticText,
      )
    ) {
      return 'error';
    }
    if (
      snapshot !== null &&
      snapshot !== undefined &&
      isSnapshotWithUnresolvedConflicts(snapshot)
    ) {
      return 'conflict';
    }
    return 'error';
  }
  return 'error';
}

/** 为结构化 CommandError 生成客观、简洁的中文指引文案（严格区分脏工作区覆盖保护、写前保护性拒绝、真实冲突、普通失败与需刷新恢复） */
export function getErrorGuidance(
  error: CommandError,
  snapshot?: RepoSnapshot | null,
): string {
  const baseGuidance = getBaseErrorGuidance(error, snapshot);
  const recovery = extractRecoveryDetailsFromError(error);
  if (recovery.needsRecovery && error.code !== 'Cancelled') {
    return `写后状态重扫失败，请先点击顶部恢复横幅中的「刷新恢复」同步最新仓库状态。${baseGuidance}`;
  }
  return baseGuidance;
}

/** 根据错误码与冲突语义生成基础中文指引（外层按 needsRecovery 叠加刷新恢复要求） */
function getBaseErrorGuidance(
  error: CommandError,
  snapshot?: RepoSnapshot | null,
): string {
  switch (error.code) {
    case 'ExternalLock':
      return '检测到外部 Git 进程持有锁文件（如 index.lock），未删除锁文件；请等待外部操作结束后重试。';
    case 'StaleState':
      return '仓库状态已在外部发生变化，请刷新快照后重新执行操作。';
    case 'RepoConflict': {
      const errorKind = classifyBannerErrorKind(error, snapshot);
      if (errorKind === 'local_changes_overwritten') {
        return '工作区存在会被覆盖的本地改动，操作已安全拒绝且原有改动已完整保留。请先提交相关改动，或将改动安全保存到其他位置后重试。';
      }
      if (errorKind === 'protective_rejection') {
        return '为保护工作区本地改动或被忽略文件，本次操作已保守中止且未修改仓库状态。请核对下方详细信息并妥善处理相关文件后重试。';
      }
      if (errorKind === 'conflict') {
        return '工作区仍存在未解决冲突，请先完成冲突解决并暂存。';
      }
      return '本次仓库操作被拒绝或未能完成，请查看下方详细诊断信息并核对当前仓库状态后重试。';
    }
    case 'HookFailed':
      return '本地 Git Hook 拒绝了本次操作，请查看错误输出并按需修复。';
    case 'AuthFailed':
      return '身份认证失败，请检查 SSH Agent、系统凭据或远端权限配置。';
    case 'Cancelled':
      return '操作已取消，已回读仓库真实状态。';
    case 'InvalidInput':
      return '当前输入参数或仓库状态不满足操作前置条件。';
    case 'GitCliFailed':
      return 'Git 命令执行返回非零退出码，请检查下方详细诊断信息。';
    case 'IoError':
      return '文件或目录读写失败，请检查路径权限与磁盘状态。';
    case 'NotImplemented':
      return '该操作暂未在当前波次接入。';
    case 'SerializationError':
      return '前后端数据序列化异常，请检查请求格式。';
    case 'Internal':
      return '执行过程中出现未预期内部错误。';
  }
}

/** 根据仓库快照、结构化错误与处理器可用性构建 StatusBanner 完整展示模型 */
export function buildStatusBannerModel(
  snapshot: RepoSnapshot | null,
  lastError: CommandError | null,
  isBusy = false,
  handlers?: StatusBannerHandlerAvailability,
): StatusBannerModel {
  let unborn: UnbornBannerModel | null = null;
  let detached: DetachedBannerModel | null = null;
  let operation: ActiveOperationBannerModel | null = null;
  let conflicts: StandaloneConflictBannerModel | null = null;

  const hasCreateBranchHandler = handlers?.canCreateBranchAtHead ?? true;
  const hasOpenEditorHandler = handlers?.canOpenInEditor ?? true;
  const hasRetryHandler = handlers?.canRetryError ?? true;
  const canOpenInEditor = !isBusy && hasOpenEditorHandler;
  const openEditorDisabledReason = isBusy
    ? '当前正在执行仓库操作，请稍候'
    : !hasOpenEditorHandler
      ? '未绑定外部编辑器处理器'
      : null;

  if (snapshot !== null) {
    if (snapshot.headKind === 'Unborn') {
      const branchLabel =
        snapshot.headBranch && snapshot.headBranch.trim().length > 0
          ? snapshot.headBranch.trim()
          : '初始分支';
      unborn = {
        visible: true,
        branchLabel,
        headline: `空仓库 · 尚未创建首个提交（Unborn HEAD · ${branchLabel}）`,
        description: '暂存需要纳入版本控制的文件并提交，即可创建当前仓库的第一个根提交。',
      };
    }

    if (snapshot.headKind === 'Detached') {
      // P2-05：严格复用 40/64 位十六进制 OID 格式校验，拒绝畸形 headOid（如 "main"）启用建分支入口
      const normalizedHeadOid = normalizeOptionalCommitOid(snapshot.headOid);
      const hasRawHeadOid =
        snapshot.headOid !== null && snapshot.headOid.trim().length > 0;
      const shortOid = formatShortOid(normalizedHeadOid);
      const canCreateBranch =
        !isBusy &&
        hasCreateBranchHandler &&
        snapshot.allowedActions.canCreateBranchAtHead &&
        normalizedHeadOid !== null;

      let createBranchDisabledReason: string | null = null;
      if (isBusy) {
        createBranchDisabledReason = '当前正在执行仓库操作，请稍候';
      } else if (hasRawHeadOid && normalizedHeadOid === null) {
        createBranchDisabledReason = '当前 HEAD 提交 OID 格式无效，无法在此创建分支';
      } else if (
        !snapshot.allowedActions.canCreateBranchAtHead ||
        normalizedHeadOid === null
      ) {
        createBranchDisabledReason = '当前无有效 HEAD 提交，无法在此创建分支';
      } else if (!hasCreateBranchHandler) {
        createBranchDisabledReason = '未绑定创建分支处理器';
      }

      detached = {
        visible: true,
        shortOid,
        fullOid: normalizedHeadOid,
        headline: shortOid
          ? `分离头指针 (Detached HEAD · ${shortOid})`
          : '分离头指针 (Detached HEAD)',
        description: '当前未检出到本地分支。你可以在当前提交处创建新分支以保留后续提交。',
        canCreateBranch,
        createBranchDisabledReason,
      };
    }

    // 独立计算冲突列表与进行中流程状态，支持无进行中操作时的独立冲突（如 stash apply 冲突）
    const conflictedPaths = collectConflictedPaths(snapshot);
    const conflictCount = Math.max(snapshot.conflictCount, conflictedPaths.length);

    if (snapshot.operationKind !== 'None') {
      const buttons = getAllowedOperationButtons(snapshot, isBusy, handlers);
      const canSkipInModel = buttons.some((b) => b.action === 'skip');
      const recoveryGuide = buildConflictRecoveryGuide({
        kind: snapshot.operationKind,
        conflictCount,
        canSkip: canSkipInModel,
      });
      operation = {
        visible: true,
        kind: snapshot.operationKind,
        title: getOperationDisplayTitle(snapshot.operationKind),
        progressText: formatOperationProgress(
          snapshot.operationStep,
          snapshot.operationTotal,
        ),
        step: snapshot.operationStep,
        total: snapshot.operationTotal,
        conflictCount,
        conflictedPaths,
        hasConflicts: conflictCount > 0,
        canOpenInEditor,
        openEditorDisabledReason,
        buttons,
        recoveryGuide,
      };
    } else if (conflictCount > 0) {
      const recoveryGuide = buildConflictRecoveryGuide({
        kind: 'StandaloneConflict',
        conflictCount,
        canSkip: false,
      });
      conflicts = {
        visible: true,
        title: '存在未解决的合并冲突',
        description:
          '当前工作区存在未合并冲突文件（如 stash apply 产生的冲突），请先在外部编辑器中解决冲突并暂存。',
        conflictCount,
        conflictedPaths,
        canOpenInEditor,
        openEditorDisabledReason,
        recoveryGuide,
      };
    }
  }

  const error: BannerErrorModel | null =
    lastError !== null
      ? (() => {
          const errorKind = classifyBannerErrorKind(lastError, snapshot);
          const isDirtyOverwrite = errorKind === 'local_changes_overwritten';
          const isProtectiveRejection = errorKind === 'protective_rejection';
          const recovery = extractRecoveryDetailsFromError(lastError);
          // R3-P2-07 & R4-P2-03：已确认的覆盖保护、写前保护、非冲突 RepoConflict 或携带 needsRecovery 的双重错误：
          // 剥离误导性「发生冲突：/进入冲突状态：」前缀，保留脱敏原始诊断并完整保留刷新恢复提示
          const displayMessage =
            isDirtyOverwrite ||
            isProtectiveRejection ||
            (lastError.code === 'RepoConflict' && errorKind === 'error') ||
            recovery.needsRecovery
              ? redactActivityText(formatProtectiveRejectionDisplayMessage(lastError))
              : lastError.message;
          return {
            code: lastError.code,
            kind: errorKind,
            title: isDirtyOverwrite
              ? '工作区改动保护（操作被拒绝）'
              : isProtectiveRejection
                ? '写前安全保护（操作已中止）'
                : '操作失败',
            codeLabel: isDirtyOverwrite
              ? '本地改动保护'
              : isProtectiveRejection
                ? '写前保护拒绝'
                : lastError.code,
            message: displayMessage,
            retryable: lastError.retryable,
            canRetry: lastError.retryable && !isBusy && hasRetryHandler,
            retryDisabledReason: !lastError.retryable
              ? '当前错误不支持重试'
              : isBusy
                ? '当前正在执行仓库操作，请稍候'
                : !hasRetryHandler
                  ? '当前操作上下文已变化或未绑定重试处理器'
                  : null,
            operationId: lastError.operationId ?? null,
            latestStateVersion:
              typeof lastError.latestStateVersion === 'number'
                ? lastError.latestStateVersion
                : null,
            latestIndexVersion:
              typeof lastError.latestIndexVersion === 'number'
                ? lastError.latestIndexVersion
                : null,
            guidance: getErrorGuidance(lastError, snapshot),
          };
        })()
      : null;

  const hasVisibleBanner =
    unborn !== null ||
    detached !== null ||
    operation !== null ||
    conflicts !== null ||
    error !== null;

  let primaryTone: StatusBannerTone | null = null;
  if (
    error !== null ||
    conflicts !== null ||
    (operation !== null && operation.hasConflicts)
  ) {
    primaryTone = 'danger';
  } else if (operation !== null || detached !== null) {
    primaryTone = 'warning';
  } else if (unborn !== null) {
    primaryTone = 'info';
  }

  return {
    unborn,
    detached,
    operation,
    conflicts,
    error,
    hasVisibleBanner,
    primaryTone,
  };
}
