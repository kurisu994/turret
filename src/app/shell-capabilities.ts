// 应用壳纯能力判定与展示投影函数：无副作用，供主壳响应式派生模块与测试共用。
import {
  MIN_MIDDLE_WIDTH,
  MIN_RIGHT_PANEL_WIDTH,
  MIN_SIDEBAR_WIDTH,
  type LayoutColumnWidths,
  type LayoutSnapshot,
  type RefTreeSnapshot,
  type RepoSnapshot,
} from '$lib/ipc';
import { computeActivitySummary } from '../components/toolbar/Activity.taskModel';
import type {
  ActivityControllerState,
  ActivitySummaryContext,
} from '../components/toolbar/Activity.types';
import type { ToolbarActivitySummary } from '../components/toolbar/Toolbar.types';
import type { RepoUpstreamStatus } from './ref-tree';

/** 工具栏、原生菜单与快捷键共享的同步与分支能力集合 */
export interface ShellSyncAndBranchCapabilities {
  canFetchNow: boolean;
  canPullNow: boolean;
  canPushNow: boolean;
  canNewBranchNow: boolean;
  /** 基于显式引用起点（如远端跟踪分支）创建分支的能力：不依赖当前 HEAD 是否已出生（P2-04） */
  canCreateBranchFromExplicitRefNow: boolean;
  canCheckoutBranchNow: boolean;
}

/**
 * 计算三栏布局与 Working Copy 分隔条内联 CSS 自定义属性字符串：
 * 当实时视口缩窄导致持久化比例低于最小列宽（160 / 280 / 260）时，按 effectiveColumnWidths
 * 动态输出钳位后的渲染比例，确保 900px 窄窗与拔屏缩放下右栏不溢出且不破坏原宽屏持久化偏好。
 */
export function computeShellLayoutStyle(
  layout: LayoutSnapshot,
  effectiveColumnWidths?: LayoutColumnWidths,
): string {
  let sidebarRatio = layout.sidebarRatio;
  let middleRatio = layout.middleRatio;
  let rightRatio = layout.rightRatio;
  let sidebarWidth = layout.sidebarWidth;
  let rightPanelWidth = layout.rightPanelWidth;

  if (effectiveColumnWidths !== undefined) {
    const available =
      effectiveColumnWidths.sidebarWidth +
      effectiveColumnWidths.middleWidth +
      effectiveColumnWidths.rightWidth;
    if (available > 0) {
      sidebarWidth = effectiveColumnWidths.sidebarWidth;
      rightPanelWidth = effectiveColumnWidths.rightWidth;
      const violatesMinColumn =
        available * sidebarRatio < MIN_SIDEBAR_WIDTH - 0.5 ||
        available * middleRatio < MIN_MIDDLE_WIDTH - 0.5 ||
        available * rightRatio < MIN_RIGHT_PANEL_WIDTH - 0.5;
      if (violatesMinColumn) {
        sidebarRatio = effectiveColumnWidths.sidebarWidth / available;
        rightRatio = effectiveColumnWidths.rightWidth / available;
        middleRatio = 1 - sidebarRatio - rightRatio;
      }
    }
  }

  return `--sidebar-ratio: ${sidebarRatio}; --middle-ratio: ${middleRatio}; --right-ratio: ${rightRatio}; --sidebar-width: ${sidebarWidth}px; --right-panel-width: ${rightPanelWidth}px; --working-copy-composer-ratio: ${layout.workingCopyComposerRatio};`;
}

/** 从 ActivityController 状态快照按当前活跃仓库与最新快照投影工具栏活动徽章摘要（透传冲突周期追踪以保持重扫失败时一致） */
export function buildToolbarActivitySummary(
  activityState: ActivityControllerState,
  context?: ActivitySummaryContext,
): ToolbarActivitySummary {
  const mergedContext: ActivitySummaryContext | undefined = context
    ? {
        ...context,
        repoConflictTracking:
          context.repoConflictTracking ?? activityState.repoConflictTracking,
      }
    : undefined;
  const effectiveSummary = mergedContext
    ? computeActivitySummary(activityState.tasks, mergedContext)
    : activityState.summary;
  return {
    runningCount: effectiveSummary.runningCount,
    conflictCount: effectiveSummary.conflictCount,
    pendingContinueCount: effectiveSummary.pendingContinueCount ?? 0,
    failedCount: effectiveSummary.failedCount,
    completedCount: effectiveSummary.completedCount,
    cancelledCount: effectiveSummary.cancelledCount,
    totalCount: effectiveSummary.totalCount,
    activeTitle: effectiveSummary.activeTitle,
    hasRunning: effectiveSummary.hasRunning,
    hasConflict: effectiveSummary.hasConflict,
    hasPendingContinue: effectiveSummary.hasPendingContinue === true,
    hasFailure: effectiveSummary.hasFailure,
  };
}

/** 推导当前活跃仓库展示名称（供设置抽屉「仓库身份」页签显示，无活跃仓库时为 null） */
export function deriveActiveRepoLabel(
  activeRepoId: string | null,
  snapshot: RepoSnapshot | null,
  deriveDefaultBookmarkName: (worktreePath: string) => string,
): string | null {
  if (activeRepoId === null) {
    return null;
  }
  const worktreePath = snapshot?.worktreePath ?? '';
  if (worktreePath.trim().length > 0) {
    return deriveDefaultBookmarkName(worktreePath);
  }
  return activeRepoId;
}

