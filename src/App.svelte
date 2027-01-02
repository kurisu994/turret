<script module lang="ts">
  // 主应用壳公共纯函数与控制器按领域拆分至 src/app/*.ts；此处保留全部既有具名导出兼容层
  export type { AppProps } from './app/app-props';
  export { resolveCurrentWindowLabel } from './app/app-props';
  export type {
    AppAiBootstrapOutcome,
    AppAiConfigController,
    AppAiConfigControllerOptions,
    AppAiConfigState,
  } from './app/ai-config';
  export {
    computeAiSyncFingerprint,
    createAppAiConfigController,
    syncLocalAiConfigVersionFloor,
  } from './app/ai-config';
  export type { AiActivityCoordinator, AiActivityCoordinatorOptions } from './app/ai-activity-coordinator';
  export { createAiActivityCoordinator } from './app/ai-activity-coordinator';
  export { resolveFileAndDiffBasisAfterSnapshot, resolveSelectedFileTogglePaths } from './app/file-selection';
  export type {
    VerticalDragCancelReason,
    VerticalDragScope,
    VerticalDragSessionMeta,
    VerticalPointerEventLike,
    VerticalSplitterDragController,
    VerticalSplitterDragControllerOptions,
    VerticalWindowTargetLike,
  } from './app/vertical-splitter';
  export { createVerticalSplitterDragController } from './app/vertical-splitter';
  export { createProductionImagePreviewResolver } from './app/image-preview';
  export { bootstrapWindowRepositoryOnStartup } from './app/repo-bootstrap';
  export type {
    NativeWindowCloseController,
    NativeWindowCloseControllerOptions,
    NativeWindowCloseOutcome,
    NativeWindowCloseOutcomeKind,
  } from './app/window-close';
  export { createNativeWindowCloseController } from './app/window-close';
  export type {
    RepoConflictErrorKind,
    SyncActivityState,
    SyncBusinessOutcomeKind,
    SyncOutcomeResolution,
    SyncOperationKind,
  } from './app/sync-outcome';
  export {
    classifyRepoConflictError,
    classifySyncOperationOutcome,
    createIdleSyncActivityState,
    isBranchConflictError,
    isDirtyWorktreeOverwriteError,
    isLocalChangesOverwrittenConflict,
    isProtectiveRejectionError,
    isSnapshotInConflictOrOperation,
    isSnapshotWithUnresolvedConflicts,
    isSyncAuthWaitingPhaseName,
  } from './app/sync-outcome';
  export { generateUniqueOperationId } from './app/operation-id';
  export type { BranchWritePartialOutcome } from './app/branch-input';
  export {
    isBranchTargetOidChangedError,
    normalizeOptionalCommitOid,
    parseBranchWritePartialOutcome,
    validatePlainBranchNameInput,
  } from './app/branch-input';
  export type { RepoUpstreamStatus } from './app/ref-tree';
  export {
    computeRefsFingerprint,
    deriveRepoHasUpstream,
    deriveRepoUpstreamStatus,
    isEmptyPlaceholderRefTree,
    isRefTreeConsistentWithSnapshot,
    resolveFullRefNameForEntry,
    shouldAcceptTransactionalRefs,
  } from './app/ref-tree';
  export { isAmendMessageOnlyReady, isRepoCommitReady } from './app/commit-readiness';
  export type { ExternalOpenWindowRegistry } from './app/window-registry';
  export {
    applyWindowFocusToExternalRegistry,
    pruneExternalRegistryWithBookmarks,
    removeRepoFromExternalWindowRegistry,
    removeWindowFromExternalWindowRegistry,
  } from './app/window-registry';
</script>

