// 主壳提交/Amend 与 AI 提交信息生成协同：编辑态切换、提交门控、成功刷新与 AI Activity 绑定（10E/10I/11B）。
import type { AiGenerateCommitRequest, CommandError, RepoSnapshot } from '$lib/ipc';
import { actionsStore } from '$stores/actions.svelte';
import { draftStore, type AmendToggleResult } from '$stores/draft.svelte';
import { repoStore } from '$stores/repo.svelte';
import { settingsStore } from '$stores/settings.svelte';
import type { AppAiConfigController } from './ai-config';
import type { AiActivityCoordinator } from './ai-activity-coordinator';
import { isRepoCommitReady } from './commit-readiness';
import { resolveRescanRepoSnapshotWithStatus } from './repo-snapshot-controller';

/** 提交与 AI 生成控制器显式依赖 */
export interface CommitAiControllerDeps {
  aiConfigController: AppAiConfigController;
  aiActivityCoordinator: AiActivityCoordinator;
  sanitizeToolbarError: (error: CommandError) => CommandError;
  getIsAnyOperationBusy: () => boolean;
  setNotice: (notice: string | null) => void;
  handleIncomingSnapshot: (snap: RepoSnapshot, options?: { verifiedCurrentWindowOwner?: boolean }) => void;
  executeRepoCommit: (request: import('$lib/ipc').CommitRequest) => Promise<RepoSnapshot>;
  rescanRepoSnapshot: (repoId: string) => Promise<RepoSnapshot>;
  loadRefsForActiveRepo: (
    repoId: string,
    expectedGen: number,
    options?: { invalidateHistoryOnRefChange?: boolean },
  ) => Promise<unknown>;
  /** 写操作完成后按原仓库与会话代次补发撤销摘要查询（防止先广播快照后入栈竞态，W1B-R1-P1-02） */
  refreshUndoStateForSession?: (repoId: string, capturedGen: number) => void;
  bumpHistoryRefreshSeq: () => void;
}

