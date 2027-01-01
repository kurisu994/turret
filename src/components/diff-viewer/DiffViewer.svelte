<script module lang="ts">
  // 纯逻辑已按职责拆分至同级 .ts 模块，此处保留原具名导出与模块作用域绑定
  import * as __mod_diffViewerModel from './diffViewerModel';
  import type {
    DiffViewMode,
    DiffFetcher,
    DiffLoadRecoveryBinding,
    DiffLoadSettlement,
    DiffSelectionTarget,
    DiffResponseValidationFailureReason,
    DiffResponseValidationResult,
    ExpectedDiffResponseContext,
    DiffViewerSplitSlotContext,
    DiffHeaderMetaSummary,
    DiffViewerState,
    DiffViewerControllerOptions,
    DiffViewerController,
  } from './diffViewerModel';
  import * as __mod_diffViewerController from './diffViewerController';
  import * as __mod_diffBasisModel from './diffBasisModel';
  import type {
    DiffBasisAvailability,
    DiffBasisDescriptor,
    EmptyDiffBasisGuidance,
  } from './diffBasisModel';
  import type { DiffBasis, DiffChunkSlice, DiffResponse } from '$lib/ipc';
  import type { ImagePreviewReleaser } from './imagePreviewModel';
  import {
    DEFAULT_DIFF_OVERSCAN,
    DEFAULT_DIFF_ROW_HEIGHT,
    DEFAULT_DIFF_VIEWPORT_HEIGHT,
    type DiffScrollAnchor,
  } from './unifiedDiffFormat';
  const isSameDiffLoadRecoveryBinding =
    __mod_diffViewerModel.isSameDiffLoadRecoveryBinding;
  export const extractDiffPreviewHandles = __mod_diffViewerModel.extractDiffPreviewHandles;
  const defaultDiffReleasePreview = __mod_diffViewerModel.defaultDiffReleasePreview;
  export const isPureMetadataDiff = __mod_diffViewerModel.isPureMetadataDiff;
  export const isCompoundPureMetadataDiff = __mod_diffViewerModel.isCompoundPureMetadataDiff;
  export const defaultDiffFetcher = __mod_diffViewerModel.defaultDiffFetcher;
  export const validateDiffResponse = __mod_diffViewerModel.validateDiffResponse;
  export const describeGitFileMode = __mod_diffViewerModel.describeGitFileMode;
  export const getDiffKindLabel = __mod_diffViewerModel.getDiffKindLabel;
  export const buildDiffHeaderMeta = __mod_diffViewerModel.buildDiffHeaderMeta;
  export const formatImageSideSummary = __mod_diffViewerModel.formatImageSideSummary;
  export const evaluateDiffBasisAvailability = __mod_diffBasisModel.evaluateDiffBasisAvailability;
  export const describeDiffBasis = __mod_diffBasisModel.describeDiffBasis;
  export const buildEmptyDiffBasisGuidance = __mod_diffBasisModel.buildEmptyDiffBasisGuidance;
  export const createDiffViewerController = __mod_diffViewerController.createDiffViewerController;
  export type {
    DiffBasisAvailability,
    DiffBasisDescriptor,
    EmptyDiffBasisGuidance,
    DiffViewMode,
    DiffFetcher,
    DiffSelectionTarget,
    DiffResponseValidationFailureReason,
    DiffResponseValidationResult,
    ExpectedDiffResponseContext,
    DiffViewerSplitSlotContext,
    DiffHeaderMetaSummary,
    DiffViewerState,
    DiffViewerControllerOptions,
    DiffViewerController,
  };
</script>

