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
  }
</script>

<script lang="ts">
  // Working Copy 提交编写面板：按仓库严格隔离草稿、Subject/Body 50/72 软提示、Amend 基准与已推送提示、--no-verify 范围说明、AI 独立流式预览区、换绑销毁清理与脱敏诊断面板
  import { untrack } from 'svelte';
  import {
    BODY_LINE_SOFT_LIMIT,
    NO_VERIFY_SCOPE_NOTE,
    SUBJECT_SOFT_LIMIT,
    draftStore,
    getAmendUnavailableReason,
    getCommitErrorGuidance,
    sanitizeAiError,
    sanitizeAiErrorMessage,
    type AmendBaselineState,
  } from '$stores/draft.svelte';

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
  }: ComposerProps = $props();

  const activeStore = $derived<DraftStore>(store ?? draftStore);

  let userDetailsExpanded = $state<boolean | null>(null);
  let lastSyncedStore: DraftStore | undefined = undefined;
  let lastSyncedStateVersion: number | undefined = undefined;
  let lastSyncedIndexVersion: number | undefined = undefined;
  let lastSyncedHeadOid: string | null | undefined = undefined;
  let submitAttemptSeq = 0;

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
        submitAttemptSeq += 1;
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
        submitAttemptSeq += 1;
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

  const effectiveSnapshot = $derived.by<RepoSnapshot | null | undefined>(() => {
    if (snapshot === undefined || snapshot === null) {
      return snapshot;
    }
    const refreshed = activeStore.refreshedSnapshot;
    if (
      refreshed !== null &&
      refreshed.repoId === snapshot.repoId &&
      (refreshed.stateVersion > snapshot.stateVersion ||
        refreshed.indexVersion > snapshot.indexVersion)
    ) {
      return refreshed;
    }
    return snapshot;
  });

  const displaySubject = $derived<string>(
    isRepoBindingMismatch ? '' : activeStore.subject,
  );
  const displayBody = $derived<string>(
    isRepoBindingMismatch ? '' : activeStore.body,
  );
  const displayNoVerify = $derived<boolean>(
    isRepoBindingMismatch ? false : activeStore.noVerify,
  );
  const displayAmend = $derived<boolean>(
    isRepoBindingMismatch ? false : activeStore.amend,
  );
  const displayAmendLoading = $derived<boolean>(
    isRepoBindingMismatch ? false : activeStore.amendBaselineLoading,
  );
  const displayAmendBaseline = $derived<AmendBaselineState | null>(
    isRepoBindingMismatch ? null : activeStore.amendBaseline,
  );
  const displayAmendTargetConfirmationRequired = $derived<boolean>(
    isRepoBindingMismatch ? false : activeStore.amendTargetConfirmationRequired,
  );
  const displayAmendDriftedFromHeadOid = $derived<string | null>(
    isRepoBindingMismatch ? null : activeStore.amendDriftedFromHeadOid,
  );
  const currentEffectiveHeadOid = $derived<string | null>(
    effectiveSnapshot !== undefined
      ? (effectiveSnapshot?.headOid ?? null)
      : activeStore.knownHeadOid,
  );
  const isAmendBaselineMatchedForHead = $derived<boolean>(
    !isRepoBindingMismatch &&
      displayAmend &&
      !displayAmendLoading &&
      displayAmendBaseline !== null &&
      displayAmendBaseline.repoId === activeStore.repoId &&
      displayAmendBaseline.hasHead &&
      displayAmendBaseline.canAmend &&
      (currentEffectiveHeadOid === null ||
        displayAmendBaseline.headOid === currentEffectiveHeadOid.trim().toLowerCase()),
  );
  const isAmendReady = $derived<boolean>(
    !isRepoBindingMismatch &&
      displayAmend &&
      (effectiveSnapshot !== undefined
        ? activeStore.isAmendBaselineReadyFor(effectiveSnapshot)
        : activeStore.isAmendBaselineReady),
  );
  const amendNotReadyReason = $derived<string | null>(
    isRepoBindingMismatch || !displayAmend
      ? null
      : (activeStore.amendNotReadyReason ??
          (!isAmendReady
            ? 'Amend 基准信息尚未就绪或与当前 HEAD 不匹配，请先重新加载并确认 Amend 目标后再提交'
            : null)),
  );
  const sanitizedAmendError = $derived<CommandError | null>(
    isRepoBindingMismatch ? null : sanitizeAiError(activeStore.amendBaselineError),
  );
  const displaySubjectLength = $derived<number>(
    isRepoBindingMismatch ? 0 : activeStore.subjectLength,
  );
  const displaySubjectOverLimit = $derived<boolean>(
    isRepoBindingMismatch ? false : activeStore.subjectOverLimit,
  );
  const displayBodyMaxLineLength = $derived<number>(
    isRepoBindingMismatch ? 0 : activeStore.bodyMaxLineLength,
  );
  const displayBodyOverLimit = $derived<boolean>(
    isRepoBindingMismatch ? false : activeStore.bodyOverLimit,
  );

  const effectiveBusy = $derived<boolean>(
    isBusy || activeStore.submitting || activeStore.refreshInFlight,
  );
  const hasSubject = $derived<boolean>(displaySubject.trim().length > 0);
  const hasStagedChanges = $derived<boolean>(
    effectiveSnapshot === undefined
      ? true
      : (effectiveSnapshot?.allowedActions.hasStagedChanges ?? false),
  );

  const amendDisabledReason = $derived.by<string | null>(() => {
    if (isRepoBindingMismatch) {
      return '正在同步当前仓库草稿绑定，请稍候';
    }
    if (effectiveSnapshot === null) {
      return '请先打开本地仓库后再启用 Amend';
    }
    if (effectiveSnapshot !== undefined) {
      return getAmendUnavailableReason({
        hasRepo: true,
        headKind: effectiveSnapshot.headKind,
        operationKind: effectiveSnapshot.operationKind,
        conflictCount: effectiveSnapshot.conflictCount,
        baseline: displayAmendBaseline,
      });
    }
    return activeStore.amendDisabledReason;
  });

  // 放在 amendDisabledReason 声明之后，避免 SSR 同步求值时触发暂时性死区（TDZ）
  const showAmendTargetConfirmationBanner = $derived<boolean>(
    !isRepoBindingMismatch &&
      displayAmend &&
      amendDisabledReason === null &&
      (displayAmendTargetConfirmationRequired || (!displayAmendLoading && !isAmendReady)),
  );

  // 已勾选 Amend 时即使外部刚出现冲突/操作也允许取消勾选以无损恢复原稿
  const amendCheckboxDisabled = $derived<boolean>(
    effectiveBusy ||
      isRepoBindingMismatch ||
      (!displayAmend && amendDisabledReason !== null),
  );

  const isMessageOnlyAmend = $derived<boolean>(
    !isRepoBindingMismatch &&
      displayAmend &&
      effectiveSnapshot !== undefined &&
      effectiveSnapshot !== null &&
      !hasStagedChanges &&
      amendDisabledReason === null &&
      isAmendReady &&
      displayAmendBaseline !== null &&
      displayAmendBaseline.allowMessageOnlyAmend,
  );

  const commitButtonLabel = $derived.by<string>(() => {
    if (activeStore.submitting) {
      return '提交中...';
    }
    if (displayAmend) {
      return isMessageOnlyAmend ? 'Amend（仅改说明）' : 'Amend Commit';
    }
    return 'Commit';
  });

  const isSnapshotBehindRequired = $derived.by<boolean>(() => {
    if (effectiveSnapshot === undefined || effectiveSnapshot === null) {
      return false;
    }
    const minState = activeStore.minRequiredStateVersion;
    const minIndex = activeStore.minRequiredIndexVersion;
    return (
      (minState !== null && effectiveSnapshot.stateVersion < minState) ||
      (minIndex !== null && effectiveSnapshot.indexVersion < minIndex)
    );
  });

  const submitDisabledReason = $derived.by<string | null>(() => {
    if (activeStore.submitting) {
      return '正在执行提交，请稍候';
    }
    if (activeStore.refreshInFlight) {
      return '正在刷新最新仓库快照，请稍候';
    }
    if (displayAmendLoading) {
      return '正在加载 Amend 基准信息，请稍候';
    }
    if (isBusy) {
      return '仓库正在执行其他操作，请稍候';
    }
    if (isRepoBindingMismatch) {
      return '正在同步当前仓库草稿绑定，请稍候';
    }
    if (effectiveSnapshot === null) {
      return '请先打开本地仓库后再执行提交';
    }
    if (activeStore.requiresRefreshReview) {
      return activeStore.snapshotAppliedForReview
        ? '最新仓库快照已刷新，请先确认最新暂存内容后再重试提交'
        : '仓库或暂存区已变更，请先刷新并确认最新快照后再重试提交';
    }
    if (isSnapshotBehindRequired) {
      return '当前仓库快照版本已过期，请刷新最新快照后再重试提交';
    }
    if (effectiveSnapshot !== undefined) {
      if (effectiveSnapshot.conflictCount > 0) {
        return '工作区存在未解决冲突，请先解决冲突并暂存';
      }
      if (!displayAmend && !effectiveSnapshot.allowedActions.canCommit) {
        return '当前暂存区没有可提交的变更';
      }
      if (displayAmend) {
        if (amendDisabledReason !== null) {
          return amendDisabledReason;
        }
        if (!isAmendReady) {
          return (
            amendNotReadyReason ??
            'Amend 基准尚未就绪或 HEAD 已发生变化，请先重新加载并确认 Amend 目标后再提交'
          );
        }
        if (
          !hasStagedChanges &&
          (displayAmendBaseline === null || !displayAmendBaseline.allowMessageOnlyAmend)
        ) {
          return '当前仓库状态不允许仅修改提交说明的 Amend';
        }
      }
    } else if (displayAmend) {
      if (amendDisabledReason !== null) {
        return amendDisabledReason;
      }
      if (!isAmendReady) {
        return (
          amendNotReadyReason ??
          'Amend 基准尚未就绪或 HEAD 已发生变化，请先重新加载并确认 Amend 目标后再提交'
        );
      }
    }
    if (!hasSubject) {
      return '请先输入提交标题（Subject）';
    }
    return null;
  });

  const canSubmit = $derived<boolean>(submitDisabledReason === null);

  const hasPreviewContent = $derived<boolean>(
    !isRepoBindingMismatch &&
      (activeStore.previewSubject.trim().length > 0 ||
        activeStore.previewBody.trim().length > 0 ||
        activeStore.streamBuffer.trim().length > 0),
  );

  const canAdoptCurrentPreview = $derived<boolean>(
    !isRepoBindingMismatch && activeStore.canAdoptPreview && !effectiveBusy,
  );

  const showAiPreview = $derived<boolean>(
    !isRepoBindingMismatch &&
      (activeStore.streamPhase !== 'idle' ||
        activeStore.streamBuffer.length > 0 ||
        activeStore.streamError !== null ||
        activeStore.cancelledByManualEdit),
  );

  const streamStatusLabel = $derived.by<string>(() => {
    if (activeStore.previewInvalidated && activeStore.streamPhase === 'completed') {
      return '预览已失效（不可采纳）';
    }
    switch (activeStore.streamPhase) {
      case 'streaming':
        return '流式生成中...';
      case 'completed':
        return '生成完成';
      case 'failed':
        return '生成失败（原草稿已保留）';
      case 'cancelled':
        return activeStore.cancelledByManualEdit
          ? '已因手动编辑中止（原草稿已保留）'
          : '已中止（原草稿已保留）';
      case 'idle':
        return '空闲';
    }
  });

  const previewInvalidationNote = $derived.by<string | null>(() => {
    if (!activeStore.previewInvalidated || activeStore.cancelledByManualEdit) {
      return null;
    }
    switch (activeStore.previewInvalidReason) {
      case 'index_changed':
        return '暂存区内容已发生变化，当前 AI 预览已失效且禁止采纳，请重新生成。';
      case 'head_changed':
        return '仓库 HEAD 提交已发生变化，当前 AI 预览已失效且禁止采纳，请重新生成。';
      case 'amend_toggled':
        return '提交模式（Amend）已切换，当前 AI 预览已失效且禁止采纳，请重新生成。';
      case 'committed':
        return '提交已完成，旧 AI 预览已自动失效。';
      case 'manual_edit':
        return '检测到草稿已手动修改，旧 AI 预览已失效且禁止采纳。';
      case 'user_cancel':
        return '本次 AI 流式生成已取消，未完成预览禁止采纳，原草稿已完整保留。';
      case 'repo_switch':
        return '仓库上下文已切换，旧 AI 预览已失效。';
      default:
        return activeStore.streamPhase === 'failed'
          ? null
          : '当前 AI 预览已失效且禁止采纳，原草稿已完整保留。';
    }
  });

  // P1-18：Composer 展示出口统一兜底脱敏，确保绝不回显原始 API Key、环境变量密钥、认证头或 URL 凭据
  const sanitizedStreamError = $derived<CommandError | null>(
    isRepoBindingMismatch ? null : sanitizeAiError(activeStore.streamError),
  );
  const sanitizedLastError = $derived<CommandError | null>(
    isRepoBindingMismatch ? null : sanitizeAiError(activeStore.lastError),
  );
  const sanitizedLastErrorStderr = $derived<string | null>(
    isRepoBindingMismatch || activeStore.lastErrorStderr === null
      ? null
      : sanitizeAiErrorMessage(activeStore.lastErrorStderr),
  );
  const sanitizedHookLogs = $derived<readonly string[]>(
    isRepoBindingMismatch
      ? []
      : activeStore.hookLogs.map((line) => sanitizeAiErrorMessage(line)),
  );

  const hasOutputDetails = $derived<boolean>(
    !isRepoBindingMismatch &&
      (sanitizedLastErrorStderr !== null || sanitizedHookLogs.length > 0),
  );

  const detailsExpanded = $derived<boolean>(
    userDetailsExpanded !== null
      ? userDetailsExpanded
      : (defaultDetailsExpanded ?? hasOutputDetails),
  );

  const showHookPanel = $derived<boolean>(
    !isRepoBindingMismatch &&
      (activeStore.submitting ||
        activeStore.refreshInFlight ||
        activeStore.requiresRefreshReview ||
        sanitizedLastError !== null ||
        hasOutputDetails),
  );

  const errorGuidance = $derived<string | null>(
    !isRepoBindingMismatch && sanitizedLastError !== null
      ? getCommitErrorGuidance(sanitizedLastError)
      : null,
  );

  function isSameCallbackContext(
    capturedStore: DraftStore,
    capturedRepoId: string,
    capturedRepoGen: number,
    capturedSubmitSeq: number,
  ): boolean {
    const currentSnapRepoId =
      snapshot === undefined ? capturedStore.repoId : (snapshot?.repoId ?? null);
    return (
      activeStore === capturedStore &&
      capturedStore.repoId === capturedRepoId &&
      capturedStore.repoGeneration === capturedRepoGen &&
      currentSnapRepoId === capturedRepoId &&
      submitAttemptSeq === capturedSubmitSeq
    );
  }

  async function handleSubmit(): Promise<void> {
    if (!canSubmit || isRepoBindingMismatch) {
      return;
    }

    const capturedStore = activeStore;
    const targetRepoId = effectiveSnapshot?.repoId ?? capturedStore.repoId ?? '';
    if (targetRepoId.trim().length === 0 || capturedStore.repoId !== targetRepoId) {
      return;
    }

    const targetStateVersion = effectiveSnapshot?.stateVersion ?? 1;
    const targetIndexVersion = effectiveSnapshot?.indexVersion ?? 1;
    const capturedRepoGen = capturedStore.repoGeneration;
    const capturedSubmitSeq = (submitAttemptSeq += 1);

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
      commitExecutor,
      {
        refreshSnapshot,
        onCommitStart,
        onCommitSettled,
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
          onSnapshotRefreshed?.(latestSnap);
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
      onCommitSuccess?.(result.snapshot);
    } else if (!result.ok && result.error !== null) {
      userDetailsExpanded = true;
      onCommitError?.(result.error);
    }
  }

  async function handleManualRefreshSnapshot(): Promise<void> {
    if (isRepoBindingMismatch || effectiveBusy) {
      return;
    }
    const capturedStore = activeStore;
    const capturedRepoId = capturedStore.repoId;
    if (capturedRepoId === null) {
      return;
    }
    const capturedRepoGen = capturedStore.repoGeneration;
    const capturedSeq = submitAttemptSeq;

    const latestSnap = await capturedStore.refreshLatestSnapshot(refreshSnapshot);
    if (
      latestSnap !== null &&
      isSameCallbackContext(capturedStore, capturedRepoId, capturedRepoGen, capturedSeq)
    ) {
      onSnapshotRefreshed?.(latestSnap);
    }
  }

  async function handleAmendToggle(
    nextChecked: boolean,
    inputEl?: HTMLInputElement | null,
  ): Promise<void> {
    if (isRepoBindingMismatch || effectiveBusy) {
      if (inputEl) {
        inputEl.checked = displayAmend;
      }
      return;
    }
    const capturedStore = activeStore;
    const capturedRepoId = capturedStore.repoId;
    const capturedRepoGen = capturedStore.repoGeneration;
    const result = await capturedStore.setAmend(nextChecked, {
      baselineLoader: amendBaselineLoader,
    });
    if (
      result.stale ||
      activeStore !== capturedStore ||
      capturedStore.repoId !== capturedRepoId ||
      capturedStore.repoGeneration !== capturedRepoGen
    ) {
      return;
    }
    if (inputEl && inputEl.checked !== capturedStore.amend) {
      inputEl.checked = capturedStore.amend;
    }
    onAmendChange?.(result);
  }

  async function handleReloadAmendBaseline(): Promise<void> {
    if (isRepoBindingMismatch || effectiveBusy || displayAmendLoading) {
      return;
    }
    await activeStore.loadAmendBaseline(amendBaselineLoader);
  }

  function handleConfirmAmendTarget(applyBaselineMessage: boolean): void {
    if (isRepoBindingMismatch || effectiveBusy || displayAmendLoading) {
      return;
    }
    activeStore.confirmAmendTarget({ applyBaselineMessage });
  }

  function handleFormSubmit(event: SubmitEvent): void {
    event.preventDefault();
    void handleSubmit();
  }

  function handleEditorKeyDown(event: KeyboardEvent): void {
    if ((event.metaKey || event.ctrlKey) && event.key === 'Enter' && canSubmit) {
      event.preventDefault();
      void handleSubmit();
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
  data-amend={displayAmend ? 'true' : 'false'}
  data-amend-loading={displayAmendLoading ? 'true' : 'false'}
  data-amend-ready={displayAmend && isAmendReady ? 'true' : 'false'}
  data-amend-confirmation-required={displayAmend && displayAmendTargetConfirmationRequired ? 'true' : 'false'}
  data-amend-pushed={displayAmend && displayAmendBaseline?.isPushedToUpstream ? 'true' : 'false'}
  data-message-only-amend={isMessageOnlyAmend ? 'true' : 'false'}
  data-stream-phase={activeStore.streamPhase}
  data-requires-refresh-review={activeStore.requiresRefreshReview ? 'true' : 'false'}
  aria-label="提交信息编写面板"
>
  <form class="composer-form" onsubmit={handleFormSubmit}>
    <!-- 用户草稿区（按仓库严格隔离，并与 AI 流式预览分离） -->
    <div class="draft-section" data-testid="composer-draft-section">
      <div class="field-group">
        <div class="field-header">
          <label class="field-label" for="composer-subject-field">提交标题 (Subject)</label>
          <span
            id="composer-subject-hint"
            class={['counter-badge', displaySubjectOverLimit && 'counter-badge-warning']}
            data-testid="composer-subject-counter"
            data-over-limit={displaySubjectOverLimit ? 'true' : 'false'}
          >
            {displaySubjectLength} / {SUBJECT_SOFT_LIMIT}
            {#if displaySubjectOverLimit}
              <span class="counter-warning-text">· 超出建议 50 字符（仅提示，不截断）</span>
            {/if}
          </span>
        </div>

        <input
          id="composer-subject-field"
          type="text"
          class={['composer-input', displaySubjectOverLimit && 'composer-field-warning']}
          data-testid="composer-subject-input"
          placeholder="简要概括本次提交变更（建议 50 字符以内，超长不会截断）"
          aria-label="提交标题 (Subject)"
          aria-describedby="composer-subject-hint"
          value={displaySubject}
          disabled={effectiveBusy || isRepoBindingMismatch}
          oninput={(event) => activeStore.setSubject(event.currentTarget.value)}
          onkeydown={handleEditorKeyDown}
        />
      </div>

      <div class="field-group">
        <div class="field-header">
          <label class="field-label" for="composer-body-field">详细说明 (Body)</label>
          <span
            id="composer-body-hint"
            class={['counter-badge', displayBodyOverLimit && 'counter-badge-warning']}
            data-testid="composer-body-counter"
            data-over-limit={displayBodyOverLimit ? 'true' : 'false'}
          >
            最长行 {displayBodyMaxLineLength} / {BODY_LINE_SOFT_LIMIT}
            {#if displayBodyOverLimit}
              <span class="counter-warning-text">· 超出建议 72 字符行宽（仅提示，不截断）</span>
            {/if}
          </span>
        </div>

        <textarea
          id="composer-body-field"
          class={['composer-textarea', displayBodyOverLimit && 'composer-field-warning']}
          data-testid="composer-body-input"
          rows={4}
          placeholder="补充变更背景、取舍与验证细节（建议每行 72 字符以内，超长不会截断）"
          aria-label="提交正文 (Body)"
          aria-describedby="composer-body-hint"
          value={displayBody}
          disabled={effectiveBusy || isRepoBindingMismatch}
          oninput={(event) => activeStore.setBody(event.currentTarget.value)}
          onkeydown={handleEditorKeyDown}
        ></textarea>
      </div>
    </div>

    <!-- Amend 目标漂移/基准未就绪确认横幅（R1-P1-01：保留用户已编辑内容，未显式确认新 HEAD 前阻断提交与 AI 生成） -->
    {#if showAmendTargetConfirmationBanner}
      <div
        class="amend-banner amend-banner-warning"
        role="alert"
        data-testid="composer-amend-drift-banner"
        data-drifted-from={displayAmendDriftedFromHeadOid ?? ''}
        data-current-head={currentEffectiveHeadOid ?? ''}
        data-baseline-matched={isAmendBaselineMatchedForHead ? 'true' : 'false'}
      >
        <strong class="amend-banner-title">
          {displayAmendTargetConfirmationRequired
            ? '仓库 HEAD 已变更，请先确认 Amend 目标'
            : 'Amend 基准尚未就绪'}
        </strong>
        <p class="amend-banner-text">
          {#if displayAmendTargetConfirmationRequired}
            当前仓库 HEAD 已从
            {displayAmendDriftedFromHeadOid ? displayAmendDriftedFromHeadOid.slice(0, 7) : '旧提交'}
            变更为
            {currentEffectiveHeadOid ? currentEffectiveHeadOid.slice(0, 7) : '新提交'}
            {#if isAmendBaselineMatchedForHead && displayAmendBaseline}
              （新 HEAD 标题：{displayAmendBaseline.headSubject}）
            {/if}
            。您的当前编辑内容已完整保留，确认目标或取消 Amend 前已暂停提交与 AI 生成。
          {:else}
            {amendNotReadyReason ?? '当前 Amend 基准尚未加载完成或与 HEAD 不匹配，请重新加载基准后再执行 Amend。'}
          {/if}
        </p>
        <div class="amend-drift-actions">
          {#if !isAmendBaselineMatchedForHead}
            <button
              type="button"
              class="composer-btn composer-btn-compact composer-btn-primary"
              data-testid="composer-amend-reload-baseline-btn"
              disabled={effectiveBusy || displayAmendLoading}
              onclick={() => void handleReloadAmendBaseline()}
            >
              {displayAmendLoading ? '正在加载新 HEAD 基准...' : '重新加载新 HEAD 基准'}
            </button>
          {:else if displayAmendTargetConfirmationRequired}
            <button
              type="button"
              class="composer-btn composer-btn-compact composer-btn-primary"
              data-testid="composer-amend-confirm-keep-draft-btn"
              disabled={effectiveBusy || displayAmendLoading}
              onclick={() => handleConfirmAmendTarget(false)}
            >
              保留当前编辑并确认 Amend 新 HEAD
            </button>
            <button
              type="button"
              class="composer-btn composer-btn-compact"
              data-testid="composer-amend-confirm-use-new-message-btn"
              disabled={effectiveBusy || displayAmendLoading}
              onclick={() => handleConfirmAmendTarget(true)}
            >
              改用新 HEAD 提交说明并确认
            </button>
          {/if}
          <button
            type="button"
            class="composer-btn composer-btn-compact"
            data-testid="composer-amend-cancel-from-drift-btn"
            disabled={effectiveBusy}
            onclick={() => void handleAmendToggle(false)}
          >
            取消 Amend（恢复原稿）
          </button>
        </div>
      </div>
    {/if}

    <!-- Amend 基准风险、结构与仅改说明提示区 -->
    {#if displayAmend && displayAmendBaseline?.isPushedToUpstream && displayAmendBaseline.warningMessage}
      <div
        class="amend-banner amend-banner-warning"
        role="status"
        data-testid="composer-amend-pushed-warning"
        data-upstream-ref={displayAmendBaseline.upstreamRef ?? ''}
      >
        <strong class="amend-banner-title">已推送至上游提示（仅提示，不阻断）</strong>
        <p class="amend-banner-text">{displayAmendBaseline.warningMessage}</p>
      </div>
    {/if}

    {#if displayAmend && displayAmendBaseline?.commitStructureNote}
      <div
        class="amend-banner amend-banner-info"
        role="status"
        data-testid="composer-amend-structure-note"
        data-commit-structure={displayAmendBaseline.isRootCommit ? 'root' : 'merge'}
        data-parent-count={displayAmendBaseline.parentCount}
      >
        <strong class="amend-banner-title">
          {displayAmendBaseline.isRootCommit ? '根提交 Amend 基准' : '多父合并提交 Amend 基准'}
        </strong>
        <p class="amend-banner-text">{displayAmendBaseline.commitStructureNote}</p>
      </div>
    {/if}

    {#if isMessageOnlyAmend}
      <p
        class="amend-banner amend-banner-info amend-banner-text"
        role="status"
        data-testid="composer-amend-message-only-note"
      >
        当前无新增暂存变更，将以“仅修改提交说明（Message-only Amend）”方式更新上次提交，文件树内容保持不变。
      </p>
    {/if}

    {#if sanitizedAmendError !== null}
      <div
        class="amend-banner amend-banner-error"
        role="alert"
        data-testid="composer-amend-error"
        data-error-code={sanitizedAmendError.code}
      >
        <div class="amend-error-row">
          <span>
            <strong>Amend 基准加载失败（[{sanitizedAmendError.code}]）</strong>
            {sanitizedAmendError.message}（原草稿已完整保留）
          </span>
          <button
            type="button"
            class="composer-btn composer-btn-compact"
            data-testid="composer-amend-error-dismiss"
            onclick={() => activeStore.clearAmendBaselineError()}
          >
            关闭
          </button>
        </div>
      </div>
    {/if}

    <!-- 提交选项与提交主按钮 -->
    <div class="composer-footer">
      <div class="composer-options">
        <div class="amend-block">
          <div class="amend-toggle-row">
            <label class="checkbox-label" title={amendDisabledReason ?? '修正最近一次提交（可逆恢复原稿）'}>
              <input
                type="checkbox"
                class="checkbox-input"
                data-testid="composer-amend-checkbox"
                checked={displayAmend}
                disabled={amendCheckboxDisabled}
                aria-disabled={amendCheckboxDisabled ? 'true' : undefined}
                aria-busy={displayAmendLoading ? 'true' : undefined}
                onchange={(event) =>
                  void handleAmendToggle(event.currentTarget.checked, event.currentTarget)}
              />
              <span class="checkbox-title">修正上次提交 (Amend)</span>
            </label>
            {#if displayAmendLoading}
              <span
                class="status-pill status-pill-info"
                role="status"
                data-testid="composer-amend-loading"
              >
                正在加载上次提交...
              </span>
            {/if}
          </div>
          {#if amendDisabledReason !== null && !displayAmend}
            <p class="amend-disabled-note" data-testid="composer-amend-disabled-reason">
              {amendDisabledReason}
            </p>
          {/if}
        </div>

        <div class="no-verify-block">
          <label class="checkbox-label">
            <input
              type="checkbox"
              class="checkbox-input"
              data-testid="composer-no-verify-checkbox"
              checked={displayNoVerify}
              disabled={effectiveBusy || isRepoBindingMismatch}
              onchange={(event) => activeStore.setNoVerify(event.currentTarget.checked)}
            />
            <span class="checkbox-title">跳过钩子 (--no-verify / Skip Hooks)</span>
          </label>
          <p
            class={['no-verify-note', displayNoVerify && 'no-verify-note-active']}
            data-testid="composer-no-verify-note"
          >
            {NO_VERIFY_SCOPE_NOTE}
          </p>
        </div>
      </div>

      <div class="submit-actions">
        <button
          type="submit"
          class="composer-btn composer-btn-primary"
          data-testid="composer-commit-button"
          disabled={!canSubmit}
          aria-disabled={!canSubmit ? 'true' : undefined}
          aria-busy={activeStore.submitting ? 'true' : undefined}
          title={submitDisabledReason ??
            (displayAmend
              ? '执行 Amend 提交 (Cmd/Ctrl + Enter)'
              : '执行 Git 提交 (Cmd/Ctrl + Enter)')}
        >
          {commitButtonLabel}
        </button>
      </div>
    </div>
  </form>

  <!-- AI 流式预览隔离区（独立展示，不自动覆写用户草稿；失效后禁用采纳） -->
  {#if showAiPreview}
    <section
      class="ai-preview-card"
      data-testid="composer-ai-preview"
      data-stream-phase={activeStore.streamPhase}
      data-preview-invalidated={activeStore.previewInvalidated ? 'true' : 'false'}
      aria-label="AI 提交信息流式预览"
      aria-live="polite"
    >
      <header class="ai-preview-header">
        <div class="ai-preview-title-row">
          <strong class="section-title">AI 流式预览</strong>
          <span class="isolation-badge">与当前草稿分离</span>
          <span
            class={[
              'status-pill',
              activeStore.streamPhase === 'streaming' && 'status-pill-info',
              activeStore.streamPhase === 'completed' &&
                !activeStore.previewInvalidated &&
                'status-pill-success',
              activeStore.streamPhase === 'completed' &&
                activeStore.previewInvalidated &&
                'status-pill-warning',
              activeStore.streamPhase === 'failed' && 'status-pill-error',
              activeStore.streamPhase === 'cancelled' && 'status-pill-warning',
            ]}
            data-testid="composer-ai-preview-status"
          >
            {streamStatusLabel}
          </span>
        </div>

        <div class="ai-preview-actions">
          {#if activeStore.streamPhase === 'streaming'}
            <button
              type="button"
              class="composer-btn composer-btn-compact"
              data-testid="composer-ai-stop-button"
              onclick={() => activeStore.cancelAiStream('user_cancel')}
            >
              停止
            </button>
          {/if}
          <button
            type="button"
            class="composer-btn composer-btn-compact composer-btn-primary"
            data-testid="composer-ai-adopt-button"
            disabled={!canAdoptCurrentPreview}
            aria-disabled={!canAdoptCurrentPreview ? 'true' : undefined}
            onclick={() => activeStore.adoptAiPreview()}
          >
            采纳
          </button>
          <button
            type="button"
            class="composer-btn composer-btn-compact"
            data-testid="composer-ai-dismiss-button"
            onclick={() => activeStore.dismissAiPreview()}
          >
            放弃
          </button>
        </div>
      </header>

      {#if activeStore.cancelledByManualEdit}
        <p class="preview-notice preview-notice-warning" data-testid="composer-ai-cancelled-manual-note">
          检测到手动编辑，已立即中止 AI 流式生成并丢弃后续旧帧；当前草稿内容不受影响。
        </p>
      {/if}

      {#if previewInvalidationNote}
        <p class="preview-notice preview-notice-warning" data-testid="composer-ai-preview-invalidated-note">
          {previewInvalidationNote}
        </p>
      {/if}

      {#if sanitizedStreamError}
        <div
          class="preview-notice preview-notice-error"
          role="alert"
          data-testid="composer-ai-preview-error"
          data-error-code={sanitizedStreamError.code}
        >
          <strong>[{sanitizedStreamError.code}]</strong>
          <span>{sanitizedStreamError.message}</span>
          <span>（原有草稿已完整保留）</span>
        </div>
      {/if}

      {#if hasPreviewContent}
        <div class="preview-content-box">
          <div class="preview-subject" data-testid="composer-ai-preview-subject">
            {activeStore.previewSubject || activeStore.streamBuffer}
          </div>
          {#if activeStore.previewBody.length > 0}
            <pre class="preview-body" data-testid="composer-ai-preview-body">{activeStore.previewBody}</pre>
          {/if}
        </div>
      {:else if activeStore.streamPhase === 'streaming'}
        <p class="preview-placeholder">正在等待 AI 返回首段提交说明...</p>
      {/if}
    </section>
  {/if}

  <!-- Hook 实时活动输出、快照刷新确认横幅与结构化 stderr 错误诊断面板 -->
  {#if showHookPanel}
    <section
      class="hook-panel"
      data-testid="composer-hook-panel"
      aria-label="Git Hook 与提交诊断面板"
    >
      {#if activeStore.submitting}
        <div class="hook-activity-bar" role="status" data-testid="composer-hook-activity">
          <span class="status-pill status-pill-warning">运行中</span>
          <span>正在执行 Git 提交与本地 Hooks，请勿关闭当前仓库窗口...</span>
        </div>
      {/if}

      {#if activeStore.requiresRefreshReview}
        <div
          class="refresh-review-banner"
          role="status"
          data-testid="composer-refresh-review-banner"
          data-snapshot-applied={activeStore.snapshotAppliedForReview ? 'true' : 'false'}
        >
          <div class="refresh-review-text">
            <strong>需要确认最新仓库快照</strong>
            <span>
              {#if activeStore.snapshotAppliedForReview}
                已自动刷新到最新仓库快照
                {#if activeStore.pendingLatestVersions}
                  (state v{activeStore.pendingLatestVersions.stateVersion ?? '?'} / index v{activeStore.pendingLatestVersions.indexVersion ?? '?'})
                {/if}
                ，请确认暂存区变更后再重试提交；原提交草稿已完整保留。
              {:else}
                检测到仓库或暂存区已在 Hook 或外部操作中变更，在刷新并确认最新快照前已阻止使用旧版本重试。
              {/if}
            </span>
          </div>
          <div class="refresh-review-actions">
            <button
              type="button"
              class="composer-btn composer-btn-compact"
              data-testid="composer-refresh-snapshot-button"
              disabled={effectiveBusy}
              onclick={() => void handleManualRefreshSnapshot()}
            >
              刷新最新快照
            </button>
            <button
              type="button"
              class="composer-btn composer-btn-compact composer-btn-primary"
              data-testid="composer-confirm-refresh-button"
              disabled={!activeStore.snapshotAppliedForReview || effectiveBusy}
              aria-disabled={!activeStore.snapshotAppliedForReview || effectiveBusy
                ? 'true'
                : undefined}
              onclick={() => activeStore.acknowledgeSnapshotRefresh()}
            >
              确认最新暂存并允许重试
            </button>
          </div>
        </div>
      {/if}

      {#if sanitizedLastError !== null}
        <div
          class="error-card"
          role="alert"
          aria-live="assertive"
          data-testid="composer-error-panel"
          data-error-code={sanitizedLastError.code}
        >
          <div class="error-card-header">
            <div class="error-title-group">
              <strong class="section-title">提交未完成</strong>
              <span class="status-pill status-pill-error" data-testid="composer-error-code">
                {sanitizedLastError.code}
              </span>
            </div>
            <button
              type="button"
              class="composer-btn composer-btn-compact"
              data-testid="composer-error-dismiss"
              onclick={() => activeStore.clearError()}
            >
              关闭
            </button>
          </div>

          <p class="draft-preserved-banner" data-testid="composer-draft-preserved-notice">
            当前提交草稿（Subject 与 Body）已完整保留，未清空；修复问题后可直接重试提交。
          </p>

          {#if errorGuidance}
            <p class="error-guidance" data-testid="composer-error-guidance">{errorGuidance}</p>
          {/if}

          <p class="error-message" data-testid="composer-error-message">
            {sanitizedLastError.message}
          </p>
        </div>
      {/if}

      {#if hasOutputDetails}
        <div class="hook-details-section">
          <div class="hook-details-bar">
            <span class="details-label">Hook / 终端输出诊断</span>
            <button
              type="button"
              class="composer-btn composer-btn-compact"
              data-testid="composer-hook-details-toggle"
              aria-expanded={detailsExpanded}
              onclick={toggleDetails}
            >
              {detailsExpanded ? '收起详细输出' : '展开详细输出'}
            </button>
          </div>

          {#if detailsExpanded}
            <div class="hook-details-body" data-testid="composer-hook-details">
              {#if sanitizedLastErrorStderr !== null}
                <div class="output-block">
                  <span class="output-heading">stderr 输出</span>
                  <pre class="output-pre" data-testid="composer-error-stderr">{sanitizedLastErrorStderr}</pre>
                </div>
              {/if}
              {#if sanitizedHookLogs.length > 0}
                <div class="output-block">
                  <span class="output-heading">Hook 日志 ({sanitizedHookLogs.length} 行)</span>
                  <pre class="output-pre" data-testid="composer-hook-logs">{sanitizedHookLogs.join('\n')}</pre>
                </div>
              {/if}
            </div>
          {/if}
        </div>
      {/if}
    </section>
  {/if}
</section>

<style>
  .composer-root {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    min-height: var(--composer-min-height);
    padding: var(--space-3);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    user-select: none;
    -webkit-user-select: none;
  }

  .composer-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }

  .draft-section {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }

  .field-group {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .field-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1);
  }

  .field-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .counter-badge {
    display: inline-flex;
    align-items: center;
    gap: var(--space-half);
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    color: var(--text-muted);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .counter-badge-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-weight: 600;
  }

  .counter-warning-text {
    font-family: var(--font-sans);
    font-weight: 500;
  }

  .composer-input,
  .composer-textarea {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    user-select: text;
    -webkit-user-select: text;
  }

  .composer-textarea {
    resize: vertical;
    font-family: var(--font-mono);
  }

  .composer-input:focus,
  .composer-textarea:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .composer-input:disabled,
  .composer-textarea:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  .composer-field-warning {
    border-color: var(--status-warning-text);
  }

  .composer-footer {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .composer-options {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }

  .amend-block,
  .no-verify-block {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .amend-toggle-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }

  .amend-disabled-note {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .amend-banner {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
  }

  .amend-banner-warning {
    border-color: var(--status-warning-text);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .amend-banner-info {
    border-color: var(--accent-primary);
    background: var(--bg-selected);
    color: var(--text-primary);
  }

  .amend-banner-error {
    border-color: var(--status-error-text);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .amend-banner-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .amend-banner-text {
    margin: 0;
    font-size: var(--font-size-xs);
    word-break: break-word;
  }

  .amend-error-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .amend-drift-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    margin-top: var(--space-half);
  }

  .checkbox-label {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    cursor: pointer;
    font-size: var(--font-size-xs);
    font-weight: 500;
    color: var(--text-primary);
  }

  .checkbox-input {
    margin: 0;
    cursor: pointer;
  }

  .checkbox-input:disabled {
    cursor: not-allowed;
  }

  .checkbox-title {
    white-space: nowrap;
  }

  .no-verify-note {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .no-verify-note-active {
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .submit-actions {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-shrink: 0;
  }

  .composer-btn {
    padding: var(--space-1) var(--space-3);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .composer-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .composer-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .composer-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .composer-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .composer-btn-primary:hover:not(:disabled) {
    background: var(--accent-primary);
    opacity: 0.92;
  }

  .composer-btn-compact {
    padding: var(--space-half) var(--space-2);
  }

  .ai-preview-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border: var(--space-hairline) solid var(--accent-primary);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
  }

  .ai-preview-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .ai-preview-title-row,
  .ai-preview-actions,
  .error-title-group,
  .refresh-review-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .section-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .isolation-badge {
    padding: 0 var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-panel);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }

  .status-pill {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .status-pill-info {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .status-pill-success {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .status-pill-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .status-pill-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .preview-notice {
    margin: 0;
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
  }

  .preview-notice-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .preview-notice-error {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .preview-content-box {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    user-select: text;
    -webkit-user-select: text;
  }

  .preview-subject {
    font-weight: 600;
    color: var(--text-primary);
    word-break: break-word;
  }

  .preview-body {
    margin: 0;
    white-space: pre-wrap;
    word-break: break-word;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .preview-placeholder {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .hook-panel {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }

  .hook-activity-bar {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .refresh-review-banner {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border: var(--space-hairline) solid var(--status-warning-text);
    border-radius: var(--radius-md);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-size: var(--font-size-xs);
  }

  .refresh-review-text {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    flex: 1;
    min-width: 0;
  }

  .error-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2) var(--space-3);
    border: var(--space-hairline) solid var(--status-error-text);
    border-radius: var(--radius-md);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .error-card-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .draft-preserved-banner {
    margin: 0;
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .error-guidance,
  .error-message {
    margin: 0;
    font-size: var(--font-size-xs);
    word-break: break-word;
  }

  .error-message {
    font-family: var(--font-mono);
    user-select: text;
    -webkit-user-select: text;
  }

  .hook-details-section {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
  }

  .hook-details-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .details-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .hook-details-body {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }

  .output-block {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .output-heading {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-muted);
  }

  .output-pre {
    margin: 0;
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    white-space: pre-wrap;
    word-break: break-word;
    user-select: text;
    -webkit-user-select: text;
  }
</style>
