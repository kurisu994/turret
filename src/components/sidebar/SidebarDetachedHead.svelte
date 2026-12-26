<script lang="ts">
  // 侧栏分离头（Detached HEAD）专属状态条目：清晰标识当前游离提交、脏状态、点击/键盘浏览历史与建分支入口，绝不渲染虚假上下游跟踪差值
  import type { SidebarDetachedHeadInfo } from './detached-head-model';

  let {
    info,
    dirty = false,
    isSelected = false,
    testId = 'sidebar-detached-head',
    onBrowse = undefined,
    onCreateBranchAtHead = undefined,
    onContextMenu = undefined,
  }: {
    info: SidebarDetachedHeadInfo;
    dirty?: boolean;
    isSelected?: boolean;
    testId?: string;
    onBrowse?: (source: 'click' | 'keyboard') => void;
    onCreateBranchAtHead?: (headOid: string) => void;
    onContextMenu?: (anchor: { clientX: number; clientY: number }) => void;
  } = $props();

  let triggerElement = $state<HTMLButtonElement | null>(null);

  const triggerAriaLabel = $derived.by<string>(() => {
    const parts = [info.ariaLabel];
    if (isSelected) {
      parts.push('正在浏览');
    }
    if (onBrowse) {
      parts.push('点击或按回车/空格查看当前分离头提交历史');
    }
    if (onContextMenu) {
      parts.push('右键或按菜单键查看分离头操作');
    }
    return parts.join('，');
  });

  /** 侧栏视觉展示文本：紧邻轻量「分离头」状态标识直接展示 7 位短哈希，完整说明保留在 title 与 aria-label 中 */
  const displayShortLabel = $derived<string>(info.shortOid ?? 'HEAD');

  const triggerTitle = $derived<string>(
    onBrowse
      ? `点击查看当前分离头提交历史 · ${info.label}`
      : info.ariaLabel,
  );

  function resolveKeyboardAnchor(): { clientX: number; clientY: number } {
    if (
      triggerElement !== null &&
      typeof triggerElement.getBoundingClientRect === 'function'
    ) {
      try {
        const rect = triggerElement.getBoundingClientRect();
        if (
          Number.isFinite(rect.left) &&
          Number.isFinite(rect.top) &&
          (rect.left !== 0 || rect.top !== 0 || rect.width !== 0 || rect.height !== 0)
        ) {
          return {
            clientX: Math.max(0, Math.round(rect.left + Math.min(rect.width * 0.5, 48))),
            clientY: Math.max(0, Math.round(rect.bottom || rect.top + rect.height)),
          };
        }
      } catch {
        return { clientX: 0, clientY: 0 };
      }
    }
    return { clientX: 0, clientY: 0 };
  }

  function handleContextMenu(event: MouseEvent): void {
    if (!onContextMenu) {
      return;
    }
    event.preventDefault?.();
    onContextMenu({
      clientX:
        typeof event.clientX === 'number' && Number.isFinite(event.clientX)
          ? event.clientX
          : 0,
      clientY:
        typeof event.clientY === 'number' && Number.isFinite(event.clientY)
          ? event.clientY
          : 0,
    });
  }

  function handleBrowseClick(): void {
    onBrowse?.('click');
  }

  function handleKeyDown(event: KeyboardEvent): void {
    if (event.defaultPrevented) {
      return;
    }
    if (
      onContextMenu &&
      (event.key === 'ContextMenu' ||
        ((event.key === 'F10' || event.code === 'F10') && event.shiftKey))
    ) {
      event.preventDefault?.();
      event.stopPropagation?.();
      onContextMenu(resolveKeyboardAnchor());
      return;
    }
    if (
      onBrowse &&
      !event.metaKey &&
      !event.ctrlKey &&
      !event.altKey &&
      (event.key === 'Enter' ||
        event.key === ' ' ||
        event.key === 'Spacebar' ||
        event.code === 'Space')
    ) {
      // 阻止浏览器默认滚动与空格释放时的二次 click 触发，避免重复调用浏览回调
      event.preventDefault?.();
      event.stopPropagation?.();
      onBrowse('keyboard');
    }
  }

  function handleCreateBranchClick(event: MouseEvent): void {
    event.stopPropagation?.();
    if (!info.canCreateBranch || info.fullOid === null || !onCreateBranchAtHead) {
      return;
    }
    onCreateBranchAtHead(info.fullOid);
  }

  function handleCreateBranchKeyDown(event: KeyboardEvent): void {
    if (
      event.key === 'Enter' ||
      event.key === ' ' ||
      event.key === 'Spacebar' ||
      event.code === 'Space'
    ) {
      // 防止「建分支」按钮上的键盘激活事件冒泡到外层侧栏导航树误触发分区折叠
      event.stopPropagation?.();
    }
  }
</script>

<div class="detached-head-host">
<div
  class={['detached-head-card', isSelected && 'detached-head-card-selected']}
  role="status"
  aria-label={info.ariaLabel}
  data-testid={testId}
  data-detached-head="true"
  data-head-oid={info.fullOid ?? undefined}
  data-has-upstream="false"
  data-browsing={isSelected ? 'true' : undefined}
  data-dirty={dirty ? 'true' : 'false'}
  title={triggerTitle}
