// Diff 检视器单 Hunk 局部写入纯逻辑：基准动作过滤、忽略空白禁写、请求校验与过期/失败分类
import {
  normalizeCommandError,
  repoApplyHunk,
  validateApplyHunkRequest,
  type ApplyHunkRequest,
  type CommandError,
  type CommandErrorCode,
  type DiffBasis,
  type DiffResponse,
  type FileStatusEntry,
  type HunkAction,
  type RepoSnapshot,
} from '$lib/ipc';

/** 忽略空白模式下禁止 Hunk 局部写入的统一中文说明 */
export const IGNORE_WHITESPACE_HUNK_BLOCK_MESSAGE =
  '忽略空白模式下禁止局部写入，请关闭「忽略空白」恢复原始 Diff 后操作。';

/** 普通未跟踪文本文件禁止块级 Discard 的中文引导说明 */
export const UNTRACKED_HUNK_DISCARD_GUIDE_MESSAGE =
  '未跟踪文件不支持块级丢弃，请使用文件右键「丢弃本地更改…」安全移入系统废纸篓。';

/** 超大未跟踪文本摘要禁止局部写入的中文引导说明 */
export const OVERSIZED_UNTRACKED_HUNK_BLOCK_MESSAGE =
  '超大未跟踪文本文件不支持单块 Hunk 局部写入，请改用左侧文件列表的文件级暂存或右键菜单操作。';

/** 单个 Hunk 头部目标元信息（附带触发时刻冻结的完整 Diff 锚点，严防旧回调跨目标错写） */
export interface HunkHeaderTarget {
  readonly hunkId: string;
  readonly hunkIndex: number;
  readonly title: string;
  readonly lineCount: number;
  readonly byteSize: number;
  readonly boundRepoId?: string;
  readonly boundRepoPath?: string;
  readonly boundBasis?: DiffBasis;
  readonly boundSourceFingerprint?: string;
  readonly boundExpectedStateVersion?: number;
  readonly boundExpectedIndexVersion?: number;
  readonly boundRepoSelectionGeneration?: number;
  readonly boundFileSelectionGeneration?: number;
  readonly boundAcceptedDiffGeneration?: number;
}

/** 触发 Hunk 局部动作时的完整上下文快照 */
export interface HunkActionContext {
  readonly repoId: string;
  readonly repoPath: string;
  readonly displayPath: string;
  readonly basis: DiffBasis;
  readonly ignoreWhitespace: boolean;
  readonly sourceFingerprint: string;
  readonly stateVersion: number;
  readonly indexVersion: number;
}

/** 在创建 Hunk 回调时就地冻结的不可变完整 Diff 身份（独立保留仓库会话代次与文件选择代次，R2-P1-01） */
export interface BoundHunkDiffIdentity {
  readonly diffIdentity: string;
  readonly repoId: string;
  readonly repoPath: string;
  readonly displayPath: string;
  readonly basis: DiffBasis;
  readonly ignoreWhitespace: boolean;
  readonly sourceFingerprint: string;
  readonly expectedStateVersion: number;
  readonly expectedIndexVersion: number;
  /** 仓库级会话代次（兼容既有 selectionGeneration 字段，绝不覆盖文件选择代次） */
  readonly selectionGeneration: number;
  /** 独立保留的仓库会话代次 */
  readonly repoSelectionGeneration: number;
  /** 独立保留的文件/目标选择代次（同仓 A→B→A 切回必递增） */
  readonly fileSelectionGeneration: number;
  /** 控制器/视图真正接纳当前 Diff 批次的单调递增代次（区分同版本同指纹的新旧加载批次，R3-P1-03） */
  readonly acceptedDiffGeneration: number;
  readonly sessionKey: string;
}

/** 构造绑定完整 Diff 身份（含双代次、加载批次代次、路径、基准、指纹与双版本）的唯一键，用于模板 {#key} 重挂载与旧身份作废 */
export function buildBoundHunkIdentityKey(
  bound: BoundHunkDiffIdentity | null,
): string {
  if (bound === null) {
    return '';
  }
  return [
    bound.sessionKey,
    bound.repoId,
    bound.repoSelectionGeneration,
    bound.fileSelectionGeneration,
    bound.acceptedDiffGeneration,
    bound.repoPath,
    bound.basis,
    bound.ignoreWhitespace ? 'iw1' : 'iw0',
    bound.sourceFingerprint,
    bound.expectedStateVersion,
    bound.expectedIndexVersion,
    bound.diffIdentity,
  ].join('|');
}

/** 当前 Diff 对应的真实 Hunk 局部写能力评估结果（P2-W2B-01） */
export interface HunkDiffCapabilityEvaluation {
  readonly isUntrackedFile: boolean;
  readonly isIntentToAdd: boolean;
  readonly isOversizedUntracked: boolean;
  readonly allowedActions: readonly HunkAction[];
  readonly untrackedDiscardHint: string | null;
  readonly unsupportedNotice: string | null;
}

