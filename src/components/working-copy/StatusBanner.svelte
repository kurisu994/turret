<script module lang="ts">
  // 仓库状态横幅纯逻辑模型、按钮门控与异步动作防假成功协调器（供组件与单元测试共用）
  import {
    normalizeCommandError,
    type CommandError,
    type CommandErrorCode,
    type RepoOperationKind,
    type RepoSnapshot,
  } from '$lib/ipc';

  /** 进行中仓库操作出口动作类型 */
  export type OperationExitActionKind = 'continue' | 'skip' | 'abort';

  /** 横幅视觉语义级别 */
  export type StatusBannerTone = 'info' | 'warning' | 'danger';

  /** 进行中操作单个出口按钮的渲染与门控描述 */
  export interface OperationButtonDescriptor {
    action: OperationExitActionKind;
    label: string;
    enabled: boolean;
    visible: boolean;
    disabledReason: string | null;
  }

  /** Unborn HEAD（空仓首提）横幅模型 */
  export interface UnbornBannerModel {
    visible: true;
    branchLabel: string;
    headline: string;
    description: string;
  }

  /** Detached HEAD（分离头指针）常驻提示模型 */
  export interface DetachedBannerModel {
    visible: true;
    shortOid: string | null;
    fullOid: string | null;
    headline: string;
    description: string;
    canCreateBranch: boolean;
    createBranchDisabledReason: string | null;
  }

  /** 进行中仓库操作（Merge / Rebase / Cherry-pick / Revert）横幅模型 */
  export interface ActiveOperationBannerModel {
    visible: true;
    kind: Exclude<RepoOperationKind, 'None'>;
    title: string;
    progressText: string | null;
    step: number | null;
    total: number | null;
    conflictCount: number;
    conflictedPaths: string[];
    hasConflicts: boolean;
    canOpenInEditor: boolean;
    openEditorDisabledReason: string | null;
    buttons: OperationButtonDescriptor[];
  }

  /** 无进行中流程（operationKind === 'None'）时的独立冲突提示横幅模型（如 stash apply 冲突） */
  export interface StandaloneConflictBannerModel {
    visible: true;
    title: string;
    description: string;
    conflictCount: number;
    conflictedPaths: string[];
    canOpenInEditor: boolean;
    openEditorDisabledReason: string | null;
  }

  /** 结构化错误展示区模型 */
  export interface BannerErrorModel {
    code: CommandErrorCode;
    message: string;
    retryable: boolean;
    canRetry: boolean;
    retryDisabledReason: string | null;
    operationId: string | null;
    latestStateVersion: number | null;
    latestIndexVersion: number | null;
    guidance: string;
  }

  /** 横幅各交互按钮外部处理器的可用性（缺省视为可用，便于纯模型计算与向后兼容） */
  export interface StatusBannerHandlerAvailability {
    canCreateBranchAtHead?: boolean;
    canContinueOperation?: boolean;
    canSkipOperation?: boolean;
    canAbortOperation?: boolean;
    canOpenInEditor?: boolean;
    canRetryError?: boolean;
  }

  /** StatusBanner 完整视图模型 */
  export interface StatusBannerModel {
    unborn: UnbornBannerModel | null;
    detached: DetachedBannerModel | null;
    operation: ActiveOperationBannerModel | null;
    conflicts: StandaloneConflictBannerModel | null;
    error: BannerErrorModel | null;
    hasVisibleBanner: boolean;
    primaryTone: StatusBannerTone | null;
  }

  /** 状态横幅内可执行动作种类 */
  export type StatusBannerActionKind =
    | OperationExitActionKind
    | 'create_branch'
    | 'open_editor'
    | 'retry';

  /** 与错误重试强绑定的仓库操作上下文快照 */
  export interface StatusBannerOperationContext {
    repoId: string | null;
    operationKind: RepoOperationKind;
    operationToken: string | null;
    stateVersion: number | null;
    indexVersion: number | null;
    headOid: string | null;
  }

  /** 绑定原始错误、仓库与操作上下文的重试目标 */
  export interface StatusBannerRetryTarget {
    action: StatusBannerActionKind;
    targetPath: string | null;
    errorCode: CommandErrorCode;
    errorOperationId: string | null;
    retryable: boolean;
    repoId: string | null;
    operationKind: RepoOperationKind;
    operationToken: string | null;
    stateVersion: number | null;
    indexVersion: number | null;
    headOid: string | null;
  }

  /** 重试动作处理器集合 */
  export interface StatusBannerRetryHandlers {
    onCreateBranchAtHead?: (headOid: string) => void | Promise<void>;
    onContinueOperation?: () => void | Promise<void>;
    onSkipOperation?: () => void | Promise<void>;
    onAbortOperation?: () => void | Promise<void>;
    onOpenInEditor?: (repoPath: string) => void | Promise<void>;
    onRetryError?: (error: CommandError) => void | Promise<void>;
  }

  /** 重试前置校验结论 */
  export interface StatusBannerRetryEligibility {
    allowed: boolean;
    reason: string | null;
  }

  /** execute 调用附加选项（兼容旧 targetPath 字符串入参） */
  export interface StatusBannerExecuteOptions {
    targetPath?: string | null;
    repoId?: string | null;
    operationKind?: RepoOperationKind;
    operationToken?: string | null;
    stateVersion?: number | null;
    indexVersion?: number | null;
    headOid?: string | null;
    context?: StatusBannerOperationContext | null;
  }

  /** 状态横幅异步动作执行快照 */
  export interface StatusBannerActionState {
    generation: number;
    repoId: string | null;
    pendingAction: StatusBannerActionKind | null;
    pendingTargetPath: string | null;
    actionError: CommandError | null;
    lastFailedAction: StatusBannerActionKind | null;
    lastFailedTargetPath: string | null;
    lastFailedContext: StatusBannerRetryTarget | null;
    /** 标记是否发生过虚假成功：本协调器恒保持 false，仅靠外部真实快照驱动状态更新 */
    optimisticSuccessDisplayed: false;
  }

  /** 异步动作执行结果 */
  export interface StatusBannerActionResult {
    ok: boolean;
    skipped: boolean;
    stale: boolean;
    error: CommandError | null;
  }

  /** 状态横幅异步动作协调器接口 */
  export interface StatusBannerActionCoordinator {
    getState(): StatusBannerActionState;
    getGeneration(): number;
    getRepoId(): string | null;
    setRepoId(repoId: string | null): number;
    syncContext(context: StatusBannerOperationContext | null): void;
    execute(
      action: StatusBannerActionKind,
      runner: () => void | Promise<void>,
      targetPathOrOptions?: string | null | StatusBannerExecuteOptions,
    ): Promise<StatusBannerActionResult>;
    retry(
      snapshot: RepoSnapshot | null,
      handlers: StatusBannerRetryHandlers,
      options?: {
        context?: StatusBannerOperationContext | null;
        isBusy?: boolean;
      },
    ): Promise<StatusBannerActionResult>;
    clearError(): void;
    reset(nextRepoId?: string | null): void;
  }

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
        if (
          snapshot.headKind !== 'Detached' ||
          !snapshot.allowedActions.canCreateBranchAtHead ||
          snapshot.headOid === null ||
          snapshot.headOid.trim().length === 0 ||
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
        if (handlers && !hasCustomRetryHandler && !handlers.onOpenInEditor) {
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
    });

    return buttons;
  }

  /** 为结构化 CommandError 生成客观、简洁的中文指引文案 */
  export function getErrorGuidance(error: CommandError): string {
    switch (error.code) {
      case 'ExternalLock':
        return '检测到外部 Git 进程持有锁文件（如 index.lock），未删除锁文件；请等待外部操作结束后重试。';
      case 'StaleState':
        return '仓库状态已在外部发生变化，请刷新快照后重新执行操作。';
      case 'RepoConflict':
        return '工作区仍存在未解决冲突，请先完成冲突解决并暂存。';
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
        const shortOid = formatShortOid(snapshot.headOid);
        const canCreateBranch =
          !isBusy &&
          hasCreateBranchHandler &&
          snapshot.allowedActions.canCreateBranchAtHead &&
          snapshot.headOid !== null &&
          snapshot.headOid.trim().length > 0;

        let createBranchDisabledReason: string | null = null;
        if (isBusy) {
          createBranchDisabledReason = '当前正在执行仓库操作，请稍候';
        } else if (!snapshot.allowedActions.canCreateBranchAtHead || shortOid === null) {
          createBranchDisabledReason = '当前无有效 HEAD 提交，无法在此创建分支';
        } else if (!hasCreateBranchHandler) {
          createBranchDisabledReason = '未绑定创建分支处理器';
        }

        detached = {
          visible: true,
          shortOid,
          fullOid: snapshot.headOid,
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
        };
      } else if (conflictCount > 0) {
        conflicts = {
          visible: true,
          title: '存在未解决的合并冲突',
          description:
            '当前工作区存在未合并冲突文件（如 stash apply 产生的冲突），请先在外部编辑器中解决冲突并暂存。',
          conflictCount,
          conflictedPaths,
          canOpenInEditor,
          openEditorDisabledReason,
        };
      }
    }

    const error: BannerErrorModel | null =
      lastError !== null
        ? {
            code: lastError.code,
            message: lastError.message,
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
            guidance: getErrorGuidance(lastError),
          }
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

  /** 创建状态横幅异步动作协调器：基于仓库代际与请求令牌严格隔离跨仓异步回调，绑定重试上下文并绝不显示假成功 */
  export function createStatusBannerActionCoordinator(
    onStateChange?: (state: StatusBannerActionState) => void,
  ): StatusBannerActionCoordinator {
    let generation = 1;
    let activeRepoId: string | null = null;
    let repoBound = false;
    let nextTokenSeq = 0;
    let activeRequestToken: number | null = null;

    let state: StatusBannerActionState = {
      generation,
      repoId: activeRepoId,
      pendingAction: null,
      pendingTargetPath: null,
      actionError: null,
      lastFailedAction: null,
      lastFailedTargetPath: null,
      lastFailedContext: null,
      optimisticSuccessDisplayed: false,
    };

    const emit = (next: StatusBannerActionState): void => {
      state = next;
      onStateChange?.({ ...state });
    };

    const resetInternal = (nextRepoId?: string | null, bindRepo = false): number => {
      generation += 1;
      if (nextRepoId !== undefined) {
        activeRepoId = nextRepoId;
        if (bindRepo) {
          repoBound = true;
        }
      }
      activeRequestToken = null;
      emit({
        generation,
        repoId: activeRepoId,
        pendingAction: null,
        pendingTargetPath: null,
        actionError: null,
        lastFailedAction: null,
        lastFailedTargetPath: null,
        lastFailedContext: null,
        optimisticSuccessDisplayed: false,
      });
      return generation;
    };

    const resolveExecuteOptions = (
      targetPathOrOptions: string | null | StatusBannerExecuteOptions | undefined,
    ): {
      targetPath: string | null;
      explicitRepoId: string | null | undefined;
      operationKind: RepoOperationKind;
      operationToken: string | null;
      stateVersion: number | null;
      indexVersion: number | null;
      headOid: string | null;
    } => {
      if (
        targetPathOrOptions === undefined ||
        targetPathOrOptions === null ||
        typeof targetPathOrOptions === 'string'
      ) {
        return {
          targetPath: targetPathOrOptions ?? null,
          explicitRepoId: undefined,
          operationKind: 'None',
          operationToken: null,
          stateVersion: null,
          indexVersion: null,
          headOid: null,
        };
      }

      const ctx = targetPathOrOptions.context ?? null;
      const explicitRepoId =
        targetPathOrOptions.repoId !== undefined
          ? targetPathOrOptions.repoId
          : ctx !== null
            ? ctx.repoId
            : undefined;

      return {
        targetPath: targetPathOrOptions.targetPath ?? null,
        explicitRepoId,
        operationKind:
          targetPathOrOptions.operationKind ?? ctx?.operationKind ?? 'None',
        operationToken:
          targetPathOrOptions.operationToken !== undefined
            ? targetPathOrOptions.operationToken
            : (ctx?.operationToken ?? null),
        stateVersion:
          targetPathOrOptions.stateVersion !== undefined
            ? targetPathOrOptions.stateVersion
            : (ctx?.stateVersion ?? null),
        indexVersion:
          targetPathOrOptions.indexVersion !== undefined
            ? targetPathOrOptions.indexVersion
            : (ctx?.indexVersion ?? null),
        headOid:
          targetPathOrOptions.headOid !== undefined
            ? targetPathOrOptions.headOid
            : (ctx?.headOid ?? null),
      };
    };

    const coordinatorApi: StatusBannerActionCoordinator = {
      getState(): StatusBannerActionState {
        return { ...state };
      },

      getGeneration(): number {
        return generation;
      },

      getRepoId(): string | null {
        return activeRepoId;
      },

      setRepoId(repoId: string | null): number {
        const wasBound = repoBound;
        repoBound = true;
        if (!wasBound && repoId === activeRepoId) {
          return generation;
        }
        if (repoId !== activeRepoId) {
          return resetInternal(repoId, true);
        }
        return generation;
      },

      syncContext(context: StatusBannerOperationContext | null): void {
        if (state.lastFailedContext === null) {
          return;
        }
        if (!isRetryTargetMatchingContext(state.lastFailedContext, context)) {
          emit({
            ...state,
            lastFailedAction: null,
            lastFailedTargetPath: null,
            lastFailedContext: null,
          });
        }
      },

      async execute(
        action: StatusBannerActionKind,
        runner: () => void | Promise<void>,
        targetPathOrOptions?: string | null | StatusBannerExecuteOptions,
      ): Promise<StatusBannerActionResult> {
        const resolved = resolveExecuteOptions(targetPathOrOptions);

        // 已绑定仓库时，来自旧仓或非当前仓的调用直接拒绝，绝不污染当前仓状态
        if (
          repoBound &&
          resolved.explicitRepoId !== undefined &&
          resolved.explicitRepoId !== activeRepoId
        ) {
          return {
            ok: false,
            skipped: true,
            stale: true,
            error: null,
          };
        }

        if (activeRequestToken !== null || state.pendingAction !== null) {
          return {
            ok: false,
            skipped: true,
            stale: false,
            error: null,
          };
        }

        if (
          !repoBound &&
          resolved.explicitRepoId !== undefined &&
          resolved.explicitRepoId !== activeRepoId
        ) {
          activeRepoId = resolved.explicitRepoId;
        }

        const requestGeneration = generation;
        const requestRepoId =
          resolved.explicitRepoId !== undefined ? resolved.explicitRepoId : activeRepoId;
        const token = ++nextTokenSeq;
        activeRequestToken = token;

        emit({
          generation: requestGeneration,
          repoId: requestRepoId,
          pendingAction: action,
          pendingTargetPath: resolved.targetPath,
          actionError: null,
          lastFailedAction: state.lastFailedAction,
          lastFailedTargetPath: state.lastFailedTargetPath,
          lastFailedContext: state.lastFailedContext,
          optimisticSuccessDisplayed: false,
        });

        try {
          await runner();
          if (
            requestGeneration !== generation ||
            activeRepoId !== requestRepoId ||
            activeRequestToken !== token
          ) {
            return {
              ok: false,
              skipped: false,
              stale: true,
              error: null,
            };
          }
          activeRequestToken = null;
          emit({
            generation,
            repoId: activeRepoId,
            pendingAction: null,
            pendingTargetPath: null,
            actionError: null,
            lastFailedAction: null,
            lastFailedTargetPath: null,
            lastFailedContext: null,
            optimisticSuccessDisplayed: false,
          });
          return {
            ok: true,
            skipped: false,
            stale: false,
            error: null,
          };
        } catch (err) {
          const normalized = normalizeCommandError(err);
          if (
            requestGeneration !== generation ||
            activeRepoId !== requestRepoId ||
            activeRequestToken !== token
          ) {
            return {
              ok: false,
              skipped: false,
              stale: true,
              error: normalized,
            };
          }
          activeRequestToken = null;
          const retryTarget: StatusBannerRetryTarget = {
            action,
            targetPath: resolved.targetPath,
            errorCode: normalized.code,
            errorOperationId: normalized.operationId ?? null,
            retryable: normalized.retryable,
            repoId: requestRepoId,
            operationKind: resolved.operationKind,
            operationToken: resolved.operationToken,
            stateVersion: resolved.stateVersion,
            indexVersion: resolved.indexVersion,
            headOid: resolved.headOid,
          };
          emit({
            generation,
            repoId: activeRepoId,
            pendingAction: null,
            pendingTargetPath: null,
            actionError: normalized,
            lastFailedAction: action,
            lastFailedTargetPath: resolved.targetPath,
            lastFailedContext: retryTarget,
            optimisticSuccessDisplayed: false,
          });
          return {
            ok: false,
            skipped: false,
            stale: false,
            error: normalized,
          };
        }
      },

      async retry(
        snapshot: RepoSnapshot | null,
        handlers: StatusBannerRetryHandlers,
        options?: {
          context?: StatusBannerOperationContext | null;
          isBusy?: boolean;
        },
      ): Promise<StatusBannerActionResult> {
        const target = state.lastFailedContext;
        const currentContext =
          options?.context !== undefined
            ? options.context
            : buildOperationContextFromSnapshot(snapshot);
        const contextMatches = isRetryTargetMatchingContext(target, currentContext);

        // 上下文已变化时先失效旧重试目标，绝不将旧操作（如旧 Abort）误派发到新操作
        if (target !== null && !contextMatches) {
          emit({
            ...state,
            lastFailedAction: null,
            lastFailedTargetPath: null,
            lastFailedContext: null,
          });
          return {
            ok: false,
            skipped: true,
            stale: true,
            error: null,
          };
        }

        const eligibility = evaluateRetryTargetEligibility(
          target,
          snapshot,
          currentContext,
          Boolean(options?.isBusy) || state.pendingAction !== null,
          handlers,
        );
        if (!eligibility.allowed || target === null) {
          return {
            ok: false,
            skipped: true,
            stale: false,
            error: null,
          };
        }

        const customRetryHandler = handlers.onRetryError;
        if (customRetryHandler && state.actionError !== null) {
          const targetErr = state.actionError;
          return await coordinatorApi.execute(
            'retry',
            () => customRetryHandler(targetErr),
            {
              targetPath: target.targetPath,
              context: currentContext,
            },
          );
        }

        switch (target.action) {
          case 'continue': {
            const handler = handlers.onContinueOperation;
            if (!handler) {
              return { ok: false, skipped: true, stale: false, error: null };
            }
            return await coordinatorApi.execute('continue', () => handler(), {
              context: currentContext,
            });
          }
          case 'skip': {
            const handler = handlers.onSkipOperation;
            if (!handler || snapshot?.operationKind === 'Merging') {
              return { ok: false, skipped: true, stale: false, error: null };
            }
            return await coordinatorApi.execute('skip', () => handler(), {
              context: currentContext,
            });
          }
          case 'abort': {
            const handler = handlers.onAbortOperation;
            if (!handler) {
              return { ok: false, skipped: true, stale: false, error: null };
            }
            return await coordinatorApi.execute('abort', () => handler(), {
              context: currentContext,
            });
          }
          case 'create_branch': {
            const oid = snapshot?.headOid ?? null;
            const handler = handlers.onCreateBranchAtHead;
            if (!oid || !handler) {
              return { ok: false, skipped: true, stale: false, error: null };
            }
            return await coordinatorApi.execute('create_branch', () => handler(oid), {
              context: currentContext,
            });
          }
          case 'open_editor': {
            const targetPath = target.targetPath;
            const handler = handlers.onOpenInEditor;
            if (!targetPath || !handler) {
              return { ok: false, skipped: true, stale: false, error: null };
            }
            return await coordinatorApi.execute(
              'open_editor',
              () => handler(targetPath),
              {
                targetPath,
                context: currentContext,
              },
            );
          }
          case 'retry': {
            return { ok: false, skipped: true, stale: false, error: null };
          }
        }
      },

      clearError(): void {
        emit({
          ...state,
          actionError: null,
          lastFailedAction: null,
          lastFailedTargetPath: null,
          lastFailedContext: null,
        });
      },

      reset(nextRepoId?: string | null): void {
        resetInternal(nextRepoId, nextRepoId !== undefined);
      },
    };

    return coordinatorApi;
  }
