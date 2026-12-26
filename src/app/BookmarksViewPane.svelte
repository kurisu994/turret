<script lang="ts">
  // 书签与最近仓库管理视图区：作为 .workspace-columns 的直接 Flex 子项渲染，完整迁移 .bookmarks-column scoped CSS。
  import { repoStore } from '$stores/repo.svelte';
  import Bookmarks from '../components/bookmarks/Bookmarks.svelte';
  import type { ShellDerivedState } from './shell-derived.svelte';
  import type { ShellViewState } from './shell-view-state.svelte';
  import type { ShellBookmarkCloneWorkflow } from './shell-workspace-interactions';

  let {
    ui,
    shellDerived,
    bookmarkClone,
  }: {
    ui: ShellViewState;
    shellDerived: ShellDerivedState;
    bookmarkClone: ShellBookmarkCloneWorkflow;
  } = $props();
</script>

<!-- 书签与最近仓库管理视图：支持分组、差值摘要刷新、同仓聚焦、Init 新仓与 CloneDialog 入口 -->
<main
  class="bookmarks-column"
  data-testid="bookmarks-slot"
  data-focus-scope="bookmarks"
  aria-label="仓库书签管理视图"
>
  <Bookmarks
    active={ui.activeView === 'bookmarks'}
    autoLoad={true}
    snapshot={ui.externalBookmarksSnapshot}
    activeRepoId={repoStore.activeRepoId}
    activeWorktreePath={repoStore.snapshot?.worktreePath ?? null}
    openRepoIds={shellDerived.openRepoIds}
    openRepoPaths={shellDerived.openRepoPaths}
    openWindowsByRepoId={shellDerived.openWindowsByRepoId}
    preferredWindowLabel={null}
    suppressHostHandledNotices={true}
    onSnapshotChange={bookmarkClone.handleBookmarksSnapshotUpdated}
    onOpenRepo={bookmarkClone.handleBookmarksOpenRepoResult}
    onRepoInitialized={bookmarkClone.handleBookmarksRepoInitialized}
    onRequestClone={bookmarkClone.handleBookmarksRequestClone}
  />
</main>

<style>
  .bookmarks-column {
    flex: 1;
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
    background: var(--bg-panel);
    overflow: hidden;
  }
</style>