<script lang="ts">
  // Diff 检视器主组件：控制器生命周期、受控/非受控状态同步、图片句柄清理与展示子组件组装
  import { onDestroy, tick, untrack } from 'svelte';
  import { createControlledPreviewHandleCoordinator } from './diffPreviewHandles';
  import {
    computeControlledImageHandlesKey,
    createDiffViewerPropSyncState,
    resolveEffectiveDiffBasis,
    resolveEffectiveIgnoreWhitespace,
    resolveEffectiveViewMode,
    syncDiffViewerTargetAndOptions,
    syncDiffViewerViewMode,
    type DiffViewerProps,
  } from './diffViewerPropSync';
  import DiffViewerToolbar from './DiffViewerToolbar.svelte';
  import DiffViewerBody from './DiffViewerBody.svelte';
  import HunkDiscardDialog from './HunkDiscardDialog.svelte';
  import type { HunkAction } from '$lib/ipc';
  import {
    IGNORE_WHITESPACE_HUNK_BLOCK_MESSAGE,
    UNTRACKED_HUNK_DISCARD_GUIDE_MESSAGE,
    buildBoundHunkIdentityKey,
    buildValidatedApplyHunkRequest,
    evaluateHunkCapabilitiesForDiff,
    executeHunkActionSafely,
    finalizeHunkFeedbackAfterRefresh,
    generateHunkOperationId,
    isBoundHunkIdentityMatching,
    toHunkActionContextFromBound,
    type BoundHunkDiffIdentity,
    type HunkActionFeedback,
    type HunkDiffCapabilityEvaluation,
    type HunkHeaderTarget,
    type HunkRefreshReason,
    type PendingHunkDiscard,
  } from './hunkActionsModel';

  let {
    controller,
    target,
    fileStatus = null,
    diff,
    initialBasis,
    initialIgnoreWhitespace,
    initialViewMode,
    basis,
    ignoreWhitespace,
    viewMode,
    theme = 'light',
    fetcher,
    shikiClient,
    viewportHeight = DEFAULT_DIFF_VIEWPORT_HEIGHT,
    rowHeight = DEFAULT_DIFF_ROW_HEIGHT,
    overscan = DEFAULT_DIFF_OVERSCAN,
    initialScrollTop = 0,
    onBasisChange,
    onIgnoreWhitespaceChange,
    onViewModeChange,
    onExpandChunk,
    resolvePreview,
    releasePreview,
    previewSources,
    imageSlot,
    metadataSlot,
    binarySlot,
    splitSlot,
    enableHunkActions = undefined,
    hunkActionsBusy = false,
    selectionGeneration = undefined,
    hunkRecoveryBlocked = false,
    hunkRecoveryReason = null,
    hunkRecoveryRepoId = null,
    hunkDiffConfirmationRequired = false,
    hunkRecoveryLockSeq = 0,
    refreshSuccessGeneration = 0,
    refreshAttemptGeneration = 0,
    acceptedRefreshAttemptGeneration = undefined,
    acceptedRefreshBinding = undefined,
    onRecoveryBlockChange,
    onApplyHunk,
    onRefreshAfterHunk,
    onHunkFeedback,
    onHunkModalOpenChange,
  }: DiffViewerProps = $props();

  interface InFlightHunkRecord {
    readonly operationId: string;
    readonly repoId: string;
    readonly repoPath: string;
    readonly basis: DiffBasis;
    readonly hunkIndex: number;
    readonly action: HunkAction;
    readonly sessionKey: string;
    readonly diffIdentity: string;
  }

  interface AutoRecoveryRefreshTracker {
    readonly operationId: string;
    /** refreshing_snapshot：自动补偿正在拉取快照；confirming_diff：快照已消费，正在等待自动补偿 Diff 确认 */
    phase: 'refreshing_snapshot' | 'confirming_diff';
    /** 自动补偿自身接纳快照后已消费的 refreshSuccessGeneration 水位（仅高于此值的推进才属于后续独立手动刷新） */
    consumedRefreshSeq: number | null;
    /** 本次自动补偿发起时观测到的 refreshAttemptGeneration 水位（任何更新的手动刷新尝试推进超过此值即瞬间作废本次确认资格） */
    consumedRefreshAttemptSeq: number;
    /** 本次自动补偿 Diff 确认占用的单调确认序号（若后续独立刷新推进 manualRecoveryConfirmSeq 则立即作废） */
    confirmSeq: number | null;
    /** 即将由自动补偿发起带恢复绑定的 Diff 请求时为 true，令 target 同步延后自动拉取避免双发 */
    deferTargetAutoFetch: boolean;
  }

  let ownedController = $state<DiffViewerController | null>(null);
  let controllerVersion = $state<number>(0);

  // 非响应式组件存活标记、当前活跃 Hunk 绑定身份键、恢复确认代次序号、自动补偿刷新追踪与 Discard 对话框活动令牌：
  // 卸载、关闭或切换目标后第一时间作废所有旧回调与旧对话框确认监听器，零 derived_inert 风险（R2-P1-01 / R3-P1-01 / R4-P1-01 / R5-P1-01 / R6-P1-03）
  let viewerAlive = true;
  let liveBoundHunkIdentityKey = '';
  let hunkDiscardConfirmTokenSeq = 0;
  let activeHunkDiscardConfirmToken: string | null = null;
  let manualRecoveryConfirmSeq = 0;
  let lastNotifiedHunkModalOpen: boolean | null = null;
  const autoRecoveryRefreshBySession = new Map<
    string,
    AutoRecoveryRefreshTracker
  >();

  /** 去重同步上报 HunkDiscardDialog 打开态，避免 Svelte $effect 微任务延迟导致同步操作窗口漏判（R5-P1-04） */
  function notifyHunkModalOpenChange(open: boolean): void {
    if (lastNotifiedHunkModalOpen === open) {
      return;
    }
    lastNotifiedHunkModalOpen = open;
    untrack(() => onHunkModalOpenChange)?.(open);
  }

  onDestroy(() => {
    viewerAlive = false;
    liveBoundHunkIdentityKey = '';
    activeHunkDiscardConfirmToken = null;
    manualRecoveryConfirmSeq += 1;
    autoRecoveryRefreshBySession.clear();
    // R5-P1-01：同仓切换视图卸载 DiffViewer 时严禁清除或降级主壳 requiresDiffConfirmation，
    // 仅清理组件自身模态打开态，确保重新挂载后无损继承待确认 Diff 恢复锁。
    if (lastNotifiedHunkModalOpen === true) {
      notifyHunkModalOpenChange(false);
    }
  });

  // Hunk 局部写入状态（按仓库会话代次、文件选择代次与接纳 Diff 批次代次三重隔离，防止跨仓、切文件、A→B→A 回切与同版本重拉误染）
  let pendingHunkDiscard = $state<PendingHunkDiscard | null>(null);
  let inFlightHunks = $state<readonly InFlightHunkRecord[]>([]);
  let localRepoSessionGen = $state<number>(1);
  let localFileSelectionGen = $state<number>(1);
  let controlledAcceptedDiffGen = $state<number>(1);
  let observedSessionRepoId: string | null | undefined = undefined;
  let lastNonNullSessionRepoId = $state<string | null>(null);
  let observedExternalSelectionGen: number | undefined = undefined;
  let observedControlledFileIdentity: string | undefined = undefined;
  let observedControlledDiffRef: DiffResponse | null | undefined = undefined;
  let lastObservedRefreshSuccessGen = untrack(() => refreshSuccessGeneration);
  let lastObservedRefreshSessionKey = '';
  let lastObservedRefreshAttemptGen = untrack(() => refreshAttemptGeneration);
  let lastObservedRefreshAttemptSessionKey = '';
  let lastObservedRefreshSuccessAttemptGen = untrack(
    () => (refreshSuccessGeneration > 0 ? refreshAttemptGeneration : 0),
  );
  let lastObservedRefreshSuccessForAttemptTracking = untrack(
    () => refreshSuccessGeneration,
  );
  let lastObservedRefreshSuccessTrackSessionKey = '';
  let localRecoveryBlockedBySession = $state<
    Record<
      string,
      {
        readonly repoId: string;
        readonly selectionGeneration: number | undefined;
        readonly reason: string;
        readonly blockedStateVersion: number;
        readonly blockedRefreshGeneration: number;
        readonly blockedAcceptedDiffGen: number;
        readonly lockSeq: number | undefined;
      }
    >
  >({});
  // R2-P1-03：按会话登记已作废的旧 Diff 身份键，收到过期/能力变化/InvalidInput 或需恢复后立即禁止同一旧身份再次提交
  let invalidatedHunkIdentitiesBySession = $state<Record<string, readonly string[]>>({});
  let hunkFeedback = $state<HunkActionFeedback | null>(null);
  let lastFeedbackScopeKey = '';

  // 无控制器纯展示模式下的本地非受控状态覆盖，避免旧 prop 阻止用户切回
  let localBasisOverride = $state<DiffBasis | null>(null);
  let localIgnoreWhitespaceOverride = $state<boolean | null>(null);
  let localViewModeOverride = $state<DiffViewMode | null>(null);

  // Unified ↔ Split 切换期间保留的逻辑滚动锚点（绑定当前 Diff 身份，切文件/切基准/换指纹自动失效）
  let savedScrollAnchor = $state<DiffScrollAnchor | null>(null);
  let savedScrollAnchorIdentity = $state<string>('');

  const propSyncState = createDiffViewerPropSyncState();

  // 严格受控模式判定：外部同时提供值与更新回调时，由外部状态作为唯一权威源
  const isBasisControlled = $derived<boolean>(
    basis !== undefined && onBasisChange !== undefined,
  );
  const isIgnoreWhitespaceControlled = $derived<boolean>(
    ignoreWhitespace !== undefined && onIgnoreWhitespaceChange !== undefined,
  );
  const isViewModeControlled = $derived<boolean>(
    viewMode !== undefined && onViewModeChange !== undefined,
  );

  // 仅由“是否需要自建控制器”及外部依赖实例决定生命周期，避免切文件/切基准/切视图/切主题销毁重建 Worker
  const shouldOwnController = $derived<boolean>(
    controller === undefined && target !== undefined,
  );

  // 浏览器运行时按需自建内部控制器（外部已传 controller 或纯受控 diff 展示时不额外创建）
  $effect(() => {
    if (!shouldOwnController) {
      ownedController = null;
      return;
    }
    const currentFetcher = fetcher;
    const currentShikiClient = shikiClient;
    const initialOptions = untrack(() => ({
      fetcher: currentFetcher,
      shikiClient: currentShikiClient,
      releasePreview: (previewHandle: string, ctx?: { repoId?: string }) => {
        const currentReleaser = untrack(() => releasePreview);
        return (currentReleaser ?? defaultDiffReleasePreview)(previewHandle, ctx);
      },
      initialBasis: basis ?? initialBasis ?? 'Unstaged',
      initialIgnoreWhitespace: ignoreWhitespace ?? initialIgnoreWhitespace ?? false,
      initialViewMode: viewMode ?? initialViewMode ?? 'unified',
      initialTheme: theme,
    }));
    const created = createDiffViewerController(initialOptions);
    ownedController = created;
    return () => {
      created.dispose();
      if (ownedController === created) {
        ownedController = null;
      }
    };
  });

  const activeController = $derived<DiffViewerController | null>(
    controller ?? ownedController,
  );

  // 订阅控制器状态变更并确保卸载时解绑；使用 untrack 隔离 controllerVersion 读写防无限响应式循环（P0-01）
  $effect(() => {
    const current = activeController;
    if (current === null) {
      return;
    }
    const unsub = current.subscribe(() => {
      untrack(() => {
        controllerVersion += 1;
      });
    });
    untrack(() => {
      controllerVersion += 1;
    });
    return () => {
      unsub();
    };
  });

  /**
   * 原子读取当前会话最近一次已接纳刷新的配对代次（R10-P1-01）：
   * - 主壳透传 `acceptedRefreshBinding` 时直接从同一不可拆分原子对象读取 `(lockSeq, refreshSeq, refreshAttemptSeq)`；
   * - 仅透传 `acceptedRefreshAttemptGeneration` 时按配对尝试代次读取；
   * - 独立组件未传新 prop 时仅使用 `refreshSuccessGeneration` 推进瞬间捕获的配对尝试代次，绝不与实时 `refreshAttemptGeneration` 跨批次拼接。
   */
  function resolveAcceptedRefreshSnapshot(): {
    readonly refreshSeq: number;
    readonly refreshAttemptSeq: number;
    readonly lockSeq: number | null;
  } {
    if (acceptedRefreshBinding !== undefined) {
      if (
        acceptedRefreshBinding === null ||
        (selectionGeneration !== undefined &&
          acceptedRefreshBinding.generation !== selectionGeneration)
      ) {
        return { refreshSeq: 0, refreshAttemptSeq: 0, lockSeq: null };
      }
      return {
        refreshSeq: acceptedRefreshBinding.refreshSeq,
        refreshAttemptSeq: acceptedRefreshBinding.refreshAttemptSeq,
        lockSeq: acceptedRefreshBinding.lockSeq,
      };
    }
    if (acceptedRefreshAttemptGeneration !== undefined) {
      return {
        refreshSeq: refreshSuccessGeneration,
        refreshAttemptSeq: acceptedRefreshAttemptGeneration,
        lockSeq: null,
      };
    }
    return {
      refreshSeq: refreshSuccessGeneration,
      refreshAttemptSeq: lastObservedRefreshSuccessAttemptGen,
      lockSeq: null,
    };
  }

  // 联合同步外部 target / basis / ignoreWhitespace 到控制器，全程以 untrack 隔离控制器调用（P0-01 & P1-12）
  $effect(() => {
    const current = activeController;
    const nextTarget = target;
    const targetRepoId = nextTarget?.repoId;
    const targetRepoPath = nextTarget?.repoPath;
    const targetDisplayPath = nextTarget?.displayPath;
    const targetStateVersion = nextTarget?.stateVersion;
    const targetIndexVersion = nextTarget?.indexVersion;
    const nextBasisProp = basis;
    const nextIgnoreWhitespaceProp = ignoreWhitespace;
    const basisControlled = isBasisControlled;
    const iwControlled = isIgnoreWhitespaceControlled;

    void targetRepoId;
    void targetRepoPath;
    void targetDisplayPath;
    void targetStateVersion;
    void targetIndexVersion;

    untrack(() => {
      const blockedForSession =
        localRecoveryBlockedBySession[currentRepoSessionKey];
      const autoTracker = autoRecoveryRefreshBySession.get(
        currentRepoSessionKey,
      );
      const hasHostRecoveryCallback = onRecoveryBlockChange !== undefined;
      const acceptedSnapshot = resolveAcceptedRefreshSnapshot();
      const latestAttemptGen = refreshAttemptGeneration;
      const acceptedMatchesLatestAttempt =
        acceptedSnapshot.refreshAttemptSeq === latestAttemptGen;
      const acceptedMatchesBlockedLock =
        acceptedSnapshot.lockSeq === null ||
        blockedForSession?.lockSeq === undefined ||
        acceptedSnapshot.lockSeq === blockedForSession.lockSeq;
      const hasEligibleHostRecoveryReload =
        blockedForSession !== undefined &&
        acceptedSnapshot.refreshSeq >
          blockedForSession.blockedRefreshGeneration &&
        acceptedMatchesLatestAttempt &&
        acceptedMatchesBlockedLock &&
        autoTracker?.phase !== 'refreshing_snapshot';
      const shouldDeferForRecoveryReload =
        current !== null &&
        nextTarget !== null &&
        nextTarget !== undefined &&
        blockedForSession !== undefined &&
        (autoTracker?.deferTargetAutoFetch === true ||
          (hasHostRecoveryCallback
            ? hasEligibleHostRecoveryReload
            : !hunkRecoveryBlocked &&
              acceptedMatchesLatestAttempt &&
              (nextTarget.stateVersion >
                blockedForSession.blockedStateVersion ||
                acceptedSnapshot.refreshSeq >
                  blockedForSession.blockedRefreshGeneration)));
      syncDiffViewerTargetAndOptions({
        syncState: propSyncState,
        current,
        ownedController,
        nextTarget,
        nextBasisProp,
        nextIgnoreWhitespaceProp,
        basisControlled,
        iwControlled,
        deferTargetAutoFetch: shouldDeferForRecoveryReload,
        onSetLocalBasis: (value) => {
          localBasisOverride = value;
        },
        onSetLocalIgnoreWhitespace: (value) => {
          localIgnoreWhitespaceOverride = value;
        },
      });
    });
  });

  // 同步外部 viewMode prop（严格受控或外部值真正变化时才驱动切换）
  $effect(() => {
    const current = activeController;
    const nextViewModeProp = viewMode;
    const vmControlled = isViewModeControlled;

    untrack(() => {
      syncDiffViewerViewMode({
        syncState: propSyncState,
        current,
        nextViewModeProp,
        vmControlled,
        onSetLocalViewMode: (value) => {
          localViewModeOverride = value;
        },
      });
    });
  });

  // 同步高亮主题到控制器（untrack 隔离订阅回调）
  $effect(() => {
    const current = activeController;
    const nextTheme = theme;
    if (current === null) {
      return;
    }
    untrack(() => {
      void current.setTheme(nextTheme);
    });
  });

  const controllerState = $derived.by<DiffViewerState | null>(() => {
    void controllerVersion;
    return activeController !== null ? activeController.getState() : null;
  });

  const activeDiff = $derived<DiffResponse | null>(
    diff !== undefined ? diff : (controllerState?.activeDiff ?? null),
  );

  const activeDiffIdentity = $derived<string>(
    activeDiff === null
      ? ''
      : `${activeDiff.repoId}|${activeDiff.commitOid ?? ''}|${activeDiff.parentOid ?? ''}|${activeDiff.repoPath}|${activeDiff.basis}|${activeDiff.ignoreWhitespace ? 'iw1' : 'iw0'}|${activeDiff.sourceFingerprint}`,
  );

  // 仅在同一份 Diff 身份内复用滚动锚点，切换文件、基准、忽略空白或提交节点时立即清空
  const activeScrollAnchor = $derived<DiffScrollAnchor | null>(
    activeDiffIdentity.length > 0 && savedScrollAnchorIdentity === activeDiffIdentity
      ? savedScrollAnchor
      : null,
  );

  $effect(() => {
    const nextIdentity = activeDiffIdentity;
    untrack(() => {
      if (savedScrollAnchorIdentity !== '' && savedScrollAnchorIdentity !== nextIdentity) {
        savedScrollAnchor = null;
        savedScrollAnchorIdentity = '';
      }
    });
  });

  // 独立保留原始逻辑锚点：仅在收到子视图确认的真实用户滚动事件时更新，程序化夹紧回声不会进入此处
  function handleScrollAnchorChange(nextAnchor: DiffScrollAnchor | null): void {
    const identity = activeDiffIdentity;
    if (identity.length === 0) {
      savedScrollAnchor = null;
      savedScrollAnchorIdentity = '';
      return;
    }
    if (nextAnchor === null) {
      return;
    }
    savedScrollAnchor = nextAnchor;
    savedScrollAnchorIdentity = identity;
  }

  // 受控 diff 模式（无控制器）下用于与内置 ImageDiff 去重协调单次释放的句柄协调器
  const controlledPreviewHandles = createControlledPreviewHandleCoordinator(() =>
    untrack(() => releasePreview),
  );

  // 透传给内置 ImageDiff 的统一去重释放器：与当前控制器共享同一已释放句柄集合，杜绝重复释放
  const coordinatedImageReleasePreview: ImagePreviewReleaser = (
    previewHandle: string,
    ctx?: { repoId?: string },
  ): Promise<void> => {
    const ctrl = untrack(() => activeController);
    if (ctrl !== null) {
      return ctrl.releasePreviewHandle(previewHandle, ctx);
    }
    return controlledPreviewHandles.releaseOnce(previewHandle, ctx);
  };

  // 当使用外部自定义 imageSlot 渲染图片 Diff 时，将当前已交付视图的句柄标记为已移交，避免与外部 ImageDiff 重复释放
  $effect(() => {
    const ctrl = activeController;
    const currentDiff = activeDiff;
    const hasCustomImageSlot = imageSlot !== undefined;
    if (ctrl !== null && hasCustomImageSlot && currentDiff !== null && currentDiff.kind === 'Image') {
      untrack(() => {
        ctrl.markPreviewHandlesHandedOff(currentDiff);
      });
    }
  });

  // 受控 diff 展示且无自定义 imageSlot 时，按句柄身份键追踪，避免对象浅拷贝误释放，在句柄切换或卸载时释放旧句柄
  const controlledImageHandlesKey = $derived<string>(
    computeControlledImageHandlesKey({
      hasController: activeController !== null,
      hasCustomImageSlot: imageSlot !== undefined,
      diff,
    }),
  );

  $effect(() => {
    const key = controlledImageHandlesKey;
    if (key.length === 0) {
      return;
    }
    const repoId = untrack(() => diff?.repoId);
    return () => {
      controlledPreviewHandles.releaseOnKeyCleanup({
        prevKey: key,
        nextKey: untrack(() => controlledImageHandlesKey),
        repoId,
        handedToCustomSlot: untrack(() => imageSlot !== undefined),
      });
    };
  });

  const activeBasis = $derived<DiffBasis>(
    resolveEffectiveDiffBasis({
      isControlled: isBasisControlled,
      basis,
      initialBasis,
      hasController: activeController !== null,
      controllerState,
      localBasisOverride,
      activeDiff,
    }),
  );

  const activeIgnoreWhitespace = $derived<boolean>(
    resolveEffectiveIgnoreWhitespace({
      isControlled: isIgnoreWhitespaceControlled,
      ignoreWhitespace,
      initialIgnoreWhitespace,
      hasController: activeController !== null,
      controllerState,
      localIgnoreWhitespaceOverride,
      activeDiff,
    }),
  );

  const activeViewMode = $derived<DiffViewMode>(
    resolveEffectiveViewMode({
      isControlled: isViewModeControlled,
      viewMode,
      initialViewMode,
      hasController: activeController !== null,
      controllerState,
      localViewModeOverride,
    }),
  );

  const isLoading = $derived<boolean>(controllerState?.loading ?? false);
  const activeError = $derived(controllerState?.error ?? null);

  const headerMeta = $derived<DiffHeaderMetaSummary | null>(
    activeDiff !== null ? buildDiffHeaderMeta(activeDiff) : null,
  );

  const fallbackPathTitle = $derived<string | null>(
    target?.displayPath ??
      target?.repoPath ??
      controllerState?.target?.displayPath ??
      controllerState?.target?.repoPath ??
      null,
  );

  const isBasisSwitchable = $derived<boolean>(activeBasis !== 'Commit');

  const basisAvailability = $derived<DiffBasisAvailability>(
    evaluateDiffBasisAvailability(fileStatus),
  );

  const effectiveDiffIgnoreWhitespace = $derived<boolean>(
    activeIgnoreWhitespace || (activeDiff?.ignoreWhitespace ?? false),
  );

  const currentScopeRepoId = $derived<string | null>(
    activeDiff?.repoId ??
      target?.repoId ??
      controllerState?.target?.repoId ??
      hunkRecoveryRepoId ??
      null,
  );

  // 切仓（含 A→B→A）或外部 selectionGeneration 变化时在渲染前同步递增本地会话代次，确保新旧会话严格隔离；
  // 同仓清空最后一个可操作文件（target 变为 null 但外部代次未变且未切到其他仓库）不误判为切仓，保留同会话刷新终态（R2-P1-03）
  $effect.pre(() => {
    const repoIdNow = currentScopeRepoId;
    const extGenNow = selectionGeneration;
    untrack(() => {
      if (observedSessionRepoId === undefined) {
        observedSessionRepoId = repoIdNow;
        observedExternalSelectionGen = extGenNow;
        if (repoIdNow !== null) {
          lastNonNullSessionRepoId = repoIdNow;
        }
        return;
      }
      const externalGenChanged = observedExternalSelectionGen !== extGenNow;
      const switchedToDifferentRepo =
        repoIdNow !== null &&
        lastNonNullSessionRepoId !== null &&
        repoIdNow !== lastNonNullSessionRepoId;
      if (externalGenChanged || switchedToDifferentRepo) {
        observedSessionRepoId = repoIdNow;
        observedExternalSelectionGen = extGenNow;
        lastNonNullSessionRepoId = repoIdNow;
        localRepoSessionGen += 1;
        return;
      }
      observedSessionRepoId = repoIdNow;
      observedExternalSelectionGen = extGenNow;
      if (repoIdNow !== null) {
        lastNonNullSessionRepoId = repoIdNow;
      }
    });
  });

  // 纯受控（无控制器）模式下同样为目标文件/Diff 身份切换与新批次 Diff 引用维护独立单调代次（含同仓 a.ts→b.ts→a.ts，R2-P1-01 / R3-P1-03）
  $effect.pre(() => {
    const controlledIdentity =
      activeController === null
        ? `${activeDiffIdentity}|${activeDiff?.stateVersion ?? 0}|${activeDiff?.indexVersion ?? 0}`
        : '';
    const controlledDiffNow = activeController === null ? activeDiff : null;
    untrack(() => {
      if (activeController !== null) {
        observedControlledFileIdentity = undefined;
        observedControlledDiffRef = undefined;
        return;
      }
      if (observedControlledFileIdentity === undefined) {
        observedControlledFileIdentity = controlledIdentity;
        observedControlledDiffRef = controlledDiffNow;
        return;
      }
      if (observedControlledFileIdentity !== controlledIdentity) {
        observedControlledFileIdentity = controlledIdentity;
        observedControlledDiffRef = controlledDiffNow;
        localFileSelectionGen += 1;
        controlledAcceptedDiffGen += 1;
        return;
      }
      if (
        controlledDiffNow !== null &&
        observedControlledDiffRef !== controlledDiffNow
      ) {
        observedControlledDiffRef = controlledDiffNow;
        controlledAcceptedDiffGen += 1;
      }
    });
  });

  // R2-P1-01 / R3-P1-03：独立保留仓库会话代次、控制器文件选择代次与接纳 Diff 批次代次，三者严禁互相覆盖，任一变化均作废旧回调
  const currentRepoSelectionGeneration = $derived<number>(
    selectionGeneration ?? localRepoSessionGen,
  );

  const currentFileSelectionGeneration = $derived<number>(
    activeController !== null
      ? (controllerState?.selectionGeneration ?? localFileSelectionGen)
      : localFileSelectionGen,
  );

  const currentAcceptedDiffGeneration = $derived<number>(
    activeController !== null
      ? (controllerState?.acceptedDiffGeneration ?? 0)
      : controlledAcceptedDiffGen,
  );

  const effectiveSessionRepoId = $derived<string | null>(
    currentScopeRepoId ?? lastNonNullSessionRepoId,
  );

  const currentRepoSessionKey = $derived<string>(
    `${effectiveSessionRepoId ?? ''}|${selectionGeneration ?? 0}|${localRepoSessionGen}`,
  );

  // P1-W2B-08：保留 boolean | undefined，显式 enableHunkActions={false} 时即使提供 onApplyHunk 也绝对禁写
  const hunkCapabilityConfigured = $derived<boolean>(
    enableHunkActions ?? Boolean(onApplyHunk),
  );

  // P2-W2B-01：结合真实文件状态与 Diff 形态过滤不支持的局部动作（如未跟踪文件隐藏 Discard、超大未跟踪摘要全禁用）
  const hunkCapability = $derived<HunkDiffCapabilityEvaluation>(
    evaluateHunkCapabilitiesForDiff({
      diff: activeDiff,
      fileStatus,
      basis: activeBasis,
    }),
  );

  const hunkActionsEnabled = $derived<boolean>(
    hunkCapabilityConfigured &&
      activeDiff !== null &&
      activeDiff.kind === 'Text' &&
      activeDiff.basis !== 'Commit' &&
      activeBasis !== 'Commit' &&
      hunkCapability.allowedActions.length > 0,
  );

  const hunkUnsupportedNotice = $derived<string | null>(
    hunkCapabilityConfigured ? hunkCapability.unsupportedNotice : null,
  );

  // P1-W2B-04：在途状态严格绑定原始仓库会话代次、repoId 与 Diff 身份，A 仓在途绝不阻塞或污染 B 仓
  const currentSessionInFlightHunk = $derived<InFlightHunkRecord | null>(
    inFlightHunks.find(
      (rec) =>
        rec.sessionKey === currentRepoSessionKey &&
        rec.repoId === (currentScopeRepoId ?? ''),
    ) ?? null,
  );

  const currentViewInFlightHunk = $derived<InFlightHunkRecord | null>(
    inFlightHunks.find(
      (rec) =>
        rec.sessionKey === currentRepoSessionKey &&
        rec.diffIdentity === activeDiffIdentity,
    ) ?? null,
  );

  const localRecoveryBlockedEntry = $derived<
    {
      readonly repoId: string;
      readonly selectionGeneration: number | undefined;
      readonly reason: string;
      readonly blockedStateVersion: number;
      readonly blockedRefreshGeneration: number;
      readonly blockedAcceptedDiffGen: number;
      readonly lockSeq: number | undefined;
    } | null
  >(localRecoveryBlockedBySession[currentRepoSessionKey] ?? null);

  const localRecoveryBlockedReason = $derived<string | null>(
    localRecoveryBlockedEntry?.reason ?? null,
  );

  const effectiveRecoveryBlocked = $derived<boolean>(
    hunkRecoveryBlocked || localRecoveryBlockedReason !== null,
  );

  const effectiveHunkStateVersion = $derived<number>(
    activeDiff !== null &&
      target !== null &&
      target !== undefined &&
      target.repoId === activeDiff.repoId &&
      target.repoPath === activeDiff.repoPath
      ? target.stateVersion
      : (activeDiff?.stateVersion ?? 0),
  );

  const effectiveHunkIndexVersion = $derived<number>(
    activeDiff !== null &&
      target !== null &&
      target !== undefined &&
      target.repoId === activeDiff.repoId &&
      target.repoPath === activeDiff.repoPath
      ? target.indexVersion
      : (activeDiff?.indexVersion ?? 0),
  );

  const currentBoundHunkIdentity = $derived.by<BoundHunkDiffIdentity | null>(() => {
    if (activeDiff === null) {
      return null;
    }
    return Object.freeze({
      diffIdentity: activeDiffIdentity,
      repoId: activeDiff.repoId,
      repoPath: activeDiff.repoPath,
      displayPath: activeDiff.displayPath || activeDiff.repoPath,
      basis: activeDiff.basis,
      ignoreWhitespace: effectiveDiffIgnoreWhitespace,
      sourceFingerprint: activeDiff.sourceFingerprint,
      expectedStateVersion: effectiveHunkStateVersion,
      expectedIndexVersion: effectiveHunkIndexVersion,
      selectionGeneration: currentRepoSelectionGeneration,
      repoSelectionGeneration: currentRepoSelectionGeneration,
      fileSelectionGeneration: currentFileSelectionGeneration,
      acceptedDiffGeneration: currentAcceptedDiffGeneration,
      sessionKey: currentRepoSessionKey,
    });
  });

  const currentBoundHunkIdentityKey = $derived<string>(
    buildBoundHunkIdentityKey(currentBoundHunkIdentity),
  );

  $effect.pre(() => {
    liveBoundHunkIdentityKey = currentBoundHunkIdentityKey;
  });

  // R5-P1-01 / R5-P1-03：从主壳按仓会话状态自动继承未完成的 Diff 恢复确认锁，并在后发写失败合并升级锁代次时同步最新 lockSeq
  $effect.pre(() => {
    const repoIdNow = effectiveSessionRepoId;
    const sessionKey = currentRepoSessionKey;
    const hostNeedsDiffConfirm = hunkDiffConfirmationRequired;
    const hostLockSeq = hunkRecoveryLockSeq;
    const hostReason = hunkRecoveryReason;
    const extGenNow = selectionGeneration;
    if (
      !hostNeedsDiffConfirm ||
      hostLockSeq <= 0 ||
      repoIdNow === null ||
      repoIdNow.length === 0
    ) {
      return;
    }
    untrack(() => {
      const existing = localRecoveryBlockedBySession[sessionKey];
      const svNow = effectiveHunkStateVersion;
      const refreshGenNow = refreshSuccessGeneration;
      const ctrlStateNow = activeController?.getState();
      const acceptedGenNow =
        ctrlStateNow?.acceptedDiffGeneration ?? currentAcceptedDiffGeneration;
      if (existing === undefined) {
        lastObservedRefreshSessionKey = sessionKey;
        lastObservedRefreshSuccessGen = Math.max(
          lastObservedRefreshSuccessGen,
          refreshGenNow,
        );
        localRecoveryBlockedBySession = {
          ...localRecoveryBlockedBySession,
          [sessionKey]: {
            repoId: repoIdNow,
            selectionGeneration: extGenNow,
            reason:
              hostReason ??
              '上次操作后 Diff 校验未完成，请手动刷新核对最新差异后再继续写操作。',
            blockedStateVersion: svNow,
            blockedRefreshGeneration: refreshGenNow,
            blockedAcceptedDiffGen: acceptedGenNow,
            lockSeq: hostLockSeq,
          },
        };
        return;
      }
      if (existing.lockSeq !== hostLockSeq) {
        // R6-P1-03：锁代次升级（如 L1 -> L2）时立即作废旧锁挂起的手动 Diff 确认流，禁止旧锁在途 Diff 解锁新锁
        manualRecoveryConfirmSeq += 1;
        const baselineRefreshGen =
          lastObservedRefreshSessionKey === sessionKey
            ? Math.max(
                existing.blockedRefreshGeneration,
                lastObservedRefreshSuccessGen,
              )
            : Math.max(existing.blockedRefreshGeneration, refreshGenNow);
        localRecoveryBlockedBySession = {
          ...localRecoveryBlockedBySession,
          [sessionKey]: {
            ...existing,
            repoId: repoIdNow,
            selectionGeneration: extGenNow,
            reason: hostReason ?? existing.reason,
            blockedStateVersion: Math.max(existing.blockedStateVersion, svNow),
            blockedRefreshGeneration: baselineRefreshGen,
            blockedAcceptedDiffGen: Math.max(
              existing.blockedAcceptedDiffGen,
              acceptedGenNow,
            ),
            lockSeq: hostLockSeq,
          },
        };
      }
    });
  });

  // R6-P1-03 路径 A：同会话发起新的显式手动刷新尝试（refreshAttemptGeneration 推进）时，
  // 即使新快照尚未返回（refreshSuccessGeneration 尚未推进），也在前渲染阶段立即递增确认序号作废所有早于本次尝试的旧确认资格；
  // 绝不将 refreshAttemptGeneration 当作快照已接纳依据，也不提前解除任何恢复锁。
  $effect.pre(() => {
    const sessionKey = currentRepoSessionKey;
    const attemptGen = refreshAttemptGeneration;
    untrack(() => {
      if (lastObservedRefreshAttemptSessionKey !== sessionKey) {
        lastObservedRefreshAttemptSessionKey = sessionKey;
        lastObservedRefreshAttemptGen = attemptGen;
        return;
      }
      if (attemptGen > lastObservedRefreshAttemptGen) {
        lastObservedRefreshAttemptGen = attemptGen;
        manualRecoveryConfirmSeq += 1;
      }
    });
  });

  // R10-P1-01：独立组件未透传 acceptedRefreshBinding / acceptedRefreshAttemptGeneration 时，
  // 仅在 refreshSuccessGeneration 真实推进的渲染前瞬间采样配对尝试代次，绝不在后续重算中跨批次拼接更新的 refreshAttemptGeneration。
  $effect.pre(() => {
    const sessionKey = currentRepoSessionKey;
    const successGen = refreshSuccessGeneration;
    untrack(() => {
      if (lastObservedRefreshSuccessTrackSessionKey !== sessionKey) {
        lastObservedRefreshSuccessTrackSessionKey = sessionKey;
        lastObservedRefreshSuccessForAttemptTracking = successGen;
        lastObservedRefreshSuccessAttemptGen =
          successGen > 0 ? refreshAttemptGeneration : 0;
        return;
      }
      if (successGen > lastObservedRefreshSuccessForAttemptTracking) {
        lastObservedRefreshSuccessForAttemptTracking = successGen;
        lastObservedRefreshSuccessAttemptGen = refreshAttemptGeneration;
      }
    });
  });

  const isCurrentHunkIdentityInvalidated = $derived<boolean>(
    currentBoundHunkIdentityKey.length > 0 &&
      (invalidatedHunkIdentitiesBySession[currentRepoSessionKey]?.includes(
        currentBoundHunkIdentityKey,
      ) ??
        false),
  );

  const effectiveHunkDisabledReason = $derived<string | null>(
    effectiveRecoveryBlocked
      ? (hunkRecoveryReason ??
          localRecoveryBlockedReason ??
          '仓库状态待刷新恢复，请先手动刷新核对后再执行写操作。')
      : isCurrentHunkIdentityInvalidated
        ? '当前 Diff 选区已作废，请等待或手动刷新最新差异后再操作。'
        : pendingHunkDiscard !== null
          ? '请先完成或取消当前打开的丢弃区块确认框。'
          : null,
  );

  const effectiveHunkActionBusy = $derived<boolean>(
    hunkActionsBusy ||
      currentSessionInFlightHunk !== null ||
      pendingHunkDiscard !== null ||
      effectiveRecoveryBlocked ||
      isCurrentHunkIdentityInvalidated,
  );

  const pendingHunkKey = $derived<string | null>(
    currentViewInFlightHunk !== null
      ? `${currentViewInFlightHunk.hunkIndex}:${currentViewInFlightHunk.action}`
      : null,
  );

  // 当当前 Diff 身份、版本号、会话代次、加载批次代次、忽略空白状态变化，或写能力被动态撤销时，立即关闭并作废待确认 Discard 弹框（P1-W2B-08 / R3-P1-01）
  $effect(() => {
    const nextBound = currentBoundHunkIdentity;
    const iw = effectiveDiffIgnoreWhitespace;
    const enabledNow = hunkActionsEnabled;
    const canDiscardNow = hunkCapability.allowedActions.includes('Discard');
    const currentPending = untrack(() => pendingHunkDiscard);
    if (
      currentPending !== null &&
      (iw ||
        !enabledNow ||
        !canDiscardNow ||
        !isBoundHunkIdentityMatching(currentPending.bound, nextBound, currentPending.target))
    ) {
      clearPendingHunkDiscardState();
    }
  });

  // 当同会话收到外部手动刷新成功（经锁代次校验的有效恢复刷新代次递增）时，
  // 处于 Diff 恢复阻断态必须复用 DiffLoadSettlement 确认新批次 Diff 真正 accepted 或 selection_cleared 后才允许解锁，
  // 绝不在发起重拉前提前解除恢复锁，也绝不允许将旧 refreshSuccessSeq 与更新的 refreshAttemptGeneration 跨批次拼接（R2-P1-06 / R3-P1-03 / R4-P1-01 / R4-P1-02 / R10-P1-01）
  $effect(() => {
    const sessionKey = currentRepoSessionKey;
    const sv = effectiveHunkStateVersion;
    const rawRefreshGen = refreshSuccessGeneration;
    const currentAcceptedBinding = acceptedRefreshBinding;
    const currentAcceptedAttemptProp = acceptedRefreshAttemptGeneration;
    const externalRecoveryBlocked = hunkRecoveryBlocked;
    const hasHostRecoveryCallback = onRecoveryBlockChange !== undefined;
    void currentAcceptedBinding;
    void currentAcceptedAttemptProp;
    const acceptedSnapshot = untrack(() => resolveAcceptedRefreshSnapshot());
    const refreshGen =
      currentAcceptedBinding !== undefined
        ? acceptedSnapshot.refreshSeq
        : rawRefreshGen;
    const acceptedAttemptGen = acceptedSnapshot.refreshAttemptSeq;
    const acceptedLockSeq = acceptedSnapshot.lockSeq;
    const blocked = untrack(() => localRecoveryBlockedBySession[sessionKey]);
    const inFlightNow = untrack(() => currentSessionInFlightHunk);
    const invalidatedNow = untrack(() => isCurrentHunkIdentityInvalidated);
    const ctrl = untrack(() => activeController);
    const latestAttemptGen = untrack(() => refreshAttemptGeneration);

    if (lastObservedRefreshSessionKey !== sessionKey) {
      lastObservedRefreshSessionKey = sessionKey;
      lastObservedRefreshSuccessGen = refreshGen;
      return;
    }

    const refreshGenAdvanced = refreshGen > lastObservedRefreshSuccessGen;
    if (refreshGenAdvanced) {
      lastObservedRefreshSuccessGen = refreshGen;
    }

    // R6-P1-03：精确区分当前自动补偿自身触发的快照刷新与后续独立手动 Refresh；
    // 自动补偿仍在等待旧 Diff 期间若收到新的手动 Refresh（refreshGen 高于自动补偿已消费水位），绝不得因 inFlightHunks 非空而跳过，
    // 必须立即由 runManualDiffRecoveryConfirmation 作废旧自动补偿确认资格并发起绑定最新 refreshSeq 的独立 Diff 请求。
    const autoTracker = autoRecoveryRefreshBySession.get(sessionKey);
    const isOwnAutoRecoverySnapshot =
      autoTracker !== undefined &&
      (autoTracker.phase === 'refreshing_snapshot' ||
        (autoTracker.consumedRefreshSeq !== null &&
          refreshGen <= autoTracker.consumedRefreshSeq));
    if (
      inFlightNow !== null &&
      (isOwnAutoRecoverySnapshot || blocked === undefined)
    ) {
      return;
    }

    const versionAdvancedBeyondBlock =
      blocked !== undefined && sv > blocked.blockedStateVersion;
    const refreshAdvancedBeyondBlock =
      blocked !== undefined && refreshGen > blocked.blockedRefreshGeneration;
    // R10-P1-01：最新手动刷新尝试仍在途或已失败（latestAttemptGen > acceptedAttemptGen）时，
    // 当前已接纳快照仅属于旧批次，严禁发起可解锁确认 Diff 或因切换 Staged/外部升版广播触发清锁。
    const acceptedMatchesLatestAttempt = acceptedAttemptGen === latestAttemptGen;
    const acceptedMatchesCurrentLock =
      acceptedLockSeq === null ||
      blocked === undefined ||
      blocked.lockSeq === undefined ||
      acceptedLockSeq === blocked.lockSeq;

    // 1. 处于 Diff 本地恢复阻断态：接主壳模式仅认属于最新尝试与当前锁的已接纳刷新推进（R4-P1-02 路径 A / R10-P1-01）；
    //    独立无主壳模式兼容外部未传 refreshSuccessGeneration 时通过版本推进恢复。
    if (blocked !== undefined) {
      const canAttemptDiffRecovery = hasHostRecoveryCallback
        ? refreshAdvancedBeyondBlock &&
          acceptedMatchesLatestAttempt &&
          acceptedMatchesCurrentLock
        : !externalRecoveryBlocked &&
          acceptedMatchesLatestAttempt &&
          (versionAdvancedBeyondBlock || refreshAdvancedBeyondBlock);
      if (canAttemptDiffRecovery) {
        if (ctrl !== null) {
          void runManualDiffRecoveryConfirmation({
            sessionKey,
            repoId: blocked.repoId,
            selectionGeneration: blocked.selectionGeneration,
            lockSeq: blocked.lockSeq,
            refreshGen,
            refreshAttemptGen: acceptedAttemptGen,
            blockedAcceptedDiffGen: blocked.blockedAcceptedDiffGen,
          });
        } else {
          // 纯受控 diff 模式（无控制器）无法主动重拉 Diff，依赖宿主刷新确认推进代次并凭专属 lockSeq 与同批次 (refreshGen, acceptedAttemptGen) 解锁
          controlledAcceptedDiffGen += 1;
          clearInvalidatedHunkIdentities(sessionKey);
          clearLocalRecoveryBlock(
            sessionKey,
            blocked.lockSeq,
            refreshGen,
            acceptedAttemptGen,
          );
        }
      }
      return;
    }

    // 2. 非本地恢复阻断但旧 Diff 身份已作废（例如仅 StaleState 触发后外部手动刷新）：等待主壳无锁且有效刷新推进后重拉新批次 Diff
    if (
      !externalRecoveryBlocked &&
      (refreshGenAdvanced || (!hasHostRecoveryCallback && invalidatedNow && sv > 0)) &&
      invalidatedNow
    ) {
      if (ctrl !== null) {
        const ctrlState = ctrl.getState();
        if (ctrlState.target !== null && !ctrlState.loading) {
          if (typeof ctrl.loadDiffWithSettlement === 'function') {
            void ctrl.loadDiffWithSettlement();
          } else {
            void ctrl.loadDiff();
          }
        }
      } else {
        controlledAcceptedDiffGen += 1;
        clearInvalidatedHunkIdentities(sessionKey);
      }
    }
  });

  // 切仓、切换会话代次或切换目标文件时清理上一份文件的 Hunk 反馈条（同文件刷新或清空至空态保留当前反馈）
  $effect(() => {
    const activePath =
      activeDiff?.repoPath ??
      target?.repoPath ??
      controllerState?.target?.repoPath ??
      null;
    const scopeKey =
      activePath !== null
        ? `${currentRepoSessionKey}|${activePath}`
        : `${currentRepoSessionKey}|__cleared__`;
    if (
      lastFeedbackScopeKey !== '' &&
      lastFeedbackScopeKey !== scopeKey &&
      activePath !== null
    ) {
      hunkFeedback = null;
    }
    if (activePath !== null || !lastFeedbackScopeKey.startsWith(`${currentRepoSessionKey}|`)) {
      if (
        lastFeedbackScopeKey !== '' &&
        !lastFeedbackScopeKey.startsWith(`${currentRepoSessionKey}|`)
      ) {
        hunkFeedback = null;
      }
      lastFeedbackScopeKey = scopeKey;
    }
  });

  // 通知宿主 Discard Hunk 确认框打开态（用于抑制全局工作区热键；配合同步上报做到零微任务延迟，R5-P1-04）
  $effect(() => {
    const isOpen = pendingHunkDiscard !== null;
    notifyHunkModalOpenChange(isOpen);
    return () => {
      if (isOpen) {
        notifyHunkModalOpenChange(false);
      }
    };
  });

  function isSameHunkSession(boundSessionKey: string, boundRepoId: string): boolean {
    if (!viewerAlive) {
      return false;
    }
    return (
      currentRepoSessionKey === boundSessionKey &&
      effectiveSessionRepoId === boundRepoId
    );
  }

  function markHunkIdentityInvalidated(bound: BoundHunkDiffIdentity): void {
    const key = buildBoundHunkIdentityKey(bound);
    if (key.length === 0) {
      return;
    }
    const existing = invalidatedHunkIdentitiesBySession[bound.sessionKey] ?? [];
    if (existing.includes(key)) {
      return;
    }
    invalidatedHunkIdentitiesBySession = {
      ...invalidatedHunkIdentitiesBySession,
      [bound.sessionKey]: [...existing, key],
    };
  }

  function isHunkIdentityInvalidated(bound: BoundHunkDiffIdentity): boolean {
    const key = buildBoundHunkIdentityKey(bound);
    if (key.length === 0) {
      return false;
    }
    return (
      invalidatedHunkIdentitiesBySession[bound.sessionKey]?.includes(key) ??
      false
    );
  }

  function clearInvalidatedHunkIdentities(sessionKey: string): void {
    if (!(sessionKey in invalidatedHunkIdentitiesBySession)) {
      return;
    }
    const next = { ...invalidatedHunkIdentitiesBySession };
    delete next[sessionKey];
    invalidatedHunkIdentitiesBySession = next;
  }

  function clearPendingHunkDiscardState(): void {
    activeHunkDiscardConfirmToken = null;
    pendingHunkDiscard = null;
    notifyHunkModalOpenChange(false);
  }

  /** 根据控制器当前快照构造兼容 DiffLoadSettlement（仅用于未实现 loadDiffWithSettlement/waitForActiveLoad 的自定义 mock） */
  function buildFallbackControllerSettlement(
    ctrl: DiffViewerController,
    loadedDiff?: DiffResponse | null,
  ): DiffLoadSettlement {
    const state = ctrl.getState();
    if (state.error !== null) {
      return {
        status: 'error',
        requestId: state.activeRequestId,
        acceptedDiffGeneration: null,
        diff: null,
        error: state.error,
        droppedReason: null,
      };
    }
    const candidate = loadedDiff !== undefined ? loadedDiff : state.activeDiff;
    if (candidate !== null) {
      return {
        status: 'accepted',
        requestId: candidate.requestId || null,
        acceptedDiffGeneration: state.acceptedDiffGeneration ?? null,
        diff: candidate,
        error: null,
        droppedReason: null,
      };
    }
    if (state.target === null && state.activeDiff === null) {
      return {
        status: 'empty',
        requestId: null,
        acceptedDiffGeneration: null,
        diff: null,
        error: null,
        droppedReason: null,
      };
    }
    return {
      status: 'dropped',
      requestId: null,
      acceptedDiffGeneration: null,
      diff: null,
      error: null,
      droppedReason: state.lastDroppedReason,
    };
  }

  /** 同步读取控制器当前静态落定终态（无在途加载时避免多余异步微任务跳数，R3-P1-02） */
  function readControllerCurrentSettlement(
    ctrl: DiffViewerController,
  ): DiffLoadSettlement {
    if (typeof ctrl.getLastLoadSettlement === 'function') {
      return ctrl.getLastLoadSettlement();
    }
    return buildFallbackControllerSettlement(ctrl);
  }

  /** 等待控制器的当前及后续在途 Diff 加载真正落定并返回真实 DiffLoadSettlement（兼容自定义 mock controller，R2-P1-03 / R3-P1-02） */
  async function waitForControllerLoadToSettle(
    ctrl: DiffViewerController,
  ): Promise<DiffLoadSettlement> {
    if (typeof ctrl.waitForActiveLoad === 'function') {
      return await ctrl.waitForActiveLoad();
    }
    if (ctrl.getState().loading) {
      await new Promise<void>((resolve) => {
        const unsub = ctrl.subscribe((nextState) => {
          if (!nextState.loading) {
            unsub();
            resolve();
          }
        });
        if (!ctrl.getState().loading) {
          unsub();
          resolve();
        }
      });
    }
    return buildFallbackControllerSettlement(ctrl);
  }

  /** 显式触发控制器重新拉取当前目标 Diff 并返回本次请求的真实落定终态（可绑定恢复锁代次与刷新批次，R3-P1-02 / R3-P1-03 / R6-P1-03） */
  async function runControllerDiffReload(
    ctrl: DiffViewerController,
    recoveryBinding?: DiffLoadRecoveryBinding | null,
  ): Promise<DiffLoadSettlement> {
    if (typeof ctrl.loadDiffWithSettlement === 'function') {
      return await ctrl.loadDiffWithSettlement(
        recoveryBinding !== undefined ? { recoveryBinding } : undefined,
      );
    }
    const loaded = await ctrl.loadDiff();
    if (typeof ctrl.waitForActiveLoad === 'function') {
      return await ctrl.waitForActiveLoad();
    }
    return buildFallbackControllerSettlement(ctrl, loaded);
  }

  function clearLocalRecoveryBlock(
    sessionKey: string,
    expectedLockSeq?: number,
    confirmedRefreshSeq?: number,
    confirmedRefreshAttemptSeq?: number,
  ): boolean {
    const existing = localRecoveryBlockedBySession[sessionKey];
    if (existing === undefined) {
      return false;
    }
    if (
      expectedLockSeq !== undefined &&
      existing.lockSeq !== expectedLockSeq
    ) {
      return false;
    }
    // R6-P1-03 / R10-P1-01：若期间已收到更新的独立刷新推进 refreshSuccessGeneration，或最新刷新尝试代次已与本次确认不匹配，
    // 或已接纳原子绑定已不再匹配本次三元组，严禁解除本地或主壳恢复锁
    if (
      confirmedRefreshSeq !== undefined &&
      refreshSuccessGeneration > confirmedRefreshSeq
    ) {
      return false;
    }
    if (
      confirmedRefreshAttemptSeq !== undefined &&
      refreshAttemptGeneration !== confirmedRefreshAttemptSeq
    ) {
      return false;
    }
    if (
      (acceptedRefreshBinding !== undefined ||
        acceptedRefreshAttemptGeneration !== undefined) &&
      (confirmedRefreshSeq !== undefined ||
        confirmedRefreshAttemptSeq !== undefined)
    ) {
      const acceptedSnapshot = resolveAcceptedRefreshSnapshot();
      if (
        (confirmedRefreshSeq !== undefined &&
          acceptedSnapshot.refreshSeq !== confirmedRefreshSeq) ||
        (confirmedRefreshAttemptSeq !== undefined &&
          acceptedSnapshot.refreshAttemptSeq !== confirmedRefreshAttemptSeq) ||
        (expectedLockSeq !== undefined &&
          acceptedSnapshot.lockSeq !== null &&
          acceptedSnapshot.lockSeq !== expectedLockSeq)
      ) {
        return false;
      }
    }
    const next = { ...localRecoveryBlockedBySession };
    delete next[sessionKey];
    localRecoveryBlockedBySession = next;
    // R6-P1-02 / R6-P1-03：仅在 DiffViewer 真实确认 Diff 落定后显式上报 diffConfirmed: true 与本次确认的 refreshSeq / refreshAttemptSeq 解锁
    onRecoveryBlockChange?.({
      repoId: existing.repoId,
      selectionGeneration: existing.selectionGeneration,
      blocked: false,
      reason: null,
      lockSeq: existing.lockSeq,
      diffConfirmed: true,
      confirmedRefreshSeq,
      confirmedRefreshAttemptSeq,
    });
    return true;
  }

  function setLocalRecoveryBlock(
    sessionKey: string,
    reason: string,
    blockedStateVersion = effectiveHunkStateVersion,
    targetRepoId = currentScopeRepoId ?? '',
    targetSelectionGeneration = selectionGeneration,
  ): number | undefined {
    const blockedRefreshGeneration = refreshSuccessGeneration;
    lastObservedRefreshSuccessGen = Math.max(
      lastObservedRefreshSuccessGen,
      blockedRefreshGeneration,
    );
    const blockedAcceptedDiffGen =
      activeController?.getState().acceptedDiffGeneration ??
      currentAcceptedDiffGeneration;
    let assignedLockSeq: number | undefined = undefined;
    if (targetRepoId.length > 0) {
      const result = onRecoveryBlockChange?.({
        repoId: targetRepoId,
        selectionGeneration: targetSelectionGeneration,
        blocked: true,
        reason,
        requiresDiffConfirmation: true,
      });
      if (typeof result === 'number' && result > 0) {
        assignedLockSeq = result;
      }
    }
    localRecoveryBlockedBySession = {
      ...localRecoveryBlockedBySession,
      [sessionKey]: {
        repoId: targetRepoId,
        selectionGeneration: targetSelectionGeneration,
        reason,
        blockedStateVersion,
        blockedRefreshGeneration,
        blockedAcceptedDiffGen,
        lockSeq: assignedLockSeq,
      },
    };
    return assignedLockSeq;
  }

  type DiffReloadVerificationResult = {
    readonly ok: boolean;
    readonly staleSession?: boolean;
    readonly selectionCleared?: boolean;
    readonly errorMessage?: string | null;
  };

  /**
   * 同步校验已落定的 DiffLoadSettlement 与控制器最终状态（自动补偿刷新与手动恢复刷新共用，零多余微任务跳数，R3-P1-02 / R3-P1-03 / R4-P1-01）：
   * 仅当终态为 selection_cleared（目标已消失）或 accepted（requestId 匹配、批次代次推进且与当前目标双版本一致）时返回 ok: true；
   * 加载中、dropped（含 request_id_mismatch）或 error 一律返回 ok: false 并携带具体原因。
   */
  function evaluateSettledControllerDiff(
    ctrl: DiffViewerController,
    settlement: DiffLoadSettlement,
    preRefreshAcceptedGen: number,
    expectedRecoveryBinding?: DiffLoadRecoveryBinding | null,
  ): DiffReloadVerificationResult {
    const finalState = ctrl.getState();
    // 明确终态 1：目标选区已消失（文件已不在变更列表中且 Diff 已清空）
    if (
      (settlement.status === 'empty' || finalState.target === null) &&
      finalState.target === null &&
      finalState.activeDiff === null &&
      !finalState.loading &&
      finalState.error === null
    ) {
      return { ok: true, selectionCleared: true, errorMessage: null };
    }
    // 明确失败终态：新 Diff 加载报错
    if (settlement.status === 'error' || finalState.error !== null) {
      return {
        ok: false,
        errorMessage:
          settlement.error?.message ??
          finalState.error?.message ??
          '最新 Diff 加载失败，请手动刷新核对',
      };
    }
    // 明确失败终态：本次新请求响应被控制器拒收（例如 request_id_mismatch 保留旧 activeDiff 时绝不误报成功，R3-P1-02 / R4-P1-01）
    if (settlement.status === 'dropped') {
      const dropReason =
        settlement.droppedReason ?? finalState.lastDroppedReason;
      const dropDetail = dropReason
        ? `最新 Diff 响应校验未通过并被丢弃（${dropReason}）`
        : '最新 Diff 响应被控制器拒收，请手动刷新核对';
      return { ok: false, errorMessage: dropDetail };
    }
    // 明确失败终态：非 accepted 终态、仍在加载中或无有效 Diff
    if (
      settlement.status !== 'accepted' ||
      settlement.diff === null ||
      finalState.loading ||
      finalState.activeDiff === null
    ) {
      const dropDetail = finalState.lastDroppedReason
        ? `最新 Diff 响应校验未通过并被丢弃（${finalState.lastDroppedReason}）`
        : '最新 Diff 尚未加载完成，请手动刷新核对';
      return { ok: false, errorMessage: dropDetail };
    }
    // R6-P1-03：恢复确认请求必须校验返回结果严格归属当前锁代次与当前刷新批次，绝不接受旧锁或重挂载初始在途请求
    if (
      expectedRecoveryBinding != null &&
      settlement.recoveryBinding !== undefined &&
      !isSameDiffLoadRecoveryBinding(
        settlement.recoveryBinding,
        expectedRecoveryBinding,
      )
    ) {
      return {
        ok: false,
        errorMessage: '收到的 Diff 响应不归属当前恢复锁与刷新批次，请重新刷新核对',
      };
    }
    // 核验本次接纳的响应 requestId 匹配且批次代次确实推进（R3-P1-02 / R3-P1-03 / R4-P1-01）
    if (
      settlement.requestId !== null &&
      settlement.diff.requestId !== settlement.requestId
    ) {
      return {
        ok: false,
        errorMessage: '最新 Diff 响应请求标识不匹配，请手动刷新核对',
      };
    }
    if (
      settlement.acceptedDiffGeneration !== null &&
      preRefreshAcceptedGen > 0 &&
      settlement.acceptedDiffGeneration <= preRefreshAcceptedGen
    ) {
      return {
        ok: false,
        errorMessage: '最新 Diff 批次尚未更新，旧差异可能已过时，请手动刷新核对',
      };
    }
    // 明确终态 2：新目标 Diff 真实完成且版本与当前控制器目标严格一致
    if (
      finalState.target !== null &&
      (finalState.activeDiff.repoId !== finalState.target.repoId ||
        finalState.activeDiff.repoPath !== finalState.target.repoPath ||
        finalState.activeDiff.stateVersion !== finalState.target.stateVersion ||
        finalState.activeDiff.indexVersion !== finalState.target.indexVersion)
    ) {
      return {
        ok: false,
        errorMessage: '最新 Diff 版本与当前选中目标不一致，请手动刷新核对',
      };
    }
    return { ok: true, selectionCleared: false, errorMessage: null };
  }

  /**
   * 公共控制器 Diff 重拉与 DiffLoadSettlement 终态判定（自动补偿刷新与手动恢复刷新共用，R3-P1-02 / R3-P1-03 / R4-P1-01 / R5-P1-01 / R6-P1-03）：
   * - 当 `forceNewRequest` 为 true（显式手动恢复刷新）且存在非空目标时，无论控制器当前是否处于 loading，
   *   一律强制发起绑定当前锁代次与刷新批次的新 Diff 请求（新 requestId），彻底杜绝复用旧锁、旧刷新批次或重挂载初始加载的在途请求；
   * - 仅当目标选区明确消失（target === null 且无 activeDiff/loading/error）时直接确认 selectionCleared。
   */
  function settleControllerDiffReload(params: {
    readonly ctrl: DiffViewerController;
    readonly preRefreshAcceptedGen: number;
    readonly preRefreshDroppedCount: number;
    readonly sessionKey: string;
    readonly repoId: string;
    readonly forceNewRequest?: boolean;
    readonly expectedRecoveryBinding?: DiffLoadRecoveryBinding | null;
    readonly isStillCurrent?: () => boolean;
  }): DiffReloadVerificationResult | Promise<DiffReloadVerificationResult> {
    const {
      ctrl,
      preRefreshAcceptedGen,
      preRefreshDroppedCount,
      sessionKey,
      repoId,
      forceNewRequest = false,
      expectedRecoveryBinding = null,
      isStillCurrent,
    } = params;
    const stillValid = (): boolean =>
      isSameHunkSession(sessionKey, repoId) &&
      (isStillCurrent === undefined || isStillCurrent());

    if (!stillValid()) {
      return { ok: false, staleSession: true, errorMessage: null };
    }

    const beforeState = ctrl.getState();
    const currentAcceptedGen = beforeState.acceptedDiffGeneration ?? 0;

    // 同步快速路径：选区明确消失或非强制重发模式下的已落定态
    if (!beforeState.loading) {
      if (
        beforeState.target === null &&
        beforeState.activeDiff === null &&
        beforeState.error === null
      ) {
        return { ok: true, selectionCleared: true, errorMessage: null };
      }
      if (beforeState.target === null) {
        return evaluateSettledControllerDiff(
          ctrl,
          readControllerCurrentSettlement(ctrl),
          preRefreshAcceptedGen,
          expectedRecoveryBinding,
        );
      }
      if (!forceNewRequest) {
        if (beforeState.error !== null) {
          return evaluateSettledControllerDiff(
            ctrl,
            readControllerCurrentSettlement(ctrl),
            preRefreshAcceptedGen,
          );
        }
        if (
          beforeState.droppedStaleCount > preRefreshDroppedCount &&
          currentAcceptedGen <= preRefreshAcceptedGen
        ) {
          return evaluateSettledControllerDiff(
            ctrl,
            readControllerCurrentSettlement(ctrl),
            preRefreshAcceptedGen,
          );
        }
        if (
          currentAcceptedGen > preRefreshAcceptedGen &&
          beforeState.activeDiff !== null
        ) {
          return evaluateSettledControllerDiff(
            ctrl,
            readControllerCurrentSettlement(ctrl),
            preRefreshAcceptedGen,
          );
        }
      }
    }

    return (async (): Promise<DiffReloadVerificationResult> => {
      let settlement: DiffLoadSettlement;
      try {
        if (!forceNewRequest && beforeState.loading) {
          settlement = await waitForControllerLoadToSettle(ctrl);
        } else {
          settlement = await runControllerDiffReload(
            ctrl,
            expectedRecoveryBinding,
          );
          if (
            !forceNewRequest &&
            (settlement.status === 'superseded' || ctrl.getState().loading)
          ) {
            settlement = await waitForControllerLoadToSettle(ctrl);
          }
        }
      } catch (err) {
        if (!stillValid()) {
          return { ok: false, staleSession: true, errorMessage: null };
        }
        const msg =
          err !== null && typeof err === 'object' && 'message' in err
            ? String(Reflect.get(err, 'message'))
            : err instanceof Error
              ? err.message
              : String(err);
        return { ok: false, errorMessage: msg };
      }

      await tick();
      if (!stillValid()) {
        return { ok: false, staleSession: true, errorMessage: null };
      }

      // 强制恢复确认模式下：若期间目标被清空则直接按选区消失确认；否则仅接受归属本次绑定的有效终态，绝不借用无关后续请求解锁
      if (forceNewRequest) {
        const currentState = ctrl.getState();
        if (
          currentState.target === null &&
          currentState.activeDiff === null &&
          !currentState.loading &&
          currentState.error === null
        ) {
          return { ok: true, selectionCleared: true, errorMessage: null };
        }
        return evaluateSettledControllerDiff(
          ctrl,
          settlement,
          preRefreshAcceptedGen,
          expectedRecoveryBinding,
        );
      }

      // 非强制模式（自动补偿刷新）：若等待期间因响应式 target 再次推进启动了新一轮加载，继续等待至完全落定并消费最终终态
      if (ctrl.getState().loading) {
        settlement = await waitForControllerLoadToSettle(ctrl);
        await tick();
        if (!stillValid()) {
          return { ok: false, staleSession: true, errorMessage: null };
        }
      }

      return evaluateSettledControllerDiff(
        ctrl,
        settlement,
        preRefreshAcceptedGen,
      );
    })();
  }

  /**
   * 手动刷新恢复路径的异步 Diff 确认流程（R4-P1-01 / R4-P1-02 路径 B / R5-P1-01 / R5-P1-03 / R6-P1-03）：
   * - 发起前严禁解除本地或主壳恢复锁；
   * - 始终构造绑定当前 (repoId, selectionGeneration, lockSeq, refreshSeq, confirmSeq) 的新 Diff 请求（新 requestId），
   *   绝不复用旧锁、旧刷新批次或重挂载初始加载的在途 Diff 请求；
   * - 仅当该次新请求真实 accepted（绑定匹配、requestId 匹配且批次推进）或 selection_cleared 且锁令牌未变化时才携带原 lockSeq 与 diffConfirmed: true 解锁；
   * - 若再次拒收（request_id_mismatch）或失败，维持组件与主壳恢复锁不解除并明确提示原因。
   */
  async function runManualDiffRecoveryConfirmation(params: {
    readonly sessionKey: string;
    readonly repoId: string;
    readonly selectionGeneration: number | undefined;
    readonly lockSeq: number | undefined;
    readonly refreshGen: number;
    readonly refreshAttemptGen: number;
    readonly blockedAcceptedDiffGen: number;
  }): Promise<void> {
    const confirmSeq = ++manualRecoveryConfirmSeq;
    const expectedRecoveryBinding: DiffLoadRecoveryBinding = Object.freeze({
      repoId: params.repoId,
      selectionGeneration: params.selectionGeneration ?? null,
      lockSeq: params.lockSeq ?? 0,
      refreshSeq: params.refreshGen,
      refreshAttemptSeq: params.refreshAttemptGen,
      confirmSeq,
    });

    // 推进已响应的刷新代次防止同一次刷新重复重入，同时严格保持本地与主壳恢复锁不解除
    const existingBefore = localRecoveryBlockedBySession[params.sessionKey];
    if (
      existingBefore !== undefined &&
      existingBefore.lockSeq === params.lockSeq
    ) {
      localRecoveryBlockedBySession = {
        ...localRecoveryBlockedBySession,
        [params.sessionKey]: {
          ...existingBefore,
          blockedRefreshGeneration: Math.max(
            existingBefore.blockedRefreshGeneration,
            params.refreshGen,
          ),
        },
      };
    }

    const isAcceptedBatchStillCurrent = (): boolean => {
      if (
        refreshSuccessGeneration > params.refreshGen ||
        refreshAttemptGeneration !== params.refreshAttemptGen
      ) {
        return false;
      }
      if (
        acceptedRefreshBinding !== undefined ||
        acceptedRefreshAttemptGeneration !== undefined
      ) {
        const latestAccepted = resolveAcceptedRefreshSnapshot();
        if (
          latestAccepted.refreshSeq !== params.refreshGen ||
          latestAccepted.refreshAttemptSeq !== params.refreshAttemptGen ||
          (params.lockSeq !== undefined &&
            latestAccepted.lockSeq !== null &&
            latestAccepted.lockSeq !== params.lockSeq)
        ) {
          return false;
        }
      }
      return true;
    };

    await tick();
    if (
      !viewerAlive ||
      confirmSeq !== manualRecoveryConfirmSeq ||
      !isSameHunkSession(params.sessionKey, params.repoId) ||
      !isAcceptedBatchStillCurrent()
    ) {
      return;
    }

    const existingBeforeReload = localRecoveryBlockedBySession[params.sessionKey];
    if (
      existingBeforeReload === undefined ||
      existingBeforeReload.lockSeq !== params.lockSeq
    ) {
      return;
    }

    const ctrl = activeController;
    if (ctrl === null) {
      if (!isAcceptedBatchStillCurrent()) {
        return;
      }
      controlledAcceptedDiffGen += 1;
      clearInvalidatedHunkIdentities(params.sessionKey);
      clearLocalRecoveryBlock(
        params.sessionKey,
        params.lockSeq,
        params.refreshGen,
        params.refreshAttemptGen,
      );
      return;
    }

    // 在 tick 后抓取发起前已接纳代次基线，彻底排除 tick 前旧在途请求抢先接纳对本次判定的干扰（R6-P1-03）
    const ctrlStateBeforeReload = ctrl.getState();
    const preRefreshAcceptedGen =
      ctrlStateBeforeReload.acceptedDiffGeneration ??
      params.blockedAcceptedDiffGen;
    const preRefreshDroppedCount = ctrlStateBeforeReload.droppedStaleCount ?? 0;

    const settled = await settleControllerDiffReload({
      ctrl,
      preRefreshAcceptedGen,
      preRefreshDroppedCount,
      sessionKey: params.sessionKey,
      repoId: params.repoId,
      forceNewRequest: true,
      expectedRecoveryBinding,
      isStillCurrent: () =>
        confirmSeq === manualRecoveryConfirmSeq &&
        isAcceptedBatchStillCurrent(),
    });

    if (
      settled.staleSession ||
      !viewerAlive ||
      confirmSeq !== manualRecoveryConfirmSeq ||
      !isSameHunkSession(params.sessionKey, params.repoId) ||
      !isAcceptedBatchStillCurrent()
    ) {
      return;
    }

    const existingAfter = localRecoveryBlockedBySession[params.sessionKey];
    if (
      existingAfter === undefined ||
      existingAfter.lockSeq !== params.lockSeq
    ) {
      return;
    }

    if (settled.ok) {
      const cleared = clearLocalRecoveryBlock(
        params.sessionKey,
        params.lockSeq,
        params.refreshGen,
        params.refreshAttemptGen,
      );
      if (!cleared) {
        return;
      }
      clearInvalidatedHunkIdentities(params.sessionKey);
      if (hunkFeedback !== null && hunkFeedback.needsRecovery) {
        publishHunkFeedbackForSession(
          {
            sessionKey: params.sessionKey,
            repoId: params.repoId,
            selectionGeneration:
              params.selectionGeneration ?? currentRepoSelectionGeneration,
          },
          {
            level: 'success',
            title: '仓库与 Diff 状态已刷新恢复',
            message: settled.selectionCleared
              ? '手动刷新已确认目标文件无剩余差异，恢复阻断已解除。'
              : '手动刷新已接纳最新 Diff，恢复阻断已解除，可继续执行写操作。',
            staleInvalidated: false,
            needsRecovery: false,
            outcomeKind: 'success',
            errorCode: null,
          },
        );
      }
      return;
    }

    const detail =
      settled.errorMessage ?? '手动刷新重拉 Diff 失败，请再次手动刷新核对';
    localRecoveryBlockedBySession = {
      ...localRecoveryBlockedBySession,
      [params.sessionKey]: {
        ...existingAfter,
        reason: `${detail}，恢复完成前已继续阻止写操作。`,
        blockedRefreshGeneration: Math.max(
          existingAfter.blockedRefreshGeneration,
          params.refreshGen,
        ),
      },
    };
    publishHunkFeedbackForSession(
      {
        sessionKey: params.sessionKey,
        repoId: params.repoId,
        selectionGeneration:
          params.selectionGeneration ?? currentRepoSelectionGeneration,
      },
      {
        level: 'error',
        title: '手动刷新后 Diff 校验未通过（继续维持恢复阻断）',
        message: `${detail}，已保持恢复阻断并暂停写操作，请再次点击刷新核对。`,
        staleInvalidated: true,
        needsRecovery: true,
        outcomeKind: 'error',
        errorCode: 'StaleState',
      },
    );
  }

  function publishHunkFeedbackForSession(
    bound: Pick<BoundHunkDiffIdentity, 'sessionKey' | 'repoId' | 'selectionGeneration'>,
    next: HunkActionFeedback,
  ): void {
    if (!isSameHunkSession(bound.sessionKey, bound.repoId)) {
      return;
    }
    const scopedFeedback: HunkActionFeedback = {
      ...next,
      repoId: bound.repoId,
      selectionGeneration: bound.selectionGeneration,
    };
    hunkFeedback = scopedFeedback;
    onHunkFeedback?.(scopedFeedback);
  }

  /**
   * 仅针对原始目标仓库与会话代次执行补偿刷新，并真实等待明确终态（P1-W2B-04 / P1-W2B-07 / R2-P1-03 / R6-P1-03）：
   * - 缺少刷新处理器且无控制器时，非 applied 刷新绝不宣称刷新成功；
   * - 存在需要 Diff 确认的恢复锁时，必须强制发起绑定当前 (repoId, selectionGeneration, lockSeq, refreshSeq, confirmSeq) 的全新 Diff 请求
   *   （`forceNewRequest: true` + `expectedRecoveryBinding`），绝不复用建锁前普通在途 Diff 或已有缓存结果；
   * - 若等待期间收到独立的手动 Refresh 或锁代次升级导致确认资格被取代，立即返回 `supersededByRecovery: true`，绝不凭旧批次解锁或覆盖新锁；
   * - 加载失败、响应被丢弃或仍处于 loading 时，一律判定刷新失败。
   */
  async function triggerHunkRefresh(
    reason: HunkRefreshReason,
    bound: BoundHunkDiffIdentity,
    options?: {
      readonly operationId?: string;
      readonly recoveryLockSeq?: number;
    },
  ): Promise<{
    readonly ok: boolean;
    readonly staleSession?: boolean;
    readonly supersededByRecovery?: boolean;
    readonly selectionCleared?: boolean;
    readonly skippedControlledNoop?: boolean;
    readonly confirmedRefreshSeq?: number;
    readonly confirmedRefreshAttemptSeq?: number;
    readonly errorMessage?: string | null;
  }> {
    if (!isSameHunkSession(bound.sessionKey, bound.repoId)) {
      return { ok: false, staleSession: true, errorMessage: null };
    }

    const initialRefreshAttemptSeq = refreshAttemptGeneration;
    const ctrlInitial = activeController;
    const preRefreshAcceptedGenInitial =
      ctrlInitial?.getState().acceptedDiffGeneration ??
      bound.acceptedDiffGeneration;
    const preRefreshDroppedCountInitial =
      ctrlInitial?.getState().droppedStaleCount ?? 0;
    if (!onRefreshAfterHunk && ctrlInitial === null) {
      if (reason === 'applied') {
        return { ok: true, skippedControlledNoop: true, errorMessage: null };
      }
      return {
        ok: false,
        errorMessage: '当前处于受控 Diff 模式且未配置可用刷新处理器，无法自动刷新最新差异',
      };
    }

    const initialBlockedEntry = localRecoveryBlockedBySession[bound.sessionKey];
    const initialNeedsRecoveryDiffConfirm =
      options?.recoveryLockSeq !== undefined ||
      initialBlockedEntry !== undefined ||
      hunkDiffConfirmationRequired ||
      reason === 'recovery';

    const tracker: AutoRecoveryRefreshTracker | null =
      initialNeedsRecoveryDiffConfirm
        ? {
            operationId: options?.operationId ?? `auto-${reason}`,
            phase: 'refreshing_snapshot',
            consumedRefreshSeq: null,
            consumedRefreshAttemptSeq: initialRefreshAttemptSeq,
            confirmSeq: null,
            deferTargetAutoFetch: true,
          }
        : null;
    if (tracker !== null) {
      autoRecoveryRefreshBySession.set(bound.sessionKey, tracker);
    }

    try {
      if (onRefreshAfterHunk) {
        try {
          const externalRes = await onRefreshAfterHunk(reason, {
            repoId: bound.repoId,
            selectionGeneration: bound.selectionGeneration,
          });
          if (!isSameHunkSession(bound.sessionKey, bound.repoId)) {
            return { ok: false, staleSession: true, errorMessage: null };
          }
          if (externalRes === false) {
            return {
              ok: false,
              errorMessage: '外部仓库状态刷新未完成，请手动刷新核对最新状态',
            };
          }
          if (
            externalRes !== null &&
            externalRes !== undefined &&
            typeof externalRes === 'object' &&
            externalRes.ok === false
          ) {
            if (
              refreshAttemptGeneration > initialRefreshAttemptSeq ||
              externalRes.superseded === true
            ) {
              return {
                ok: false,
                supersededByRecovery: true,
                errorMessage: null,
              };
            }
            const detailErr =
              typeof externalRes.error === 'string'
                ? externalRes.error
                : externalRes.error && typeof externalRes.error.message === 'string'
                  ? externalRes.error.message
                  : '外部仓库状态刷新失败';
            return {
              ok: false,
              errorMessage: detailErr,
            };
          }
        } catch (err) {
          if (!isSameHunkSession(bound.sessionKey, bound.repoId)) {
            return { ok: false, staleSession: true, errorMessage: null };
          }
          const msg =
            err !== null && typeof err === 'object' && 'message' in err
              ? String(Reflect.get(err, 'message'))
              : err instanceof Error
                ? err.message
                : String(err);
          return { ok: false, errorMessage: msg };
        }
      }

      const blockedBeforeTick = localRecoveryBlockedBySession[bound.sessionKey];
      const requiresRecoveryDiffConfirm =
        initialNeedsRecoveryDiffConfirm ||
        blockedBeforeTick !== undefined ||
        hunkDiffConfirmationRequired;

      let autoConsumedRefreshSeq: number | undefined = undefined;
      let autoConsumedRefreshAttemptSeq: number | undefined = undefined;
      let autoConfirmSeq: number | null = null;
      const expectedLockSeqForAuto =
        options?.recoveryLockSeq ??
        blockedBeforeTick?.lockSeq ??
        (hunkRecoveryLockSeq > 0 ? hunkRecoveryLockSeq : undefined);

      if (requiresRecoveryDiffConfirm) {
        // R6-P1-03 路径 A：若在自动补偿拉取快照期间用户已发起新的手动刷新尝试（即使手动快照仍在途），
        // 立即作废本次旧自动补偿的确认资格，绝不继续发起或凭旧批次清锁
        if (refreshAttemptGeneration > initialRefreshAttemptSeq) {
          return {
            ok: false,
            supersededByRecovery: true,
            errorMessage: null,
          };
        }
        // R6-P1-03 / R10-P1-01：登记本次自动补偿自身消费的原子已接纳刷新配对与确认序号，
        // 后续任何独立触发的手动 Refresh 均会在发起瞬间推进 refreshAttemptGeneration 并作废旧自动补偿确认资格。
        const acceptedSnapshotForAuto = resolveAcceptedRefreshSnapshot();
        if (
          acceptedRefreshBinding !== undefined &&
          (acceptedSnapshotForAuto.refreshAttemptSeq !==
            initialRefreshAttemptSeq ||
            (expectedLockSeqForAuto !== undefined &&
              acceptedSnapshotForAuto.lockSeq !== null &&
              acceptedSnapshotForAuto.lockSeq !== expectedLockSeqForAuto))
        ) {
          return {
            ok: false,
            supersededByRecovery: true,
            errorMessage: null,
          };
        }
        const currentRefreshSeq =
          acceptedRefreshBinding !== undefined
            ? acceptedSnapshotForAuto.refreshSeq
            : refreshSuccessGeneration;
        autoConsumedRefreshSeq = currentRefreshSeq;
        autoConsumedRefreshAttemptSeq =
          acceptedRefreshBinding !== undefined
            ? acceptedSnapshotForAuto.refreshAttemptSeq
            : initialRefreshAttemptSeq;
        autoConfirmSeq = ++manualRecoveryConfirmSeq;
        if (tracker !== null) {
          tracker.consumedRefreshSeq = currentRefreshSeq;
          tracker.consumedRefreshAttemptSeq = autoConsumedRefreshAttemptSeq;
          tracker.confirmSeq = autoConfirmSeq;
          tracker.phase = 'confirming_diff';
        }
        if (blockedBeforeTick !== undefined) {
          localRecoveryBlockedBySession = {
            ...localRecoveryBlockedBySession,
            [bound.sessionKey]: {
              ...blockedBeforeTick,
              blockedRefreshGeneration: Math.max(
                blockedBeforeTick.blockedRefreshGeneration,
                currentRefreshSeq,
              ),
            },
          };
        }
        if (lastObservedRefreshSessionKey === bound.sessionKey) {
          lastObservedRefreshSuccessGen = Math.max(
            lastObservedRefreshSuccessGen,
            currentRefreshSeq,
          );
        }
      }

      await tick();
      if (tracker !== null) {
        tracker.deferTargetAutoFetch = false;
      }

      if (!isSameHunkSession(bound.sessionKey, bound.repoId)) {
        return { ok: false, staleSession: true, errorMessage: null };
      }

      if (requiresRecoveryDiffConfirm) {
        const latestBlockedBeforeReload =
          localRecoveryBlockedBySession[bound.sessionKey];
        if (
          (autoConfirmSeq !== null &&
            autoConfirmSeq !== manualRecoveryConfirmSeq) ||
          (autoConsumedRefreshSeq !== undefined &&
            refreshSuccessGeneration > autoConsumedRefreshSeq) ||
          (autoConsumedRefreshAttemptSeq !== undefined &&
            refreshAttemptGeneration > autoConsumedRefreshAttemptSeq) ||
          (expectedLockSeqForAuto !== undefined &&
            latestBlockedBeforeReload !== undefined &&
            latestBlockedBeforeReload.lockSeq !== expectedLockSeqForAuto)
        ) {
          return {
            ok: false,
            supersededByRecovery: true,
            errorMessage: null,
          };
        }
      }

      const ctrl = activeController;
      if (ctrl !== null) {
        if (requiresRecoveryDiffConfirm) {
          // R6-P1-03：在 tick 后抓取发起前已接纳代次基线，强制发起绑定当前锁代次与刷新批次的全新 Diff 请求，绝不复用建锁前普通在途 Diff 或旧缓存
          const ctrlStateBeforeReload = ctrl.getState();
          const preRefreshAcceptedGen =
            ctrlStateBeforeReload.acceptedDiffGeneration ??
            preRefreshAcceptedGenInitial;
          const preRefreshDroppedCount =
            ctrlStateBeforeReload.droppedStaleCount ??
            preRefreshDroppedCountInitial;
          const fallbackAccepted = resolveAcceptedRefreshSnapshot();
          const expectedRecoveryBinding: DiffLoadRecoveryBinding = Object.freeze({
            repoId: bound.repoId,
            selectionGeneration: selectionGeneration ?? null,
            lockSeq: expectedLockSeqForAuto ?? 0,
            refreshSeq: autoConsumedRefreshSeq ?? fallbackAccepted.refreshSeq,
            refreshAttemptSeq:
              autoConsumedRefreshAttemptSeq ??
              fallbackAccepted.refreshAttemptSeq,
            confirmSeq: autoConfirmSeq ?? 0,
          });
          const settledOrPromise = settleControllerDiffReload({
            ctrl,
            preRefreshAcceptedGen,
            preRefreshDroppedCount,
            sessionKey: bound.sessionKey,
            repoId: bound.repoId,
            forceNewRequest: true,
            expectedRecoveryBinding,
            isStillCurrent: () =>
              (autoConfirmSeq === null ||
                autoConfirmSeq === manualRecoveryConfirmSeq) &&
              (autoConsumedRefreshSeq === undefined ||
                refreshSuccessGeneration <= autoConsumedRefreshSeq) &&
              (autoConsumedRefreshAttemptSeq === undefined ||
                refreshAttemptGeneration <= autoConsumedRefreshAttemptSeq),
          });
          const settled =
            settledOrPromise instanceof Promise
              ? await settledOrPromise
              : settledOrPromise;
          if (!isSameHunkSession(bound.sessionKey, bound.repoId)) {
            return { ok: false, staleSession: true, errorMessage: null };
          }
          const latestBlockedAfterReload =
            localRecoveryBlockedBySession[bound.sessionKey];
          if (
            (autoConfirmSeq !== null &&
              autoConfirmSeq !== manualRecoveryConfirmSeq) ||
            (autoConsumedRefreshSeq !== undefined &&
              refreshSuccessGeneration > autoConsumedRefreshSeq) ||
            (autoConsumedRefreshAttemptSeq !== undefined &&
              refreshAttemptGeneration > autoConsumedRefreshAttemptSeq) ||
            (expectedLockSeqForAuto !== undefined &&
              latestBlockedAfterReload !== undefined &&
              latestBlockedAfterReload.lockSeq !== expectedLockSeqForAuto)
          ) {
            return {
              ok: false,
              supersededByRecovery: true,
              errorMessage: null,
            };
          }
          return {
            ...settled,
            confirmedRefreshSeq: autoConsumedRefreshSeq,
            confirmedRefreshAttemptSeq: autoConsumedRefreshAttemptSeq,
          };
        }

        const settledOrPromise = settleControllerDiffReload({
          ctrl,
          preRefreshAcceptedGen: preRefreshAcceptedGenInitial,
          preRefreshDroppedCount: preRefreshDroppedCountInitial,
          sessionKey: bound.sessionKey,
          repoId: bound.repoId,
        });
        return settledOrPromise instanceof Promise
          ? await settledOrPromise
          : settledOrPromise;
      }

      // 纯受控 diff 模式（已通过 onRefreshAfterHunk 成功返回）
      if (
        requiresRecoveryDiffConfirm &&
        ((autoConfirmSeq !== null &&
          autoConfirmSeq !== manualRecoveryConfirmSeq) ||
          (autoConsumedRefreshSeq !== undefined &&
            refreshSuccessGeneration > autoConsumedRefreshSeq) ||
          (autoConsumedRefreshAttemptSeq !== undefined &&
            refreshAttemptGeneration > autoConsumedRefreshAttemptSeq))
      ) {
        return {
          ok: false,
          supersededByRecovery: true,
          errorMessage: null,
        };
      }
      if (activeDiff === null) {
        return {
          ok: true,
          selectionCleared: true,
          confirmedRefreshSeq: autoConsumedRefreshSeq,
          confirmedRefreshAttemptSeq: autoConsumedRefreshAttemptSeq,
          errorMessage: null,
        };
      }
      if (
        reason === 'stale' &&
        isBoundHunkIdentityMatching(bound, currentBoundHunkIdentity)
      ) {
        return {
          ok: false,
          errorMessage: '受控 Diff 视图尚未更新为最新快照，旧选区保持作废状态',
        };
      }
      return {
        ok: true,
        selectionCleared: false,
        confirmedRefreshSeq: autoConsumedRefreshSeq,
        confirmedRefreshAttemptSeq: autoConsumedRefreshAttemptSeq,
        errorMessage: null,
      };
    } finally {
      if (
        tracker !== null &&
        autoRecoveryRefreshBySession.get(bound.sessionKey) === tracker
      ) {
        autoRecoveryRefreshBySession.delete(bound.sessionKey);
      }
    }
  }

  async function executeHunkWrite(
    bound: BoundHunkDiffIdentity,
    hunkTarget: HunkHeaderTarget,
    action: HunkAction,
  ): Promise<void> {
    if (
      !viewerAlive ||
      !hunkActionsEnabled ||
      !hunkCapability.allowedActions.includes(action) ||
      effectiveRecoveryBlocked ||
      isCurrentHunkIdentityInvalidated ||
      isHunkIdentityInvalidated(bound) ||
      hunkActionsBusy ||
      currentSessionInFlightHunk !== null
    ) {
      return;
    }
    if (!isBoundHunkIdentityMatching(bound, currentBoundHunkIdentity, hunkTarget)) {
      return;
    }

    const operationId = generateHunkOperationId(action);
    const context = toHunkActionContextFromBound(bound);
    const record: InFlightHunkRecord = {
      operationId,
      repoId: bound.repoId,
      repoPath: bound.repoPath,
      basis: bound.basis,
      hunkIndex: hunkTarget.hunkIndex,
      action,
      sessionKey: bound.sessionKey,
      diffIdentity: bound.diffIdentity,
    };
    inFlightHunks = [...inFlightHunks, record];

    try {
      const result = await executeHunkActionSafely({
        context,
        target: hunkTarget,
        action,
        executor: onApplyHunk,
        operationId,
      });

      // 迟到结果先核验组件存活与原仓库会话代次，跨仓、卸载或 A→B→A 切回后绝不污染新会话反馈、弹框或刷新（P1-W2B-04）
      if (!isSameHunkSession(bound.sessionKey, bound.repoId)) {
        return;
      }

      if (pendingHunkDiscard?.bound.sessionKey === bound.sessionKey) {
        clearPendingHunkDiscardState();
      }

      // R2-P1-03：收到版本/能力过期、InvalidInput、失败或需恢复结果时，立即将旧 Diff 身份标记为作废，禁止同一旧身份再次提交
      if (
        result.feedback.staleInvalidated ||
        result.needsRecovery ||
        result.refreshReason === 'stale' ||
        result.refreshReason === 'failed' ||
        result.refreshReason === 'recovery'
      ) {
        markHunkIdentityInvalidated(bound);
      }

      let ownedRecoveryLockSeq: number | undefined = undefined;
      if (result.needsRecovery) {
        ownedRecoveryLockSeq = setLocalRecoveryBlock(
          bound.sessionKey,
          '上次 Hunk 写入后重扫失败，需完成刷新恢复后再继续写操作。',
          effectiveHunkStateVersion,
          bound.repoId,
          selectionGeneration,
        );
      }

      publishHunkFeedbackForSession(bound, result.feedback);

      if (result.shouldRefresh) {
        const refreshRes = await triggerHunkRefresh(
          result.refreshReason ?? 'applied',
          bound,
          {
            operationId,
            recoveryLockSeq: ownedRecoveryLockSeq,
          },
        );
        if (
          refreshRes.staleSession ||
          refreshRes.supersededByRecovery ||
          !isSameHunkSession(bound.sessionKey, bound.repoId)
        ) {
          return;
        }
        if (refreshRes.ok) {
          if (!refreshRes.skippedControlledNoop) {
            // R4-P1-02 路径 B / R6-P1-03：仅凭本次操作建立锁时分配的专属 lockSeq 与本次确认的 refreshSeq / refreshAttemptSeq 解锁，
            // 绝不清除等待期间由其他失败新建的恢复锁或过期批次锁
            let recoveryCleared = true;
            if (ownedRecoveryLockSeq !== undefined) {
              recoveryCleared = clearLocalRecoveryBlock(
                bound.sessionKey,
                ownedRecoveryLockSeq,
                refreshRes.confirmedRefreshSeq,
                refreshRes.confirmedRefreshAttemptSeq,
              );
            } else if (
              localRecoveryBlockedBySession[bound.sessionKey] !== undefined &&
              localRecoveryBlockedBySession[bound.sessionKey].lockSeq === undefined
            ) {
              recoveryCleared = clearLocalRecoveryBlock(
                bound.sessionKey,
                undefined,
                refreshRes.confirmedRefreshSeq,
                refreshRes.confirmedRefreshAttemptSeq,
              );
            }
            if (!recoveryCleared) {
              return;
            }
            if (!result.ok || result.needsRecovery) {
              publishHunkFeedbackForSession(
                bound,
                finalizeHunkFeedbackAfterRefresh(result.feedback, {
                  ok: true,
                  selectionCleared: refreshRes.selectionCleared,
                }),
              );
            }
          }
        } else {
          // 补偿刷新失败、响应被丢弃或缺少可用刷新处理器时绝不宣布成功：阻断重复提交并明确提示人工核对（P1-W2B-07 / R2-P1-03）
          markHunkIdentityInvalidated(bound);
          setLocalRecoveryBlock(
            bound.sessionKey,
            '自动补偿刷新失败，请手动点击刷新核对仓库状态后再继续写操作。',
            effectiveHunkStateVersion,
            bound.repoId,
            selectionGeneration,
          );
          publishHunkFeedbackForSession(
            bound,
            finalizeHunkFeedbackAfterRefresh(result.feedback, {
              ok: false,
              errorMessage: refreshRes.errorMessage,
            }),
          );
        }
      }
    } finally {
      if (viewerAlive) {
        inFlightHunks = inFlightHunks.filter(
          (item) => item.operationId !== operationId,
        );
      }
    }
  }

  function isHunkPresentInActiveDiff(hunkTarget: HunkHeaderTarget): boolean {
    const diffNow = activeDiff;
    if (diffNow === null) {
      return false;
    }
    if (diffNow.chunks.length > 0) {
      return diffNow.chunks.some(
        (slice) =>
          slice.hunkIndex === hunkTarget.hunkIndex &&
          slice.hunkId === hunkTarget.hunkId,
      );
    }
    if (diffNow.lines.length > 0) {
      return diffNow.lines.some((line) => line.hunkId === hunkTarget.hunkId);
    }
    return false;
  }

  /**
   * 绑定原始 Diff 身份的 Hunk 操作请求统一入口（P1-W2B-03 / P1-W2B-08 / P2-W2B-01 / P2-W2B-02）：
   * - 确认框打开期间严禁触发背景写入；
   * - 逐项比对回调绑定的原始 Diff 身份与当前展示 Diff 身份，任一不匹配直接拒绝且零写入；
   * - 严禁从当前 activeDiff 重新拼装新目标的 repoId / repoPath / sourceFingerprint。
   */
  function handleBoundHunkActionRequest(
    bound: BoundHunkDiffIdentity,
    hunkTarget: HunkHeaderTarget,
    action: HunkAction,
  ): void {
    // 1. 模态确认框打开期间拦截全部背景 Hunk 操作（P2-W2B-02）
    if (pendingHunkDiscard !== null) {
      return;
    }

    // 2. 严格校验当前能力、旧身份作废态与恢复阻断态（P1-W2B-08 / P1-W2B-07 / R2-P1-03）
    if (
      !viewerAlive ||
      !hunkActionsEnabled ||
      hunkActionsBusy ||
      currentSessionInFlightHunk !== null ||
      effectiveRecoveryBlocked ||
      isCurrentHunkIdentityInvalidated ||
      isHunkIdentityInvalidated(bound)
    ) {
      return;
    }

    // 3. 逐项比对绑定身份与当前展示身份，跨仓/换文件/换基准/换指纹/换版本一律零写入（P1-W2B-03）
    if (!isBoundHunkIdentityMatching(bound, currentBoundHunkIdentity, hunkTarget)) {
      return;
    }

    // 4. 按文件真实 Hunk 能力拦截后端必拒动作（P2-W2B-01：如未跟踪文件禁止 Discard Hunk）
    if (!hunkCapability.allowedActions.includes(action)) {
      if (action === 'Discard' && hunkCapability.untrackedDiscardHint) {
        publishHunkFeedbackForSession(bound, {
          level: 'warning',
          title: '未跟踪文件不支持块级丢弃',
          message: UNTRACKED_HUNK_DISCARD_GUIDE_MESSAGE,
          staleInvalidated: false,
          needsRecovery: false,
          outcomeKind: 'rejected',
          errorCode: 'InvalidInput',
        });
      }
      return;
    }

    if (bound.ignoreWhitespace || effectiveDiffIgnoreWhitespace) {
      publishHunkFeedbackForSession(bound, {
        level: 'warning',
        title: '忽略空白模式下禁止局部写入',
        message: IGNORE_WHITESPACE_HUNK_BLOCK_MESSAGE,
        staleInvalidated: false,
        needsRecovery: false,
        outcomeKind: 'rejected',
        errorCode: 'InvalidInput',
      });
      return;
    }

    if (!isHunkPresentInActiveDiff(hunkTarget)) {
      markHunkIdentityInvalidated(bound);
      const staleFeedback: HunkActionFeedback = {
        level: 'warning',
        title: 'Diff 选区已失效',
        message:
          '目标区块在当前展示的 Diff 中已不存在，已作废旧选区，需要刷新最新差异。',
        staleInvalidated: true,
        needsRecovery: false,
        outcomeKind: 'rejected',
        errorCode: 'StaleState',
      };
      publishHunkFeedbackForSession(bound, staleFeedback);
      void triggerHunkRefresh('stale', bound).then((refreshRes) => {
        if (refreshRes.staleSession || !isSameHunkSession(bound.sessionKey, bound.repoId)) {
          return;
        }
        if (!refreshRes.ok) {
          setLocalRecoveryBlock(
            bound.sessionKey,
            '自动刷新最新差异失败，请手动刷新核对后再继续写操作。',
          );
        }
        publishHunkFeedbackForSession(
          bound,
          finalizeHunkFeedbackAfterRefresh(staleFeedback, refreshRes),
        );
      });
      return;
    }

    const context = toHunkActionContextFromBound(bound);
    const precheck = buildValidatedApplyHunkRequest({
      context,
      target: hunkTarget,
      action,
    });

    if (!precheck.ok) {
      const isStale = precheck.reason === 'stale_selection';
      clearPendingHunkDiscardState();
      if (isStale) {
        markHunkIdentityInvalidated(bound);
      }
      const precheckFeedback: HunkActionFeedback = {
        level: precheck.reason === 'ignore_whitespace' ? 'warning' : 'error',
        title:
          precheck.reason === 'ignore_whitespace'
            ? '忽略空白模式下禁止局部写入'
            : isStale
              ? 'Diff 选区已失效'
              : '无法执行 Hunk 局部写入',
        message: precheck.message,
        staleInvalidated: isStale,
        needsRecovery: false,
        outcomeKind: 'rejected',
        errorCode: isStale ? 'StaleState' : 'InvalidInput',
      };
      publishHunkFeedbackForSession(bound, precheckFeedback);
      if (isStale) {
        void triggerHunkRefresh('stale', bound).then((refreshRes) => {
          if (refreshRes.staleSession || !isSameHunkSession(bound.sessionKey, bound.repoId)) {
            return;
          }
          if (!refreshRes.ok) {
            setLocalRecoveryBlock(
              bound.sessionKey,
              '自动刷新最新差异失败，请手动刷新核对后再继续写操作。',
            );
          }
          publishHunkFeedbackForSession(
            bound,
            finalizeHunkFeedbackAfterRefresh(precheckFeedback, refreshRes),
          );
        });
      }
      return;
    }

    if (action === 'Discard') {
      hunkDiscardConfirmTokenSeq += 1;
      const confirmToken = `hunk-discard-${hunkDiscardConfirmTokenSeq}`;
      const frozenPending: PendingHunkDiscard = Object.freeze({
        confirmToken,
        diffIdentity: bound.diffIdentity,
        bound,
        target: Object.freeze({ ...hunkTarget }),
        context: Object.freeze({ ...context }),
      });
      activeHunkDiscardConfirmToken = confirmToken;
      pendingHunkDiscard = frozenPending;
      notifyHunkModalOpenChange(true);
      return;
    }

    void executeHunkWrite(bound, hunkTarget, action);
  }

  // 为当前展示的 Diff 就地冻结专属 Hunk 回调（切文件/切仓/换指纹/换代次/换加载批次立即作废旧闭包，R2-P1-01 / R3-P1-03）
  const boundRequestHunkAction = $derived.by<
    ((target: HunkHeaderTarget, action: HunkAction) => void) | undefined
  >(() => {
    const bound = currentBoundHunkIdentity;
    if (!hunkActionsEnabled || bound === null) {
      return undefined;
    }
    const capturedKey = buildBoundHunkIdentityKey(bound);
    return (hunkTarget: HunkHeaderTarget, action: HunkAction) => {
      if (!viewerAlive) {
        return;
      }
      if (liveBoundHunkIdentityKey !== '' && liveBoundHunkIdentityKey !== capturedKey) {
        return;
      }
      handleBoundHunkActionRequest(bound, hunkTarget, action);
    };
  });

  function handleCancelHunkDiscard(expectedToken?: string): void {
    if (
      !viewerAlive ||
      currentSessionInFlightHunk !== null ||
      (expectedToken !== undefined &&
        activeHunkDiscardConfirmToken !== expectedToken)
    ) {
      return;
    }
    clearPendingHunkDiscardState();
  }

  function handleConfirmHunkDiscard(
    expectedToken: string,
    expectedPending: PendingHunkDiscard,
  ): void {
    // 第一关（非响应式）：旧确认监听器在关闭/取消/切目标/重开/卸载后必须静默拒绝且绝不发出任何写请求（R3-P1-01）
    if (
      !viewerAlive ||
      activeHunkDiscardConfirmToken === null ||
      expectedToken.length === 0 ||
      activeHunkDiscardConfirmToken !== expectedToken
    ) {
      return;
    }
    const pending = pendingHunkDiscard;
    if (
      pending === null ||
      pending.confirmToken !== expectedToken ||
      pending.diffIdentity !== expectedPending.diffIdentity ||
      !isBoundHunkIdentityMatching(
        expectedPending.bound,
        pending.bound,
        expectedPending.target,
      ) ||
      hunkActionsBusy ||
      currentSessionInFlightHunk !== null ||
      effectiveRecoveryBlocked ||
      isCurrentHunkIdentityInvalidated ||
      isHunkIdentityInvalidated(expectedPending.bound)
    ) {
      return;
    }
    // 最终确认入口再次校验当前能力、忽略空白、文件能力与完整绑定身份（P1-W2B-03 / P1-W2B-08 / R3-P1-01）
    if (
      !hunkActionsEnabled ||
      !hunkCapability.allowedActions.includes('Discard')
    ) {
      clearPendingHunkDiscardState();
      return;
    }
    if (
      effectiveDiffIgnoreWhitespace ||
      !isBoundHunkIdentityMatching(
        expectedPending.bound,
        currentBoundHunkIdentity,
        expectedPending.target,
      )
    ) {
      clearPendingHunkDiscardState();
      const expiredFeedback: HunkActionFeedback = {
        level: 'warning',
        title: effectiveDiffIgnoreWhitespace
          ? '忽略空白模式下禁止局部写入'
          : 'Diff 选区已过期（已取消写入）',
        message: effectiveDiffIgnoreWhitespace
          ? IGNORE_WHITESPACE_HUNK_BLOCK_MESSAGE
          : '待确认的 Hunk 选区已过期，已作废旧选区，需要刷新最新差异后重试。',
        staleInvalidated: !effectiveDiffIgnoreWhitespace,
        needsRecovery: false,
        outcomeKind: 'rejected',
        errorCode: effectiveDiffIgnoreWhitespace ? 'InvalidInput' : 'StaleState',
      };
      publishHunkFeedbackForSession(expectedPending.bound, expiredFeedback);
      if (!effectiveDiffIgnoreWhitespace) {
        void triggerHunkRefresh('stale', expectedPending.bound).then((refreshRes) => {
          if (
            refreshRes.staleSession ||
            !isSameHunkSession(
              expectedPending.bound.sessionKey,
              expectedPending.bound.repoId,
            )
          ) {
            return;
          }
          if (!refreshRes.ok) {
            setLocalRecoveryBlock(
              expectedPending.bound.sessionKey,
              '自动刷新最新差异失败，请手动刷新核对后再继续写操作。',
            );
          }
          publishHunkFeedbackForSession(
            expectedPending.bound,
            finalizeHunkFeedbackAfterRefresh(expiredFeedback, refreshRes),
          );
        });
      }
      return;
    }
    // 消费当次不可变令牌，防止在途重放
    activeHunkDiscardConfirmToken = null;
    void executeHunkWrite(
      expectedPending.bound,
      expectedPending.target,
      'Discard',
    );
  }

  const handleChunkExpand = async (slice: DiffChunkSlice): Promise<void> => {
    if (onExpandChunk) {
      await onExpandChunk(slice);
      return;
    }
    if (activeController !== null) {
      await activeController.expandChunk(slice);
    }
  };

  const splitSlotContext = $derived.by<DiffViewerSplitSlotContext | null>(() => {
    if (activeDiff === null) {
      return null;
    }
    return {
      diff: activeDiff,
      highlightedLines: controllerState?.highlightedLines ?? new Map(),
      expandedChunks: controllerState?.expandedChunks ?? new Map(),
      expandingChunkKeys: controllerState?.expandingChunkKeys ?? new Set(),
      chunkErrors: controllerState?.chunkErrors ?? new Map(),
      onExpandChunk: handleChunkExpand,
      ignoreWhitespace: activeIgnoreWhitespace,
      highlightLanguage: controllerState?.highlightLanguage ?? '',
      highlightPending: controllerState?.highlightPending ?? false,
      scrollAnchor: activeScrollAnchor,
      onScrollAnchorChange: handleScrollAnchorChange,
      viewportHeight,
      rowHeight,
      overscan,
      initialScrollTop,
      basisAvailability,
      onSwitchBasis: isBasisSwitchable ? selectBasis : undefined,
      hunkActionsEnabled,
      hunkActionBusy: effectiveHunkActionBusy,
      pendingHunkKey,
      hunkAllowedActions: hunkCapability.allowedActions,
      hunkUntrackedDiscardHint: hunkCapability.untrackedDiscardHint,
      hunkDisabledReason: effectiveHunkDisabledReason,
      hunkIdentityKey: currentBoundHunkIdentityKey,
      onRequestHunkAction: boundRequestHunkAction,
    };
  });

  function selectBasis(nextBasis: DiffBasis): void {
    if (activeBasis === nextBasis) {
      return;
    }
    onBasisChange?.(nextBasis);
    // 严格受控模式下仅触发外部回调，避免擅自修改 controller 导致显示与请求分裂
    if (isBasisControlled) {
      return;
    }
    if (activeController !== null) {
      void activeController.setBasis(nextBasis);
    } else {
      localBasisOverride = nextBasis;
    }
  }

  function toggleIgnoreWhitespace(): void {
    const nextValue = !activeIgnoreWhitespace;
    onIgnoreWhitespaceChange?.(nextValue);
    if (isIgnoreWhitespaceControlled) {
      return;
    }
    if (activeController !== null) {
      void activeController.setIgnoreWhitespace(nextValue);
    } else {
      localIgnoreWhitespaceOverride = nextValue;
    }
  }

  function selectViewMode(nextMode: DiffViewMode): void {
    if (activeViewMode === nextMode) {
      return;
    }
    onViewModeChange?.(nextMode);
    if (isViewModeControlled) {
      return;
    }
    if (activeController !== null) {
      activeController.setViewMode(nextMode);
    } else {
      localViewModeOverride = nextMode;
    }
  }

  function retryLoad(): void {
    if (activeController !== null) {
      void activeController.loadDiff();
    }
  }