>
  <button
    {@attach (node) => {
      triggerElement = node;
      return () => {
        triggerElement = null;
      };
    }}
    type="button"
    class={[
      'detached-head-trigger',
      onBrowse && 'detached-head-trigger-interactive',
      isSelected && 'detached-head-trigger-selected',
    ]}
    data-testid={`${testId}-trigger`}
    data-node-id="detached:HEAD"
    data-browsing={isSelected ? 'true' : undefined}
    aria-pressed={onBrowse ? isSelected : undefined}
    aria-label={triggerAriaLabel}
    title={triggerTitle}
    onclick={handleBrowseClick}
    oncontextmenu={handleContextMenu}
    onkeydown={handleKeyDown}
  >
    <svg
      class="detached-head-icon"
      width="13"
      height="13"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      stroke-width="1.5"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <path d="M8 2.25 14 13H2L8 2.25Z" />
      <path d="M8 6.25v3" />
      <circle cx="8" cy="11.2" r="0.6" fill="currentColor" stroke="none" />
    </svg>

    <span class="detached-head-badges">
      <span
        class="detached-head-pill"
        data-testid={`${testId}-badge`}
        title="分离头状态：未检出任何本地分支，无上游跟踪"
      >
        分离头
      </span>
    </span>

    <span
      class="detached-head-label"
      data-testid={`${testId}-label`}
      title={info.ariaLabel}
    >
      {displayShortLabel}
    </span>

    {#if dirty}
      <span
        class="detached-dirty-mark"
        data-testid={`${testId}-dirty`}
        title="当前工作区存在未提交改动"
        aria-label="当前工作区存在未提交改动"
      >
        *
      </span>
    {/if}
  </button>

  {#if onCreateBranchAtHead && info.fullOid !== null}
    <button
      type="button"
      class="detached-create-btn"
      data-testid={`${testId}-create-branch`}
      disabled={!info.canCreateBranch}
      aria-label={info.shortOid
        ? `基于分离头提交 ${info.shortOid} 创建本地分支`
        : '基于当前分离头创建本地分支'}
      title={info.canCreateBranch
        ? '基于当前分离头提交创建新本地分支'
        : '当前状态暂不可创建新分支'}
      onclick={handleCreateBranchClick}
      onkeydown={handleCreateBranchKeyDown}
    >
      建分支
    </button>
  {/if}
</div>
</div>

<style>
  .detached-head-host {
    container-type: inline-size;
    container-name: sidebar-detached-head;
    width: 100%;
    min-width: 0;
  }

  .detached-head-card {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: var(--sidebar-detached-card-wrap);
    gap: var(--sidebar-row-inner-gap);
    min-width: 0;
    padding: var(--space-half) var(--sidebar-detached-card-pad-end) var(--space-half) var(--space-1);
    margin-bottom: var(--space-half);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    box-shadow: inset var(--sidebar-indicator-width) 0 0 var(--sidebar-detached-border);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    box-sizing: border-box;
  }

  .detached-head-card-selected {
    background: var(--bg-selected);
    box-shadow:
      inset var(--sidebar-indicator-width) 0 0 var(--accent-primary),
      inset 0 0 0 var(--space-hairline) var(--sidebar-selected-border);
  }

  .detached-head-trigger {
    display: inline-flex;
    align-items: center;
    gap: var(--sidebar-row-inner-gap);
    flex: 1 1 var(--sidebar-detached-trigger-basis);
    min-width: 0;
    overflow: hidden;
    padding: var(--space-hairline) var(--space-half);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: inherit;
    font-family: inherit;
    font-size: inherit;
    line-height: inherit;
    text-align: left;
    cursor: default;
  }

  .detached-head-trigger-interactive {
    cursor: pointer;
  }

  .detached-head-trigger-interactive:hover {
    background: var(--bg-surface-hover);
  }

  .detached-head-trigger-selected {
    background: var(--bg-selected);
    color: var(--text-primary);
  }

  .detached-head-trigger-selected:hover {
    background: var(--bg-selected);
  }

  .detached-head-trigger:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .detached-head-icon {
    display: var(--sidebar-detached-icon-display);
    flex-shrink: 0;
    color: var(--sidebar-detached-text);
  }

  .detached-head-label {
    flex: 0 0 auto;
    flex-shrink: 0;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-weight: 600;
  }

  .detached-head-badges {
    display: inline-flex;
    align-items: center;
    gap: var(--sidebar-badge-gap);
    flex-shrink: 0;
  }

  .detached-head-pill {
    flex-shrink: 0;
    padding: 0 var(--sidebar-detached-pill-pad-x);
    border: var(--space-hairline) solid var(--sidebar-detached-border);
    border-radius: var(--radius-sm);
    background: var(--sidebar-detached-bg);
    color: var(--sidebar-detached-text);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .detached-dirty-mark {
    flex-shrink: 0;
    padding: 0 var(--sidebar-badge-pad-x);
    border-radius: var(--radius-pill);
    background: var(--sidebar-detached-bg);
    color: var(--sidebar-detached-text);
    font-family: var(--font-mono);
    font-weight: 700;
    white-space: nowrap;
  }

  .detached-create-btn {
    flex-shrink: 0;
    padding: var(--space-hairline) var(--space-1);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .detached-create-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--sidebar-detached-border);
  }

  .detached-create-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .detached-create-btn:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }
</style>
