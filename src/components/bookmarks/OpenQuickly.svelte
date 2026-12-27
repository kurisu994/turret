<script module lang="ts">
  import type {
    BookmarkEntry,
    BookmarkFolder,
    BookmarkStoreSnapshot,
    RecentRepoEntry,
  } from '$lib/ipc_m11';
  import {
    type OpenQuicklyCandidateKind,
    type OpenQuicklyMatchField,
    type OpenQuicklyCandidate,
    type OpenQuicklyOpenResult,
    type OpenQuicklyKeyEventLike,
    type OpenQuicklyShortcutOptions,
    type OpenQuicklyKeyAction,
    type OpenQuicklyFocusableTarget,
    type OpenQuicklySearchInput,
    type OpenQuicklyProps,
    type OpenQuicklyExecutorOptions,
  } from './OpenQuickly.types';
  import {
    detectOpenQuicklyPlatform,
    normalizeOpenQuicklyPathKey,
    computeFuzzyMatchScore,
    isExplicitDirectRepoPath,
    isLikelyDirectRepoPath,
    isOpenQuicklyShortcut,
    wrapCandidateIndex,
    resolveOpenQuicklyKeyAction,
    captureRestoreFocusTarget,
  } from './OpenQuickly.search';
  import {
    buildOpenQuicklyCandidates,
    executeOpenQuicklyCandidate,
  } from './OpenQuickly.candidates';
  export {
    detectOpenQuicklyPlatform, normalizeOpenQuicklyPathKey, computeFuzzyMatchScore,
    isExplicitDirectRepoPath, isLikelyDirectRepoPath, isOpenQuicklyShortcut,
    wrapCandidateIndex, resolveOpenQuicklyKeyAction, captureRestoreFocusTarget,
    buildOpenQuicklyCandidates, executeOpenQuicklyCandidate, type OpenQuicklyCandidateKind,
    type OpenQuicklyMatchField, type OpenQuicklyCandidate, type OpenQuicklyOpenResult,
    type OpenQuicklyKeyEventLike, type OpenQuicklyShortcutOptions, type OpenQuicklyKeyAction,
    type OpenQuicklyFocusableTarget, type OpenQuicklySearchInput, type OpenQuicklyProps,
    type OpenQuicklyExecutorOptions,
  };
</script>

