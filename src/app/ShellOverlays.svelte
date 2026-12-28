<script lang="ts">
  // 应用壳浮层、对话框、通知与设置抽屉群组装配：无外层包裹容器，保持与顶层 .turret-shell 完全一致的 Flex 直接子层级。
  import { repoStore } from '$stores/repo.svelte';
  import { settingsStore } from '$stores/settings.svelte';
  import CloneDialog from '../components/bookmarks/CloneDialog.svelte';
  import OpenQuickly, {
    type OpenQuicklyOpenResult,
  } from '../components/bookmarks/OpenQuickly.svelte';
  import type { AppAiConfigController } from './ai-config';
  import BranchOpDialog from './BranchOpDialog.svelte';
  import type { ShellBranchOperations } from './branch-operations-bundle';
  import RepoDropOverlay from './RepoDropOverlay.svelte';
  import SettingsDrawer from './SettingsDrawer.svelte';
  import type { ShellDerivedState } from './shell-derived.svelte';
  import type { ShellRepoPipeline } from './shell-repo-pipeline';
  import type { ShellViewState } from './shell-view-state.svelte';
  import type { ShellBookmarkCloneWorkflow } from './shell-workspace-interactions';
  import ShellNotices from './ShellNotices.svelte';

  let {
    ui,
    shellDerived,
    aiConfigController,
    repoPipeline,
    branchOps,
    bookmarkClone,
  }: {
    ui: ShellViewState;
    shellDerived: ShellDerivedState;
    aiConfigController: AppAiConfigController;
    repoPipeline: ShellRepoPipeline;
    branchOps: ShellBranchOperations;
    bookmarkClone: ShellBookmarkCloneWorkflow;
  } = $props();

  /** 绑定当前 OpenQuickly 会话代次的关闭回调（旧代次迟到回调绝不误关新打开面板，R1-P2-02） */
  const activeOpenQuicklyCloseHandler = $derived.by<() => void>(() => {
    const capturedGen = ui.openQuicklyGeneration;
    return () => {
      bookmarkClone.closeOpenQuicklyPanel(capturedGen);
    };
  });

  /** 绑定当前 OpenQuickly 会话代次的选仓回调（隔离跨代次迟到响应，R1-P2-02） */
  const activeOpenQuicklyRepoHandler = $derived.by<
    (result: OpenQuicklyOpenResult) => void
  >(() => {
    const capturedGen = ui.openQuicklyGeneration;
    return (result: OpenQuicklyOpenResult) => {
      bookmarkClone.handleOpenQuicklyRepoResult(result, capturedGen);
    };
  });
  /** 空仓窗口在快速打开面板打开仓库时原地复用当前窗口，已有仓库时交由后端按单仓单窗模型打开或聚焦 */
  const openQuicklyPreferredWindowLabel = $derived<string | null>(
    repoStore.hasRepo ? null : shellDerived.currentWindowLabel,
  );
</script>

<RepoDropOverlay visible={ui.fileDragHovering} />

<!-- 正式接入 OpenQuickly.svelte（listenGlobalShortcut=false 避免与 actionsStore 的 repo.open_quickly 双触发，每次激活均拉取权威快照） -->
<OpenQuickly
  open={ui.openQuicklyOpen}
  snapshot={ui.bookmarksSnapshot}
  activeRepoId={repoStore.activeRepoId}
  activeWorktreePath={repoStore.snapshot?.worktreePath ?? null}
  openRepoIds={shellDerived.openRepoIds}
  openRepoPaths={shellDerived.openRepoPaths}
  openWindowsByRepoId={shellDerived.openWindowsByRepoId}
  preferredWindowLabel={openQuicklyPreferredWindowLabel}
  autoLoadOnOpen={true}
  listenGlobalShortcut={false}
  platform={shellDerived.keyboardPlatform}
  onRequestOpen={bookmarkClone.openOpenQuicklyPanel}
  onClose={activeOpenQuicklyCloseHandler}
  onSnapshotChange={bookmarkClone.handleBookmarksSnapshotUpdated}
  onOpenRepo={activeOpenQuicklyRepoHandler}
