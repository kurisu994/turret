<script lang="ts">
  // Stashes 主视图工作区装配（12B.4）：中栏 StashList + 垂直分隔线 + 右栏 StashDetails，
  // 通过 StashViewController 绑定 repoId 与 selectionGeneration，切仓/关仓或刷新序号变化自动重拉与防串仓。
  import { onDestroy, untrack } from 'svelte';
  import type { FocusStore } from '$stores/focus.svelte';
  import { repoStore } from '$stores/repo.svelte';
  import StashDetails from '../components/stash-view/StashDetails.svelte';
  import StashList from '../components/stash-view/StashList.svelte';
  import { createStashViewController } from '../components/stash-view/stash-controller';
  import type { StashViewState } from '../components/stash-view/stash-types';
  import type { NativeLayoutController } from './native-layout-controller';
  import type { ShellDerivedState } from './shell-derived.svelte';
  import type { ShellViewState } from './shell-view-state.svelte';
  import type { ShellNavigation } from './shell-workspace-interactions';
  import type { StashOperationsController } from './stash-operations';

  let {
    ui,
    shellDerived,
    focus,
    nativeLayout,
    viewNav,
    stashOps,
    onOpenSaveDialog,
  }: {
    ui: ShellViewState;
    shellDerived: ShellDerivedState;
    focus: FocusStore;
    nativeLayout: NativeLayoutController;
    viewNav: ShellNavigation;
    stashOps: StashOperationsController;
    onOpenSaveDialog: () => void;
  } = $props();

  const controller = createStashViewController();
  let viewState = $state<StashViewState>(controller.getState());
  const unsubscribe = controller.subscribe((next) => {
    viewState = next;
  });

  onDestroy(() => {
    unsubscribe();
    controller.dispose();
    // W3B-R1-P1-10：切换视图卸载 Stash 工作区时必须兜底复位全局 Drop 模态标记，防止写入口永久锁死
    ui.stashDropDialogOpen = false;
  });

  let lastRepoKey: string | null = null;
  let lastRefreshSeq: number | undefined = undefined;

  // 绑定当前活跃仓库与会话代次；切仓、关仓或 stashRefreshSeq 变化时自动刷新并作废过期请求
  $effect(() => {
    const activeRepoId = repoStore.activeRepoId;
    const activeGen = repoStore.selectionGeneration;
    const refreshSeq = ui.stashRefreshSeq;
    const repoKey = `${activeRepoId ?? ''}::${activeGen}`;

    untrack(() => {
      if (repoKey !== lastRepoKey) {
        lastRepoKey = repoKey;
        lastRefreshSeq = refreshSeq;
        void controller.setContext(activeRepoId, activeGen, { autoLoad: true });
      } else if (lastRefreshSeq !== refreshSeq) {
        lastRefreshSeq = refreshSeq;
        if (activeRepoId !== null) {
          void controller.refreshList();
        }
      }
    });
  });

  const selectedEntry = $derived(
    viewState.entries.find(
      (item) =>
        viewState.selectedStashOid !== null &&
        item.stashOid.toLowerCase() === viewState.selectedStashOid.toLowerCase(),
    ) ?? null,
  );
</script>

<main
  class="center-column"
  data-testid="center-slot"
  data-focus-scope="stash_list"
  aria-label="Stash 列表区"
  inert={shellDerived.isModalOpen ? true : undefined}
  aria-hidden={shellDerived.isModalOpen ? 'true' : undefined}
>
  <div class="stash-list-slot" data-testid="stash-list-slot">
    <StashList
      repoId={repoStore.activeRepoId}
      entries={viewState.entries}
      selectedStashOid={viewState.selectedStashOid}
      loading={viewState.loadingList}
      error={viewState.listError}
      isWriteBlocked={shellDerived.isWorkingCopyWriteBlocked}
      writeBlockedReason={shellDerived.activeRepoRecoveryReason}
      {focus}
      onSelectStash={(entry) => {
        void controller.selectStash(entry.stashOid);
      }}
      onRefresh={() => {
        void controller.refreshList();
      }}
      {onOpenSaveDialog}
    />
  </div>
</main>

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
  onpointerdown={(event) =>
    nativeLayout.handleVerticalSplitterPointerDown('center-right', event)
  }
  onkeydown={(event) =>
    nativeLayout.handleVerticalSplitterKeyDown('center-right', event)
  }
  ondblclick={nativeLayout.handleVerticalSplitterDoubleClick}
></div>

<section
  class="right-column"
  data-testid="right-slot"
  data-focus-scope="diff_viewer"
  aria-label="Stash 详情与差异预览区"
>
  <div class="stash-details-slot" data-testid="stash-details-slot">
    <StashDetails
      repoId={repoStore.activeRepoId}
      selectionGeneration={repoStore.selectionGeneration}
      {selectedEntry}
      detail={viewState.detail}
      loading={viewState.loadingDetail}
      error={viewState.detailError}
      selectedPreviewPath={viewState.selectedPreviewPath}
      selectedPreviewSource={viewState.selectedPreviewSource}
      isWriteBlocked={shellDerived.isWorkingCopyWriteBlocked}
      writeBlockedReason={shellDerived.activeRepoRecoveryReason}
      needsRecovery={shellDerived.activeRepoNeedsRecovery}
      recoveryReason={shellDerived.activeRepoRecoveryReason}
      externalBusy={shellDerived.isAnyOperationBusy}
      onSelectPreviewFile={(repoPath, source) => {
        void controller.selectPreviewFile(repoPath, source);
      }}
      onSwitchPreviewSource={(source) => {
        void controller.switchPreviewSource(source);
      }}
      onRetryDetail={() => {
        if (viewState.selectedStashOid !== null) {
          void controller.selectStash(viewState.selectedStashOid, {
            previewPath: viewState.selectedPreviewPath,
            previewSource: viewState.selectedPreviewSource,
          });
        }
      }}
      onApplyStash={(input) => stashOps.applyStash(input)}
      onPopStash={(input) => stashOps.popStash(input)}
      onDropStash={(input) => stashOps.dropStash(input)}
      onOpenWorkingCopy={viewNav.switchToWorkingCopyView}
      onDropDialogOpenChange={(open) => {
        ui.stashDropDialogOpen = open;
      }}
    />
  </div>
</section>

<style>
  .center-column {
    flex: var(--middle-ratio) 1 0%;
    min-width: var(--center-min-width);
    display: flex;
    flex-direction: column;
    background: var(--bg-panel);
    overflow: hidden;
  }

  .stash-list-slot {
    flex: 1;
    height: 100%;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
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

  .right-column {
    flex: var(--right-ratio) 1 0%;
    min-width: var(--right-panel-min-width);
    background: var(--bg-panel);
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .stash-details-slot {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }
</style>
