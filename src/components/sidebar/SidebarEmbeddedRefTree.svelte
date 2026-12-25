<script lang="ts">
  // 侧边栏嵌入的 local/remote/tags 引用树槽：透传权威 HEAD 角色、分离头与右键方向上下文
  import type { HeadKind } from '$lib/ipc';
  import type { RefEntry, RefTreeSnapshot } from '$lib/ipc_m11';
  import type { SidebarSectionId } from '$stores/focus.svelte';
  import Branches from './Branches.svelte';
  import type {
    BranchContextActionEvent,
    BranchSelectionEvent,
  } from './branches-types';

  let {
    sectionId,
    refTree,
    headKind,
    headOid,
    headBranch,
    canCreateBranchAtHead,
    isDetachedHeadSelected = false,
    fallbackLocalBranchEntries,
    fallbackRemoteBranchEntries,
    fallbackTagEntries,
    branchesDirty,
    branchesLastFetchTimestampMs,
    selectedRef,
    showBranchesStatusMeta,
    isBusy,
    branchesDisabled,
    onToggleCollapse,
    onBrowseRef,
    onCheckoutRef,
    onBranchContextAction,
    onCreateTrackingBranch,
    onNewBranchFrom,
    onRenameBranch,
    onDeleteBranch,
    onMergeIntoCurrent,
    onRebaseCurrentOnto,
    onCreateBranchAtHead,
  }: {
    sectionId: SidebarSectionId;
    refTree: RefTreeSnapshot | null | undefined;
    headKind: HeadKind | null | undefined;
    headOid: string | null | undefined;
    headBranch: string | null | undefined;
    canCreateBranchAtHead: boolean | undefined;
    isDetachedHeadSelected?: boolean;
    fallbackLocalBranchEntries: readonly RefEntry[];
    fallbackRemoteBranchEntries: readonly RefEntry[];
    fallbackTagEntries: readonly RefEntry[];
    branchesDirty: boolean | undefined;
    branchesLastFetchTimestampMs: number | null | undefined;
    selectedRef: string | null | undefined;
    showBranchesStatusMeta: boolean;
    isBusy: boolean;
    branchesDisabled: boolean;
    onToggleCollapse: ((nodeId: string, collapsed: boolean) => void) | undefined;
    onBrowseRef: (event: BranchSelectionEvent) => void;
    onCheckoutRef: (event: BranchSelectionEvent) => void;
    onBranchContextAction: ((event: BranchContextActionEvent) => void) | undefined;
    onCreateTrackingBranch: ((entry: RefEntry) => void) | undefined;
    onNewBranchFrom: ((entry: RefEntry) => void) | undefined;
    onRenameBranch: ((entry: RefEntry) => void) | undefined;
    onDeleteBranch: ((entry: RefEntry) => void) | undefined;
    onMergeIntoCurrent: ((entry: RefEntry) => void) | undefined;
    onRebaseCurrentOnto: ((entry: RefEntry) => void) | undefined;
    onCreateBranchAtHead: ((headOid: string) => void) | undefined;
  } = $props();
</script>

{#if sectionId === 'branches'}
  <div class="sidebar-ref-tree-slot" data-testid="sidebar-branches-ref-tree">
    {#key refTree?.repoId ?? '__no_repo__'}
      <Branches
        snapshot={refTree ?? null}
        branches={refTree !== null && refTree !== undefined ? undefined : fallbackLocalBranchEntries}
        mode="local"
        {headKind}
        {headOid}
        {headBranch}
        {canCreateBranchAtHead}
        {isDetachedHeadSelected}
        dirty={branchesDirty}
        lastFetchTimestampMs={branchesLastFetchTimestampMs}
        {selectedRef}
        showSectionHeader={false}
        showStatusMeta={showBranchesStatusMeta}
        {isBusy}
        disabled={branchesDisabled}
        emptyText="No local branches"
        treeTestIdPrefix="branches-tree"
        {onToggleCollapse}
        onBrowseRef={onBrowseRef}
        onCheckoutRef={onCheckoutRef}
        onContextAction={onBranchContextAction}
        {onCreateTrackingBranch}
        {onNewBranchFrom}
        {onRenameBranch}
        {onDeleteBranch}
        {onMergeIntoCurrent}
        {onRebaseCurrentOnto}
        {onCreateBranchAtHead}
      />
    {/key}
  </div>
{:else if sectionId === 'remotes'}
  <div class="sidebar-ref-tree-slot" data-testid="sidebar-remotes-ref-tree">
    {#key refTree?.repoId ?? '__no_repo__'}
      <Branches
        snapshot={refTree ?? null}
        branches={refTree !== null && refTree !== undefined ? undefined : fallbackRemoteBranchEntries}
        mode="remote"
        {headKind}
        {headOid}
        {headBranch}
        {selectedRef}
        showSectionHeader={false}
        showStatusMeta={false}
        {isBusy}
        disabled={branchesDisabled}
        emptyText="No remotes configured"
        treeTestIdPrefix="remotes-tree"
        {onToggleCollapse}
        onBrowseRef={onBrowseRef}
        onCheckoutRef={onCheckoutRef}
        onContextAction={onBranchContextAction}
        {onCreateTrackingBranch}
        {onNewBranchFrom}
        {onRenameBranch}
        {onDeleteBranch}
        {onMergeIntoCurrent}
        {onRebaseCurrentOnto}
      />
    {/key}
  </div>
{:else if sectionId === 'tags'}
  <div class="sidebar-ref-tree-slot" data-testid="sidebar-tags-ref-tree">
    {#key refTree?.repoId ?? '__no_repo__'}
      <Branches
        snapshot={refTree ?? null}
        branches={refTree !== null && refTree !== undefined ? undefined : fallbackTagEntries}
        mode="tags"
        {headKind}
        {headOid}
        {headBranch}
        {selectedRef}
        showSectionHeader={false}
        showStatusMeta={false}
        {isBusy}
        disabled={branchesDisabled}
        emptyText="No tags"
        treeTestIdPrefix="tags-tree"
        {onToggleCollapse}
        onBrowseRef={onBrowseRef}
        onCheckoutRef={onCheckoutRef}
        onContextAction={onBranchContextAction}
        {onCreateTrackingBranch}
        {onNewBranchFrom}
        {onRenameBranch}
        {onDeleteBranch}
        {onMergeIntoCurrent}
        {onRebaseCurrentOnto}
      />
    {/key}
  </div>
{/if}

<style>
  .sidebar-ref-tree-slot {
    min-width: 0;
  }
</style>