/** 统一计算 Fetch / Pull / Push / New Branch / Checkout 能力判定（工具栏、原生菜单与快捷键同源，R3-P1-05 / W3B-R1-P1-05） */
export function computeSyncAndBranchCapabilities(params: {
  snapshot: RepoSnapshot | null;
  upstreamStatus: RepoUpstreamStatus;
  isAnyOperationBusy: boolean;
  activeRepoNeedsRecovery: boolean;
  /** 当前恢复锁是否仅开放只读 Fetch 核验远端实际状态（强推远端不确定态专用，绝不放行 Pull/Push/本地写入） */
  allowFetchDuringRecovery?: boolean;
  /** 精准远端同步阻断态（含忙碌态、恢复锁与工作副本危险确认模态；优先于 isWorkingCopyWriteBlocked） */
  isSyncWriteBlocked?: boolean;
  isWorkingCopyWriteBlocked?: boolean;
  /** 工作副本危险确认模态是否处于打开态（打开期间即使远端核验恢复锁也不开放 Fetch） */
  isWorkingCopyDiscardModalOpen?: boolean;
}): ShellSyncAndBranchCapabilities {
  const {
    snapshot: snap,
    upstreamStatus,
    isAnyOperationBusy,
    activeRepoNeedsRecovery,
    allowFetchDuringRecovery = false,
    isSyncWriteBlocked,
    isWorkingCopyWriteBlocked = false,
    isWorkingCopyDiscardModalOpen = false,
  } = params;

  const extraSyncBlocked =
    isSyncWriteBlocked !== undefined
      ? isSyncWriteBlocked
      : isWorkingCopyWriteBlocked;
  const syncBlocked =
    isAnyOperationBusy || activeRepoNeedsRecovery || extraSyncBlocked;

  const canFetchNow =
    snap !== null &&
    (!syncBlocked ||
      (allowFetchDuringRecovery &&
        activeRepoNeedsRecovery &&
        !isAnyOperationBusy &&
        !isWorkingCopyDiscardModalOpen));

  const canPullNow =
    snap !== null &&
    !syncBlocked &&
    upstreamStatus === 'configured' &&
    snap.operationKind === 'None' &&
    snap.conflictCount === 0 &&
    snap.headKind !== 'Detached';

  // P2-04：Detached HEAD 下普通 Push 必然被后端拒绝，提前在主壳与原生菜单同步禁用
  const canPushNow =
    snap !== null &&
    !syncBlocked &&
    snap.headKind !== 'Unborn' &&
    snap.headKind !== 'Detached' &&
    snap.headOid !== null;

  const canNewBranchNow =
    snap !== null &&
    !isAnyOperationBusy &&
    !activeRepoNeedsRecovery &&
    !(snap.headKind === 'Unborn' && !snap.allowedActions.canCreateBranchAtHead);

  const canCreateBranchFromExplicitRefNow =
    snap !== null && !isAnyOperationBusy && !activeRepoNeedsRecovery;

  const canCheckoutBranchNow =
    snap !== null && !isAnyOperationBusy && !activeRepoNeedsRecovery;

  return {
    canFetchNow,
    canPullNow,
    canPushNow,
    canNewBranchNow,
    canCreateBranchFromExplicitRefNow,
    canCheckoutBranchNow,
  };
}

/** 推导当前仓库本地分支短名列表（供重命名重名实时校验消费） */
export function deriveActiveLocalBranchNames(
  activeRepoRefs: RefTreeSnapshot | null,
  snapshot: RepoSnapshot | null,
): readonly string[] {
  if (activeRepoRefs !== null && activeRepoRefs.localBranches.length > 0) {
    return activeRepoRefs.localBranches.map((entry) => entry.shortName);
  }
  if (snapshot !== null && snapshot.headKind === 'Normal' && snapshot.headBranch !== null) {
    return [snapshot.headBranch];
  }
  return [];
}

/** 推导侧边栏 BRANCHES 区块工作区脏标记（合并权威 refTree.dirty 与当前快照未提交文件数） */
export function deriveSidebarBranchesDirty(
  activeRepoRefs: RefTreeSnapshot | null,
  snapshot: RepoSnapshot | null,
): boolean | undefined {
  if (activeRepoRefs !== null) {
    return activeRepoRefs.dirty || (snapshot?.files.length ?? 0) > 0;
  }
  if (snapshot !== null) {
    return snapshot.files.length > 0;
  }
  return undefined;
}

/** 统一判定当前仓库是否允许发起 AI 提交信息生成（Amend 下强制校验基准匹配且未待确认） */
export function computeCanAiGenerateNow(params: {
  snapshot: RepoSnapshot | null;
  aiConfigured: boolean;
  amend: boolean;
  amendBaselineLoading: boolean;
  isAmendBaselineReadyFor: (snapshot: RepoSnapshot) => boolean;
  canAmendMessageOnlyNow: boolean;
}): boolean {
  const { snapshot: snap, aiConfigured } = params;
  if (!snap || !aiConfigured) {
    return false;
  }
  if (params.amend) {
    return (
      !params.amendBaselineLoading &&
      params.isAmendBaselineReadyFor(snap) &&
      (snap.allowedActions.hasStagedChanges || params.canAmendMessageOnlyNow)
    );
  }
  return snap.allowedActions.hasStagedChanges;
}