</script>

<script lang="ts">
  // Working Copy 顶部状态横幅：呈现 Unborn、Detached、进行中操作进度/冲突与结构化错误区
  interface StatusBannerProps {
    /** 当前仓库快照（为 null 时仅在存在错误时渲染错误区） */
    snapshot: RepoSnapshot | null;
    /** 外部传入的最近一次结构化命令错误 */
    lastError?: CommandError | null;
    /** 仓库当前是否处于全局忙碌状态 */
    isBusy?: boolean;
    /** 在分离头当前提交处创建分支回调 */
    onCreateBranchAtHead?: (headOid: string) => void | Promise<void>;
    /** 继续进行中操作回调 */
    onContinueOperation?: () => void | Promise<void>;
    /** 跳过当前步骤回调（Merging 下绝不触发） */
    onSkipOperation?: () => void | Promise<void>;
    /** 中止进行中操作回调 */
    onAbortOperation?: () => void | Promise<void>;
    /** 在外部编辑器中打开冲突文件回调 */
    onOpenInEditor?: (repoPath: string) => void | Promise<void>;
    /** 重试可重试错误回调 */
    onRetryError?: (error: CommandError) => void | Promise<void>;
    /** 关闭当前错误展示回调 */
    onDismissError?: () => void;
  }

  let {
    snapshot,
    lastError = null,
    isBusy = false,
    onCreateBranchAtHead,
    onContinueOperation,
    onSkipOperation,
    onAbortOperation,
    onOpenInEditor,
    onRetryError,
    onDismissError,
  }: StatusBannerProps = $props();

  let actionState = $state<StatusBannerActionState>({
    generation: 1,
    repoId: null,
    pendingAction: null,
    pendingTargetPath: null,
    actionError: null,
    lastFailedAction: null,
    lastFailedTargetPath: null,
    lastFailedContext: null,
    optimisticSuccessDisplayed: false,
  });

  const coordinator = createStatusBannerActionCoordinator((nextState) => {
    actionState = nextState;
  });

  const currentOperationContext = $derived<StatusBannerOperationContext>(
    buildOperationContextFromSnapshot(snapshot),
  );

  // 切仓（含 null -> repoId 与 repoId -> null）后递增代际并清理旧仓异步状态，防止旧回调污染新仓
  $effect(() => {
    const nextRepoId = snapshot?.repoId ?? null;
    coordinator.setRepoId(nextRepoId);
  });

  // 操作类型、操作令牌、版本或 HEAD 变化后立即失效旧的重试目标
  $effect(() => {
    coordinator.syncContext(currentOperationContext);
  });

  const effectiveError = $derived<CommandError | null>(
    actionState.actionError ?? lastError,
  );
  const effectiveBusy = $derived<boolean>(
    isBusy || actionState.pendingAction !== null,
  );

  const retryHandlers = $derived<StatusBannerRetryHandlers>({
    onCreateBranchAtHead,
    onContinueOperation,
    onSkipOperation,
    onAbortOperation,
    onOpenInEditor,
    onRetryError,
  });

  const canRetryEffectiveError = $derived.by<boolean>(() => {
    if (effectiveError === null || !effectiveError.retryable || effectiveBusy) {
      return false;
    }
    if (actionState.actionError !== null) {
      return evaluateRetryTargetEligibility(
        actionState.lastFailedContext,
        snapshot,
        currentOperationContext,
        effectiveBusy,
        retryHandlers,
      ).allowed;
    }
    return Boolean(onRetryError);
  });

  const handlerAvailability = $derived<StatusBannerHandlerAvailability>({
    canCreateBranchAtHead: Boolean(onCreateBranchAtHead),
    canContinueOperation: Boolean(onContinueOperation),
    canSkipOperation: Boolean(onSkipOperation),
    canAbortOperation: Boolean(onAbortOperation),
    canOpenInEditor: Boolean(onOpenInEditor),
    canRetryError: canRetryEffectiveError,
  });

  const bannerModel = $derived<StatusBannerModel>(
    buildStatusBannerModel(
      snapshot,
      effectiveError,
      effectiveBusy,
      handlerAvailability,
    ),
  );

  function ensureCoordinatorRepoSynced(): void {
    const nextRepoId = snapshot?.repoId ?? null;
    if (coordinator.getRepoId() !== nextRepoId) {
      coordinator.setRepoId(nextRepoId);
    }
  }

  function handleCreateBranchClick(): void {
    const oid = bannerModel.detached?.fullOid;
    const handler = onCreateBranchAtHead;
    if (!bannerModel.detached?.canCreateBranch || !oid || !handler) {
      return;
    }
    ensureCoordinatorRepoSynced();
    void coordinator.execute('create_branch', () => handler(oid), {
      context: currentOperationContext,
    });
  }

  function handleOperationButtonClick(button: OperationButtonDescriptor): void {
    if (!button.enabled) {
      return;
    }
    ensureCoordinatorRepoSynced();
    if (button.action === 'continue') {
      const handler = onContinueOperation;
      if (!handler) {
        return;
      }
      void coordinator.execute('continue', () => handler(), {
        context: currentOperationContext,
      });
      return;
    }
    if (button.action === 'skip') {
      // 双重守卫：Merging 绝不执行 Skip
      const handler = onSkipOperation;
      if (snapshot?.operationKind === 'Merging' || !handler) {
        return;
      }
      void coordinator.execute('skip', () => handler(), {
        context: currentOperationContext,
      });
      return;
    }
    const abortHandler = onAbortOperation;
    if (!abortHandler) {
      return;
    }
    void coordinator.execute('abort', () => abortHandler(), {
      context: currentOperationContext,
    });
  }

  function handleOpenConflictInEditor(conflictPath: string): void {
    const handler = onOpenInEditor;
    if (effectiveBusy || !handler) {
      return;
    }
    ensureCoordinatorRepoSynced();
    void coordinator.execute('open_editor', () => handler(conflictPath), {
      targetPath: conflictPath,
      context: currentOperationContext,
    });
  }

  function handleRetryClick(): void {
    if (!canRetryEffectiveError || effectiveError === null) {
      return;
    }
    ensureCoordinatorRepoSynced();

    if (actionState.actionError !== null) {
      void coordinator.retry(snapshot, retryHandlers, {
        context: currentOperationContext,
        isBusy: effectiveBusy,
      });
      return;
    }

    const retryHandler = onRetryError;
    if (retryHandler) {
      const targetErr = effectiveError;
      void coordinator.execute('retry', () => retryHandler(targetErr), {
        context: currentOperationContext,
      });
    }
  }

  function handleDismissErrorClick(): void {
    if (actionState.actionError !== null) {
      coordinator.clearError();
      return;
    }
    onDismissError?.();
  }