/** 创建提交与 AI 生成协同控制器 */
export function createCommitAiController(deps: CommitAiControllerDeps) {
  /** 消费 Composer Amend 模式切换结果并同步动作勾选态与错误反馈 */
  function handleComposerAmendChange(result: AmendToggleResult): void {
    actionsStore.setChecked('repo.amend_toggle', draftStore.amend);
    if (!result.stale && result.error !== null) {
      const sanitized = deps.sanitizeToolbarError(result.error);
      deps.setNotice(`加载 Amend 基准失败 [${sanitized.code}]：${sanitized.message}`);
    }
  }

  /** 通过快捷键或原生菜单切换 Amend Last Commit 模式 */
  async function handleToggleAmendAction(): Promise<void> {
    const snap = repoStore.snapshot;
    if (!snap || deps.getIsAnyOperationBusy() || draftStore.submitting) {
      return;
    }
    if (draftStore.repoId !== snap.repoId) {
      draftStore.syncRepoSnapshot(snap);
    } else {
      draftStore.syncRepoMetadata(snap);
    }
    if (!draftStore.amend && !draftStore.canAmendCurrentRepo) {
      if (draftStore.amendDisabledReason) {
        deps.setNotice(draftStore.amendDisabledReason);
      }
      actionsStore.setChecked('repo.amend_toggle', false);
      return;
    }
    const result = await draftStore.toggleAmend();
    handleComposerAmendChange(result);
  }

  /** 提交成功后统一刷新仓库快照、Amend 勾选态、引用树、历史列表与撤销栈摘要（保留仍有效的历史选择并同步远端风险） */
  function handleCommitSuccess(
    committedSnap: RepoSnapshot,
    expectedSelectionGeneration?: number,
  ): void {
    const capturedGen =
      expectedSelectionGeneration ?? repoStore.selectionGeneration;
    const prevAcceptedSeq = repoStore.acceptedSnapshotSeq;
    deps.handleIncomingSnapshot(committedSnap, { verifiedCurrentWindowOwner: true });
    actionsStore.setChecked('repo.amend_toggle', draftStore.amend);
    deps.bumpHistoryRefreshSeq();
    void deps.loadRefsForActiveRepo(
      committedSnap.repoId,
      capturedGen,
      { invalidateHistoryOnRefChange: false },
    );
    // W1B-R1-P1-02：若后端先广播同版本快照、提交后才完成撤销记录入栈，handleIncomingSnapshot 会被单调性检查跳过；
    // 无论快照是否被重新接纳，写完成后均确保按仓库与会话代次补发一次撤销摘要查询。
    if (repoStore.acceptedSnapshotSeq === prevAcceptedSeq) {
      deps.refreshUndoStateForSession?.(committedSnap.repoId, capturedGen);
    }
  }

  /** 统一执行主壳提交动作（R1-P1-01：严格拒绝空基准或与当前 repo/HEAD 不匹配或未确认漂移目标的 Amend 提交） */
  async function handleCommitAction(): Promise<void> {
    const snap = repoStore.snapshot;
    if (
      !snap ||
      deps.getIsAnyOperationBusy() ||
      draftStore.submitting ||
      draftStore.amendBaselineLoading ||
      draftStore.repoId !== snap.repoId ||
      draftStore.subject.trim().length === 0
    ) {
      return;
    }
    if (draftStore.amend && !draftStore.isAmendBaselineReadyFor(snap)) {
      deps.setNotice(
        draftStore.amendNotReadyReason ??
          'Amend 基准尚未就绪或 HEAD 已变化，请重新确认目标后再提交。',
      );
      return;
    }
    if (!isRepoCommitReady(draftStore, snap)) {
      return;
    }
    const capturedGen = repoStore.selectionGeneration;
    const rescanWithStatus = resolveRescanRepoSnapshotWithStatus(
      deps.rescanRepoSnapshot,
    );
    const res = await draftStore.commit(
      {
        repoId: snap.repoId,
        stateVersion: snap.stateVersion,
        indexVersion: snap.indexVersion,
        expectedHeadOid: snap.headOid,
      },
      deps.executeRepoCommit,
      {
        refreshSnapshot: rescanWithStatus
          ? async (repoId) => {
              const outcome = await rescanWithStatus(repoId);
              return {
                snapshot: outcome.snapshot,
                applied: outcome.applied,
                staleSession: outcome.staleSession,
                alreadyHandledByController: true,
              };
            }
          : deps.rescanRepoSnapshot,
        onSnapshotRefreshed: rescanWithStatus
          ? undefined
          : deps.handleIncomingSnapshot,
      },
    );
    if (res.ok && res.snapshot !== null) {
      handleCommitSuccess(res.snapshot, capturedGen);
    }
  }

  function handleAiGenerateStart(request: AiGenerateCommitRequest): void {
    const state = deps.aiConfigController.getState();
    const expectedBinding = draftStore.confirmedAiConfigBinding;
    const currentSnap = repoStore.snapshot;
    // R1-P1-01：Amend 模式下发起 AI 生成同样必须校验基准已加载、与当前 repo/HEAD 完全匹配且无需确认漂移目标
    const amendReadyForAi =
      !draftStore.amend ||
      (currentSnap !== null &&
        request.repoId === currentSnap.repoId &&
        draftStore.isAmendBaselineReadyFor(currentSnap));
    if (
      !amendReadyForAi ||
      !state.configConfirmed ||
      state.recoveryBlocked ||
      state.endpointBindingRequired ||
      settingsStore.endpointConfirmationRequired ||
      settingsStore.recoveryBlocked ||
      settingsStore.endpointBindingRequired ||
      settingsStore.endpointBindingMismatch ||
      expectedBinding === null ||
      request.configVersion !== expectedBinding.configVersion ||
      request.expectedBaseUrl !== expectedBinding.expectedBaseUrl ||
      request.expectedModel !== expectedBinding.expectedModel
    ) {
      if (!amendReadyForAi) {
        deps.setNotice(
          draftStore.amendNotReadyReason ??
            'Amend 基准尚未就绪或 HEAD 已变化，已中止 AI 生成，请先确认目标。',
        );
      }
      void draftStore.stopAiGeneration('user_cancel');
      return;
    }
    deps.aiActivityCoordinator.trackGeneration(request);
  }

  return {
    handleComposerAmendChange,
    handleToggleAmendAction,
    handleCommitSuccess,
    handleCommitAction,
    handleAiGenerateStart,
  };
}
