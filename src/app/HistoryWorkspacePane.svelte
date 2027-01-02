<script lang="ts">
  // 历史与提交详情视图装配：无外层包裹容器，直接向 .workspace-columns 输出中栏 CommitList、垂直分隔线与右栏 CommitDetails（含 ImageDiff/MetadataDiff 插槽）。
  import type { CommitSummaryEntry } from '$lib/ipc_m11';
  import type { FocusStore } from '$stores/focus.svelte';
  import { repoStore } from '$stores/repo.svelte';
  import CommitDetails from '../components/commit-list/CommitDetails.svelte';
  import CommitList from '../components/commit-list/CommitList.svelte';
  import { buildTagPresetFromCommit } from '../components/sidebar/tags-model';
  import type { DiffViewMode } from '../components/diff-viewer/DiffViewer.svelte';
  import ImageDiff from '../components/diff-viewer/ImageDiff.svelte';
  import MetadataDiff from '../components/diff-viewer/MetadataDiff.svelte';
  import type { ShellBranchOperations } from './branch-operations-bundle';
  import type { NativeLayoutController } from './native-layout-controller';
  import type { ShellDerivedState } from './shell-derived.svelte';
  import type { ShellViewState } from './shell-view-state.svelte';
  import type { ShellNavigation } from './shell-workspace-interactions';

  let {
    ui,
    shellDerived,
    focus,
    nativeLayout,
    viewNav,
    branchOps = undefined,
    onViewModeChange,
    onIgnoreWhitespaceChange,
  }: {
    ui: ShellViewState;
    shellDerived: ShellDerivedState;
    focus: FocusStore;
    nativeLayout: NativeLayoutController;
    viewNav: ShellNavigation;
    branchOps?: ShellBranchOperations;
    onViewModeChange: (nextMode: DiffViewMode) => void;
    onIgnoreWhitespaceChange: (nextIgnore: boolean) => void;
  } = $props();

  function handleCopyCommitSha(entry: CommitSummaryEntry, copied: boolean): void {
    ui.setShellNotice(
      copied
        ? {
            level: 'success',
            title: '已复制提交哈希',
            message: `已将提交完整哈希 ${entry.oid} 复制到剪贴板。`,
            nextStep: null,
          }
        : {
            level: 'error',
            title: '复制提交哈希失败',
            message: '无法写入系统剪贴板，请检查剪贴板权限后重试。',
            nextStep: null,
          },
    );
  }

  function handleCheckoutCommit(entry: CommitSummaryEntry): void {
    if (!branchOps || shellDerived.isWorkingCopyWriteBlocked) {
      return;
    }
    void branchOps.executeCheckoutRef(entry.oid, { rethrowError: false });
  }

  function handleNewBranchFromCommit(entry: CommitSummaryEntry): void {
    if (!branchOps || shellDerived.isWorkingCopyWriteBlocked) {
      return;
    }
    branchOps.openNewBranchDialog(entry.oid, {
      startPointKind: 'commit_oid',
    });
  }

  function handleNewTagFromCommit(entry: CommitSummaryEntry): void {
    if (shellDerived.isWorkingCopyWriteBlocked) {
      return;
    }
    ui.openTagDialog({
      mode: 'create',
      presetTarget: buildTagPresetFromCommit(entry),
    });
  }

  function handleRequestRevertCommit(entry: CommitSummaryEntry): void {
    if (shellDerived.isWorkingCopyWriteBlocked) {
      return;
    }
    ui.openRevertDialog(entry);
  }

  function handleRequestResetCommit(entry: CommitSummaryEntry): void {
    if (shellDerived.isWorkingCopyWriteBlocked) {
      return;
    }
    ui.openResetDialog(entry);
  }
</script>

<!-- 历史视图中栏：接入 CommitList 虚拟分页历史列表与 ref 筛选（使用 refreshSeq 定向刷新，保留有效提交选择，R1-P1-12 & R1-P1-15） -->
<main
  class="center-column"
  data-testid="center-slot"
  data-focus-scope="commit_list"
  aria-label="提交历史列表区"
>
  <div class="history-list-slot" data-testid="history-list-slot">
    <CommitList
      repoId={repoStore.activeRepoId}
      refName={ui.historyRefName}
      refs={shellDerived.activeRepoRefs}
      refreshSeq={ui.historyRefreshSeq}
      selectedOid={ui.selectedCommitOid}
      autoSelectFirst={true}
      autoLoad={true}
      {focus}
      onSelectCommit={viewNav.handleSelectHistoryCommit}
      onRefChange={viewNav.handleHistoryRefChange}
      headKind={repoStore.snapshot?.headKind}
      operationKind={repoStore.snapshot?.operationKind ?? 'None'}
      isWriteBlocked={shellDerived.isWorkingCopyWriteBlocked}
      writeBlockedReason={shellDerived.activeRepoRecoveryReason}
      needsRecovery={shellDerived.activeRepoNeedsRecovery}
      recoveryReason={shellDerived.activeRepoRecoveryReason}
      onCopyCommitSha={handleCopyCommitSha}
      onCheckoutCommit={branchOps ? handleCheckoutCommit : undefined}
      onNewBranchFromCommit={branchOps ? handleNewBranchFromCommit : undefined}
      onNewTagFromCommit={handleNewTagFromCommit}
      onRequestRevertCommit={handleRequestRevertCommit}
      onRequestResetCommit={handleRequestResetCommit}
    />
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
  onpointerdown={(event) =>
    nativeLayout.handleVerticalSplitterPointerDown('center-right', event)
  }
  onkeydown={(event) =>
    nativeLayout.handleVerticalSplitterKeyDown('center-right', event)
  }
  ondblclick={nativeLayout.handleVerticalSplitterDoubleClick}
></div>

<!-- 历史视图右栏：接入 CommitDetails 提交详情、多父切换与内置 DiffViewer -->
<section
  class="right-column"
  data-testid="right-slot"
  data-focus-scope="diff_viewer"
  aria-label="提交详情与 Diff 检视区"
>
  <div class="commit-details-slot" data-testid="commit-details-slot">
    <CommitDetails
      repoId={repoStore.activeRepoId}
      commitOid={ui.selectedCommitOid}
      stateVersion={repoStore.stateVersion}
      indexVersion={repoStore.indexVersion}
      refs={shellDerived.activeRepoRefs}
      viewMode={ui.diffViewMode}
      ignoreWhitespace={ui.ignoreWhitespace}
      theme={shellDerived.resolvedDiffTheme}
      resolvePreview={shellDerived.effectiveResolvePreview}
      releasePreview={shellDerived.effectiveReleasePreview}
      {focus}
      {onViewModeChange}
      {onIgnoreWhitespaceChange}
    >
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
    </CommitDetails>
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

  .history-list-slot {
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

  .commit-details-slot {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }
</style>