<script lang="ts">
  // Turret 生产主应用壳：仅留窗口生命周期、顶层三栏视图组装与必要接线；状态、派生、操作管线与子视图已拆至 src/app/*
  import { onDestroy, onMount, untrack } from 'svelte';
  import { actionsStore, registerProductionShellActions } from '$stores/actions.svelte';
  import { draftStore } from '$stores/draft.svelte';
  import { layoutStore } from '$stores/layout.svelte';
  import { repoStore } from '$stores/repo.svelte';
  import { deriveDefaultBookmarkName } from './components/bookmarks/Bookmarks.svelte';
  import Sidebar from './components/sidebar/Sidebar.svelte';
  import Toolbar, {
    invokeRefreshRepoSnapshot,
    sanitizeToolbarError,
  } from './components/toolbar/Toolbar.svelte';
  import Activity, {
    createActivityController,
    invokeCancelBackendOperation,
    redactActivityText,
  } from './components/toolbar/Activity.svelte';
  import WorkingCopySplit from './components/working-copy/WorkingCopySplit.svelte';
  import StatusBanner from './components/working-copy/StatusBanner.svelte';
  import AiControls from './components/working-copy/AiControls.svelte';
  import Composer from './components/working-copy/Composer.svelte';
  import FileList, {
    getStageablePaths,
    getUnstageablePaths,
    isStagedStatus,
    isUnstagedStatus,
  } from './components/working-copy/FileList.svelte';
  import DiffViewer from './components/diff-viewer/DiffViewer.svelte';
  import ImageDiff, { defaultReleaseImagePreview } from './components/diff-viewer/ImageDiff.svelte';
  import MetadataDiff from './components/diff-viewer/MetadataDiff.svelte';
  import BookmarksViewPane from './app/BookmarksViewPane.svelte';
  import BootstrapOverviewCard from './app/BootstrapOverviewCard.svelte';
  import HistoryWorkspacePane from './app/HistoryWorkspacePane.svelte';
  import ShellOverlays from './app/ShellOverlays.svelte';
  import ShellStatusBar from './app/ShellStatusBar.svelte';
  import ShellViewBar from './app/ShellViewBar.svelte';
  import StashWorkspacePane from './app/StashWorkspacePane.svelte';
  import type { AppProps } from './app/app-props';
  import { createProductionImagePreviewResolver } from './app/image-preview';
  import {
    buildShellActionEffects,
    buildShellActionState,
  } from './app/shell-action-registration';
  import {
    mountShellRuntimeServices,
    runAiConfigSyncEffect,
    runRepoSwitchCleanupEffect,
  } from './app/shell-runtime-effects';
  import { syncDocumentThemeDataset } from './app/shell-view-navigation';
  import { createShellRuntimeWiring } from './app/shell-runtime-wiring';

  let { resolvePreview, releasePreview, windowBridge, windowLabel }: AppProps = $props();

  /** Tower 侧边栏严格五分区标识常量 */
  const TOWER_SIDEBAR_SECTIONS = [
    'WORKSPACE',
    'BRANCHES',
    'REMOTES',
    'TAGS',
    'SUBMODULES',
  ] as const;

  /** 后端仓库快照版本广播事件名（与 Rust REPO_SNAPSHOT_UPDATED_EVENT 对齐） */
  const REPO_SNAPSHOT_UPDATED_EVENT = 'turret:repo-snapshot-updated';

  /** Working Copy 提交面板最小可读逻辑高度（保证默认、冲突横幅与分离头横幅下标题与提交按钮始终清晰可见） */
  const WORKING_COPY_MIN_COMPOSER_HEIGHT = 216;

  const activityController = createActivityController();
  const defaultProductionPreviewResolver = createProductionImagePreviewResolver();

  const shell = createShellRuntimeWiring({
    getWindowLabelProp: () => windowLabel,
    getWindowBridgeProp: () => windowBridge,
    getResolvePreviewProp: () => resolvePreview,
    getReleasePreviewProp: () => releasePreview,
    defaultResolvePreview: defaultProductionPreviewResolver,
    defaultReleasePreview: defaultReleaseImagePreview,
    activityController,
    invokeRefreshRepoSnapshot,
    sanitizeToolbarError,
    invokeCancelBackendOperation,
    redactActivityText,
    deriveDefaultBookmarkName,
    getStageablePaths,
    getUnstageablePaths,
    isStagedStatus,
    isUnstagedStatus,
  });
  const { ui, shellDerived, nativeLayout, repoPipeline, viewNav, branchOps, interactions, slotBindings } = shell;

  // W3B-R2-P1-01：仅对不包含当前活动弹窗的背景容器施加 inert / aria-hidden，防止嵌套弹窗本身被祖先 inert 锁死
  const toolbarSlotInert = $derived<boolean>(
    shellDerived.isModalOpen && !ui.branchCreateDialogOpen,
  );
  const workspaceColumnsInert = $derived<boolean>(
    shellDerived.isModalOpen &&
      !ui.stashDropDialogOpen &&
      !ui.fileDiscardDialogOpen &&
      !ui.hunkDiscardDialogOpen,
  );
  const workingCopyCenterInert = $derived<boolean>(
    shellDerived.isModalOpen && !ui.fileDiscardDialogOpen,
  );
  const workingCopyRightInert = $derived<boolean>(
    shellDerived.isModalOpen && !ui.hunkDiscardDialogOpen,
  );

  // 订阅 ActivityController 状态变更以驱动工具栏活动徽章与抽屉同步
  $effect(() => {
    const unsubscribe = activityController.subscribe(() => {
      untrack(() => { ui.activityStateTick += 1; });
    });
    return () => { unsubscribe(); };
  });

  // 同步当前活跃仓库 ID、选择代次与权威快照至 ActivityController，保证按仓隔离切仓、收敛待解决冲突并阻断旧代次同步取消（P2-01 / r2d）
  $effect(() => {
    const activeRepoId = repoStore.activeRepoId;
    const activeSelectionGeneration = repoStore.selectionGeneration;
    const snap = repoStore.snapshot;
    untrack(() => {
      activityController.setActiveRepo?.(activeRepoId, activeSelectionGeneration);
      if (snap !== null) {
        activityController.syncRepoSnapshot?.(snap, {
          setActive: snap.repoId === activeRepoId,
          selectionGeneration: activeSelectionGeneration,
        });
      }
    });
  });

  // 同步 AI 生成真实终态与底层取消确认状态到对应 Activity 任务（10E P0-06 / 10I P0-09）
  $effect(() => {
    void draftStore.streamPhase;
    void draftStore.lastTerminalRecord;
    void draftStore.cancelLifecycleVersion;
    void draftStore.lastCancelRecord;
    if (shell.aiActivityCoordinator.getTrackedCount() === 0) {
      return;
    }
    untrack(() => { shell.aiActivityCoordinator.reconcile(); });
  });

  // 监测 AI 非敏感配置变更并驱动后端单调同步或恢复阻断清空
  $effect(() => { runAiConfigSyncEffect(ui, shellDerived, shell.aiConfigController); });

  // 将当前仓库、视图、Amend、分支与同步能力实时同步至原生菜单
  $effect(() => { shell.nativeMenuSync.syncNow(); });

  // 切仓或仓库选择代次变化时同步按仓忙碌态、取消垂直分隔线拖动、清理旧仓分支与 Wave 4B 远端/标签弹窗及缓存
  $effect(() => {
    runRepoSwitchCleanupEffect(
      ui,
      shell.repoOperationState,
      () => {
        nativeLayout.verticalDragController.cancel('repo_switch');
      },
      repoPipeline.clearRemotesTagsIfRepoMismatch,
    );
  });

  // 侧边栏折叠或切入 Bookmarks 视图时取消进行中的垂直分隔线拖动
  $effect(() => {
    const visible = ui.sidebarVisible;
    const view = ui.activeView;
    void visible;
    if (view === 'bookmarks' || !visible) {
      untrack(() => { nativeLayout.verticalDragController.cancel('dispose'); });
    }
  });

  // 响应式同步主题模式至文档根节点 dataset.theme，确保挂载与模式变化始终与 UI 一致
  $effect(() => {
    syncDocumentThemeDataset(ui.themeMode);
  });

  $effect(() => interactions.attachDomListeners());

  onDestroy(() => { shell.dispose(); });

  onMount(() =>
    mountShellRuntimeServices({
      ui,
      derived: shellDerived,
      nativeLayout,
      repoPipeline,
      interactions,
      aiConfigController: shell.aiConfigController,
      snapshotUpdatedEvent: REPO_SNAPSHOT_UPDATED_EVENT,
      registerPrimaryActions: (shellActionDeps) =>
        registerProductionShellActions(
          actionsStore,
          buildShellActionState(shellActionDeps),
          buildShellActionEffects(shellActionDeps),
        ),
    }),
  );