/** 单个 Hunk 按钮视图模型 */
export interface HunkActionItem {
  readonly action: HunkAction;
  readonly label: string;
  readonly pendingLabel: string;
  readonly ariaLabel: string;
  readonly destructive: boolean;
  readonly disabled: boolean;
  readonly disabledReason: string | null;
}

/** 待用户二次确认的 Discard Hunk 状态（绑定当次打开的不可变令牌、完整 Diff 身份与目标快照，R3-P1-01） */
export interface PendingHunkDiscard {
  readonly confirmToken: string;
  readonly diffIdentity: string;
  readonly bound: BoundHunkDiffIdentity;
  readonly target: HunkHeaderTarget;
  readonly context: HunkActionContext;
}

/** Hunk 局部写反馈语义级别 */
export type HunkActionFeedbackLevel = 'success' | 'warning' | 'error';

/** Hunk 局部写终态分类（严格区分成功、明确拒写、写入完成但刷新失败、结果不确定需恢复） */
export type HunkActionOutcomeKind =
  | 'success'
  | 'rejected'
  | 'write_succeeded_refresh_failed'
  | 'uncertain_needs_recovery'
  | 'cancelled'
  | 'external_lock'
  | 'error';

/** Hunk 局部写执行结果反馈载荷 */
export interface HunkActionFeedback {
  readonly level: HunkActionFeedbackLevel;
  readonly title: string;
  readonly message: string;
  readonly staleInvalidated: boolean;
  readonly needsRecovery?: boolean;
  readonly outcomeKind?: HunkActionOutcomeKind;
  readonly errorCode?: CommandErrorCode | null;
  readonly repoId?: string | null;
  readonly selectionGeneration?: number | null;
}

/** Hunk 局部写失败前校验拦截原因 */
export type HunkRequestBuildFailureReason =
  | 'ignore_whitespace'
  | 'invalid_basis_action'
  | 'stale_selection'
  | 'invalid_request';

/** 构造并校验 ApplyHunkRequest 的结果联合类型 */
export type BuildApplyHunkRequestResult =
  | {
      readonly ok: true;
      readonly request: ApplyHunkRequest;
    }
  | {
      readonly ok: false;
      readonly reason: HunkRequestBuildFailureReason;
      readonly message: string;
    };

/** Hunk 局部写执行器签名（允许注入自定义处理器或走默认 repoApplyHunk IPC） */
export type HunkApplyExecutor = (
  request: ApplyHunkRequest,
) => Promise<RepoSnapshot | void>;

/** Hunk 请求刷新原因 */
export type HunkRefreshReason = 'applied' | 'stale' | 'failed' | 'recovery';

/** Hunk 刷新回调附加目标仓库上下文（用于按原始仓/代次校验刷新，防跨仓污染） */
export interface HunkRefreshContext {
  readonly repoId: string;
  readonly selectionGeneration?: number;
}

/** 单调计数器，确保同毫秒连续 Hunk 写入的 operationId 严格唯一 */
let hunkOperationSeq = 0;

/** 生成唯一 Hunk 局部写操作标识 */
export function generateHunkOperationId(action: HunkAction): string {
  hunkOperationSeq += 1;
  const suffix = action.toLowerCase();
  const maybeCrypto = globalThis.crypto;
  if (maybeCrypto && typeof maybeCrypto.randomUUID === 'function') {
    return `hunk-${suffix}-${hunkOperationSeq}-${maybeCrypto.randomUUID()}`;
  }
  const randomPart = Math.random().toString(36).slice(2, 10);
  return `hunk-${suffix}-${Date.now()}-${hunkOperationSeq}-${randomPart}`;
}

/** 按 Diff 基准返回允许展示的 Hunk 局部动作列表（Unstaged: Stage/Discard；Staged: Unstage；Commit: 空） */
export function resolveHunkActionsForBasis(
  basis: DiffBasis,
): readonly HunkAction[] {
  if (basis === 'Unstaged') {
    return ['Stage', 'Discard'];
  }
  if (basis === 'Staged') {
    return ['Unstage'];
  }
  return [];
}

/** 返回 Hunk 局部动作的中文按钮文案 */
export function getHunkActionLabel(action: HunkAction): string {
  switch (action) {
    case 'Stage':
      return '暂存区块';
    case 'Unstage':
      return '取消暂存';
    case 'Discard':
      return '丢弃区块';
  }
}

/** 返回 Hunk 局部动作执行中的中文状态文案 */
export function getHunkActionPendingLabel(action: HunkAction): string {
  switch (action) {
    case 'Stage':
      return '暂存中…';
    case 'Unstage':
      return '取消暂存中…';
    case 'Discard':
      return '丢弃中…';
  }
}

/** 判断指定基准与动作组合是否合法 */
export function isValidHunkBasisAction(
  basis: DiffBasis,
  action: HunkAction,
): boolean {
  if (basis === 'Unstaged') {
    return action === 'Stage' || action === 'Discard';
  }
  if (basis === 'Staged') {
    return action === 'Unstage';
  }
  return false;
}

