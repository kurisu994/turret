// Working Copy 提交编写面板异步动作协调器：管理提交流程、代际防串仓回调、快照刷新与 Amend 基准操作
import type { CommandError, RepoSnapshot } from '$lib/ipc';
import type {
  AmendBaselineLoader,
  AmendToggleResult,
  CommitExecutor,
  DraftCommitSettledContext,
  DraftCommitStartContext,
  DraftStore,
  SnapshotRefresher,
} from '$stores/draft.svelte';

/** Composer 异步动作协调器运行期上下文读取接口 */
export interface ComposerActionContext {
  getActiveStore: () => DraftStore;
  getSnapshot: () => RepoSnapshot | null | undefined;
  getEffectiveSnapshot: () => RepoSnapshot | null | undefined;
  isRepoBindingMismatch: () => boolean;
  isEffectiveBusy: () => boolean;
  canSubmit: () => boolean;
  getDisplayAmend: () => boolean;
  isDisplayAmendLoading: () => boolean;
  getCommitExecutor: () => CommitExecutor | undefined;
  getRefreshSnapshot: () => SnapshotRefresher | undefined;
  getAmendBaselineLoader: () => AmendBaselineLoader | undefined;
  getCommitOperationId: () => string | undefined;
  getOnCommitStart: () => ((context: DraftCommitStartContext) => void) | undefined;
  getOnCommitSettled: () => ((context: DraftCommitSettledContext) => void) | undefined;
  getOnCommitSuccess: () => ((snapshot: RepoSnapshot) => void) | undefined;
  getOnCommitError: () => ((error: CommandError) => void) | undefined;
  getOnSnapshotRefreshed: () => ((snapshot: RepoSnapshot) => void) | undefined;
  getOnAmendChange: () => ((result: AmendToggleResult) => void) | undefined;
  expandDetailsOnError: () => void;
}

/** Composer 异步动作协调器对外句柄 */
export interface ComposerActionRunner {
  /** 切仓或换绑 Store 时递增提交序号，使旧仓在途回调自动失效 */
  invalidateInFlightCallbacks: () => void;
  /** 发起 Git 提交（含 Amend / --no-verify / Hook 诊断与防 stale 回调守卫） */
  submit: () => Promise<void>;
  /** 手动刷新最新仓库快照并回调通知上层 */
  manualRefreshSnapshot: () => Promise<void>;
  /** 切换 Amend 勾选态并在阻断或回退时同步还原 DOM 复选框状态 */
  toggleAmend: (
    nextChecked: boolean,
    inputEl?: HTMLInputElement | null,
  ) => Promise<void>;
  /** 手动重新加载当前 HEAD 的 Amend 基准 */
  reloadAmendBaseline: () => Promise<void>;
  /** 显式确认漂移后的新 HEAD Amend 目标 */
  confirmAmendTarget: (applyBaselineMessage: boolean) => void;
}