<script lang="ts">
  // 模态快速切换仓库面板壳层：协调会话代次、焦点捕获与恢复、全局快捷键与键盘导航，并装配搜索头部与候选列表子组件
  import { untrack } from 'svelte';
  import { pickDirectoryDialog } from '$lib/ipc';
  import { derivePathTitle } from './OpenQuickly.search';
  import {
    createOpenQuicklySessionController,
    mergeOpenQuicklyWindowState,
    type OpenQuicklySessionState,
  } from './OpenQuickly.session';
  import OpenQuicklyListbox from './OpenQuicklyListbox.svelte';
  import OpenQuicklySearchHeader from './OpenQuicklySearchHeader.svelte';

  let {
    open = false,
    snapshot = undefined,
    bookmarks = undefined,
    recents = undefined,
    folders = undefined,
    activeRepoId = null,
    activeWorktreePath = null,
    openRepoIds = undefined,
    openRepoPaths = undefined,
    openWindowsByRepoId = undefined,
    preferredWindowLabel = null,
    initialQuery = '',
    idPrefix = 'open-quickly',
    autoLoadOnOpen = true,
    listenGlobalShortcut = true,
    platform = undefined,
    listBookmarks = undefined,
    focusOrOpenRepo = undefined,
    onRequestOpen = undefined,
    onClose = undefined,
    onSnapshotChange = undefined,
    onOpenRepo = undefined,
    pickDirectory = undefined,
  }: OpenQuicklyProps = $props();

  let query = $state<string>(untrack(() => initialQuery));
  let activeIndex = $state<number>(0);
  let stateTick = $state<number>(0);
  let browsingDirectory = $state<boolean>(false);
  let inputEl = $state<HTMLInputElement | null>(null);

  let previousFocusTarget: OpenQuicklyFocusableTarget | null = null;
  let wasOpen = false;

  const sessionController = createOpenQuicklySessionController({
    isOpen: () => open,
    getAutoLoadOnOpen: () => autoLoadOnOpen,
    hasControlledLists: () => bookmarks !== undefined || recents !== undefined,
    getExternalSnapshot: () => snapshot,
    getListBookmarks: () => listBookmarks,
    getFocusOrOpenRepo: () => focusOrOpenRepo,
    getPreferredWindowLabel: () => preferredWindowLabel,
    onSnapshotChange: (fresh) => onSnapshotChange?.(fresh),
    onOpenRepo: (result) => onOpenRepo?.(result),
    onCandidateCommitted: () => {
      query = '';
      activeIndex = 0;
      closePanel(true);
    },
  });

  const sessionState = $derived.by<OpenQuicklySessionState>(() => {
    void stateTick;
    return sessionController.getState();
  });

  $effect(() => {
    const unsubscribe = sessionController.subscribe(() => {
      untrack(() => {
        stateTick += 1;
      });
    });
    return () => {
      unsubscribe();
    };
  });

  $effect(() => {
    sessionController.markActive();
    return () => {
      sessionController.dispose();
    };
  });

  // 外部受控 snapshot 切换为更新的对象引用时同步为即时过渡数据，待本次激活刷新返回权威快照后覆盖
  let lastExternalSnapshotRef: BookmarkStoreSnapshot | null | undefined =
    untrack(() => snapshot);
  $effect(() => {
    const ext = snapshot;
    if (ext !== lastExternalSnapshotRef) {
      lastExternalSnapshotRef = ext;
      if (ext !== undefined && ext !== null) {
        untrack(() => {
          sessionController.recordExternalSnapshotUpdated();
        });
      }
    }
  });

  const resolvedPlatform = $derived<'macos' | 'windows' | 'linux'>(
    platform ?? detectOpenQuicklyPlatform(),
  );

  const shortcutBadgeText = $derived<string>(
    resolvedPlatform === 'macos' ? 'Cmd+Shift+O' : 'Ctrl+Shift+O / Ctrl+O',
  );

  const activeSnapshot = $derived<BookmarkStoreSnapshot | null>(
    sessionState.preferLoadedSnapshot
      ? (sessionState.loadedSnapshot ?? snapshot ?? null)
      : (snapshot ?? sessionState.loadedSnapshot ?? null),
  );

  const effectiveBookmarks = $derived<readonly BookmarkEntry[]>(
    bookmarks ?? activeSnapshot?.bookmarks ?? [],
  );

  const effectiveRecents = $derived<readonly RecentRepoEntry[]>(
    recents ?? activeSnapshot?.recents ?? [],
  );

  const effectiveFolders = $derived<readonly BookmarkFolder[]>(
    folders ?? activeSnapshot?.folders ?? [],
  );

  const mergedWindowState = $derived(
    mergeOpenQuicklyWindowState({
      activeRepoId,
      activeWorktreePath,
      openRepoIds,
      openRepoPaths,
      openWindowsByRepoId,
      runtimeOpenRepoIds: sessionState.runtimeOpenRepoIds,
      runtimeOpenPaths: sessionState.runtimeOpenPaths,
      runtimeWindowsByRepoId: sessionState.runtimeWindowsByRepoId,
    }),
  );

  const candidates = $derived<OpenQuicklyCandidate[]>(
    buildOpenQuicklyCandidates({
      query,
      bookmarks: effectiveBookmarks,
      recents: effectiveRecents,
      folders: effectiveFolders,
      activeRepoId,
      activeWorktreePath,
      openRepoIds: mergedWindowState.openRepoIds,
      openRepoPaths: mergedWindowState.openRepoPaths,
      openWindowsByRepoId: mergedWindowState.openWindowsByRepoId,
      platform: resolvedPlatform,
    }),
  );

  const clampedActiveIndex = $derived<number>(
    candidates.length === 0
      ? -1
      : activeIndex >= 0 && activeIndex < candidates.length
        ? activeIndex
        : 0,
  );

  const titleId = $derived(`${idPrefix}-title`);
  const inputId = $derived(`${idPrefix}-input`);
  const listboxId = $derived(`${idPrefix}-listbox`);
  const activeOptionId = $derived<string | undefined>(
    clampedActiveIndex >= 0
      ? `${idPrefix}-option-${clampedActiveIndex}`
      : undefined,
  );

  function restorePreviousFocus(): void {
    const target = previousFocusTarget;
    previousFocusTarget = null;
    if (target !== null) {
      target.focus();
    }
  }

  function closePanel(shouldRestoreFocus = true): void {
    sessionController.invalidateActiveSession();
    if (shouldRestoreFocus) {
      restorePreviousFocus();
    } else {
      previousFocusTarget = null;
    }
    onClose?.();
  }

  function handleFormSubmit(event: SubmitEvent): void {
    event.preventDefault();
    const selected = candidates[clampedActiveIndex] ?? null;
    if (selected !== null) {
      void sessionController.openCandidate(selected);
    }
  }

  /** 在快速打开面板内唤起系统原生目录选择器并直接打开选中的仓库 */
  async function handleBrowseDirectory(): Promise<void> {
    if (!open || browsingDirectory || sessionState.submitting) {
      return;
    }
    browsingDirectory = true;
    try {
      const picker = pickDirectory ?? pickDirectoryDialog;
      const outcome = await picker({
        title: '选择本地 Git 仓库目录',
        prompt: '打开',
        defaultPath: activeWorktreePath,
        canCreateDirectories: false,
      });
      if (!open) {
        return;
      }
      if (outcome.status === 'selected') {
        const directCandidate: OpenQuicklyCandidate = {
          id: `direct:${normalizeOpenQuicklyPathKey(outcome.path, resolvedPlatform)}`,
          kind: 'direct_path',
          title: derivePathTitle(outcome.path, resolvedPlatform),
          worktreePath: outcome.path,
          canonicalGitDirPath: null,
          repoId: null,
          branchLabel: null,
          folderName: null,
          dirty: false,
          ahead: 0,
          behind: 0,
          diverged: false,
          isOpen: false,
          openWindowLabel: null,
          lastOpenedAtMs: null,
          score: 2000,
          matchedFields: ['direct'],
        };
        await sessionController.openCandidate(directCandidate);
        return;
      }
      inputEl?.focus();
    } catch {
      if (open) {
        inputEl?.focus();
      }
    } finally {
      browsingDirectory = false;
    }
  }

  function handleDialogKeyDown(event: KeyboardEvent): void {
    const action = resolveOpenQuicklyKeyAction(
      candidates,
      clampedActiveIndex,
      event,
    );
    switch (action.type) {
      case 'close':
        event.preventDefault();
        event.stopPropagation();
        closePanel(true);
        break;
      case 'move':
        event.preventDefault();
        activeIndex = action.nextIndex;
        break;
      case 'confirm':
        event.preventDefault();
        if (action.candidate !== null) {
          void sessionController.openCandidate(action.candidate);
        }
        break;
      case 'none':
        break;
    }
  }

  // 监测 open 受控开关转换：打开时推进代次、捕获原焦点并刷新权威快照；关闭时推进代次并恢复原焦点
  $effect(() => {
    const isNowOpen = open;
    if (isNowOpen && !wasOpen) {
      wasOpen = true;
      untrack(() => {
        if (typeof document !== 'undefined' && previousFocusTarget === null) {
          previousFocusTarget = captureRestoreFocusTarget(
            document.activeElement,
          );
        }
        query = initialQuery;
        activeIndex = 0;
        sessionController.beginOpenSession();
      });
    } else if (!isNowOpen && wasOpen) {
      wasOpen = false;
      untrack(() => {
        sessionController.invalidateActiveSession();
        restorePreviousFocus();
      });
    }
  });

  // 输入框挂载且面板打开时立即聚焦搜索框
  $effect(() => {
    const el = inputEl;
    if (open && el !== null) {
      untrack(() => {
        el.focus();
      });
    }
  });

  // 面板打开期间兜底监听 Escape 关闭并恢复焦点（无需在非交互 dialog 容器上挂 onkeydown，零 a11y 告警）
  $effect(() => {
    if (!open || typeof window === 'undefined') {
      return undefined;
    }
    const handleOpenEscape = (event: KeyboardEvent): void => {
      if (event.defaultPrevented) {
        return;
      }
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        closePanel(true);
      }
    };
    window.addEventListener('keydown', handleOpenEscape);
    return () => {
      window.removeEventListener('keydown', handleOpenEscape);
    };
  });

  // 独立挂载模式下监听全局快捷键 Cmd+Shift+O / Ctrl+Shift+O（以及 Windows Ctrl+O）
  $effect(() => {
    if (!listenGlobalShortcut || typeof window === 'undefined') {
      return undefined;
    }
    const currentPlatform = resolvedPlatform;
    const handleWindowKeyDown = (event: KeyboardEvent): void => {
      if (isOpenQuicklyShortcut(event, { platform: currentPlatform })) {
        event.preventDefault();
        if (open) {
          inputEl?.focus();
        } else {
          if (typeof document !== 'undefined') {
            previousFocusTarget = captureRestoreFocusTarget(
              document.activeElement,
            );
          }
          onRequestOpen?.();
        }
      }
    };
    window.addEventListener('keydown', handleWindowKeyDown);
    return () => {
      window.removeEventListener('keydown', handleWindowKeyDown);
    };
  });