/**
 * 结合当前 DiffResponse 与 FileStatusEntry 评估真实的 Hunk 局部写能力（P2-W2B-01）：
 * - 普通未跟踪文本文件（及 git add -N 意图新增文件）：Unstaged 下保留可用的 Stage Hunk，隐藏后端必拒的 Discard Hunk 并提供废纸篓引导；
 * - 超大未跟踪文本摘要（OversizedText / GiantTextSummary，即未跟踪且 `summaryOnly: true`）：后端明确不支持单块补丁构造，不暴露任何局部写入按钮；
 * - Commit 只读基准与非 Text 差异：零局部写入能力。
 */
export function evaluateHunkCapabilitiesForDiff(params: {
  readonly diff: DiffResponse | null;
  readonly fileStatus?: FileStatusEntry | null;
  readonly basis?: DiffBasis;
}): HunkDiffCapabilityEvaluation {
  const { diff, fileStatus } = params;
  const effectiveBasis = params.basis ?? diff?.basis ?? 'Commit';

  if (
    diff === null ||
    diff.kind !== 'Text' ||
    diff.basis === 'Commit' ||
    effectiveBasis === 'Commit'
  ) {
    return {
      isUntrackedFile: false,
      isIntentToAdd: false,
      isOversizedUntracked: false,
      allowedActions: [],
      untrackedDiscardHint: null,
      unsupportedNotice: null,
    };
  }

  const matchedFileStatus =
    fileStatus !== null &&
    fileStatus !== undefined &&
    fileStatus.repoPath === diff.repoPath
      ? fileStatus
      : null;

  const isUntrackedByStatus =
    matchedFileStatus !== null &&
    !matchedFileStatus.isConflicted &&
    matchedFileStatus.worktreeStatus === 'Untracked';

  const isIntentToAddByStatus =
    matchedFileStatus !== null &&
    !matchedFileStatus.isConflicted &&
    matchedFileStatus.indexStatus === 'Unmodified' &&
    matchedFileStatus.worktreeStatus === 'Added';

  // 未传 fileStatus 时，Unstaged 下旧侧模式与旧路径均为空且新侧存在仅出现在未跟踪或 intent-to-add 文件
  const isUntrackedOrItaByDiff =
    matchedFileStatus === null &&
    diff.basis === 'Unstaged' &&
    diff.oldMode === null &&
    diff.oldPath === null &&
    diff.newMode !== null;

  const isUntrackedFile = isUntrackedByStatus || isUntrackedOrItaByDiff;
  const isIntentToAdd = isIntentToAddByStatus;
  const isOversizedUntracked = isUntrackedFile && diff.summaryOnly === true;

  if (isOversizedUntracked) {
    return {
      isUntrackedFile: true,
      isIntentToAdd,
      isOversizedUntracked: true,
      allowedActions: [],
      untrackedDiscardHint: null,
      unsupportedNotice: OVERSIZED_UNTRACKED_HUNK_BLOCK_MESSAGE,
    };
  }

  if (effectiveBasis === 'Staged') {
    return {
      isUntrackedFile,
      isIntentToAdd,
      isOversizedUntracked: false,
      allowedActions: ['Unstage'],
      untrackedDiscardHint: null,
      unsupportedNotice: null,
    };
  }

  if (effectiveBasis === 'Unstaged') {
    if (isUntrackedFile || isIntentToAdd) {
      return {
        isUntrackedFile,
        isIntentToAdd,
        isOversizedUntracked: false,
        allowedActions: ['Stage'],
        untrackedDiscardHint: UNTRACKED_HUNK_DISCARD_GUIDE_MESSAGE,
        unsupportedNotice: null,
      };
    }
    return {
      isUntrackedFile: false,
      isIntentToAdd: false,
      isOversizedUntracked: false,
      allowedActions: ['Stage', 'Discard'],
      untrackedDiscardHint: null,
      unsupportedNotice: null,
    };
  }

  return {
    isUntrackedFile,
    isIntentToAdd,
    isOversizedUntracked: false,
    allowedActions: [],
    untrackedDiscardHint: null,
    unsupportedNotice: null,
  };
}

/**
 * 逐项比对回调冻结身份与当前展示 Diff 实时身份（R2-P1-01）：
 * - 同时严格核验仓库会话代次与文件选择代次（任一变化即视为身份失效）；
 * - 任一字段失配即返回 false，严禁将旧回调与当前活动 Diff 的新指纹/新版本重新组合。
 */
