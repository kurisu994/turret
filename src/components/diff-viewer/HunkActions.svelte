<script lang="ts">
  // Diff Hunk 头部局部写入操作组件（12B.3）：
  // - Unstaged 基准仅呈现「暂存区块（Stage）」与「丢弃区块（Discard）」；
  // - Staged 基准仅呈现「取消暂存（Unstage）」；
  // - Commit 只读基准不渲染任何局部写入按钮；
  // - Ignore Whitespace 开启时禁用全部写入按钮并展示清晰中文提示，绝不发起写入回调。
  import { onDestroy } from 'svelte';
  import type { DiffBasis, HunkAction } from '$lib/ipc';
  import {
    IGNORE_WHITESPACE_HUNK_BLOCK_MESSAGE,
    buildHunkActionItems,
    type HunkActionItem,
  } from './hunkActionsModel';

  interface HunkActionsProps {
    /** 当前 Diff 对比基准（Unstaged / Staged / Commit） */
    basis: DiffBasis;
    /** 当前 Hunk 唯一标识（如 hunk-0） */
    hunkId: string;
    /** 当前 Hunk 序号（0-based） */
    hunkIndex: number;
    /** 当前 Hunk 头部可读标题（用于无障碍标签） */
    hunkTitle: string;
    /** 可选完整 Diff 身份键（用于销毁/作废旧按钮监听器，防切文件/切仓错写，R2-P1-01） */
    identityKey?: string;
    /** 是否开启忽略空白模式（开启时强制禁用全部写入按钮） */
    ignoreWhitespace?: boolean;
    /** 当前是否处于写入中或全局忙碌态 */
    busy?: boolean;
    /** 当前 Hunk 正在执行中的动作（用于加载态文案） */
    pendingAction?: HunkAction | null;
    /** 可选额外禁用原因 */
    disabledReason?: string | null;
    /** 可选当前文件真实允许的 Hunk 动作子集（用于未跟踪文件隐藏必拒 Discard 等场景） */
    allowedActions?: readonly HunkAction[];
    /** 可选未跟踪文件改用文件右键移入废纸篓的中文引导提示 */
    untrackedDiscardHint?: string | null;
    /** 点击 Hunk 动作回调 */
    onTriggerAction: (action: HunkAction) => void;
  }

  let {
    basis,
    hunkId,
    hunkIndex,
    hunkTitle,
    identityKey = undefined,
    ignoreWhitespace = false,
    busy = false,
    pendingAction = null,
    disabledReason = null,
    allowedActions = undefined,
    untrackedDiscardHint = null,
    onTriggerAction,
  }: HunkActionsProps = $props();

  // 非响应式存活标记与身份键快照：组件卸载或身份切换后立即作废所有旧按钮点击监听器（R2-P1-01）
  let componentAlive = true;
  let liveIdentityKey = '';

  onDestroy(() => {
    componentAlive = false;
    liveIdentityKey = '';
  });

  const effectiveIdentityKey = $derived<string>(
    identityKey !== undefined && identityKey.length > 0
      ? identityKey
      : `${basis}|${hunkId}|${hunkIndex}`,
  );

  $effect.pre(() => {
    liveIdentityKey = effectiveIdentityKey;
  });

  const items = $derived<HunkActionItem[]>(
    buildHunkActionItems({
      basis,
      hunkTitle,
      ignoreWhitespace,
      busy,
      pendingAction,
      disabledReason,
      allowedActions,
    }),
  );

  /**
   * 按钮点击统一处理器（无任何模板内联 $derived 捕获，R2-P1-01）：
   * - 组件卸载后第一时间凭非响应式 componentAlive 退出，杜绝 derived_inert 与旧监听器触发；
   * - 从按钮固化的 data-hunk-identity-key / data-hunk-action 属性核验身份一致性，绝不向新目标错派。
   */
  function handleActionButtonClick(event: MouseEvent): void {
    event.stopPropagation();
    if (!componentAlive) {
      return;
    }
    const targetEl = event.currentTarget;
    if (
      targetEl === null ||
      typeof targetEl !== 'object' ||
      typeof Reflect.get(targetEl, 'getAttribute') !== 'function'
    ) {
      return;
    }
    const getAttr = Reflect.get(targetEl, 'getAttribute') as (
      name: string,
    ) => string | null;
    const rawAction = getAttr.call(targetEl, 'data-hunk-action');
    const rawBoundKey = getAttr.call(targetEl, 'data-hunk-identity-key');
    if (
      (rawAction !== 'Stage' &&
        rawAction !== 'Unstage' &&
        rawAction !== 'Discard') ||
      rawBoundKey === null ||
      (liveIdentityKey !== '' && rawBoundKey !== liveIdentityKey) ||
      rawBoundKey !== effectiveIdentityKey
    ) {
      return;
    }
    const currentItem = items.find((candidate) => candidate.action === rawAction);
    if (
      ignoreWhitespace ||
      busy ||
      currentItem === undefined ||
      currentItem.disabled
    ) {
      return;
    }
    onTriggerAction(rawAction);
  }
