<script lang="ts">
  // 侧边栏嵌入的 local/remote/tags 引用树槽：透传权威 HEAD 角色、分离头、Remotes(12D.3) 与 Tags(12E.2) 上下文
  import type { HeadKind, RemoteEntry, TagEntry } from '$lib/ipc';
  import type { RefEntry, RefTreeSnapshot } from '$lib/ipc_m11';
  import type { SidebarSectionId } from '$stores/focus.svelte';
  import Branches from './Branches.svelte';
  import Remotes from './Remotes.svelte';
  import Tags from './Tags.svelte';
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
    remoteEntries = null,
    remotesLoading = false,
    remotesError = null,
    tagEntries = null,
    tagsLoading = false,
    tagsError = null,
    verifyTagSignatures = false,
    onAddRemote = undefined,
    onEditRemote = undefined,
    onRenameRemote = undefined,
    onDeleteRemote = undefined,
    onPruneRemote = undefined,
    onRefreshRemotes = undefined,
    onCreateTag = undefined,
    onCheckoutTag = undefined,
    onDeleteTagLocal = undefined,
    onPushTagSingle = undefined,
    onPushTagsAll = undefined,
    onDeleteTagRemote = undefined,
    onToggleVerifyTagSignatures = undefined,
    onRefreshTags = undefined,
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
    remoteEntries?: readonly RemoteEntry[] | null;
    remotesLoading?: boolean;
    remotesError?: string | null;
    tagEntries?: readonly TagEntry[] | null;
    tagsLoading?: boolean;
    tagsError?: string | null;
    verifyTagSignatures?: boolean;
    onAddRemote?: () => void;
    onEditRemote?: (remote: RemoteEntry) => void;
    onRenameRemote?: (remote: RemoteEntry) => void;
    onDeleteRemote?: (remote: RemoteEntry) => void;
    onPruneRemote?: (remote: RemoteEntry) => void;
    onRefreshRemotes?: () => void;
    onCreateTag?: () => void;
    onCheckoutTag?: (tag: TagEntry) => void;
    onDeleteTagLocal?: (tag: TagEntry) => void;
    onPushTagSingle?: (tag: TagEntry) => void;
    onPushTagsAll?: () => void;
    onDeleteTagRemote?: (tag: TagEntry) => void;
    onToggleVerifyTagSignatures?: (nextVerify: boolean) => void;
    onRefreshTags?: () => void;
  } = $props();

  const hasConfiguredRemotes = $derived<boolean>(
    remoteEntries !== null
      ? remoteEntries.length > 0
      : (refTree?.remoteBranches.length ?? 0) > 0 ||
          fallbackRemoteBranchEntries.length > 0,
  );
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
    <Remotes
      refTree={refTree ?? null}
      {fallbackRemoteBranchEntries}
      {remoteEntries}
      {remotesLoading}
      {remotesError}
      {headKind}
      {headOid}
      {headBranch}
      {selectedRef}
      {isBusy}
      disabled={branchesDisabled}
      {onToggleCollapse}
      {onBrowseRef}
      {onCheckoutRef}
      {onBranchContextAction}
      {onCreateTrackingBranch}
      {onNewBranchFrom}
      {onRenameBranch}
      {onDeleteBranch}
      {onMergeIntoCurrent}
      {onRebaseCurrentOnto}
      {onAddRemote}
      {onEditRemote}
      {onRenameRemote}
      {onDeleteRemote}
      {onPruneRemote}
      {onRefreshRemotes}
    />
  </div>
{:else if sectionId === 'tags'}
  <div class="sidebar-ref-tree-slot" data-testid="sidebar-tags-ref-tree">
    <Tags
      refTree={refTree ?? null}
      {fallbackTagEntries}
      {tagEntries}
      {tagsLoading}
      {tagsError}
      verifySignatures={verifyTagSignatures}
      hasRemotes={hasConfiguredRemotes}
      {headKind}
      {headOid}
      {headBranch}
      {selectedRef}
      {isBusy}
      disabled={branchesDisabled}
      {onToggleCollapse}
      {onBrowseRef}
      {onCheckoutRef}
      {onBranchContextAction}
      {onCreateTrackingBranch}
      {onNewBranchFrom}
      {onRenameBranch}
      {onDeleteBranch}
      {onMergeIntoCurrent}
      {onRebaseCurrentOnto}
      {onCreateTag}
      {onCheckoutTag}
      {onDeleteTagLocal}
      {onPushTagSingle}
      {onPushTagsAll}
      {onDeleteTagRemote}
      onToggleVerifySignatures={onToggleVerifyTagSignatures}
      {onRefreshTags}
    />
  </div>
{/if}

<style>
  .sidebar-ref-tree-slot {
    min-width: 0;
  }
</style>
