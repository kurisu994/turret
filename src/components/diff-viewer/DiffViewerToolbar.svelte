<script lang="ts">
  // Diff 检视器顶部工具条子组件：展示文件标题/类型/语言/重命名/权限元信息、双基准语义标识与视图/忽略空白控制
  import type { DiffBasis, DiffResponse } from '$lib/ipc';
  import type { DiffHeaderMetaSummary, DiffViewMode } from './diffViewerModel';
  import {
    describeDiffBasis,
    type DiffBasisAvailability,
    type DiffBasisDescriptor,
  } from './diffBasisModel';

  interface DiffViewerToolbarProps {
    headerMeta: DiffHeaderMetaSummary | null;
    activeDiff: DiffResponse | null;
    highlightLanguage: string;
    fallbackPathTitle: string | null;
    activeBasis: DiffBasis;
    isBasisSwitchable: boolean;
    basisAvailability?: DiffBasisAvailability;
    activeViewMode: DiffViewMode;
    activeIgnoreWhitespace: boolean;
    onSelectBasis: (nextBasis: DiffBasis) => void;
    onSelectViewMode: (nextMode: DiffViewMode) => void;
    onToggleIgnoreWhitespace: () => void;
  }

  let {
    headerMeta,
    activeDiff,
    highlightLanguage,
    fallbackPathTitle,
    activeBasis,
    isBasisSwitchable,
    basisAvailability = {
      hasStaged: false,
      hasUnstaged: false,
      isConflicted: false,
      isPartiallyStaged: false,
    },
    activeViewMode,
    activeIgnoreWhitespace,
    onSelectBasis,
    onSelectViewMode,
    onToggleIgnoreWhitespace,
  }: DiffViewerToolbarProps = $props();

  const unstagedDesc = describeDiffBasis('Unstaged');
  const stagedDesc = describeDiffBasis('Staged');
  const activeBasisDesc = $derived<DiffBasisDescriptor>(describeDiffBasis(activeBasis));
</script>