/** 创建 Composer 异步动作协调器：确保切仓、切换 Store 或重复提交后的迟到回调绝不污染新上下文 */
export function createComposerActionRunner(
  ctx: ComposerActionContext,
): ComposerActionRunner {
  let submitAttemptSeq = 0;

  function isSameCallbackContext(
    capturedStore: DraftStore,
    capturedRepoId: string,
    capturedRepoGen: number,
    capturedSubmitSeq: number,
  ): boolean {
    const currentSnapshot = ctx.getSnapshot();
    const currentSnapRepoId =
      currentSnapshot === undefined
        ? capturedStore.repoId
        : (currentSnapshot?.repoId ?? null);
    return (
      ctx.getActiveStore() === capturedStore &&
      capturedStore.repoId === capturedRepoId &&
      capturedStore.repoGeneration === capturedRepoGen &&
      currentSnapRepoId === capturedRepoId &&
      submitAttemptSeq === capturedSubmitSeq
    );
  }

  return {
    invalidateInFlightCallbacks(): void {
      submitAttemptSeq += 1;
    },

    async submit(): Promise<void> {
      if (!ctx.canSubmit() || ctx.isRepoBindingMismatch()) {
        return;
      }

      const capturedStore = ctx.getActiveStore();
      const effectiveSnapshot = ctx.getEffectiveSnapshot();
      const targetRepoId = effectiveSnapshot?.repoId ?? capturedStore.repoId ?? '';
      if (targetRepoId.trim().length === 0 || capturedStore.repoId !== targetRepoId) {
        return;
      }

      const targetStateVersion = effectiveSnapshot?.stateVersion ?? 1;
      const targetIndexVersion = effectiveSnapshot?.indexVersion ?? 1;
      const capturedRepoGen = capturedStore.repoGeneration;
      const capturedSubmitSeq = (submitAttemptSeq += 1);
      const commitOperationId = ctx.getCommitOperationId();

      const result = await capturedStore.commit(
        {
          repoId: targetRepoId,
          stateVersion: targetStateVersion,
          indexVersion: targetIndexVersion,
          ...(effectiveSnapshot !== undefined
            ? { expectedHeadOid: effectiveSnapshot?.headOid ?? null }
            : {}),
          ...(commitOperationId && commitOperationId.trim().length > 0
            ? { operationId: commitOperationId.trim() }
            : {}),
        },
        ctx.getCommitExecutor(),
        {
          refreshSnapshot: ctx.getRefreshSnapshot(),
          onCommitStart: ctx.getOnCommitStart(),
          onCommitSettled: ctx.getOnCommitSettled(),
          onSnapshotRefreshed: (latestSnap) => {
            if (
              !isSameCallbackContext(
                capturedStore,
                targetRepoId,
                capturedRepoGen,
                capturedSubmitSeq,
              )
            ) {
              return;
            }
            ctx.getOnSnapshotRefreshed()?.(latestSnap);
          },
        },
      );

      // P1-12：收到 stale 结果，或期间发生切仓/切换 Store/代际变化，绝不触发新仓库回调
      if (
        result.stale ||
        !isSameCallbackContext(
          capturedStore,
          targetRepoId,
          capturedRepoGen,
          capturedSubmitSeq,
        )
      ) {
        return;
      }

      if (result.ok && result.snapshot !== null) {
        ctx.getOnCommitSuccess()?.(result.snapshot);
      } else if (!result.ok && result.error !== null) {
        ctx.expandDetailsOnError();
        ctx.getOnCommitError()?.(result.error);
      }
    },

    async manualRefreshSnapshot(): Promise<void> {
      if (ctx.isRepoBindingMismatch() || ctx.isEffectiveBusy()) {
        return;
      }
      const capturedStore = ctx.getActiveStore();
      const capturedRepoId = capturedStore.repoId;
      if (capturedRepoId === null) {
        return;
      }
      const capturedRepoGen = capturedStore.repoGeneration;
      const capturedSeq = submitAttemptSeq;

      // R5-P1-02：统一经 refreshLatestSnapshot 的 onApplied 回调通知上层，
      // 避免把已由重扫控制器裁决（尤其是未获接纳或已处理）的快照再次交给 handleIncomingSnapshot 重复应用
      await capturedStore.refreshLatestSnapshot(
        ctx.getRefreshSnapshot(),
        (latestSnap) => {
          if (
            isSameCallbackContext(
              capturedStore,
              capturedRepoId,
              capturedRepoGen,
              capturedSeq,
            )
          ) {
            ctx.getOnSnapshotRefreshed()?.(latestSnap);
          }
        },
      );
    },

    async toggleAmend(
      nextChecked: boolean,
      inputEl?: HTMLInputElement | null,
    ): Promise<void> {
      if (ctx.isRepoBindingMismatch() || ctx.isEffectiveBusy()) {
        if (inputEl) {
          inputEl.checked = ctx.getDisplayAmend();
        }
        return;
      }
      const capturedStore = ctx.getActiveStore();
      const capturedRepoId = capturedStore.repoId;
      const capturedRepoGen = capturedStore.repoGeneration;
      const result = await capturedStore.setAmend(nextChecked, {
        baselineLoader: ctx.getAmendBaselineLoader(),
      });
      if (
        result.stale ||
        ctx.getActiveStore() !== capturedStore ||
        capturedStore.repoId !== capturedRepoId ||
        capturedStore.repoGeneration !== capturedRepoGen
      ) {
        return;
      }
      if (inputEl && inputEl.checked !== capturedStore.amend) {
        inputEl.checked = capturedStore.amend;
      }
      ctx.getOnAmendChange()?.(result);
    },

    async reloadAmendBaseline(): Promise<void> {
      if (
        ctx.isRepoBindingMismatch() ||
        ctx.isEffectiveBusy() ||
        ctx.isDisplayAmendLoading()
      ) {
        return;
      }
      await ctx.getActiveStore().loadAmendBaseline(ctx.getAmendBaselineLoader());
    },

    confirmAmendTarget(applyBaselineMessage: boolean): void {
      if (
        ctx.isRepoBindingMismatch() ||
        ctx.isEffectiveBusy() ||
        ctx.isDisplayAmendLoading()
      ) {
        return;
      }
      ctx.getActiveStore().confirmAmendTarget({ applyBaselineMessage });
    },
  };
}