</script>

{#if open}
  <div class="open-quickly-panel-root" data-testid="open-quickly-panel">
    <div class="open-quickly-layer" data-testid="open-quickly-layer">
      <button
        type="button"
        class="open-quickly-backdrop"
        tabindex={-1}
        aria-label="关闭快速切换仓库面板"
        data-testid="open-quickly-backdrop"
        onclick={() => closePanel(true)}
      ></button>

      <div
        class="open-quickly-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        data-testid="open-quickly-dialog"
        data-focus-scope="global"
      >
        <OpenQuicklySearchHeader
          {titleId}
          {inputId}
          {listboxId}
          {activeOptionId}
          {shortcutBadgeText}
          {query}
          submitting={sessionState.submitting}
          {browsingDirectory}
          errorMessage={sessionState.errorMessage}
          onClose={() => closePanel(true)}
          onSubmit={handleFormSubmit}
          onKeyDown={handleDialogKeyDown}
          onQueryInput={(value) => {
            query = value;
            activeIndex = 0;
            sessionController.clearError();
          }}
          onBrowseDirectory={() => void handleBrowseDirectory()}
          onInputMount={(node) => {
            inputEl = node;
          }}
        />

        <OpenQuicklyListbox
          {listboxId}
          {idPrefix}
          {candidates}
          {clampedActiveIndex}
          loadingList={sessionState.loadingList}
          submitting={sessionState.submitting}
          onHoverOption={(index) => {
            activeIndex = index;
          }}
          onOptionKeyDown={handleDialogKeyDown}
          onSelectCandidate={(candidate) =>
            void sessionController.openCandidate(candidate)}
        />

        <footer class="oq-footer">
          <span>↑/↓ 循环选择</span>
          <span>Enter 打开或聚焦原窗</span>
          <span>Esc 关闭并恢复焦点</span>
        </footer>
      </div>
    </div>
  </div>
{/if}

<style>
  .open-quickly-layer {
    position: fixed;
    inset: 0;
    z-index: 40;
    display: flex;
    align-items: flex-start;
    justify-content: center;
    padding-top: 10vh;
    padding-inline: var(--space-3);
    box-sizing: border-box;
  }

  .open-quickly-backdrop {
    position: fixed;
    inset: 0;
    border: none;
    padding: 0;
    margin: 0;
    background: rgba(0, 0, 0, 0.35);
    cursor: default;
  }

  .open-quickly-dialog {
    position: relative;
    z-index: 1;
    width: min(42rem, 100%);
    max-height: 70vh;
    display: flex;
    flex-direction: column;
    background: var(--bg-panel);
    color: var(--text-primary);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    overflow: hidden;
  }

  .oq-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-toolbar);
    border-top: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }
</style>
