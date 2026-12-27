<script lang="ts">
  // Open Quickly 头部、搜索输入框与错误横幅子组件：无外层包裹节点，直接作为 .open-quickly-dialog 的子元素渲染
  interface OpenQuicklySearchHeaderProps {
    titleId: string;
    inputId: string;
    listboxId: string;
    activeOptionId: string | undefined;
    shortcutBadgeText: string;
    query: string;
    submitting: boolean;
    browsingDirectory?: boolean;
    errorMessage: string | null;
    onClose: () => void;
    onSubmit: (event: SubmitEvent) => void;
    onKeyDown: (event: KeyboardEvent) => void;
    onQueryInput: (value: string) => void;
    onBrowseDirectory?: () => void;
    onInputMount: (el: HTMLInputElement | null) => void;
  }

  let {
    titleId,
    inputId,
    listboxId,
    activeOptionId,
    shortcutBadgeText,
    query,
    submitting,
    browsingDirectory = false,
    errorMessage,
    onClose,
    onSubmit,
    onKeyDown,
    onQueryInput,
    onBrowseDirectory = undefined,
    onInputMount,
  }: OpenQuicklySearchHeaderProps = $props();
</script>

<header class="oq-header">
  <span id={titleId} class="oq-title">Open Quickly</span>
  <span class="oq-header-right">
    <kbd class="oq-shortcut">{shortcutBadgeText}</kbd>
    <button
      type="button"
      class="oq-close-btn"
      data-testid="open-quickly-close-btn"
      onclick={onClose}
    >
      Esc
    </button>
  </span>
</header>

<form class="oq-form" data-testid="open-quickly-form" onsubmit={onSubmit}>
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
        onInputMount(node);
        return () => {
          onInputMount(null);
        };
      }}
      onkeydown={onKeyDown}
      oninput={(event) => onQueryInput(event.currentTarget.value)}
    />
    {#if onBrowseDirectory}
      <button
        type="button"
        class="oq-browse-btn"
        data-testid="open-quickly-browse-btn"
        title="打开系统文件夹选择器浏览本地 Git 仓库"
        aria-label="浏览本地文件夹并打开仓库"
        disabled={submitting || browsingDirectory}
        onclick={onBrowseDirectory}
      >
        <svg
          class="oq-browse-icon"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.5"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <path d="M2.5 4.25A1.25 1.25 0 0 1 3.75 3h2.6l1.3 1.5h4.6a1.25 1.25 0 0 1 1.25 1.25v6a1.25 1.25 0 0 1-1.25 1.25h-8.5A1.25 1.25 0 0 1 2.5 11.75v-7.5Z" />
        </svg>
        <span>{browsingDirectory ? '打开中…' : '浏览文件夹…'}</span>
      </button>
    {/if}
  </div>
</form>

{#if errorMessage}
  <div class="oq-error" role="alert" data-testid="open-quickly-error">
    {errorMessage}
  </div>
{/if}

<style>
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

  .oq-browse-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .oq-browse-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .oq-browse-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .oq-browse-btn:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .oq-browse-icon {
    width: 13px;
    height: 13px;
    flex-shrink: 0;
    color: var(--text-secondary);
  }

  .oq-error {
    padding: var(--space-2) var(--space-3);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }
</style>