</script>

{#if items.length > 0}
  <div
    class="hunk-actions"
    role="group"
    aria-label={`区块操作：${hunkTitle}`}
    data-testid={`hunk-actions-${hunkIndex}`}
    data-hunk-actions="true"
    data-hunk-id={hunkId}
    data-hunk-index={hunkIndex}
    data-basis={basis}
    data-ignore-whitespace={ignoreWhitespace ? 'true' : 'false'}
  >
    {#if ignoreWhitespace}
      <span
        class="hunk-ignore-ws-hint"
        data-testid={`hunk-ignore-whitespace-hint-${hunkIndex}`}
        title={IGNORE_WHITESPACE_HUNK_BLOCK_MESSAGE}
      >
        忽略空白禁写
      </span>
    {:else if untrackedDiscardHint}
      <span
        class="hunk-untracked-guide"
        data-testid={`hunk-untracked-discard-hint-${hunkIndex}`}
        title={untrackedDiscardHint}
      >
        丢弃请右键移入废纸篓
      </span>
    {/if}

    {#key effectiveIdentityKey}
      {#each items as item (item.action)}
        <button
          type="button"
          class={[
            'hunk-action-btn',
            item.destructive && 'hunk-action-btn-destructive',
            pendingAction === item.action && 'hunk-action-btn-pending',
          ]}
          disabled={item.disabled}
          aria-disabled={item.disabled ? 'true' : undefined}
          aria-busy={pendingAction === item.action ? 'true' : undefined}
          aria-label={item.ariaLabel}
          title={item.disabledReason ?? item.label}
          data-testid={`hunk-action-${item.action.toLowerCase()}-${hunkIndex}`}
          data-hunk-action={item.action}
          data-hunk-identity-key={effectiveIdentityKey}
          data-hunk-id={hunkId}
          data-hunk-index={hunkIndex}
          data-basis={basis}
          onclick={handleActionButtonClick}
        >
          {pendingAction === item.action ? item.pendingLabel : item.label}
        </button>
      {/each}
    {/key}
  </div>
{/if}

<style>
  .hunk-actions {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    margin-left: auto;
    flex-shrink: 0;
  }

  .hunk-ignore-ws-hint {
    display: var(--split-hunk-hint-display, inline-flex);
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    white-space: nowrap;
  }

  .hunk-untracked-guide {
    display: var(--split-hunk-hint-display, inline-flex);
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--details-hint-pill-bg);
    color: var(--details-hint-pill-text);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    white-space: nowrap;
  }

  .hunk-action-btn {
    padding: 0 var(--space-1-5);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    cursor: pointer;
    white-space: nowrap;
  }

  .hunk-action-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--accent-primary);
  }

  .hunk-action-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .hunk-action-btn:disabled {
    opacity: 0.5;
    color: var(--text-muted);
    cursor: not-allowed;
  }

  .hunk-action-btn-destructive:not(:disabled) {
    color: var(--status-error-text);
    border-color: var(--branch-risk-high-border);
  }

  .hunk-action-btn-destructive:hover:not(:disabled) {
    background: var(--status-error-bg);
    border-color: var(--status-error-text);
  }

  .hunk-action-btn-pending {
    opacity: 0.75;
  }
</style>