export function isBoundHunkIdentityMatching(
  bound: BoundHunkDiffIdentity,
  current: BoundHunkDiffIdentity | null,
  target?: Pick<
    HunkHeaderTarget,
    | 'hunkId'
    | 'hunkIndex'
    | 'boundRepoId'
    | 'boundRepoPath'
    | 'boundBasis'
    | 'boundSourceFingerprint'
    | 'boundExpectedStateVersion'
    | 'boundExpectedIndexVersion'
    | 'boundRepoSelectionGeneration'
    | 'boundFileSelectionGeneration'
    | 'boundAcceptedDiffGeneration'
  >,
): boolean {
  if (current === null) {
    return false;
  }
  if (
    bound.diffIdentity !== current.diffIdentity ||
    bound.repoId !== current.repoId ||
    bound.repoPath !== current.repoPath ||
    bound.basis !== current.basis ||
    bound.ignoreWhitespace !== current.ignoreWhitespace ||
    bound.sourceFingerprint !== current.sourceFingerprint ||
    bound.expectedStateVersion !== current.expectedStateVersion ||
    bound.expectedIndexVersion !== current.expectedIndexVersion ||
    bound.selectionGeneration !== current.selectionGeneration ||
    bound.repoSelectionGeneration !== current.repoSelectionGeneration ||
    bound.fileSelectionGeneration !== current.fileSelectionGeneration ||
    bound.acceptedDiffGeneration !== current.acceptedDiffGeneration ||
    bound.sessionKey !== current.sessionKey
  ) {
    return false;
  }
  if (target !== undefined) {
    if (
      !Number.isSafeInteger(target.hunkIndex) ||
      target.hunkIndex < 0 ||
      target.hunkId !== `hunk-${target.hunkIndex}`
    ) {
      return false;
    }
    if (
      target.boundRepoId !== undefined &&
      target.boundRepoId !== current.repoId
    ) {
      return false;
    }
    if (
      target.boundRepoPath !== undefined &&
      target.boundRepoPath !== current.repoPath
    ) {
      return false;
    }
    if (
      target.boundBasis !== undefined &&
      target.boundBasis !== current.basis
    ) {
      return false;
    }
    if (
      target.boundSourceFingerprint !== undefined &&
      target.boundSourceFingerprint !== current.sourceFingerprint
    ) {
      return false;
    }
    if (
      target.boundExpectedStateVersion !== undefined &&
      target.boundExpectedStateVersion !== current.expectedStateVersion
    ) {
      return false;
    }
    if (
      target.boundExpectedIndexVersion !== undefined &&
      target.boundExpectedIndexVersion !== current.expectedIndexVersion
    ) {
      return false;
    }
    if (
      target.boundRepoSelectionGeneration !== undefined &&
      target.boundRepoSelectionGeneration !== current.repoSelectionGeneration
    ) {
      return false;
    }
    if (
      target.boundFileSelectionGeneration !== undefined &&
      target.boundFileSelectionGeneration !== current.fileSelectionGeneration
    ) {
      return false;
    }
    if (
      target.boundAcceptedDiffGeneration !== undefined &&
      target.boundAcceptedDiffGeneration !== current.acceptedDiffGeneration
    ) {
      return false;
    }
  }
  return true;
}

/** 将已通过校验的不可变绑定身份转换为标准 HunkActionContext */
export function toHunkActionContextFromBound(
  bound: BoundHunkDiffIdentity,
): HunkActionContext {
  return {
    repoId: bound.repoId,
    repoPath: bound.repoPath,
    displayPath: bound.displayPath,
    basis: bound.basis,
    ignoreWhitespace: bound.ignoreWhitespace,
    sourceFingerprint: bound.sourceFingerprint,
    stateVersion: bound.expectedStateVersion,
    indexVersion: bound.expectedIndexVersion,
  };
}

/** 构建单个 Hunk 头部的按钮视图模型列表 */
export function buildHunkActionItems(params: {
  basis: DiffBasis;
  hunkTitle: string;
  ignoreWhitespace: boolean;
  busy: boolean;
  pendingAction: HunkAction | null;
  disabledReason?: string | null;
  allowedActions?: readonly HunkAction[];
}): HunkActionItem[] {
  const basisActions = resolveHunkActionsForBasis(params.basis);
  const actions =
    params.allowedActions !== undefined
      ? basisActions.filter((action) => params.allowedActions!.includes(action))
      : basisActions;
  if (actions.length === 0) {
    return [];
  }

  return actions.map((action) => {
    const label = getHunkActionLabel(action);
    const pendingLabel = getHunkActionPendingLabel(action);
    const isThisPending = params.pendingAction === action;
    let disabled = false;
    let disabledReason: string | null = null;

    if (params.ignoreWhitespace) {
      disabled = true;
      disabledReason = IGNORE_WHITESPACE_HUNK_BLOCK_MESSAGE;
    } else if (params.busy) {
      disabled = true;
      disabledReason = isThisPending
        ? `正在执行${label}，请稍候。`
        : '当前有仓库写操作正在执行，请稍候。';
    } else if (
      typeof params.disabledReason === 'string' &&
      params.disabledReason.trim().length > 0
    ) {
      disabled = true;
      disabledReason = params.disabledReason.trim();
    }

    return {
      action,
      label,
      pendingLabel,
      ariaLabel: `${label} ${params.hunkTitle}`,
      destructive: action === 'Discard',
      disabled,
      disabledReason,
    };
  });
}