<!-- 顶部 Diff 工具条：文件标题、元信息、双基准切换、视图模式与忽略空白开关 -->
<header class="diff-toolbar" data-testid="diff-viewer-toolbar">
  <div class="diff-file-identity">
    {#if headerMeta !== null}
      <div class="file-title-row">
        <strong class="file-title" data-testid="diff-file-title">{headerMeta.title}</strong>
        <span class="kind-badge" data-testid="diff-kind-badge">{headerMeta.kindLabel}</span>
        {#if activeDiff !== null && activeDiff.kind === 'Text' && highlightLanguage}
          <span class="lang-badge" data-testid="diff-lang-badge">
            {highlightLanguage}
          </span>
        {/if}
      </div>
      <div class="file-meta-row">
        <span class="file-path" data-testid="diff-file-path">{headerMeta.displayPath}</span>
        {#if headerMeta.renameText !== null}
          <span class="meta-pill meta-pill-rename" data-testid="diff-meta-rename">
            重命名: {headerMeta.renameText}
          </span>
        {/if}
        {#if headerMeta.modeChangeText !== null}
          <span class="meta-pill meta-pill-mode" data-testid="diff-meta-mode">
            权限: {headerMeta.modeChangeText}
          </span>
        {/if}
      </div>
    {:else if fallbackPathTitle !== null}
      <div class="file-title-row">
        <strong class="file-title" data-testid="diff-file-title">{fallbackPathTitle}</strong>
      </div>
    {:else}
      <div class="file-title-row">
        <strong class="file-title file-title-muted" data-testid="diff-file-title">
          未选择变更文件
        </strong>
      </div>
    {/if}
  </div>

  <div class="diff-toolbar-controls">
    <!-- 双基准切换（Unstaged: Worktree vs Index / Staged: Index vs HEAD） -->
    {#if isBasisSwitchable}
      <div class="segmented-group" role="group" aria-label="Diff 对比基准">
        <button
          type="button"
          class={['segmented-btn', activeBasis === 'Unstaged' && 'segmented-btn-active']}
          data-testid="diff-basis-unstaged"
          data-has-changes={basisAvailability.hasUnstaged ? 'true' : 'false'}
          aria-pressed={activeBasis === 'Unstaged'}
          title={unstagedDesc.tooltip}
          onclick={() => onSelectBasis('Unstaged')}
        >
          {#if basisAvailability.hasUnstaged}
            <span class="basis-dot basis-dot-unstaged" aria-hidden="true"></span>
          {/if}
          <span>{unstagedDesc.shortLabel}</span>
          <span class="basis-code-hint">{unstagedDesc.codeLabel}</span>
        </button>
        <button
          type="button"
          class={['segmented-btn', activeBasis === 'Staged' && 'segmented-btn-active']}
          data-testid="diff-basis-staged"
          data-has-changes={basisAvailability.hasStaged ? 'true' : 'false'}
          aria-pressed={activeBasis === 'Staged'}
          title={stagedDesc.tooltip}
          onclick={() => onSelectBasis('Staged')}
        >
          {#if basisAvailability.hasStaged}
            <span class="basis-dot basis-dot-staged" aria-hidden="true"></span>
          {/if}
          <span>{stagedDesc.shortLabel}</span>
          <span class="basis-code-hint">{stagedDesc.codeLabel}</span>
        </button>
      </div>
    {:else}
      <span class="readonly-basis-badge" data-testid="diff-basis-commit">Commit</span>
    {/if}

    <!-- 视图切换：Unified / Split（为 12A.3 SplitDiff 预留） -->
    <div class="segmented-group" role="group" aria-label="Diff 展示模式">
      <button
        type="button"
        class={['segmented-btn', activeViewMode === 'unified' && 'segmented-btn-active']}
        data-testid="diff-view-unified"
        aria-pressed={activeViewMode === 'unified'}
        onclick={() => onSelectViewMode('unified')}
      >
        Unified
      </button>
      <button
        type="button"
        class={['segmented-btn', activeViewMode === 'split' && 'segmented-btn-active']}
        data-testid="diff-view-split"
        aria-pressed={activeViewMode === 'split'}
        onclick={() => onSelectViewMode('split')}
      >
        Split
      </button>
    </div>

    <!-- Ignore Whitespace 开关 -->
    <button
      type="button"
      class={['toggle-btn', activeIgnoreWhitespace && 'toggle-btn-active']}
      data-testid="diff-ignore-whitespace-toggle"
      aria-pressed={activeIgnoreWhitespace}
      title="忽略行内空白变更（开启期间仅阅读，不执行局部 Patch 写入）"
      onclick={onToggleIgnoreWhitespace}
    >
      Ignore Whitespace
    </button>
  </div>
</header>

{#if isBasisSwitchable}
  <div
    class={[
      'diff-basis-context-bar',
      activeBasis === 'Staged' ? 'diff-basis-bar-staged' : 'diff-basis-bar-unstaged',
    ]}
    data-testid="diff-basis-context-bar"
    data-active-basis={activeBasis}
    data-partial-staged={basisAvailability.isPartiallyStaged ? 'true' : 'false'}
  >
    <span class="basis-context-primary" data-testid="diff-basis-context-label">
      {activeBasisDesc.shortLabel} ({activeBasisDesc.rangeLabel})
    </span>
    <span class="basis-context-scope" data-testid="diff-basis-context-scope">
      {activeBasisDesc.commitScopeLabel}
    </span>
    {#if basisAvailability.isPartiallyStaged}
      <span
        class="dual-basis-badge"
        data-testid="diff-dual-basis-badge"
        title="该文件同时包含已暂存（Index vs HEAD）与未暂存（Worktree vs Index）更改，可切换双基准分别核对"
      >
        双侧变更 · 可切换核对
      </span>
    {/if}
  </div>
{/if}

<style>
  .diff-toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1-5) var(--space-2);
    min-height: var(--toolbar-height);
    padding: var(--space-1-5) var(--details-pad-x);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
    min-width: 0;
  }

  .diff-file-identity {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: min(100%, var(--details-toolbar-identity-min-width));
    flex: 1 1 var(--details-toolbar-identity-min-width);
  }

  .file-title-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .file-title {
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .file-title-muted {
    color: var(--text-muted);
    font-weight: 500;
  }

  .kind-badge,
  .lang-badge,
  .readonly-basis-badge {
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    border: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    white-space: nowrap;
    flex-shrink: 0;
  }

  .file-meta-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .file-path {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    min-width: 0;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .meta-pill {
    padding: var(--space-half) var(--space-1);
    border-radius: var(--radius-sm);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    background: var(--bg-surface);
    color: var(--text-secondary);
    border: var(--space-hairline) solid var(--border-subtle);
    max-width: 100%;
    overflow-wrap: anywhere;
  }

  .meta-pill-rename {
    background: var(--bg-selected);
    color: var(--text-primary);
  }

  .meta-pill-mode {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .diff-toolbar-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5);
    min-width: 0;
    max-width: 100%;
    flex-shrink: 0;
  }

  .segmented-group {
    display: inline-flex;
    align-items: center;
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    overflow: hidden;
    background: var(--bg-surface);
    max-width: 100%;
  }

  .segmented-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-2);
    border: none;
    background: transparent;
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
  }

  .basis-code-hint {
    opacity: 0.78;
    font-family: var(--font-mono);
  }

  .basis-dot {
    width: var(--space-1-5);
    height: var(--space-1-5);
    border-radius: var(--radius-pill);
    flex-shrink: 0;
  }

  .basis-dot-staged {
    background: var(--wc-staged-text);
  }

  .basis-dot-unstaged {
    background: var(--wc-partial-border);
  }

  .segmented-btn-active .basis-dot-staged,
  .segmented-btn-active .basis-dot-unstaged {
    background: var(--accent-contrast);
  }

  .diff-basis-context-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5) var(--space-2);
    padding: var(--wc-diff-basis-bar-pad-y) var(--wc-diff-basis-bar-pad-x);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
    min-width: 0;
  }

  .diff-basis-bar-staged {
    background: var(--wc-basis-staged-bg);
    border-bottom-color: var(--wc-basis-staged-border);
    color: var(--wc-basis-staged-text);
  }

  .diff-basis-bar-unstaged {
    background: var(--wc-basis-unstaged-bg);
    border-bottom-color: var(--wc-basis-unstaged-border);
    color: var(--wc-basis-unstaged-text);
  }

  .basis-context-primary {
    font-weight: 600;
    white-space: nowrap;
  }

  .basis-context-scope {
    opacity: 0.9;
  }

  .dual-basis-badge {
    margin-left: auto;
    padding: 0 var(--space-1-5);
    border: var(--space-hairline) solid var(--wc-partial-border);
    border-radius: var(--radius-pill);
    background: var(--wc-partial-bg);
    color: var(--wc-partial-text);
    font-weight: 600;
    white-space: nowrap;
  }

  .segmented-btn + .segmented-btn {
    border-left: var(--space-hairline) solid var(--border-subtle);
  }

  .segmented-btn:hover {
    background: var(--bg-surface-hover);
    color: var(--text-primary);
  }

  .segmented-btn-active {
    background: var(--accent-primary);
    color: var(--accent-contrast);
    font-weight: 600;
  }

  .segmented-btn-active:hover {
    background: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .toggle-btn {
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .toggle-btn:hover {
    background: var(--bg-surface-hover);
  }

  .toggle-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
    color: var(--text-primary);
    font-weight: 600;
  }

  .segmented-btn:focus-visible,
  .toggle-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }
</style>