/>

<!-- 11C 轻量分支操作确认/输入对话框（Rename / Delete / Merge / Rebase / Checkout，按仓库与代次隔离） -->
{#if ui.branchOpDialog !== null}
  <BranchOpDialog
    dialog={ui.branchOpDialog}
    checkoutOptions={shellDerived.checkoutDialogOptions}
    renameValidation={shellDerived.renameDialogValidation}
    headBranch={repoStore.snapshot?.headBranch ?? null}
    headKind={repoStore.snapshot?.headKind ?? null}
    headOid={repoStore.snapshot?.headOid ?? null}
    browsingRefName={shellDerived.sidebarSelectedRef}
    snapshot={repoStore.snapshot}
    onClose={branchOps.closeBranchOpDialog}
    onSubmit={branchOps.handleBranchOpDialogSubmit}
    onDialogChange={(next) => {
      ui.branchOpDialog = next;
    }}
  />
{/if}

<!-- 11D.1 正式接入 CloneDialog（独立分组选择、隔离模式自动禁用前台交互认证、原生窗口关闭协调在途 Clone 取消等待、成功校验交付身份并按单调序号刷新书签） -->
<CloneDialog
  open={ui.pendingCloneRequest !== null}
  folderId={ui.pendingCloneRequest?.folderId ?? null}
  suggestedTargetPath={ui.pendingCloneRequest?.suggestedTargetPath ?? null}
  folders={ui.bookmarksSnapshot?.folders ?? []}
  isolatedMode={repoStore.bootstrap?.isolatedMode === true}
  isolationStatePending={shellDerived.isCloneIsolationStatePending}
  isolationStateFailed={shellDerived.isCloneIsolationStateFailed}
  isolationErrorMessage={shellDerived.cloneIsolationErrorMessage}
  onRetryIsolationCheck={() => {
    void repoStore.bootstrapApp();
  }}
  onClose={bookmarkClone.handleCloneDialogClose}
  onCloseCoordinatorReady={(coordinator) => {
    ui.activeCloneCloseCoordinator = coordinator;
  }}
  onCloned={(result) => {
    void bookmarkClone.handleCloneDialogCloned(result);
  }}
/>

<ShellNotices
  showRecovery={shellDerived.activeRepoNeedsRecovery && repoStore.activeRepoId !== null}
  recoveryReason={shellDerived.activeRepoRecoveryReason}
  notice={ui.activeShellNoticeMeta ?? ui.activeShellNotice}
  noticeMeta={ui.activeShellNoticeMeta}
  onRecover={() => {
    if (repoStore.activeRepoId !== null) {
      void repoPipeline.recoverRepoAfterBranchRefreshFailure(repoStore.activeRepoId);
    }
  }}
  onDismissNotice={() => {
    ui.setShellNotice(null);
  }}
/>

{#if ui.settingsOpen}
  <SettingsDrawer
    settingsTab={ui.settingsTab}
    repoIdentitySaving={ui.repoIdentitySaving}
    aiRecoveryBlocked={shellDerived.aiRecoveryBlocked}
    aiConfigState={ui.aiConfigState}
    {settingsStore}
    repoId={repoStore.activeRepoId}
    activeRepoLabel={shellDerived.activeRepoLabel}
    onSelectTab={(tab) => {
      ui.settingsTab = tab;
    }}
    onRequestClose={() => {
      ui.settingsOpen = false;
    }}
    onNotice={(notice) => {
      ui.setShellNotice(notice);
    }}
    onAiSaved={(savedAi) => {
      void aiConfigController.handleUserExplicitAiSave(savedAi);
    }}
    onAiReset={(resetAi) => {
      void aiConfigController.handleUserResetAi(resetAi);
    }}
    onApiKeyChange={() => {
      void aiConfigController.handleUserApiKeyChange();
    }}
    onIdentitySaved={bookmarkClone.handleRepoIdentitySaved}
    onIdentityRecover={repoPipeline.handleRepoIdentityRecover}
    onIdentitySavingChange={(saving) => {
      ui.repoIdentitySaving = saving;
    }}
  />
{/if}
