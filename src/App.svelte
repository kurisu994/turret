<script lang="ts">
  // Turret 主应用壳：Tower 经典三栏布局、Working Copy 垂直分栏、动作处理器注册与主题切换
  import { onMount } from 'svelte';
  import type { FocusScope } from '$lib/actions';
  import { DEFAULT_MAIN_LAYOUT } from '$lib/ipc';
  import { actionsStore } from '$stores/actions.svelte';
  import { repoStore } from '$stores/repo.svelte';

  type ThemeMode = 'auto' | 'light' | 'dark';

  const VALID_FOCUS_SCOPES: ReadonlySet<FocusScope> = new Set<FocusScope>([
    'global',
    'bookmarks',
    'sidebar',
    'working_copy',
    'file_list',
    'composer',
    'commit_list',
    'stash_list',
    'diff_viewer',
    'text_input',
  ]);

  let themeMode = $state<ThemeMode>('auto');
  let draftSubject = $state<string>('');
  let draftBody = $state<string>('');
  let activeView = $state<'working_copy'>('working_copy');
  let activeShellNotice = $state<string | null>(null);

  const activeLayout = $derived(repoStore.bootstrap?.defaultLayout ?? DEFAULT_MAIN_LAYOUT);

  const shellLayoutStyle = $derived(
    `--sidebar-ratio: ${activeLayout.sidebarRatio ?? 0.1875}; --middle-ratio: ${activeLayout.middleRatio ?? 0.4375}; --right-ratio: ${activeLayout.rightRatio ?? 0.375}; --sidebar-width: ${activeLayout.sidebarWidth}px; --right-panel-width: ${activeLayout.rightPanelWidth}px; --working-copy-composer-ratio: ${activeLayout.workingCopyComposerRatio};`,
  );

  const bootstrapHealthText = $derived.by(() => {
    if (repoStore.lastError) {
      return `IPC Error (${repoStore.lastError.code}): ${repoStore.lastError.message}`;
    }
    if (repoStore.bootstrap) {
      return `IPC Ready · ${repoStore.bootstrap.platform}/${repoStore.bootstrap.arch}`;
    }
    if (repoStore.isNonTauriFallback) {
      return 'Browser Preview Mode (Non-Tauri Fallback)';
    }
    return 'Initializing IPC...';
  });

  const toolbarPlaceholders: readonly { label: string; wave: string }[] = [
    { label: 'Open Repo', wave: '10E.3' },
    { label: 'Refresh', wave: '10E.3' },
    { label: 'Fetch', wave: '11C.3' },
    { label: 'Pull', wave: '11C.3' },
    { label: 'Push', wave: '11C.3' },
    { label: 'Branch', wave: '11C.1' },
    { label: 'Stash', wave: '12B.4' },
  ];

  function isTextInputElement(element: Element | null): boolean {
    if (!element) {
      return false;
    }
    if (element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement) {
      return !element.readOnly && !element.disabled;
    }
    if (element instanceof HTMLElement && element.isContentEditable) {
      return true;
    }
    return false;
  }

  function resolveFocusScopeFromElement(element: Element | null): FocusScope {
    const scopeHost = element?.closest('[data-focus-scope]');
    const rawScope = scopeHost?.getAttribute('data-focus-scope') ?? null;
    if (rawScope && VALID_FOCUS_SCOPES.has(rawScope as FocusScope)) {
      return rawScope as FocusScope;
    }
    return 'working_copy';
  }

  function syncFocusFromDom(): { scope: FocusScope; isTextInput: boolean } {
    const active = typeof document !== 'undefined' ? document.activeElement : null;
    const isTextInput = isTextInputElement(active);
    const scope = resolveFocusScopeFromElement(active);
    actionsStore.setFocusState(scope, isTextInput);
    return { scope, isTextInput };
  }

  function buildActionContext(scope: FocusScope, isTextInput: boolean) {
    return {
      focusScope: scope,
      isTextInputFocused: isTextInput,
      hasRepo: repoStore.hasRepo,
      hasSelection: false,
      hasStagedChanges: repoStore.hasStagedChanges,
      hasUnstagedChanges: false,
      hasActiveOperation: repoStore.hasActiveOperation,
      hasUpstream: false,
      isBusy: repoStore.isBusy,
    };
  }

  function handleGlobalKeyDown(event: KeyboardEvent): void {
    const { scope, isTextInput } = syncFocusFromDom();
    void actionsStore.handleKeyDown(event, buildActionContext(scope, isTextInput));
  }

  function setThemeMode(mode: ThemeMode): void {
    themeMode = mode;
    if (typeof document === 'undefined') {
      return;
    }
    if (mode === 'auto') {
      delete document.documentElement.dataset.theme;
    } else {
      document.documentElement.dataset.theme = mode;
    }
  }

  onMount(() => {
    syncFocusFromDom();

    const unregisters = [
      actionsStore.registerHandler('view.working_copy', () => {
        activeView = 'working_copy';
        activeShellNotice = null;
      }),
      actionsStore.registerHandler('app.about', () => {
        activeShellNotice = 'Turret v0.1.0 — Cross-platform Git Client (10P Shell)';
      }),
      actionsStore.registerHandler('help.documentation', () => {
        activeShellNotice = 'Turret Documentation: Refer to docs/PROJECT_SPEC.md';
      }),
    ];

    void repoStore.bootstrapApp();

    return () => {
      for (const unregister of unregisters) {
        unregister();
      }
    };
  });