</script>

<section
  class="diff-viewer-root"
  data-focus-scope="diff_viewer"
  data-testid="diff-viewer-root"
  data-basis={activeBasis}
  data-view-mode={activeViewMode}
  data-ignore-whitespace={activeIgnoreWhitespace ? 'true' : 'false'}
  data-diff-kind={activeDiff?.kind ?? 'none'}
  aria-label="文件 Diff 检视器"
  inert={pendingHunkDiscard !== null ? true : undefined}
  aria-hidden={pendingHunkDiscard !== null ? 'true' : undefined}
>
  <DiffViewerToolbar
    {headerMeta}
    {activeDiff}
    highlightLanguage={controllerState?.highlightLanguage ?? ''}
    {fallbackPathTitle}
    {activeBasis}
    {isBasisSwitchable}
    {basisAvailability}
    {activeViewMode}
    {activeIgnoreWhitespace}
    onSelectBasis={selectBasis}
    onSelectViewMode={selectViewMode}
    onToggleIgnoreWhitespace={toggleIgnoreWhitespace}
  />

  {#if hunkUnsupportedNotice !== null}
    <div
      class="hunk-feedback-bar hunk-feedback-warning"
      role="note"
      data-testid="diff-hunk-unsupported-notice"
    >
      <div class="hunk-feedback-copy">
        <span>{hunkUnsupportedNotice}</span>
      </div>
    </div>
  {/if}

  {#if hunkFeedback !== null}
    <div
      class={[
        'hunk-feedback-bar',
        hunkFeedback.level === 'success' && 'hunk-feedback-success',
        hunkFeedback.level === 'warning' && 'hunk-feedback-warning',
        hunkFeedback.level === 'error' && 'hunk-feedback-error',
      ]}
      role={hunkFeedback.level === 'error' ? 'alert' : 'status'}
      aria-live={hunkFeedback.level === 'error' ? 'assertive' : 'polite'}
      data-testid="diff-hunk-feedback"
      data-feedback-level={hunkFeedback.level}
      data-stale-invalidated={hunkFeedback.staleInvalidated ? 'true' : 'false'}
      data-needs-recovery={hunkFeedback.needsRecovery ? 'true' : 'false'}
      data-outcome-kind={hunkFeedback.outcomeKind ?? undefined}
      data-error-code={hunkFeedback.errorCode ?? undefined}
    >
      <div class="hunk-feedback-copy">
        <strong class="hunk-feedback-title">{hunkFeedback.title}：</strong>
        <span>{hunkFeedback.message}</span>
      </div>
      <button
        type="button"
        class="hunk-feedback-dismiss"
        data-testid="diff-hunk-feedback-dismiss"
        aria-label="关闭区块操作提示"
        onclick={() => {
          hunkFeedback = null;
        }}
      >
        关闭
      </button>
    </div>
  {/if}

  <DiffViewerBody
    {isLoading}
    {activeBasis}
    {isBasisSwitchable}
    {basisAvailability}
    {activeError}
    hasController={activeController !== null}
    {activeDiff}
    {activeViewMode}
    {activeIgnoreWhitespace}
    {controllerState}
    {splitSlotContext}
    {resolvePreview}
    {coordinatedImageReleasePreview}
    {previewSources}
    {imageSlot}
    {metadataSlot}
    {binarySlot}
    {splitSlot}
    {viewportHeight}
    {rowHeight}
    {overscan}
    {initialScrollTop}
    scrollAnchor={activeScrollAnchor}
    onScrollAnchorChange={handleScrollAnchorChange}
    onRetryLoad={retryLoad}
    onSelectBasis={selectBasis}
    onSelectViewMode={selectViewMode}
    onExpandChunk={handleChunkExpand}
    {hunkActionsEnabled}
    hunkActionBusy={effectiveHunkActionBusy}
    {pendingHunkKey}
    hunkAllowedActions={hunkCapability.allowedActions}
    hunkUntrackedDiscardHint={hunkCapability.untrackedDiscardHint}
    hunkDisabledReason={effectiveHunkDisabledReason}
    hunkIdentityKey={currentBoundHunkIdentityKey}
    onRequestHunkAction={boundRequestHunkAction}
  />
</section>

{#if pendingHunkDiscard !== null}
  {#key pendingHunkDiscard.confirmToken}
    <HunkDiscardDialog
      pending={pendingHunkDiscard}
      submitting={currentSessionInFlightHunk !== null}
      onCancel={handleCancelHunkDiscard}
      onConfirm={handleConfirmHunkDiscard}
    />
  {/key}
{/if}

<style>
  .diff-viewer-root {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    min-width: 0;
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    user-select: none;
    -webkit-user-select: none;
  }

  .hunk-feedback-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .hunk-feedback-success {
    background: var(--branch-notice-success-bg);
    border-bottom-color: var(--branch-notice-success-border);
    color: var(--branch-notice-success-text);
  }

  .hunk-feedback-warning {
    background: var(--branch-notice-warning-bg);
    border-bottom-color: var(--branch-notice-warning-border);
    color: var(--branch-notice-warning-text);
  }

  .hunk-feedback-error {
    background: var(--branch-notice-error-bg);
    border-bottom-color: var(--branch-notice-error-border);
    color: var(--branch-notice-error-text);
  }

  .hunk-feedback-copy {
    flex: 1;
    min-width: 0;
    word-break: break-word;
  }

  .hunk-feedback-title {
    font-weight: 600;
  }

  .hunk-feedback-dismiss {
    padding: var(--space-half) var(--space-1-5);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    flex-shrink: 0;
  }

  .hunk-feedback-dismiss:hover {
    background: var(--bg-surface-hover);
  }

  .hunk-feedback-dismiss:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }
</style>