/**
 * 校验当前上下文并构造完整的 ApplyHunkRequest 载荷：
 * - 忽略空白开启时一律硬拦截；
 * - Commit 只读基准或基准/动作不匹配一律拒绝；
 * - 来源指纹、hunkId/hunkIndex 或版本号缺失/漂移时标记为 stale_selection，通知调用方立即作废旧选区并刷新。
 */
export function buildValidatedApplyHunkRequest(params: {
  context: HunkActionContext;
  target: Pick<HunkHeaderTarget, 'hunkId' | 'hunkIndex'>;
  action: HunkAction;
  operationId?: string;
}): BuildApplyHunkRequestResult {
  const { context, target, action } = params;

  if (context.ignoreWhitespace) {
    return {
      ok: false,
      reason: 'ignore_whitespace',
      message: IGNORE_WHITESPACE_HUNK_BLOCK_MESSAGE,
    };
  }

  if (!isValidHunkBasisAction(context.basis, action)) {
    return {
      ok: false,
      reason: 'invalid_basis_action',
      message:
        context.basis === 'Commit'
          ? '历史提交只读差异不支持执行 Hunk 局部写入。'
          : `当前对比基准（${context.basis}）不支持执行 ${getHunkActionLabel(action)} 操作。`,
    };
  }

  const expectedHunkId = `hunk-${target.hunkIndex}`;
  const hasValidFingerprint =
    typeof context.sourceFingerprint === 'string' &&
    context.sourceFingerprint.trim().length > 0;
  const hasValidVersions =
    Number.isSafeInteger(context.stateVersion) &&
    context.stateVersion >= 1 &&
    Number.isSafeInteger(context.indexVersion) &&
    context.indexVersion >= 1;
  const hasValidHunkMeta =
    Number.isSafeInteger(target.hunkIndex) &&
    target.hunkIndex >= 0 &&
    typeof target.hunkId === 'string' &&
    target.hunkId === expectedHunkId;

  if (!hasValidFingerprint || !hasValidVersions || !hasValidHunkMeta) {
    return {
      ok: false,
      reason: 'stale_selection',
      message:
        '当前 Hunk 选区或来源指纹已缺失/过期，已作废旧选区并触发刷新，请核对最新差异后重试。',
    };
  }

  const request: ApplyHunkRequest = {
    repoId: context.repoId,
    repoPath: context.repoPath,
    basis: context.basis,
    action,
    hunkIndex: target.hunkIndex,
    hunkId: target.hunkId,
    sourceFingerprint: context.sourceFingerprint,
    ignoreWhitespace: false,
    operationId: params.operationId ?? generateHunkOperationId(action),
    expectedStateVersion: context.stateVersion,
    expectedIndexVersion: context.indexVersion,
  };

  const validation = validateApplyHunkRequest(request);
  if (!validation.ok) {
    return {
      ok: false,
      reason: 'invalid_request',
      message: validation.errors.join('；'),
    };
  }

  return { ok: true, request };
}

/** 从结构化 CommandError.details 提取写后恢复与重扫失败信息（P1-W2B-07） */
export function extractHunkErrorRecoveryDetails(error: CommandError): {
  readonly needsRecovery: boolean;
  readonly writeSucceeded: boolean;
  readonly refreshFailed: boolean;
  readonly rescanError: string | null;
} {
  if (error.details === null || typeof error.details !== 'object') {
    return {
      needsRecovery: false,
      writeSucceeded: false,
      refreshFailed: false,
      rescanError: null,
    };
  }
  const rawRescanError: unknown = Reflect.get(error.details, 'rescanError');
  const rescanError =
    typeof rawRescanError === 'string' && rawRescanError.trim().length > 0
      ? rawRescanError.trim()
      : null;
  const refreshFailed = Reflect.get(error.details, 'refreshFailed') === true;
  const needsRecovery =
    Reflect.get(error.details, 'needsRecovery') === true ||
    rescanError !== null ||
    refreshFailed;
  const writeSucceeded = Reflect.get(error.details, 'writeSucceeded') === true;
  return {
    needsRecovery,
    writeSucceeded,
    refreshFailed,
    rescanError,
  };
}

/** 识别结构化错误中的明确版本/凭据过期拒写证据（绝不以版本推进单独推定，R2-P1-05） */
function hasExplicitStructuredHunkRejectionEvidence(
  error: CommandError,
): boolean {
  if (error.details === null || typeof error.details !== 'object') {
    return false;
  }
  const candidates = [
    Reflect.get(error.details, 'reason'),
    Reflect.get(error.details, 'code'),
    Reflect.get(error.details, 'errorKind'),
    Reflect.get(error.details, 'rejectionReason'),
  ];
  return candidates.some(
    (value) =>
      typeof value === 'string' &&
      /^(?:VersionMismatch|StaleToken|StaleState|FingerprintMismatch|version_mismatch|stale_token|stale_state|fingerprint_mismatch)$/i.test(
        value.trim(),
      ),
  );
}

