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
    errorMessage: string | null;
    onClose: () => void;
    onSubmit: (event: SubmitEvent) => void;
    onKeyDown: (event: KeyboardEvent) => void;
    onQueryInput: (value: string) => void;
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
    errorMessage,
    onClose,
    onSubmit,
    onKeyDown,
    onQueryInput,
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

  .oq-error {
    padding: var(--space-2) var(--space-3);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }
</style>