</script>

{#if bannerModel.hasVisibleBanner}
  <section
    class="status-banner-stack"
    data-testid="working-copy-status-banner"
    data-primary-tone={bannerModel.primaryTone ?? undefined}
    data-pending-action={actionState.pendingAction ?? undefined}
    aria-label="仓库状态横幅"
  >
    {#if bannerModel.unborn}
      <div
        class="banner-card banner-info"
        role="status"
        data-testid="status-banner-unborn"
        data-head-kind="Unborn"
      >
        <div class="banner-header">
          <span class="banner-icon" aria-hidden="true">
            <svg
              width="14"
              height="14"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
            >
              <circle cx="8" cy="8" r="6" />
              <path d="M8 7v4" />
              <circle cx="8" cy="4.7" r="0.6" fill="currentColor" />
            </svg>
          </span>
          <div class="banner-copy">
            <strong class="banner-title">{bannerModel.unborn.headline}</strong>
            <p class="banner-description">{bannerModel.unborn.description}</p>
          </div>
        </div>
      </div>
    {/if}

    {#if bannerModel.detached}
      <div
        class="banner-card banner-warning"
        role="status"
        data-testid="status-banner-detached"
        data-head-kind="Detached"
        data-head-oid={bannerModel.detached.shortOid ?? ''}
      >
        <div class="banner-header">
          <span class="banner-icon" aria-hidden="true">
            <svg
              width="14"
              height="14"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
            >
              <circle cx="5" cy="4" r="1.6" />
              <circle cx="11" cy="12" r="1.6" />
              <path d="M5 5.6v2.2c0 1.4 1.1 2.2 2.5 2.2h1.9" />
            </svg>
          </span>
          <div class="banner-copy">
            <strong class="banner-title">{bannerModel.detached.headline}</strong>
            <p class="banner-description">{bannerModel.detached.description}</p>
          </div>
          <div class="banner-actions">
            <button
              type="button"
              class="banner-btn banner-btn-primary"
              data-testid="status-banner-create-branch"
              disabled={!bannerModel.detached.canCreateBranch}
              aria-disabled={!bannerModel.detached.canCreateBranch ? 'true' : undefined}
              title={bannerModel.detached.createBranchDisabledReason ?? '基于当前分离头提交创建本地分支'}
              onclick={handleCreateBranchClick}
            >
              {#if actionState.pendingAction === 'create_branch'}
                正在创建分支...
              {:else}
                在此创建分支
              {/if}
            </button>
          </div>
        </div>
      </div>
    {/if}

    {#if bannerModel.operation}
      <div
        class={[
          'banner-card',
          bannerModel.operation.hasConflicts ? 'banner-danger' : 'banner-warning',
        ]}
        role="region"
        aria-label={bannerModel.operation.title}
        data-testid="status-banner-operation"
        data-operation-kind={bannerModel.operation.kind}
        data-conflict-count={bannerModel.operation.conflictCount}
      >
        <div class="banner-header">
          <span class="banner-icon" aria-hidden="true">
            <svg
              width="14"
              height="14"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
            >
              <path d="M8 2.2l6 11H2z" />
              <path d="M8 6.2v3.3" />
              <circle cx="8" cy="11.5" r="0.6" fill="currentColor" />
            </svg>
          </span>

          <div class="banner-copy">
            <div class="banner-title-row">
              <strong class="banner-title">{bannerModel.operation.title}</strong>
              {#if bannerModel.operation.progressText}
                <span
                  class="meta-pill"
                  data-testid="status-banner-progress"
                >
                  {bannerModel.operation.progressText}
                </span>
              {/if}
              {#if bannerModel.operation.hasConflicts}
                <span
                  class="meta-pill meta-pill-danger"
                  data-testid="status-banner-conflict-count"
                >
                  {bannerModel.operation.conflictCount} 个冲突文件
                </span>
              {:else}
                <span
                  class="meta-pill meta-pill-ready"
                  data-testid="status-banner-conflicts-resolved"
                >
                  冲突已全部解决
                </span>
              {/if}
            </div>
            <p class="banner-description">
              {#if bannerModel.operation.hasConflicts}
                请先在外部编辑器中解决下列冲突文件并暂存，随后可继续操作；也可按需中止当前流程。
              {:else}
                所有冲突均已解决，你可以继续完成当前流程或中止回退。
              {/if}
            </p>
          </div>

          <div class="banner-actions" role="group" aria-label="进行中操作出口">
            {#each bannerModel.operation.buttons as button (button.action)}
              <button
                type="button"
                class={[
                  'banner-btn',
                  button.action === 'continue' && 'banner-btn-primary',
                  button.action === 'abort' && 'banner-btn-danger',
                ]}
                data-testid={`status-banner-action-${button.action}`}
                data-operation-action={button.action}
                disabled={!button.enabled}
                aria-disabled={!button.enabled ? 'true' : undefined}
                title={button.disabledReason ?? button.label}
                onclick={() => handleOperationButtonClick(button)}
              >
                {#if actionState.pendingAction === button.action}
                  处理中...
                {:else}
                  {button.label}
                {/if}
              </button>
            {/each}
          </div>
        </div>

        {#if bannerModel.operation.conflictedPaths.length > 0}
          <ul
            class="conflict-list"
            data-testid="status-banner-conflict-list"
            aria-label="冲突文件列表"
          >
            {#each bannerModel.operation.conflictedPaths as conflictPath (conflictPath)}
              <li
                class="conflict-item"
                data-testid="status-banner-conflict-item"
                data-conflict-path={conflictPath}
              >
                <span class="conflict-path" title={conflictPath}>{conflictPath}</span>
                <button
                  type="button"
                  class="banner-btn banner-btn-compact"
                  data-testid="status-banner-open-editor"
                  data-editor-path={conflictPath}
                  disabled={!bannerModel.operation.canOpenInEditor}
                  aria-disabled={!bannerModel.operation.canOpenInEditor ? 'true' : undefined}
                  title={bannerModel.operation.openEditorDisabledReason ?? `在外部编辑器中打开 ${conflictPath}`}
                  onclick={() => handleOpenConflictInEditor(conflictPath)}
                >
                  {#if actionState.pendingAction === 'open_editor' && actionState.pendingTargetPath === conflictPath}
                    打开中...
                  {:else}
                    用外部编辑器打开
                  {/if}
                </button>
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    {/if}

    {#if bannerModel.conflicts}
      <div
        class="banner-card banner-danger"
        role="region"
        aria-label={bannerModel.conflicts.title}
        data-testid="status-banner-conflicts"
        data-conflict-count={bannerModel.conflicts.conflictCount}
      >
        <div class="banner-header">
          <span class="banner-icon" aria-hidden="true">
            <svg
              width="14"
              height="14"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
            >
              <path d="M8 2.2l6 11H2z" />
              <path d="M8 6.2v3.3" />
              <circle cx="8" cy="11.5" r="0.6" fill="currentColor" />
            </svg>
          </span>

          <div class="banner-copy">
            <div class="banner-title-row">
              <strong class="banner-title">{bannerModel.conflicts.title}</strong>
              <span
                class="meta-pill meta-pill-danger"
                data-testid="status-banner-conflict-count"
              >
                {bannerModel.conflicts.conflictCount} 个冲突文件
              </span>
            </div>
            <p class="banner-description">{bannerModel.conflicts.description}</p>
          </div>
        </div>

        {#if bannerModel.conflicts.conflictedPaths.length > 0}
          <ul
            class="conflict-list"
            data-testid="status-banner-conflict-list"
            aria-label="冲突文件列表"
          >
            {#each bannerModel.conflicts.conflictedPaths as conflictPath (conflictPath)}
              <li
                class="conflict-item"
                data-testid="status-banner-conflict-item"
                data-conflict-path={conflictPath}
              >
                <span class="conflict-path" title={conflictPath}>{conflictPath}</span>
                <button
                  type="button"
                  class="banner-btn banner-btn-compact"
                  data-testid="status-banner-open-editor"
                  data-editor-path={conflictPath}
                  disabled={!bannerModel.conflicts.canOpenInEditor}
                  aria-disabled={!bannerModel.conflicts.canOpenInEditor ? 'true' : undefined}
                  title={bannerModel.conflicts.openEditorDisabledReason ?? `在外部编辑器中打开 ${conflictPath}`}
                  onclick={() => handleOpenConflictInEditor(conflictPath)}
                >
                  {#if actionState.pendingAction === 'open_editor' && actionState.pendingTargetPath === conflictPath}
                    打开中...
                  {:else}
                    用外部编辑器打开
                  {/if}
                </button>
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    {/if}

    {#if bannerModel.error}
      <div
        class="banner-card banner-danger"
        role="alert"
        aria-live="assertive"
        data-testid="status-banner-error"
        data-error-code={bannerModel.error.code}
        data-error-retryable={bannerModel.error.retryable ? 'true' : 'false'}
      >
        <div class="banner-header">
          <span class="banner-icon" aria-hidden="true">
            <svg
              width="14"
              height="14"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
            >
              <circle cx="8" cy="8" r="6" />
              <path d="M5.7 5.7l4.6 4.6" />
              <path d="M10.3 5.7l-4.6 4.6" />
            </svg>
          </span>

          <div class="banner-copy">
            <div class="banner-title-row">
              <strong class="banner-title">操作失败</strong>
              <span class="meta-pill meta-pill-danger" data-testid="status-banner-error-code">
                {bannerModel.error.code}
              </span>
              {#if bannerModel.error.latestStateVersion !== null}
                <span class="meta-pill" data-testid="status-banner-error-version">
                  state v{bannerModel.error.latestStateVersion}
                </span>
              {/if}
            </div>
            <p class="banner-description" data-testid="status-banner-error-guidance">
              {bannerModel.error.guidance}
            </p>
            <p class="error-detail" data-testid="status-banner-error-message">
              {bannerModel.error.message}
            </p>
          </div>

          <div class="banner-actions">
            {#if bannerModel.error.retryable}
              <button
                type="button"
                class="banner-btn banner-btn-primary"
                data-testid="status-banner-error-retry"
                disabled={!bannerModel.error.canRetry}
                aria-disabled={!bannerModel.error.canRetry ? 'true' : undefined}
                title={bannerModel.error.retryDisabledReason ?? '重试当前失败操作'}
                onclick={handleRetryClick}
              >
                {#if actionState.pendingAction === 'retry'}
                  重试中...
                {:else}
                  重试
                {/if}
              </button>
            {/if}
            <button
              type="button"
              class="banner-btn banner-btn-compact"
              data-testid="status-banner-error-dismiss"
              onclick={handleDismissErrorClick}
            >
              关闭
            </button>
          </div>
        </div>
      </div>
    {/if}
  </section>
{/if}

<style>
  .status-banner-stack {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2) var(--space-3);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    user-select: none;
    -webkit-user-select: none;
  }

  .banner-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
  }

  .banner-info {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .banner-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-color: var(--border-strong);
  }

  .banner-danger {
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-color: var(--border-strong);
  }

  .banner-header {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
  }

  .banner-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    margin-top: var(--space-half);
    flex-shrink: 0;
  }

  .banner-copy {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .banner-title-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .banner-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .banner-description {
    margin: 0;
    font-size: var(--font-size-xs);
    opacity: 0.9;
  }

  .error-detail {
    margin: 0;
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    word-break: break-word;
    user-select: text;
    -webkit-user-select: text;
  }

  .meta-pill {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .meta-pill-danger {
    background: var(--bg-panel);
    color: var(--status-error-text);
  }

  .meta-pill-ready {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .banner-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .banner-btn {
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .banner-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .banner-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .banner-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .banner-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .banner-btn-primary:hover:not(:disabled) {
    background: var(--accent-primary);
    opacity: 0.92;
  }

  .banner-btn-danger {
    background: var(--bg-panel);
    border-color: var(--status-error-text);
    color: var(--status-error-text);
  }

  .banner-btn-compact {
    padding: var(--space-half) var(--space-2);
  }

  .conflict-list {
    list-style: none;
    margin: 0;
    padding: var(--space-1) 0 0 0;
    border-top: var(--space-hairline) solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .conflict-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-half) var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
  }

  .conflict-path {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }
</style>
