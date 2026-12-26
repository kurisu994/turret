<script module lang="ts">
  // 导出 Composer 组件属性类型与 Amend 基准辅助，供父级应用壳与单元测试直接消费
  import type { CommandError, RepoSnapshot } from '$lib/ipc';
  import type { RefTreeSnapshot } from '$lib/ipc_m11';
  import type {
    AmendBaselineLoader,
    AmendToggleResult,
    CommitExecutor,
    DraftCommitSettledContext,
    DraftCommitStartContext,
    DraftStore,
    SnapshotRefresher,
  } from '$stores/draft.svelte';
  import {
    countCommitIncludedStagedFiles,
    extractHookStageDiagnostic,
    summarizeCollapsedBody,
    syncTextInputDomValue,
    type ComposerBodyCollapsedSummary,
    type ExtractHookStageDiagnosticParams,
    type HookStageDiagnosticInfo,
    type TextInputValueTarget,
  } from './composerInputSync';
  export {
    countCommitIncludedStagedFiles,
    extractHookStageDiagnostic,
    summarizeCollapsedBody,
    syncTextInputDomValue,
    type ComposerBodyCollapsedSummary,
    type ExtractHookStageDiagnosticParams,
    type HookStageDiagnosticInfo,
    type TextInputValueTarget,
  };

  export interface ComposerProps {
    /** 可注入独立 DraftStore 实例，缺省使用全局单例 */
    store?: DraftStore;
    /** 当前仓库快照，用于提供 repoId/版本/HEAD 与提交门控 */
    snapshot?: RepoSnapshot | null;
    /** 可选当前仓库引用树快照，用于在 HEAD OID 不变时重新核实 Amend 已推送风险（R1-P2-05） */
    refs?: RefTreeSnapshot | null;
    /** 外部全局忙碌态（如其他写操作在途） */
    isBusy?: boolean;
    /** 自定义提交执行器，默认调用后端 repo_commit */
    commitExecutor?: CommitExecutor;
    /** 自定义快照刷新器，Hook 拒绝或 StaleState 后主动拉取最新快照 */
    refreshSnapshot?: SnapshotRefresher;
    /** 可选自定义 Amend 基准加载器（缺省在 Tauri 或 IPC 适配器环境下直连 repo_get_amend_baseline） */
    amendBaselineLoader?: AmendBaselineLoader;
    /** 可选预分配提交 operationId（配合 Activity 关联真实取消链路） */
    commitOperationId?: string;
    /** 提交启动前同步回调（透传 repoId 与真实 operationId，供 Activity 绑定取消令牌） */
    onCommitStart?: (context: DraftCommitStartContext) => void;
    /** 提交落定（成功、失败、取消或 stale）回调，供 Activity 结束任务并解绑 */
    onCommitSettled?: (context: DraftCommitSettledContext) => void;
    /** 提交成功回调，通知上层同步最新快照 */
    onCommitSuccess?: (snapshot: RepoSnapshot) => void;
    /** 提交失败回调 */
    onCommitError?: (error: CommandError) => void;
    /** 失败后自动或手动刷新快照成功回调，通知上层更新仓库快照 */
    onSnapshotRefreshed?: (snapshot: RepoSnapshot) => void;
    /** Amend 模式切换结果回调（便于上层同步原生菜单勾选态或触发联动） */
    onAmendChange?: (result: AmendToggleResult) => void;
    /** 初始详细输出面板展开状态（缺省在存在日志或 stderr 时默认展开） */
    defaultDetailsExpanded?: boolean;
    /** 详细说明框初始展开状态（默认展开，可点击收起） */
    defaultBodyExpanded?: boolean;
  }
</script>