/** 识别写入结果不确定/需人工核对的原子交换或回滚失败类 IoError（R2-P1-05） */
function isUncertainHunkIoError(error: CommandError): boolean {
  const msg = error.message ?? '';
  if (
    /SWAP_VERIFY_IO_ERROR|ROLLBACK_FAILED|REPLACE_PARTIAL_FAILURE|SWAP_CONCURRENT_TARGET_CHANGED/.test(
      msg,
    ) ||
    /反向原子换回失败|原子交换已完成但读取校验发生|部分替换异常|已停止回滚并保留双方文件/.test(
      msg,
    )
  ) {
    return true;
  }
  if (error.details !== null && typeof error.details === 'object') {
    if (
      Reflect.get(error.details, 'uncertainOutcome') === true ||
      Reflect.get(error.details, 'rollbackFailed') === true
    ) {
      return true;
    }
  }
  return false;
}

/**
 * 识别后端错误语义性质（P1-W2B-06 / P1-W2B-07 / R2-P1-05）：
 * 彻底解耦三个独立维度：
 * 1. 是否需要刷新视图（`hasVersionAdvancement` / `shouldInvalidateAndRefresh`）；
 * 2. 是否有明确拒写证据（`hasExplicitRejectionEvidence` / `isStale`，仅凭明确错误码或结构化字段，绝不因版本推进把 GitCliFailed 或不确定 IoError 误报为版本/凭据过期）；
 * 3. 写入结果是否不确定/需人工核对（`isUncertainOutcome` / `needsRecovery`）。
 */
export function classifyHunkErrorNature(
  error: CommandError,
  expectedVersions?: {
    readonly expectedStateVersion: number;
    readonly expectedIndexVersion: number;
  },
): {
  readonly needsRecovery: boolean;
  readonly writeSucceeded: boolean;
  readonly refreshFailed: boolean;
  readonly rescanError: string | null;
  readonly hasVersionAdvancement: boolean;
  readonly isCapabilityChanged: boolean;
  readonly hasExplicitRejectionEvidence: boolean;
  readonly isUncertainOutcome: boolean;
  readonly isStale: boolean;
  readonly isApplyFailure: boolean;
  readonly shouldInvalidateAndRefresh: boolean;
} {
  const recovery = extractHunkErrorRecoveryDetails(error);
  const uncertainIo = isUncertainHunkIoError(error);
  const effectiveNeedsRecovery = recovery.needsRecovery || uncertainIo;
  const isUncertainOutcome =
    uncertainIo ||
    (recovery.needsRecovery && !recovery.writeSucceeded && !recovery.refreshFailed);

  const hasVersionAdvancement =
    expectedVersions !== undefined &&
    ((typeof error.latestStateVersion === 'number' &&
      error.latestStateVersion > expectedVersions.expectedStateVersion) ||
      (typeof error.latestIndexVersion === 'number' &&
        error.latestIndexVersion > expectedVersions.expectedIndexVersion));

  const lowerMsg = (error.message ?? '').toLowerCase();
  const isCapabilityChanged =
    error.code === 'InvalidInput' &&
    (/no unstaged or conflicted files are available to stage/.test(lowerMsg) ||
      /no staged changes are available to unstage/.test(lowerMsg) ||
      /没有可暂存|无可暂存|没有可取消暂存|无可取消暂存|工作区已无.*变更|暂存区已无.*变更/.test(
        lowerMsg,
      ));

  const isApplyFailure =
    !effectiveNeedsRecovery &&
    (error.code === 'GitCliFailed' ||
      /git apply|patch does not apply|corrupt patch|patch failed|补丁|应用失败/.test(
        lowerMsg,
      ));

  const matchesExplicitStaleMessage =
    /stale|fingerprint|指纹|过期|version mismatch|版本不匹配|版本已变化|外部修改|已不存在|hunkid/.test(
      lowerMsg,
    );

  const hasExplicitRejectionEvidence =
    !effectiveNeedsRecovery &&
    !isApplyFailure &&
    (isCapabilityChanged ||
      error.code === 'StaleState' ||
      hasExplicitStructuredHunkRejectionEvidence(error) ||
      (error.code === 'InvalidInput' &&
        (hasVersionAdvancement || matchesExplicitStaleMessage)));

  const isStale = hasExplicitRejectionEvidence;

  return {
    needsRecovery: effectiveNeedsRecovery,
    writeSucceeded: recovery.writeSucceeded,
    refreshFailed: recovery.refreshFailed,
    rescanError: recovery.rescanError,
    hasVersionAdvancement,
    isCapabilityChanged,
    hasExplicitRejectionEvidence,
    isUncertainOutcome,
    isStale,
    isApplyFailure,
    shouldInvalidateAndRefresh:
      effectiveNeedsRecovery || isStale || isApplyFailure || hasVersionAdvancement,
  };
}

/**
 * 将 Hunk 局部写入失败错误转化为清晰中文提示（P1-W2B-06 / P1-W2B-07 / R2-P1-05）：
 * - 严格区分：明确拒写 / 补丁应用失败 / 写入已完成但刷新失败 / 结果不确定需人工核对与恢复；
 * - 刷新成功前绝不提前宣称“已刷新最新差异”；
 * - 绝不因附带版本推进而把 GitCliFailed 或不确定 IoError 误报为版本/凭据过期；
 * - 绝不降级全文件覆盖。
 */