</script>

<svelte:window
  onkeydown={handleGlobalKeyDown}
  onfocusin={syncFocusFromDom}
  onfocusout={syncFocusFromDom}
/>

<div class="turret-shell" style={shellLayoutStyle}>
  <!-- 顶部工具栏与后台活动指示区 -->
  <header class="turret-toolbar" data-testid="toolbar-slot">
    <div class="toolbar-brand">
      <span class="brand-title">Turret</span>
      <span class="repo-indicator">
        {repoStore.snapshot?.worktreePath ?? 'No Repository Open'}
      </span>
    </div>

    <div class="toolbar-actions" role="toolbar" aria-label="仓库工具栏">
      {#each toolbarPlaceholders as item (item.label)}
        <button
          type="button"
          class="toolbar-btn"
          disabled
          aria-disabled="true"
          title={`未接入（计划波次 ${item.wave}）`}
        >
          {item.label}
        </button>
      {/each}
    </div>

    <div class="activity-slot" data-testid="activity-slot" aria-live="polite">
      {#if repoStore.isBusy}
        <span class="activity-pill">Working...</span>
      {:else}
        <span class="activity-idle">Idle</span>
      {/if}
    </div>
  </header>

  {#if activeShellNotice}
    <div class="shell-notice-bar" role="status">
      <span>{activeShellNotice}</span>
      <button
        type="button"
        class="notice-close-btn"
        onclick={() => {
          activeShellNotice = null;
        }}
      >
        Dismiss
      </button>
    </div>
  {/if}

  <!-- Tower 经典三栏主体区 -->
  <div class="workspace-columns" data-testid="workspace-columns">
    <!-- 左栏：严格按 Tower 顺序组织分区 -->
    <aside
      class="sidebar-column"
      data-testid="sidebar-slot"
      data-focus-scope="sidebar"
      aria-label="仓库导航侧边栏"
    >
      <nav aria-label="仓库分区导航">
        <section class="sidebar-section">
          <h2 class="sidebar-heading">WORKSPACE</h2>
          <ul class="sidebar-list">
            <li>
              <button
                type="button"
                class={[
                  'sidebar-item',
                  activeView === 'working_copy' &&
                    actionsStore.isChecked('view.working_copy') &&
                    'sidebar-item-active',
                ]}
                aria-current={actionsStore.isChecked('view.working_copy') ? 'page' : undefined}
                onclick={() =>
                  void actionsStore.dispatchAction(
                    'view.working_copy',
                    buildActionContext('sidebar', false),
                  )}
              >
                Working Copy
              </button>
            </li>
            <li>
              <button
                type="button"
                class="sidebar-item"
                disabled
                aria-disabled="true"
                title="未接入（计划波次 11B.2）"
              >
                History
              </button>
            </li>
            <li>
              <button
                type="button"
                class="sidebar-item"
                disabled
                aria-disabled="true"
                title="未接入（计划波次 12B.4）"
              >
                Stashes
              </button>
            </li>
          </ul>
        </section>

        <section class="sidebar-section">
          <h2 class="sidebar-heading">BRANCHES</h2>
          <p class="sidebar-placeholder">No repository loaded</p>
        </section>

        <section class="sidebar-section">
          <h2 class="sidebar-heading">REMOTES</h2>
          <p class="sidebar-placeholder">No remotes loaded</p>
        </section>

        <section class="sidebar-section">
          <h2 class="sidebar-heading">TAGS</h2>
          <p class="sidebar-placeholder">No tags loaded</p>
        </section>

        <section class="sidebar-section">
          <h2 class="sidebar-heading">SUBMODULES</h2>
          <p class="sidebar-placeholder">No submodules loaded</p>
        </section>
      </nav>
    </aside>

    <!-- 左-中栏分隔线 -->
    <div
      class="splitter-vertical"
      data-testid="splitter-left-center"
      role="separator"
      aria-orientation="vertical"
      aria-label="左侧栏与中栏分隔线"
    ></div>

    <!-- 中栏：Working Copy 垂直分栏（状态横幅 + 提交表单 + 变更文件列表） -->
    <main
      class="center-column"
      data-testid="center-slot"
      data-focus-scope="working_copy"
    >
      <div class="working-copy-split" data-testid="working-copy-split">
        <section
          class="status-banner-slot"
          data-testid="status-banner-slot"
          aria-label="仓库状态横幅"
        >
          {#if repoStore.snapshot}
            <span>
              HEAD: {repoStore.snapshot.headKind}
              {#if repoStore.snapshot.headBranch}
                ({repoStore.snapshot.headBranch})
              {/if}
            </span>
          {:else}
            <span class="muted-text">Working Copy — Open a local repository to inspect status.</span>
          {/if}
        </section>

        <section
          class="composer-slot"
          data-testid="composer-slot"
          data-focus-scope="composer"
          aria-label="提交信息编辑面板"
        >
          <div class="composer-fields">
            <input
              type="text"
              class="composer-input"
              bind:value={draftSubject}
              placeholder="Commit summary (Subject)"
              aria-label="Commit Subject"
              onfocus={syncFocusFromDom}
            />
            <textarea
              class="composer-textarea"
              bind:value={draftBody}
              rows={3}
              placeholder="Extended description (Body)"
              aria-label="Commit Body"
              onfocus={syncFocusFromDom}
            ></textarea>
          </div>
          <div class="composer-actions">
            <button
              type="button"
              class="action-btn"
              disabled
              aria-disabled="true"
              title="未接入（计划波次 10E.2）"
            >
              AI Generate
            </button>
            <button
              type="button"
              class="action-btn action-btn-primary"
              disabled
              aria-disabled="true"
              title="未接入（计划波次 10D.2）"
            >
              Commit
            </button>
          </div>
        </section>

        <!-- Working Copy 上下分隔线 -->
        <div
          class="splitter-horizontal"
          data-testid="splitter-working-copy"
          role="separator"
          aria-orientation="horizontal"
          aria-label="提交面板与变更文件列表分隔线"
        ></div>

        <section
          class="file-list-slot"
          data-testid="file-list-slot"
          data-focus-scope="file_list"
          aria-label="变更文件列表"
        >
          <p class="empty-state">No changed files (10P skeleton).</p>
        </section>
      </div>
    </main>

    <!-- 中-右栏分隔线 -->
    <div
      class="splitter-vertical"
      data-testid="splitter-center-right"
      role="separator"
      aria-orientation="vertical"
      aria-label="中栏与右栏分隔线"
    ></div>

    <!-- 右栏：Diff / Details 检视器与 Bootstrap 状态面板 -->
    <section
      class="right-column"
      data-testid="right-slot"
      data-focus-scope="diff_viewer"
      aria-label="Diff 与详情检视区"
    >
      <div class="diff-viewer-slot" data-testid="diff-viewer-slot">
        <h2 class="panel-heading">Bootstrap &amp; Diff Inspector</h2>
        <div class="bootstrap-card">
          {#if repoStore.bootstrap}
            <dl class="meta-grid">
              <dt>App</dt>
              <dd>
                {repoStore.bootstrap.appName} v{repoStore.bootstrap.appVersion}
              </dd>
              <dt>Platform</dt>
              <dd>
                {repoStore.bootstrap.platform} ({repoStore.bootstrap.arch})
              </dd>
              <dt>Git</dt>
              <dd>
                {repoStore.bootstrap.gitAvailable
                  ? repoStore.bootstrap.gitVersion ?? 'Available'
                  : 'Unavailable'}
              </dd>
              <dt>Diff Limits</dt>
              <dd>
                {repoStore.bootstrap.diffThresholds.maxDiffLines} lines /
                {repoStore.bootstrap.diffThresholds.maxDiffBytes} bytes /
                {repoStore.bootstrap.diffThresholds.maxDiffLineChars} chars
              </dd>
            </dl>
          {:else if repoStore.lastError}
            <p class="error-banner">
              [{repoStore.lastError.code}] {repoStore.lastError.message}
            </p>
          {:else}
            <p class="muted-text">
              {repoStore.isNonTauriFallback
                ? 'Running outside Tauri desktop shell. IPC runtime checks are in preview mode.'
                : 'Waiting for Tauri app_bootstrap response...'}
            </p>
          {/if}
        </div>
      </div>
    </section>
  </div>

  <!-- 底部状态栏与明暗主题切换器 -->
  <footer class="turret-statusbar" data-testid="statusbar-slot">
    <div class="statusbar-left">
      <span>{bootstrapHealthText}</span>
      <span class="statusbar-divider">|</span>
      <span>focusScope: {actionsStore.activeFocusScope}</span>
      <span class="statusbar-divider">|</span>
      <span>textInput: {actionsStore.isTextInputFocused ? 'true' : 'false'}</span>
      <span class="statusbar-divider">|</span>
      <span>stateVersion: {repoStore.stateVersion}</span>
    </div>

    <div class="theme-switcher" role="group" aria-label="界面主题切换">
      {#each ['auto', 'light', 'dark'] as mode (mode)}
        <button
          type="button"
          class={['theme-btn', themeMode === mode && 'theme-btn-active']}
          aria-pressed={themeMode === mode}
          onclick={() => setThemeMode(mode as ThemeMode)}
        >
          {mode}
        </button>
      {/each}
    </div>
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

  .turret-toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
    height: var(--toolbar-height);
    padding: 0 var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .shell-notice-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--space-1) var(--space-3);
    background: var(--bg-selected);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-sm);
  }

  .notice-close-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .toolbar-brand {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }

  .brand-title {
    font-weight: 600;
    font-size: var(--font-size-md);
  }

  .repo-indicator {
    color: var(--text-secondary);
    font-size: var(--font-size-sm);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .toolbar-actions {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }

  .toolbar-btn,
  .action-btn {
    padding: var(--space-1) var(--space-3);
    border-radius: var(--radius-sm);
    border: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-sm);
    cursor: pointer;
  }

  .toolbar-btn:disabled,
  .action-btn:disabled,
  .sidebar-item:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .action-btn-primary {
    background: var(--accent-primary);
    color: var(--accent-contrast);
    border-color: var(--accent-primary);
  }

  .activity-slot {
    font-size: var(--font-size-sm);
    color: var(--text-secondary);
  }

  .activity-pill {
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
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
    padding: var(--space-2);
    overflow-y: auto;
  }

  .sidebar-section + .sidebar-section {
    margin-top: var(--space-3);
  }

  .sidebar-heading {
    margin: 0 0 var(--space-1) var(--space-1);
    font-size: var(--font-size-xs);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-heading);
    color: var(--text-muted);
  }

  .sidebar-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .sidebar-item {
    width: 100%;
    text-align: left;
    padding: var(--space-1) var(--space-2);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    font-size: var(--font-size-sm);
    cursor: pointer;
  }

  .sidebar-item-active {
    background: var(--bg-selected);
    font-weight: 500;
  }

  .sidebar-placeholder {
    margin: var(--space-half) var(--space-1);
    font-size: var(--font-size-sm);
    color: var(--text-muted);
  }

  .splitter-vertical {
    width: var(--splitter-size);
    background: var(--splitter-color);
    flex-shrink: 0;
  }

  .splitter-horizontal {
    height: var(--splitter-size);
    background: var(--splitter-color);
    flex-shrink: 0;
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
    padding: var(--space-2) var(--space-3);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    font-size: var(--font-size-sm);
  }

  .composer-slot {
    flex: 0 0 calc(var(--working-copy-composer-ratio) * 100%);
    min-height: var(--composer-min-height);
    padding: var(--space-3);
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    background: var(--bg-panel);
  }

  .composer-fields {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .composer-input,
  .composer-textarea {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
  }

  .composer-input:focus,
  .composer-textarea:focus {
    outline: none;
    box-shadow: var(--focus-ring);
    border-color: var(--accent-primary);
  }

  .composer-actions {
    display: flex;
    justify-content: flex-end;
    gap: var(--space-2);
  }

  .file-list-slot {
    flex: 1;
    padding: var(--space-3);
    overflow-y: auto;
  }

  .right-column {
    flex: var(--right-ratio) 1 0%;
    min-width: var(--right-panel-min-width);
    background: var(--bg-panel);
    padding: var(--space-3);
    overflow-y: auto;
  }

  .diff-viewer-slot {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
  }

  .panel-heading {
    margin: 0;
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .bootstrap-card {
    padding: var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    font-size: var(--font-size-sm);
  }

  .meta-grid {
    display: grid;
    grid-template-columns: var(--meta-label-width) 1fr;
    gap: var(--space-1) var(--space-3);
    margin: 0;
  }

  .meta-grid dt {
    color: var(--text-muted);
    font-weight: 500;
  }

  .meta-grid dd {
    margin: 0;
    font-family: var(--font-mono);
    word-break: break-word;
  }

  .error-banner {
    margin: 0;
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .empty-state,
  .muted-text {
    margin: 0;
    color: var(--text-muted);
    font-size: var(--font-size-sm);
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

  .statusbar-left {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    overflow: hidden;
    white-space: nowrap;
  }

  .statusbar-divider {
    color: var(--border-strong);
  }

  .theme-switcher {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }

  .theme-btn {
    padding: var(--space-hairline) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    cursor: pointer;
    text-transform: capitalize;
  }

  .theme-btn-active {
    background: var(--accent-primary);
    color: var(--accent-contrast);
    border-color: var(--accent-primary);
  }
</style>
