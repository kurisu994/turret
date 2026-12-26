import type { CommandError, CommandErrorCode, RepoOperationKind, RepoSnapshot } from '$lib/ipc';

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
  /** 可用状态下的悬停说明（明确解释 Continue / Skip / Abort 对仓库的实际影响） */
  tooltip?: string;
}

/** 冲突恢复状态类别（覆盖五类：Merge / Rebase / Cherry-pick / Revert / 独立冲突） */
export type ConflictRecoveryKind =
  | Exclude<RepoOperationKind, 'None'>
  | 'StandaloneConflict';

/** 冲突解决引导单个步骤的状态 */
export type ConflictRecoveryStepStatus = 'done' | 'current' | 'pending';

/** 冲突解决引导步骤条目 */
export interface ConflictRecoveryStep {
  index: 1 | 2 | 3;
  label: string;
  detail: string;
  status: ConflictRecoveryStepStatus;
}

/** 冲突解决步骤指引与恢复出口说明模型 */
export interface ConflictRecoveryGuide {
  kind: ConflictRecoveryKind;
  kindLabel: string;
  readyToContinue: boolean;
  summaryText: string;
  abortImpactNote: string;
  skipHint: string | null;
  steps: readonly ConflictRecoveryStep[];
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
  recoveryGuide: ConflictRecoveryGuide;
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
  recoveryGuide: ConflictRecoveryGuide;
}

/** 错误展示卡片语义分类（区分常规失败、真实冲突、脏工作区覆盖保护拒绝与其他写前保护性拒绝） */
export type BannerErrorKind =
  | 'error'
  | 'conflict'
  | 'local_changes_overwritten'
  | 'protective_rejection';

/** 结构化错误展示区模型 */
export interface BannerErrorModel {
  code: CommandErrorCode;
  kind: BannerErrorKind;
  title: string;
  codeLabel: string;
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