export function classifyHunkApplyError(
  error: CommandError,
  action: HunkAction,
  displayPath: string,
  expectedVersions?: {
    readonly expectedStateVersion: number;
    readonly expectedIndexVersion: number;
  },
): HunkActionFeedback {
  const actionLabel = getHunkActionLabel(action);
  const nature = classifyHunkErrorNature(error, expectedVersions);

  if (nature.needsRecovery) {
    if (nature.writeSucceeded || nature.refreshFailed) {
      return {
        level: 'warning',
        title: `${actionLabel}已完成，但仓库状态刷新失败`,
        message: `对「${displayPath}」的${actionLabel}已执行，但写后重扫刷新仓库状态失败（${nature.rescanError ?? error.message}）。正在尝试补偿刷新，恢复完成前请勿重复提交。`,
        staleInvalidated: true,
        needsRecovery: true,
        outcomeKind: 'write_succeeded_refresh_failed',
        errorCode: error.code,
      };
    }
    return {
      level: 'error',
      title: `${actionLabel}结果不确定（需人工核对与刷新恢复）`,
      message: `对「${displayPath}」执行${actionLabel}后无法确认写入最终结果，请先依据诊断信息核对仓库与文件状态（${error.message}${nature.rescanError ? `；重扫错误：${nature.rescanError}` : ''}）。正在尝试补偿刷新，恢复完成前请勿盲目重复提交。`,
      staleInvalidated: true,
      needsRecovery: true,
      outcomeKind: 'uncertain_needs_recovery',
      errorCode: error.code,
    };
  }

  if (error.code === 'Cancelled') {
    return {
      level: 'warning',
      title: `${actionLabel}已取消`,
      message: `已取消对「${displayPath}」的${actionLabel}操作，仓库状态未做整文件覆盖。`,
      staleInvalidated: false,
      needsRecovery: false,
      outcomeKind: 'cancelled',
      errorCode: error.code,
    };
  }

  if (error.code === 'ExternalLock') {
    return {
      level: 'error',
      title: '检测到外部 Git 锁文件',
      message: `无法对「${displayPath}」执行${actionLabel}：${error.message}。请等待外部 Git 进程结束后重试。`,
      staleInvalidated: false,
      needsRecovery: false,
      outcomeKind: 'external_lock',
      errorCode: error.code,
    };
  }

  if (nature.isApplyFailure) {
    return {
      level: 'error',
      title: `${actionLabel}补丁应用失败（已保护原有改动）`,
      message: `对「${displayPath}」执行局部补丁应用失败，已作废旧选区，绝不降级执行整文件覆盖，需要刷新最新差异。详情：${error.message}`,
      staleInvalidated: true,
      needsRecovery: false,
      outcomeKind: 'rejected',
      errorCode: error.code,
    };
  }

  if (nature.isStale) {
    return {
      level: 'warning',
      title: 'Diff 选区或版本已过期（已拒绝写入）',
      message: `文件「${displayPath}」的内容、暂存区能力或版本已发生变化，已作废旧选区，未执行整文件覆盖，需要刷新最新差异。详情：${error.message}`,
      staleInvalidated: true,
      needsRecovery: false,
      outcomeKind: 'rejected',
      errorCode: error.code,
    };
  }

  return {
    level: 'error',
    title: `${actionLabel}失败`,
    message: `对「${displayPath}」执行${actionLabel}失败 [${error.code}]：${error.message}`,
    staleInvalidated: nature.hasVersionAdvancement,
    needsRecovery: false,
    outcomeKind: 'error',
    errorCode: error.code,
  };
}

/** 根据补偿刷新实际结果生成最终展示的 Hunk 反馈（绝不在刷新未完成、失败或无刷新处理器时宣称“已刷新最新差异”，R2-P1-03） */
export function finalizeHunkFeedbackAfterRefresh(
  baseFeedback: HunkActionFeedback,
  refreshOutcome: {
    readonly ok: boolean;
    readonly errorMessage?: string | null;
    readonly selectionCleared?: boolean;
  },
): HunkActionFeedback {
  if (refreshOutcome.ok) {
    if (baseFeedback.needsRecovery) {
      return {
        ...baseFeedback,
        level: 'warning',
        message: refreshOutcome.selectionCleared
          ? `${baseFeedback.message} 已完成补偿刷新，当前目标文件已无剩余待操作变更。`
          : `${baseFeedback.message} 已完成补偿刷新并恢复仓库最新状态，请核对最新差异后再决定是否继续操作。`,
        needsRecovery: false,
      };
    }
    if (baseFeedback.staleInvalidated) {
      return {
        ...baseFeedback,
        message: refreshOutcome.selectionCleared
          ? `${baseFeedback.message} 已刷新仓库状态，目标选区已清空（无剩余待操作变更）。`
          : `${baseFeedback.message} 已刷新最新差异，请核对后重试。`,
      };
    }
    return baseFeedback;
  }

  const errSuffix =
    typeof refreshOutcome.errorMessage === 'string' &&
    refreshOutcome.errorMessage.trim().length > 0
      ? `（${refreshOutcome.errorMessage.trim()}）`
      : '';
  return {
    ...baseFeedback,
    level: 'error',
    title: baseFeedback.needsRecovery
      ? `${baseFeedback.title}（自动恢复刷新失败）`
      : `${baseFeedback.title}（自动刷新失败）`,
    message: `${baseFeedback.message} 自动补偿刷新失败${errSuffix}，当前展示的差异可能已过时，请先手动点击刷新核对仓库状态，在恢复完成前请勿盲目重复提交。`,
    needsRecovery: true,
  };
}