<script lang="ts">
  // Working Copy 提交编写面板：按仓库严格隔离草稿、Subject/Body 50/72 软提示、Amend 基准与已推送提示、--no-verify 范围说明、AI 独立流式预览区、换绑销毁清理与脱敏诊断面板
  import { untrack } from 'svelte';
  import { draftStore } from '$stores/draft.svelte';
  import {
    buildComposerDiagnostics,
    evaluateAmendViewModel,
    resolveAiStreamStatusLabel,
    resolveCommitButtonLabel,
    resolveComposerDraftDisplay,
    resolveEffectiveSnapshot,
    resolvePreviewInvalidationNote,
    resolveSubmitDisabledReason,
    type AmendViewModel,
    type ComposerDiagnosticsModel,
    type ComposerDraftDisplay,
  } from './composerModel';
  import { createComposerActionRunner } from './composerActions';
  import ComposerFormFields from './ComposerFormFields.svelte';
  import ComposerAmendBanners from './ComposerAmendBanners.svelte';
  import ComposerAiPreview from './ComposerAiPreview.svelte';
  import ComposerDiagnosticsPanel from './ComposerDiagnosticsPanel.svelte';

  let {
    store,
    snapshot,
    refs,
    isBusy = false,
    commitExecutor,
    refreshSnapshot,
    amendBaselineLoader,
    commitOperationId,
    onCommitStart,
    onCommitSettled,
    onCommitSuccess,
    onCommitError,
    onSnapshotRefreshed,
    onAmendChange,
    defaultDetailsExpanded,
    defaultBodyExpanded = true,
  }: ComposerProps = $props();

  const activeStore = $derived<DraftStore>(store ?? draftStore);

  let userDetailsExpanded = $state<boolean | null>(null);
  let lastSyncedStore: DraftStore | undefined = undefined;
  let lastSyncedStateVersion: number | undefined = undefined;
  let lastSyncedIndexVersion: number | undefined = undefined;
  let lastSyncedHeadOid: string | null | undefined = undefined;

  // P1-16：换绑 DraftStore 或组件销毁卸载时，主动取消并释放旧 store 所属在途 AI 请求
  $effect(() => {
    const boundStore = activeStore;
    return () => {
      untrack(() => {
        if (boundStore.isGenerating) {
          void boundStore.stopAiGeneration('disposed');
        }
      });
    };
  });

  // P1-11 / P1-14：首次挂载与后续任意仓库/Store/快照（含 HEAD OID）变化时均立即同步绑定，并用 untrack 隔离写入防止重入循环
  $effect(() => {
    const currentStore = activeStore;
    const nextSnapshot = snapshot;

    untrack(() => {
      if (lastSyncedStore !== currentStore) {
        lastSyncedStore = currentStore;
        lastSyncedStateVersion = undefined;
        lastSyncedIndexVersion = undefined;
        lastSyncedHeadOid = undefined;
        userDetailsExpanded = null;
        actionRunner.invalidateInFlightCallbacks();
      }

      if (nextSnapshot === undefined) {
        return;
      }

      const nextRepoId = nextSnapshot?.repoId ?? null;
      const nextStateVersion = nextSnapshot?.stateVersion;
      const nextIndexVersion = nextSnapshot?.indexVersion;
      const nextHeadOid = nextSnapshot?.headOid ?? null;

      if (currentStore.repoId !== nextRepoId) {
        currentStore.resetForRepoSwitch(
          nextRepoId,
          nextIndexVersion ?? null,
          nextSnapshot === null ? undefined : nextHeadOid,
        );
        if (nextSnapshot !== null) {
          currentStore.syncRepoMetadata(nextSnapshot);
        }
        userDetailsExpanded = null;
        actionRunner.invalidateInFlightCallbacks();
      } else if (nextSnapshot !== null) {
        const versionChanged =
          nextStateVersion !== lastSyncedStateVersion ||
          nextIndexVersion !== lastSyncedIndexVersion;
        if (
          nextIndexVersion !== undefined &&
          lastSyncedIndexVersion !== undefined &&
          nextIndexVersion !== lastSyncedIndexVersion
        ) {
          currentStore.onIndexVersionChanged(nextIndexVersion);
        }
        currentStore.syncRepoMetadata(nextSnapshot);
        if (lastSyncedHeadOid === undefined || nextHeadOid !== lastSyncedHeadOid) {
          currentStore.onHeadOidChanged(nextHeadOid);
        }
        if (versionChanged && currentStore.requiresRefreshReview) {
          currentStore.applyRefreshedSnapshot(nextSnapshot);
        }
      }

      lastSyncedStateVersion = nextStateVersion;
      lastSyncedIndexVersion = nextIndexVersion;
      lastSyncedHeadOid = nextSnapshot === null ? undefined : nextHeadOid;
    });
  });

  // R1-P2-05：当外部传入最新引用树快照时，同步至 DraftStore 重新核实 HEAD 不变场景下的 Amend 已推送风险（内部自带指纹去重）
  $effect(() => {
    const currentStore = activeStore;
    const nextRefs = refs;
    const loader = amendBaselineLoader;
    if (nextRefs === undefined || nextRefs === null) {
      return;
    }
    untrack(() => {
      if (currentStore.repoId === nextRefs.repoId) {
        void currentStore.syncRepoRefs(nextRefs, {
          baselineLoader: loader,
        });
      }
    });
  });

  const snapshotRepoId = $derived<string | null | undefined>(
    snapshot === undefined ? undefined : (snapshot?.repoId ?? null),
  );

  // SSR 或异步切仓瞬间防护：当外部 snapshot.repoId 与 Store 绑定仓库不一致时禁止回显与提交
  const isRepoBindingMismatch = $derived<boolean>(
    snapshotRepoId !== undefined && activeStore.repoId !== snapshotRepoId,
  );

  const effectiveSnapshot = $derived<RepoSnapshot | null | undefined>(
    resolveEffectiveSnapshot(snapshot, activeStore.refreshedSnapshot),
  );

  const effectiveBusy = $derived<boolean>(
    isBusy || activeStore.submitting || activeStore.refreshInFlight,
  );
  const draftDisplay = $derived<ComposerDraftDisplay>(
    resolveComposerDraftDisplay(activeStore, isRepoBindingMismatch, effectiveBusy),
  );
  const currentEffectiveHeadOid = $derived<string | null>(
    effectiveSnapshot !== undefined
      ? (effectiveSnapshot?.headOid ?? null)
      : activeStore.knownHeadOid,
  );
  const isAmendReady = $derived<boolean>(
    !isRepoBindingMismatch &&
      draftDisplay.amend &&
      (effectiveSnapshot !== undefined
        ? activeStore.isAmendBaselineReadyFor(effectiveSnapshot)
        : activeStore.isAmendBaselineReady),
  );
  const hasSubject = $derived<boolean>(draftDisplay.subject.trim().length > 0);
  const hasStagedChanges = $derived<boolean>(
    effectiveSnapshot === undefined
      ? true
      : (effectiveSnapshot?.allowedActions.hasStagedChanges ?? false),
  );

  const amendVm = $derived<AmendViewModel>(
    evaluateAmendViewModel({
      isRepoBindingMismatch,
      storeRepoId: activeStore.repoId,
      displayAmend: draftDisplay.amend,
      displayAmendLoading: draftDisplay.amendLoading,
      displayAmendBaseline: draftDisplay.amendBaseline,
      displayAmendTargetConfirmationRequired: draftDisplay.amendTargetConfirmationRequired,
      currentEffectiveHeadOid,
      effectiveSnapshot,
      hasStagedChanges,
      isAmendReady,
      storeAmendNotReadyReason: activeStore.amendNotReadyReason,
      storeAmendDisabledReason: activeStore.amendDisabledReason,
      effectiveBusy,
    }),
  );

  const commitButtonLabel = $derived<string>(
    resolveCommitButtonLabel(
      activeStore.submitting,
      draftDisplay.amend,
      amendVm.isMessageOnlyAmend,
    ),
  );

  const submitDisabledReason = $derived<string | null>(
    resolveSubmitDisabledReason({
      submitting: activeStore.submitting,
      refreshInFlight: activeStore.refreshInFlight,
      displayAmendLoading: draftDisplay.amendLoading,
      isBusy,
      isRepoBindingMismatch,
      effectiveSnapshot,
      requiresRefreshReview: activeStore.requiresRefreshReview,
      snapshotAppliedForReview: activeStore.snapshotAppliedForReview,
      minRequiredStateVersion: activeStore.minRequiredStateVersion,
      minRequiredIndexVersion: activeStore.minRequiredIndexVersion,
      displayAmend: draftDisplay.amend,
      amendDisabledReason: amendVm.amendDisabledReason,
      isAmendReady,
      amendNotReadyReason: amendVm.amendNotReadyReason,
      hasStagedChanges,
      displayAmendBaseline: draftDisplay.amendBaseline,
      hasSubject,
    }),
  );

  const canSubmit = $derived<boolean>(submitDisabledReason === null);

  const commitScopeSummary = $derived.by<string | null>(() => {
    if (isRepoBindingMismatch || effectiveSnapshot === undefined || effectiveSnapshot === null) {
      return null;
    }
    if (amendVm.isMessageOnlyAmend) {
      return 'Amend 仅更新提交说明，文件树内容保持不变';
    }
    const stagedCount = countCommitIncludedStagedFiles(effectiveSnapshot.files);
    if (draftDisplay.amend) {
      return stagedCount > 0
        ? `Amend 将合并 ${stagedCount} 个已暂存文件变更并更新上次提交`
        : 'Amend 模式就绪';
    }
    if (stagedCount > 0) {
      return `本次将提交 ${stagedCount} 个已暂存文件变更`;
    }
    return effectiveSnapshot.allowedActions.hasStagedChanges
      ? '本次将提交当前已暂存变更'
      : null;
  });

  const streamStatusLabel = $derived<string>(
    resolveAiStreamStatusLabel(
      activeStore.streamPhase,
      activeStore.previewInvalidated,
      activeStore.cancelledByManualEdit,
    ),
  );

  const previewInvalidationNote = $derived<string | null>(
    resolvePreviewInvalidationNote(
      activeStore.streamPhase,
      activeStore.previewInvalidated,
      activeStore.previewInvalidReason,
      activeStore.cancelledByManualEdit,
    ),
  );

  // P1-18：Composer 展示出口统一兜底脱敏，确保绝不回显原始 API Key、环境变量密钥、认证头或 URL 凭据
  const diagnostics = $derived<ComposerDiagnosticsModel>(
    buildComposerDiagnostics({
      isRepoBindingMismatch,
      submitting: activeStore.submitting,
      refreshInFlight: activeStore.refreshInFlight,
      requiresRefreshReview: activeStore.requiresRefreshReview,
      amendBaselineError: activeStore.amendBaselineError,
      streamError: activeStore.streamError,
      lastError: activeStore.lastError,
      lastErrorStderr: activeStore.lastErrorStderr,
      hookLogs: activeStore.hookLogs,
      submittedIndexVersion: activeStore.lastFailedSubmittedIndexVersion,
      latestIndexVersion: activeStore.lastFailedLatestIndexVersion,
    }),
  );

  const detailsExpanded = $derived<boolean>(
    userDetailsExpanded !== null
      ? userDetailsExpanded
      : (defaultDetailsExpanded ?? diagnostics.hasOutputDetails),
  );

  const actionRunner = createComposerActionRunner({
    getActiveStore: () => activeStore,
    getSnapshot: () => snapshot,
    getEffectiveSnapshot: () => effectiveSnapshot,
    isRepoBindingMismatch: () => isRepoBindingMismatch,
    isEffectiveBusy: () => effectiveBusy,
    canSubmit: () => canSubmit,
    getDisplayAmend: () => draftDisplay.amend,
    isDisplayAmendLoading: () => draftDisplay.amendLoading,
    getCommitExecutor: () => commitExecutor,
    getRefreshSnapshot: () => refreshSnapshot,
    getAmendBaselineLoader: () => amendBaselineLoader,
    getCommitOperationId: () => commitOperationId,
    getOnCommitStart: () => onCommitStart,
    getOnCommitSettled: () => onCommitSettled,
    getOnCommitSuccess: () => onCommitSuccess,
    getOnCommitError: () => onCommitError,
    getOnSnapshotRefreshed: () => onSnapshotRefreshed,
    getOnAmendChange: () => onAmendChange,
    expandDetailsOnError: () => {
      userDetailsExpanded = true;
    },
  });

  function handleFormSubmit(event: SubmitEvent): void {
    event.preventDefault();
    void actionRunner.submit();
  }

  function handleEditorKeyDown(event: KeyboardEvent): void {
    if ((event.metaKey || event.ctrlKey) && event.key === 'Enter' && canSubmit) {
      event.preventDefault();
      void actionRunner.submit();
    }
  }

  function toggleDetails(): void {
    userDetailsExpanded = !detailsExpanded;
  }
