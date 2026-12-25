<script module lang="ts">
  import { getIpcTransportAdapter, isTauriRuntime, normalizeCommandError } from '$lib/ipc';
  import {
    bookmarksList,
    windowFocusOrOpenRepo,
    type BookmarkEntry,
    type BookmarkFolder,
    type BookmarkStoreSnapshot,
    type RecentRepoEntry,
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
    sanitizeOpenQuicklyError,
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
  // 模态快速切换仓库面板：支持 Cmd+Shift+O / Ctrl+Shift+O 唤起、模糊检索书签与最近仓库、直接路径打开、循环键盘导航与焦点恢复
  import { untrack } from 'svelte';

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
  }: OpenQuicklyProps = $props();

  let query = $state<string>(untrack(() => initialQuery));
  let activeIndex = $state<number>(0);
  let loadingList = $state<boolean>(false);
  let submitting = $state<boolean>(false);
  let errorMessage = $state<string | null>(null);
  let loadedSnapshot = $state<BookmarkStoreSnapshot | null>(null);
  let preferLoadedSnapshot = $state<boolean>(false);
  let inputEl = $state<HTMLInputElement | null>(null);

  // 独立模式下记录经 Open Quickly 确认已打开/聚焦的窗口映射（外部传入权威映射时不叠加此本地缓存，且排除 ReservedConcurrent）
  let runtimeOpenRepoIds = $state<string[]>([]);
  let runtimeOpenPaths = $state<string[]>([]);
  let runtimeWindowsByRepoId = $state<Record<string, string>>({});

  let previousFocusTarget: OpenQuicklyFocusableTarget | null = null;
  let wasOpen = false;
  let openGeneration = 0;
  let submitGeneration = 0;
  let loadSeq = 0;
  let disposed = false;

  /** 作废当前面板代次的在途加载与提交请求，杜绝旧响应关闭或污染新打开的面板（R1-P2-02） */
  function invalidateActiveSession(): void {
    openGeneration += 1;
    submitGeneration += 1;
    loadSeq += 1;
    loadingList = false;
    submitting = false;
    errorMessage = null;
  }

  $effect(() => {
    disposed = false;
    return () => {
      disposed = true;
      invalidateActiveSession();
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
          preferLoadedSnapshot = false;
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
    preferLoadedSnapshot
      ? (loadedSnapshot ?? snapshot ?? null)
      : (snapshot ?? loadedSnapshot ?? null),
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

  // 当父壳传入外部已打开窗口映射时以其为权威来源，避免关闭窗口后被旧 runtimeOpen* 累积污染（R1-P2-03）
  const hasExternalOpenWindowAuthority = $derived(
    openRepoIds !== undefined ||
      openRepoPaths !== undefined ||
      openWindowsByRepoId !== undefined,
  );

  const mergedOpenRepoIds = $derived.by<ReadonlySet<string>>(() => {
    const next = new Set<string>(
      hasExternalOpenWindowAuthority ? [] : runtimeOpenRepoIds,
    );
    if (activeRepoId && activeRepoId.trim().length > 0) {
      next.add(activeRepoId.trim());
    }
    if (openRepoIds) {
      for (const id of openRepoIds) {
        if (id.trim().length > 0) {
          next.add(id.trim());
        }
      }
    }
    if (openWindowsByRepoId) {
      for (const [id, label] of Object.entries(openWindowsByRepoId)) {
        if (id.trim().length > 0 && label.trim().length > 0) {
          next.add(id.trim());
        }
      }
    }
    return next;
  });

  const mergedOpenPaths = $derived.by<ReadonlySet<string>>(() => {
    const next = new Set<string>(
      hasExternalOpenWindowAuthority ? [] : runtimeOpenPaths,
    );
    if (activeWorktreePath && activeWorktreePath.trim().length > 0) {
      next.add(activeWorktreePath);
    }
    if (openRepoPaths) {
      for (const p of openRepoPaths) {
        if (p.trim().length > 0) {
          next.add(p);
        }
      }
    }
    return next;
  });

  const mergedWindowsByRepoId = $derived.by<Readonly<Record<string, string>>>(() =>
    hasExternalOpenWindowAuthority
      ? { ...(openWindowsByRepoId ?? {}) }
      : { ...runtimeWindowsByRepoId },
  );

  const candidates = $derived<OpenQuicklyCandidate[]>(
    buildOpenQuicklyCandidates({
      query,
      bookmarks: effectiveBookmarks,
      recents: effectiveRecents,
      folders: effectiveFolders,
      activeRepoId,
      activeWorktreePath,
      openRepoIds: mergedOpenRepoIds,
      openRepoPaths: mergedOpenPaths,
      openWindowsByRepoId: mergedWindowsByRepoId,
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
    clampedActiveIndex >= 0 ? `${idPrefix}-option-${clampedActiveIndex}` : undefined,
  );

  function restorePreviousFocus(): void {
    const target = previousFocusTarget;
    previousFocusTarget = null;
    if (target !== null) {
      target.focus();
    }
  }

  function closePanel(shouldRestoreFocus = true): void {
    invalidateActiveSession();
    if (shouldRestoreFocus) {
      restorePreviousFocus();
    } else {
      previousFocusTarget = null;
    }
    onClose?.();
  }

  /** 每次面板打开激活时主动拉取权威书签与最近记录快照（即使外部已传初始 snapshot 也不跳过刷新，R1-P2-03） */
  async function loadBookmarksForOpen(capturedOpenGen: number): Promise<void> {
    if (!autoLoadOnOpen || bookmarks !== undefined || recents !== undefined) {
      return;
    }
    const hasIpcSource =
      listBookmarks !== undefined ||
      isTauriRuntime() ||
      getIpcTransportAdapter() !== null;
    if (!hasIpcSource && snapshot !== undefined && snapshot !== null) {
      return;
    }
    const mySeq = ++loadSeq;
    loadingList = true;
    try {
      const fresh = await (listBookmarks ?? bookmarksList)();
      if (
        disposed ||
        !open ||
        capturedOpenGen !== openGeneration ||
        mySeq !== loadSeq
      ) {
        return;
      }
      loadedSnapshot = fresh;
      preferLoadedSnapshot = true;
      onSnapshotChange?.(fresh);
    } catch (err) {
      if (
        disposed ||
        !open ||
        capturedOpenGen !== openGeneration ||
        mySeq !== loadSeq
      ) {
        return;
      }
      const normalized = sanitizeOpenQuicklyError(normalizeCommandError(err));
      errorMessage = `[${normalized.code}] ${normalized.message}`;
    } finally {
      if (
        !disposed &&
        capturedOpenGen === openGeneration &&
        mySeq === loadSeq
      ) {
        loadingList = false;
      }
    }
  }

  async function openCandidate(candidate: OpenQuicklyCandidate): Promise<void> {
    if (disposed || !open || submitting) {
      return;
    }
    const capturedOpenGen = openGeneration;
    const capturedSubmitGen = ++submitGeneration;
    submitting = true;
    errorMessage = null;

    let result: OpenQuicklyOpenResult;
    try {
      result = await executeOpenQuicklyCandidate(candidate, {
        focusOrOpenRepo: focusOrOpenRepo ?? windowFocusOrOpenRepo,
        preferredWindowLabel,
      });
    } catch (err) {
      if (
        disposed ||
        !open ||
        capturedOpenGen !== openGeneration ||
        capturedSubmitGen !== submitGeneration
      ) {
        return;
      }
      submitting = false;
      const normalized = sanitizeOpenQuicklyError(normalizeCommandError(err));
      errorMessage = `[${normalized.code}] ${normalized.message}`;
      return;
    }

    // 旧打开代次或旧提交代次的成功/失败响应严禁关闭或污染当前新面板（R1-P2-02）
    if (
      disposed ||
      !open ||
      capturedOpenGen !== openGeneration ||
      capturedSubmitGen !== submitGeneration
    ) {
      return;
    }

    submitting = false;

    if (!result.ok || result.response === null) {
      if (result.error) {
        errorMessage = `[${result.error.code}] ${result.error.message}`;
      }
      return;
    }

    const resp = result.response;
    // 仅确认已打开或聚焦既有窗口时记录独立模式运行期窗口映射，严格排除 ReservedConcurrent（R1-P2-03）
    if (result.openedNewWindow || result.focusedExistingWindow) {
      if (resp.repoId.trim().length > 0) {
        if (!runtimeOpenRepoIds.includes(resp.repoId)) {
          runtimeOpenRepoIds = [...runtimeOpenRepoIds, resp.repoId];
        }
        if (resp.windowLabel.trim().length > 0) {
          runtimeWindowsByRepoId = {
            ...runtimeWindowsByRepoId,
            [resp.repoId]: resp.windowLabel,
          };
        }
      }
      if (
        resp.canonicalWorktreePath.trim().length > 0 &&
        !runtimeOpenPaths.includes(resp.canonicalWorktreePath)
      ) {
        runtimeOpenPaths = [...runtimeOpenPaths, resp.canonicalWorktreePath];
      }
    }

    onOpenRepo?.(result);

    // 若回调期间面板已关闭或切换到新打开代次，绝不误关新面板
    if (
      disposed ||
      !open ||
      capturedOpenGen !== openGeneration ||
      capturedSubmitGen !== submitGeneration
    ) {
      return;
    }

    query = '';
    activeIndex = 0;
    closePanel(true);
  }

  function handleFormSubmit(event: SubmitEvent): void {
    event.preventDefault();
    const selected = candidates[clampedActiveIndex] ?? null;
    if (selected !== null) {
      void openCandidate(selected);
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
          void openCandidate(action.candidate);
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
        openGeneration += 1;
        submitGeneration += 1;
        const currentOpenGen = openGeneration;
        if (typeof document !== 'undefined' && previousFocusTarget === null) {
          previousFocusTarget = captureRestoreFocusTarget(document.activeElement);
        }
        query = initialQuery;
        activeIndex = 0;
        submitting = false;
        errorMessage = null;
        void loadBookmarksForOpen(currentOpenGen);
      });
    } else if (!isNowOpen && wasOpen) {
      wasOpen = false;
      untrack(() => {
        invalidateActiveSession();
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
            previousFocusTarget = captureRestoreFocusTarget(document.activeElement);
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
      <header class="oq-header">
        <span id={titleId} class="oq-title">Open Quickly</span>
        <span class="oq-header-right">
          <kbd class="oq-shortcut">{shortcutBadgeText}</kbd>
          <button
            type="button"
            class="oq-close-btn"
            data-testid="open-quickly-close-btn"
            onclick={() => closePanel(true)}
          >
            Esc
          </button>
        </span>
      </header>

      <form class="oq-form" data-testid="open-quickly-form" onsubmit={handleFormSubmit}>
      <div class="oq-input-wrap">
        <svg
          class="oq-search-icon"
          width="14"
          height="14"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.6"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <circle cx="7" cy="7" r="4.5" />
          <path d="M10.5 10.5L13.5 13.5" />
        </svg>
        <input
          id={inputId}
          type="text"
          class="oq-input"
          role="combobox"
          aria-label="快速搜索书签、最近仓库或输入本地路径"
          aria-autocomplete="list"
          aria-expanded="true"
          aria-controls={listboxId}
          aria-activedescendant={activeOptionId}
          data-testid="open-quickly-input"
          placeholder="搜索书签别名、路径、分支，或直接输入本地仓库路径…"
          value={query}
          disabled={submitting}
          {@attach (node) => {
            inputEl = node;
            return () => {
              inputEl = null;
            };
          }}
          onkeydown={handleDialogKeyDown}
          oninput={(event) => {
            query = event.currentTarget.value;
            activeIndex = 0;
            if (errorMessage !== null) {
              errorMessage = null;
            }
          }}
        />
      </div>
      </form>

      {#if errorMessage}
        <div
          class="oq-error"
          role="alert"
          data-testid="open-quickly-error"
        >
          {errorMessage}
        </div>
      {/if}

      <div
        id={listboxId}
        class="oq-listbox"
        role="listbox"
        aria-label="匹配仓库列表"
        data-testid="open-quickly-listbox"
      >
        {#if loadingList && candidates.length === 0}
          <p class="oq-empty" data-testid="open-quickly-loading">
            正在加载书签与最近仓库…
          </p>
        {:else if candidates.length === 0}
          <p class="oq-empty" data-testid="open-quickly-empty">
            暂无可选仓库；可直接输入本地 Git 仓库路径并按 Enter 打开。
          </p>
        {:else}
          {#each candidates as candidate, index (candidate.id)}
            {@const isSelected = index === clampedActiveIndex}
            <button
              type="button"
              id={`${idPrefix}-option-${index}`}
              class={['oq-option', isSelected && 'oq-option-active']}
              role="option"
              aria-selected={isSelected}
              data-testid={`open-quickly-option-${index}`}
              data-candidate-id={candidate.id}
              data-candidate-kind={candidate.kind}
              data-open={candidate.isOpen ? 'true' : 'false'}
              disabled={submitting}
              onmouseenter={() => {
                activeIndex = index;
              }}
              onkeydown={handleDialogKeyDown}
              onclick={() => void openCandidate(candidate)}
            >
              <span class="oq-option-main">
                <span class="oq-option-top">
                  <span class="oq-option-title">{candidate.title}</span>
                  <span class="oq-kind-tag">
                    {candidate.kind === 'bookmark'
                      ? '书签'
                      : candidate.kind === 'recent'
                        ? '最近'
                        : '直接打开路径'}
                  </span>
                  {#if candidate.folderName}
                    <span class="oq-folder-tag">{candidate.folderName}</span>
                  {/if}
                  {#if candidate.isOpen}
                    <span
                      class="oq-open-badge"
                      data-testid="open-quickly-focused-badge"
                      title={candidate.openWindowLabel
                        ? `已在窗口 ${candidate.openWindowLabel} 打开，选择后直接聚焦原窗`
                        : '已在窗口中打开，选择后直接聚焦原窗'}
                    >
                      已打开 · 聚焦窗口
                    </span>
                  {/if}
                </span>
                <span class="oq-option-path" title={candidate.worktreePath}>
                  {candidate.worktreePath}
                </span>
              </span>

              <span class="oq-option-meta">
                {#if candidate.branchLabel}
                  <span class="oq-branch-badge">{candidate.branchLabel}</span>
                {/if}
                {#if candidate.ahead > 0}
                  <span class="oq-delta-ahead">↑{candidate.ahead}</span>
                {/if}
                {#if candidate.behind > 0}
                  <span class="oq-delta-behind">↓{candidate.behind}</span>
                {/if}
                {#if candidate.dirty}
                  <span class="oq-dirty-badge">未提交</span>
                {/if}
              </span>
            </button>
          {/each}
        {/if}
      </div>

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

  .oq-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .oq-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-heading);
    color: var(--text-secondary);
  }

  .oq-header-right {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
  }

  .oq-shortcut {
    padding: var(--space-hairline) var(--space-1);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-muted);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .oq-close-btn {
    padding: var(--space-hairline) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .oq-close-btn:hover {
    background: var(--bg-surface-hover);
    color: var(--text-primary);
  }

  .oq-input-wrap {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    background: var(--bg-input);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .oq-search-icon {
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .oq-input {
    flex: 1;
    min-width: 0;
    border: none;
    padding: var(--space-1) 0;
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-md);
  }

  .oq-input:focus {
    outline: none;
  }

  .oq-error {
    padding: var(--space-2) var(--space-3);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .oq-listbox {
    display: flex;
    flex-direction: column;
    overflow-y: auto;
    padding: var(--space-1);
    gap: var(--space-half);
  }

  .oq-empty {
    margin: 0;
    padding: var(--space-3);
    text-align: center;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .oq-option {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    width: 100%;
    padding: var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    text-align: left;
    cursor: pointer;
  }

  .oq-option:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .oq-option-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .oq-option:disabled {
    opacity: 0.55;
    cursor: wait;
  }

  .oq-option-main {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    flex: 1;
    min-width: 0;
  }

  .oq-option-top {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .oq-option-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
  }

  .oq-kind-tag,
  .oq-folder-tag,
  .oq-branch-badge,
  .oq-open-badge,
  .oq-dirty-badge {
    display: inline-flex;
    align-items: center;
    padding: var(--space-hairline) var(--space-1);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    white-space: nowrap;
  }

  .oq-kind-tag {
    background: var(--bg-surface);
    color: var(--text-muted);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .oq-folder-tag {
    background: var(--bg-surface);
    color: var(--text-secondary);
  }

  .oq-open-badge {
    background: var(--status-success-bg);
    color: var(--status-success-text);
    font-weight: 600;
  }

  .oq-branch-badge {
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    color: var(--text-secondary);
    font-family: var(--font-mono);
  }

  .oq-dirty-badge {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .oq-option-path {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .oq-option-meta {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
    font-size: var(--font-size-xs);
  }

  .oq-delta-ahead {
    font-family: var(--font-mono);
    color: var(--diff-add-text);
    font-weight: 600;
  }

  .oq-delta-behind {
    font-family: var(--font-mono);
    color: var(--diff-del-text);
    font-weight: 600;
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