/** 构造 Hunk 局部写入成功后的中文反馈 */
export function buildHunkApplySuccessFeedback(params: {
  action: HunkAction;
  displayPath: string;
  hunkTitle: string;
  nextStateVersion?: number | null;
}): HunkActionFeedback {
  const actionLabel = getHunkActionLabel(params.action);
  const versionSuffix =
    typeof params.nextStateVersion === 'number'
      ? `（state v${params.nextStateVersion}）`
      : '';
  return {
    level: 'success',
    title: `${actionLabel}完成`,
    message: `已对「${params.displayPath}」的 ${params.hunkTitle} 完成${actionLabel}${versionSuffix}。`,
    staleInvalidated: false,
    needsRecovery: false,
    outcomeKind: 'success',
    errorCode: null,
  };
}

/**
 * 程序化安全执行 Hunk 局部写入（UI 点击与单测程序调用共用同一守卫）：
 * - `ignoreWhitespace === true` 时在发往 IPC 前硬拦截，绝不调用 `executor` / `repoApplyHunk`；
 * - 上下文缺失/过期、后端版本推进、能力变化、apply 失败或写后重扫失败时返回 `shouldRefresh: true` 并附带清晰中文提示。
 */
export async function executeHunkActionSafely(params: {
  context: HunkActionContext;
  target: HunkHeaderTarget;
  action: HunkAction;
  executor?: HunkApplyExecutor;
  operationId?: string;
}): Promise<{
  readonly ok: boolean;
  readonly snapshot?: RepoSnapshot;
  readonly request?: ApplyHunkRequest;
  readonly shouldRefresh: boolean;
  readonly needsRecovery: boolean;
  readonly refreshReason?: HunkRefreshReason;
  readonly feedback: HunkActionFeedback;
}> {
  const built = buildValidatedApplyHunkRequest({
    context: params.context,
    target: params.target,
    action: params.action,
    operationId: params.operationId,
  });

  if (!built.ok) {
    const isStale = built.reason === 'stale_selection';
    return {
      ok: false,
      shouldRefresh: isStale,
      needsRecovery: false,
      refreshReason: isStale ? 'stale' : undefined,
      feedback: {
        level: built.reason === 'ignore_whitespace' ? 'warning' : 'error',
        title:
          built.reason === 'ignore_whitespace'
            ? '忽略空白模式下禁止局部写入'
            : isStale
              ? 'Diff 选区已失效'
              : '无法执行 Hunk 局部写入',
        message: built.message,
        staleInvalidated: isStale,
        needsRecovery: false,
        outcomeKind: 'rejected',
        errorCode: isStale ? 'StaleState' : 'InvalidInput',
      },
    };
  }

  const runExecutor: HunkApplyExecutor = params.executor ?? repoApplyHunk;
  try {
    const result = await runExecutor(built.request);
    const snapshot =
      result !== undefined && typeof result === 'object' ? result : undefined;
    return {
      ok: true,
      snapshot,
      request: built.request,
      shouldRefresh: true,
      needsRecovery: false,
      refreshReason: 'applied',
      feedback: buildHunkApplySuccessFeedback({
        action: params.action,
        displayPath: params.context.displayPath,
        hunkTitle: params.target.title,
        nextStateVersion: snapshot?.stateVersion ?? null,
      }),
    };
  } catch (err) {
    const normalized = normalizeCommandError(err);
    const expectedVersions = {
      expectedStateVersion: built.request.expectedStateVersion,
      expectedIndexVersion: built.request.expectedIndexVersion,
    };
    const nature = classifyHunkErrorNature(normalized, expectedVersions);
    return {
      ok: false,
      request: built.request,
      shouldRefresh: nature.shouldInvalidateAndRefresh,
      needsRecovery: nature.needsRecovery,
      refreshReason: nature.needsRecovery
        ? 'recovery'
        : nature.isStale
          ? 'stale'
          : nature.isApplyFailure || nature.hasVersionAdvancement
            ? 'failed'
            : undefined,
      feedback: classifyHunkApplyError(
        normalized,
        params.action,
        params.context.displayPath,
        expectedVersions,
      ),
    };
  }
}