</script>

<section
  class="composer-root"
  data-focus-scope="composer"
  data-testid="composer-root"
  data-repo-id={activeStore.repoId ?? ''}
  data-submitting={activeStore.submitting ? 'true' : 'false'}
  data-amend={draftDisplay.amend ? 'true' : 'false'}
  data-amend-loading={draftDisplay.amendLoading ? 'true' : 'false'}
  data-amend-ready={draftDisplay.amend && isAmendReady ? 'true' : 'false'}
  data-amend-confirmation-required={draftDisplay.amend && draftDisplay.amendTargetConfirmationRequired ? 'true' : 'false'}
  data-amend-pushed={draftDisplay.amend && draftDisplay.amendBaseline?.isPushedToUpstream ? 'true' : 'false'}
  data-message-only-amend={amendVm.isMessageOnlyAmend ? 'true' : 'false'}
  data-stream-phase={activeStore.streamPhase}
  data-requires-refresh-review={activeStore.requiresRefreshReview ? 'true' : 'false'}
  aria-label="提交信息编写面板"
>
  <form class="composer-form" onsubmit={handleFormSubmit}>
    <ComposerFormFields
      repoKey={activeStore.repoId}
      displaySubject={draftDisplay.subject}
      displayBody={draftDisplay.body}
      displaySubjectLength={draftDisplay.subjectLength}
      displaySubjectOverLimit={draftDisplay.subjectOverLimit}
      displayBodyMaxLineLength={draftDisplay.bodyMaxLineLength}
      displayBodyOverLimit={draftDisplay.bodyOverLimit}
      {defaultBodyExpanded}
      inputsDisabled={effectiveBusy || isRepoBindingMismatch}
      displayAmend={draftDisplay.amend}
      displayAmendLoading={draftDisplay.amendLoading}
      amendCheckboxDisabled={amendVm.amendCheckboxDisabled}
      amendDisabledReason={amendVm.amendDisabledReason}
      displayNoVerify={draftDisplay.noVerify}
      submitting={activeStore.submitting}
      {canSubmit}
      {submitDisabledReason}
      {commitScopeSummary}
      {commitButtonLabel}
      onSubjectInput={(value) => activeStore.setSubject(value)}
      onBodyInput={(value) => activeStore.setBody(value)}
      onEditorKeyDown={handleEditorKeyDown}
      onAmendToggle={(checked, inputEl) => void actionRunner.toggleAmend(checked, inputEl)}
      onNoVerifyChange={(checked) => activeStore.setNoVerify(checked)}
    >
      {#snippet amendNotices()}
        <ComposerAmendBanners
          displayAmend={draftDisplay.amend}
          displayAmendLoading={draftDisplay.amendLoading}
          displayAmendBaseline={draftDisplay.amendBaseline}
          displayAmendTargetConfirmationRequired={draftDisplay.amendTargetConfirmationRequired}
          displayAmendDriftedFromHeadOid={draftDisplay.amendDriftedFromHeadOid}
          {currentEffectiveHeadOid}
          isAmendBaselineMatchedForHead={amendVm.isAmendBaselineMatchedForHead}
          amendNotReadyReason={amendVm.amendNotReadyReason}
          showAmendTargetConfirmationBanner={amendVm.showAmendTargetConfirmationBanner}
          isMessageOnlyAmend={amendVm.isMessageOnlyAmend}
          sanitizedAmendError={diagnostics.sanitizedAmendError}
          {effectiveBusy}
          onReloadAmendBaseline={() => void actionRunner.reloadAmendBaseline()}
          onConfirmAmendTarget={(applyMsg) => actionRunner.confirmAmendTarget(applyMsg)}
          onCancelAmend={() => void actionRunner.toggleAmend(false)}
          onDismissAmendError={() => activeStore.clearAmendBaselineError()}
        />
      {/snippet}
    </ComposerFormFields>
  </form>

  <!-- AI 流式预览与 Hook 诊断共享限高滚动容器：双面板同时出现时统一受最大高度限制并内部滚动，严防挤压提交标题与贴底操作栏 -->
  {#if draftDisplay.showAiPreview || diagnostics.showHookPanel}
    <div class="composer-aux-panels" data-testid="composer-aux-panels">
      {#if draftDisplay.showAiPreview}
        <div class="composer-aux-panel" data-testid="composer-aux-ai-panel">
          <ComposerAiPreview
            streamPhase={activeStore.streamPhase}
            previewInvalidated={activeStore.previewInvalidated}
            {streamStatusLabel}
            cancelledByManualEdit={activeStore.cancelledByManualEdit}
            {previewInvalidationNote}
            sanitizedStreamError={diagnostics.sanitizedStreamError}
            hasPreviewContent={draftDisplay.hasPreviewContent}
            previewSubject={activeStore.previewSubject}
            previewBody={activeStore.previewBody}
            streamBuffer={activeStore.streamBuffer}
            canAdoptCurrentPreview={draftDisplay.canAdoptCurrentPreview}
            onStop={() => activeStore.cancelAiStream('user_cancel')}
            onAdopt={() => activeStore.adoptAiPreview()}
            onDismiss={() => activeStore.dismissAiPreview()}
          />
        </div>
      {/if}

      {#if diagnostics.showHookPanel}
        <div class="composer-aux-panel" data-testid="composer-aux-hook-panel">
          <ComposerDiagnosticsPanel
            submitting={activeStore.submitting}
            {effectiveBusy}
            requiresRefreshReview={activeStore.requiresRefreshReview}
            snapshotAppliedForReview={activeStore.snapshotAppliedForReview}
            pendingLatestVersions={activeStore.pendingLatestVersions}
            sanitizedLastError={diagnostics.sanitizedLastError}
            hookStage={diagnostics.hookStage}
            errorGuidance={diagnostics.errorGuidance}
            hasOutputDetails={diagnostics.hasOutputDetails}
            {detailsExpanded}
            sanitizedLastErrorStderr={diagnostics.sanitizedLastErrorStderr}
            sanitizedHookLogs={diagnostics.sanitizedHookLogs}
            onManualRefreshSnapshot={() => void actionRunner.manualRefreshSnapshot()}
            onAcknowledgeSnapshotRefresh={() => activeStore.acknowledgeSnapshotRefresh()}
            onDismissError={() => activeStore.clearError()}
            onToggleDetails={toggleDetails}
          />
        </div>
      {/if}
    </div>
  {/if}
</section>

<style>
  .composer-root {
    display: flex;
    flex-direction: column;
    flex: 1 1 0%;
    gap: var(--wc-composer-gap);
    min-height: var(--wc-composer-root-min-height);
    min-width: 0;
    padding: var(--wc-composer-pad-y) var(--wc-composer-pad-x);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    overflow-x: hidden;
    overflow-y: auto;
    overscroll-behavior: contain;
    box-sizing: border-box;
    user-select: none;
    -webkit-user-select: none;
  }

  .composer-form {
    display: flex;
    flex-direction: column;
    flex: 1 1 0%;
    min-height: var(--wc-composer-form-min-height);
    gap: var(--wc-composer-gap);
    min-width: 0;
    overflow-x: hidden;
    overflow-y: auto;
    overscroll-behavior: contain;
    box-sizing: border-box;
  }

  .composer-aux-panels {
    display: flex;
    flex-direction: column;
    gap: var(--wc-composer-gap);
    flex: 0 0 auto;
    min-height: var(--wc-composer-aux-min-height);
    max-height: var(--wc-composer-aux-max-height);
    overflow-y: auto;
    overscroll-behavior: contain;
    min-width: 0;
  }

  .composer-aux-panel {
    flex-shrink: 0;
    min-width: 0;
  }
</style>