</script>

<div
  class="turret-shell"
  style={shellDerived.shellLayoutStyle}
  data-active-view={ui.activeView}
  data-amend-active={draftStore.amend ? 'true' : 'false'}
  data-diff-view-mode={ui.diffViewMode}
  data-sidebar-visible={ui.sidebarVisible ? 'true' : 'false'}
  data-window-label={shellDerived.currentWindowLabel}
  data-layout-stale-conflict={layoutStore.isWritePaused ? 'true' : 'false'}
  data-ai-config-latest-version={ui.aiConfigState.latestConfigVersion}
  data-ai-config-confirmed-version={ui.aiConfigState.confirmedConfigVersion}
  data-ai-config-confirmed={shellDerived.aiConfigConfirmed ? 'true' : 'false'}
  data-ai-recovery-blocked={shellDerived.aiRecoveryBlocked ? 'true' : 'false'}
>
  <!-- 单条主工具栏：统一承载仓库与当前分支摘要、主视图切换、仓库/分支/同步动作组与活动入口（仅当不包含当前活动弹窗时施加 inert，W3B-R2-P1-01） -->
  <div
    class="turret-toolbar-slot"
    data-testid="toolbar-slot"
    inert={toolbarSlotInert ? true : undefined}
    aria-hidden={toolbarSlotInert ? 'true' : undefined}
  >
    <Toolbar {...slotBindings.toolbarProps}>
      {#snippet viewNavigation()}
        <ShellViewBar
          embedded={true}
          activeView={ui.activeView}
          hasRepo={repoStore.hasRepo}
          amendActive={draftStore.amend}
          activeHistoryRefLabel={shellDerived.activeHistoryRefLabel}
          onSwitchWorkingCopy={viewNav.switchToWorkingCopyView}
          onSwitchHistory={() => viewNav.switchToHistoryView()}
          onSwitchBookmarks={viewNav.switchToBookmarksView}
        />
      {/snippet}
    </Toolbar>
  </div>

  <!-- 浮层、对话框、通知条与设置抽屉群组 -->
  <ShellOverlays
    {ui}
    {shellDerived}
    aiConfigController={shell.aiConfigController}
    {repoPipeline}
    {branchOps}
    syncOps={shell.syncOps}
    remoteOps={shell.remoteOps}
    tagOps={shell.tagOps}
    {invokeCancelBackendOperation}
    {viewNav}
    bookmarkClone={interactions.bookmarkClone}
  />

  <!-- Tower 经典三栏主体区（仅当不包含当前嵌套活动弹窗时整体施加 inert，否则仅隔离不含当前弹窗的兄弟栏，W3B-R2-P1-01） -->
  <div
    class="workspace-columns"
    data-testid="workspace-columns"
    data-sidebar-visible={ui.sidebarVisible ? 'true' : 'false'}
    inert={workspaceColumnsInert ? true : undefined}
    aria-hidden={workspaceColumnsInert ? 'true' : undefined}
    {@attach (node) => { ui.workspaceColumnsEl = node; return () => { ui.workspaceColumnsEl = null; }; }}
  >
    {#if ui.sidebarVisible && (repoStore.hasRepo || ui.activeView !== 'bookmarks')}
      <!-- 左栏：严格按 Tower 五分区顺序组织（WORKSPACE / BRANCHES / REMOTES / TAGS / SUBMODULES） -->
      <div
        class="sidebar-column"
        data-testid="sidebar-slot"
        data-focus-scope="sidebar"
        data-sidebar-sections={TOWER_SIDEBAR_SECTIONS.join(',')}
        inert={shellDerived.isModalOpen ? true : undefined}
        aria-hidden={shellDerived.isModalOpen ? 'true' : undefined}
      >
        <Sidebar {...slotBindings.sidebarProps} />
      </div>

      {#if ui.activeView !== 'bookmarks'}
        <div
          class={[
            'splitter-vertical',
            ui.activeVerticalSplitter === 'left-center' && 'splitter-vertical-active',
          ]}
          data-testid="splitter-left-center"
          role="separator"
          aria-orientation="vertical"
          aria-label="左侧栏与中栏分隔线"
          aria-valuenow={shellDerived.leftCenterAria.valueNow}
          aria-valuemin={shellDerived.leftCenterAria.valueMin}
          aria-valuemax={shellDerived.leftCenterAria.valueMax}
          tabindex="0"
          inert={shellDerived.isModalOpen ? true : undefined}
          aria-hidden={shellDerived.isModalOpen ? 'true' : undefined}
          onpointerdown={(event) => nativeLayout.handleVerticalSplitterPointerDown('left-center', event)}
          onkeydown={(event) => nativeLayout.handleVerticalSplitterKeyDown('left-center', event)}
          ondblclick={nativeLayout.handleVerticalSplitterDoubleClick}
        ></div>
      {/if}
    {/if}

    {#if ui.activeView === 'bookmarks'}
      <BookmarksViewPane {ui} {shellDerived} bookmarkClone={interactions.bookmarkClone} />
    {:else if ui.activeView === 'history'}
      <HistoryWorkspacePane
        {ui}
        {shellDerived}
        focus={shell.appFocusStore}
        {nativeLayout}
        {viewNav}
        {branchOps}
        onViewModeChange={slotBindings.handleDiffViewModeChange}
        onIgnoreWhitespaceChange={slotBindings.handleIgnoreWhitespaceChange}
      />
    {:else if ui.activeView === 'stashes'}
      <StashWorkspacePane
        {ui}
        {shellDerived}
        focus={shell.appFocusStore}
        {nativeLayout}
        {viewNav}
        stashOps={repoPipeline.stashOps}
        onOpenSaveDialog={() => {
          if (!shellDerived.isWorkingCopyWriteBlocked) {
            ui.openStashSaveDialog();
          }
        }}
      />
    {:else}
      <!-- 中栏：Working Copy 垂直分栏（默认视图） -->
      <main
        class="center-column"
        data-testid="center-slot"
        data-focus-scope="working_copy"
        inert={workingCopyCenterInert ? true : undefined}
        aria-hidden={workingCopyCenterInert ? 'true' : undefined}
      >
        <div class="working-copy-split" data-testid="working-copy-split">
          <WorkingCopySplit
            ratio={shellDerived.activeLayout.workingCopyComposerRatio}
            minComposerHeight={WORKING_COPY_MIN_COMPOSER_HEIGHT}
            repoId={repoStore.activeRepoId}
            selectionGeneration={repoStore.selectionGeneration}
            onRatioChange={nativeLayout.handleWorkingCopyRatioChange}
            onCommitRatio={nativeLayout.handleWorkingCopyCommitRatio}
            onCancelDrag={nativeLayout.handleWorkingCopyCancelDrag}
          >
            {#snippet banner()}
              <section
                class="status-banner-slot"
                data-testid="status-banner-slot"
                aria-label="仓库状态横幅"
                inert={shellDerived.isModalOpen ? true : undefined}
                aria-hidden={shellDerived.isModalOpen ? 'true' : undefined}
              >
                {#if repoStore.snapshot || repoStore.lastError}
                  <StatusBanner {...slotBindings.statusBannerProps} />
                {:else}
                  <span class="muted-text status-banner-empty">工作区 — 打开本地仓库以查看变更状态。</span>
                {/if}
              </section>
            {/snippet}

            {#snippet composer()}
              <section
                class="composer-slot"
                data-testid="composer-slot"
                data-focus-scope="composer"
                aria-label="提交信息与 AI 生成面板"
                inert={shellDerived.isModalOpen ? true : undefined}
                aria-hidden={shellDerived.isModalOpen ? 'true' : undefined}
              >
                <div class="composer-ai-slot">
                  <AiControls {...slotBindings.aiControlsProps} />
                </div>
                <Composer {...slotBindings.composerProps} />
              </section>
            {/snippet}

            {#snippet splitterGrip()}
              <span class="splitter-grip" data-testid="splitter-working-copy" aria-hidden="true"></span>
            {/snippet}

            {#snippet files()}
              <section
                class="file-list-slot"
                data-testid="file-list-slot"
                data-focus-scope="file_list"
                aria-label="变更文件列表"
              >
                <FileList {...slotBindings.fileListProps} />
              </section>
            {/snippet}
          </WorkingCopySplit>
        </div>
      </main>

      <!-- 中-右栏垂直可调分隔线 -->
      <div
        class={[
          'splitter-vertical',
          ui.activeVerticalSplitter === 'center-right' && 'splitter-vertical-active',
        ]}
        data-testid="splitter-center-right"
        role="separator"
        aria-orientation="vertical"
        aria-label="中栏与右栏分隔线"
        aria-valuenow={shellDerived.centerRightAria.valueNow}
        aria-valuemin={shellDerived.centerRightAria.valueMin}
        aria-valuemax={shellDerived.centerRightAria.valueMax}
        tabindex="0"
        inert={shellDerived.isModalOpen ? true : undefined}
        aria-hidden={shellDerived.isModalOpen ? 'true' : undefined}
        onpointerdown={(event) => nativeLayout.handleVerticalSplitterPointerDown('center-right', event)}
        onkeydown={(event) => nativeLayout.handleVerticalSplitterKeyDown('center-right', event)}
        ondblclick={nativeLayout.handleVerticalSplitterDoubleClick}
      ></div>

      <!-- 右栏：DiffViewer + ImageDiff / MetadataDiff 与空仓 Bootstrap 概览 -->
      <section
        class="right-column"
        data-testid="right-slot"
        data-focus-scope="diff_viewer"
        aria-label="Diff 与详情检视区"
        inert={workingCopyRightInert ? true : undefined}
        aria-hidden={workingCopyRightInert ? 'true' : undefined}
      >
        <div class="diff-viewer-slot" data-testid="diff-viewer-slot">
          <div class="diff-viewer-surface">
            <DiffViewer {...slotBindings.diffViewerProps}>
              {#snippet imageSlot(imageDiff)}
                <ImageDiff
                  diff={imageDiff}
                  resolvePreview={shellDerived.effectiveResolvePreview}
                  releasePreview={shellDerived.effectiveReleasePreview}
                />
              {/snippet}
              {#snippet metadataSlot(metadataDiff)}
                <MetadataDiff diff={metadataDiff} />
              {/snippet}
            </DiffViewer>
          </div>

          {#if !repoStore.hasRepo}
            <BootstrapOverviewCard
              bootstrap={repoStore.bootstrap}
              lastError={repoStore.lastError}
              isNonTauriFallback={repoStore.isNonTauriFallback}
            />
          {/if}
        </div>
      </section>
    {/if}
  </div>

  <!-- 非模态活动输出与取消抽屉 -->
  <section
    class="activity-slot"
    data-testid="activity-slot"
    aria-live="polite"
    inert={shellDerived.isModalOpen ? true : undefined}
    aria-hidden={shellDerived.isModalOpen ? 'true' : undefined}
  >
    <Activity
      controller={activityController}
      open={ui.activityOpen}
      activeRepoId={repoStore.activeRepoId}
      activeSelectionGeneration={repoStore.selectionGeneration}
      activeSnapshot={repoStore.snapshot}
      listenCommitHookEvents={true}
      disposeOnUnmount={false}
      onClose={() => { ui.activityOpen = false; }}
    />
  </section>

  <!-- 底部状态栏与明暗主题切换器 -->
  <footer
    class="turret-statusbar"
    data-testid="statusbar-slot"
    inert={shellDerived.isModalOpen ? true : undefined}
    aria-hidden={shellDerived.isModalOpen ? 'true' : undefined}
  >
    <ShellStatusBar
      {ui}
      {shellDerived}
      onSelectThemeMode={viewNav.setThemeMode}
      onOpenActivity={() => { ui.activityOpen = true; }}
      onCancelSync={slotBindings.toolbarProps.onCancelSync}
      onDismissError={slotBindings.onDismissStatusError}
    />
  </footer>
</div>

<style>
  .turret-shell {
    display: flex;
    flex-direction: column;
    height: 100%;
    width: 100%;
    background: var(--bg-app);
    color: var(--text-primary);
  }

  .turret-toolbar-slot {
    flex-shrink: 0;
  }

  .workspace-columns {
    display: flex;
    flex: 1;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
  }

  .sidebar-column {
    flex: var(--sidebar-ratio) 1 0%;
    min-width: var(--sidebar-min-width);
    background: var(--bg-sidebar);
    display: flex;
    flex-direction: column;
    overflow-y: auto;
  }

  .splitter-vertical {
    position: relative;
    width: var(--splitter-size);
    background: var(--splitter-color);
    flex-shrink: 0;
    cursor: col-resize;
    touch-action: none;
    z-index: 2;
  }

  .splitter-vertical::after {
    content: '';
    position: absolute;
    top: 0;
    bottom: 0;
    left: calc(var(--splitter-hit-area) * -0.5);
    right: calc(var(--splitter-hit-area) * -0.5);
  }

  .splitter-vertical:hover,
  .splitter-vertical:focus-visible,
  .splitter-vertical-active {
    background: var(--splitter-hover-color);
    outline: none;
  }

  .splitter-vertical:focus-visible {
    box-shadow: var(--focus-ring);
  }

  .splitter-grip {
    display: block;
    width: var(--splitter-grip-length);
    height: var(--splitter-grip-thickness);
    border-radius: var(--radius-pill);
    background: var(--border-strong);
  }

  .center-column {
    flex: var(--middle-ratio) 1 0%;
    min-width: var(--center-min-width);
    display: flex;
    flex-direction: column;
    background: var(--bg-panel);
    overflow: hidden;
  }

  .working-copy-split {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }

  .status-banner-slot {
    padding: 0;
    background: var(--bg-surface);
    font-size: var(--font-size-sm);
    flex-shrink: 0;
  }

  .status-banner-empty {
    display: block;
    padding: var(--space-1) var(--space-2);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .composer-slot {
    flex: 1 1 auto;
    height: 100%;
    min-height: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 0;
    background: var(--bg-panel);
    overflow-x: hidden;
    overflow-y: auto;
    overscroll-behavior: contain;
    box-sizing: border-box;
  }

  .composer-ai-slot {
    flex: 0 0 auto;
    max-height: var(--wc-ai-slot-max-height);
    overflow-x: hidden;
    overflow-y: auto;
    overscroll-behavior: contain;
    padding: var(--wc-composer-pad-y) var(--wc-composer-pad-x) 0;
    box-sizing: border-box;
  }

  .file-list-slot {
    flex: 1;
    height: 100%;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .right-column {
    flex: var(--right-ratio) 1 0%;
    min-width: var(--right-panel-min-width);
    background: var(--bg-panel);
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .diff-viewer-slot {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    gap: var(--space-2);
    padding: var(--space-2);
    overflow-y: auto;
  }

  .diff-viewer-surface {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
  }

  .muted-text {
    margin: 0;
    color: var(--text-muted);
    font-size: var(--font-size-sm);
  }

  .activity-slot {
    flex-shrink: 0;
  }

  .turret-statusbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    height: var(--statusbar-height);
    padding: 0 var(--space-3);
    background: var(--bg-toolbar);
    border-top: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    flex-shrink: 0;
  }
</style>
