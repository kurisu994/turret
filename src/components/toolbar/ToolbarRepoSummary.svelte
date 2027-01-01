<script lang="ts">
  // 工具栏左侧仓库与当前分支常驻摘要区：仓库名、HEAD 分支/分离头/未提交分支、进行中操作与冲突数徽标
  import {
    splitSlashedBranchDisplay,
    type ToolbarRepoSummary,
  } from './Toolbar.types';

  interface ToolbarRepoSummaryProps {
    repoSummary: ToolbarRepoSummary;
    /** 书签视图等工具栏右侧宽裕场景下放宽仓库名上限，避免短仓名被压断 */
    relaxedWidth?: boolean;
    /** 点击仓库摘要胶囊时唤起快速切换面板（Open Quickly）的可选回调 */
    onTriggerQuickSwitch?: () => void;
    /** 快速切换快捷键展示文案（例如 Cmd+Shift+O / Ctrl+O） */
    quickSwitchShortcutLabel?: string;
    /** 同栏弹窗（如新建分支对话框）打开期间隔离背景交互 */
    inert?: boolean;
  }

  let {
    repoSummary,
    relaxedWidth = false,
    onTriggerQuickSwitch = undefined,
    quickSwitchShortcutLabel = undefined,
    inert = false,
  }: ToolbarRepoSummaryProps = $props();

  /** 依据 HEAD 类型生成非颜色依赖的中文语义前缀 */
  const headKindPrefix = $derived.by<string>(() => {
    switch (repoSummary.headKind) {
      case 'Detached':
        return '分离头';
      case 'Unborn':
        return '初始';
      case 'Normal':
        return '分支';
      default:
        return '';
    }
  });

  /** 视觉展示值：分离头场景去掉与中文「分离头」前缀重复的 Detached @ 冗余文本，直接展示 7 位短哈希 */
  const displayHeadValue = $derived.by<string>(() => {
    const raw = repoSummary.headLabel ?? '';
    if (repoSummary.headKind !== 'Detached') {
      return raw;
    }
    const trimmed = raw.trim();
    const match = /^Detached\s*@\s*(\S+)/i.exec(trimmed);
    if (match && match[1]) {
      return match[1];
    }
    if (/^Detached\s+HEAD$/i.test(trimmed)) {
      return 'HEAD';
    }
    return trimmed;
  });

  /** 对常规带斜杠分支名按最后斜杠拆段，受限时优先保留末段名称可辨认 */
  const slashedHeadSegments = $derived<{ prefix: string; leaf: string } | null>(
    repoSummary.headKind === 'Normal'
      ? splitSlashedBranchDisplay(displayHeadValue)
      : null,
  );

  /** 依据 HEAD 类型生成完整的可访问说明与悬停提示 */
  const headStatusTooltip = $derived.by<string>(() => {
    if (!repoSummary.headLabel) {
      return '';
    }
    switch (repoSummary.headKind) {
      case 'Detached':
        return `当前处于分离头状态（Detached HEAD）：${repoSummary.headLabel}`;
      case 'Unborn':
        return `当前为尚未创建首个提交的初始分支：${repoSummary.headLabel}`;
      default:
        return `当前分支：${repoSummary.headLabel}`;
    }
  });

  /** 仓库名称悬停与辅助技术说明 */
  const repoTooltip = $derived<string>(
    repoSummary.hasRepo
      ? `当前仓库：${repoSummary.repoName}${repoSummary.worktreePath ? `（${repoSummary.worktreePath}）` : ''}`
      : '未打开本地仓库，请点击打开仓库或切换到 Bookmarks 打开仓库',
  );

  /** 快速切换按钮的无障碍名称与完整悬停说明 */
  const quickSwitchHint = $derived<string>(
    quickSwitchShortcutLabel ? ` (${quickSwitchShortcutLabel})` : '',
  );
  const switcherAriaLabel = $derived<string>(
    repoSummary.hasRepo
      ? `当前仓库：${repoSummary.repoName}，点击快速切换或打开仓库${quickSwitchHint}`
      : `未打开本地仓库，点击快速打开最近仓库、书签或浏览文件夹${quickSwitchHint}`,
  );
  const switcherTooltip = $derived<string>(
    repoSummary.hasRepo
      ? `${repoTooltip} — 点击快速切换或打开仓库${quickSwitchHint}`
      : `未打开本地仓库 — 点击快速打开最近仓库、书签或浏览本地文件夹${quickSwitchHint}`,
  );
  const hasStatusBadges = $derived<boolean>(
    repoSummary.operationLabel !== null || repoSummary.conflictCount > 0,
  );
  const hasBothStatusBadges = $derived<boolean>(
    repoSummary.operationLabel !== null && repoSummary.conflictCount > 0,
  );
  const isNormalRepoSummary = $derived<boolean>(
    repoSummary.hasRepo && !hasStatusBadges,
  );
</script>

<div
  class={[
    'toolbar-repo-summary',
    isNormalRepoSummary && 'toolbar-repo-summary-normal',
    relaxedWidth && 'toolbar-repo-summary-relaxed',
    hasStatusBadges && 'toolbar-repo-summary-with-status',
    hasBothStatusBadges && 'toolbar-repo-summary-with-both-status',
  ]}
  inert={inert ? true : undefined}
  aria-hidden={inert ? 'true' : undefined}
  data-testid="toolbar-repo-summary"
  data-repo-state={repoSummary.hasRepo ? 'open' : 'empty'}
  data-relaxed-width={relaxedWidth ? 'true' : 'false'}
  data-has-status-badges={hasStatusBadges ? 'true' : 'false'}
  data-has-both-status-badges={hasBothStatusBadges ? 'true' : 'false'}
>
  {#if onTriggerQuickSwitch}
    <button
      type="button"
      class={[
        'repo-identity',
        'repo-identity-trigger',
        !repoSummary.hasRepo && 'repo-identity-empty',
      ]}
      data-testid="toolbar-repo-switcher"
      aria-haspopup="dialog"
      aria-label={switcherAriaLabel}
      title={switcherTooltip}
      onclick={onTriggerQuickSwitch}
    >
      <svg
        class="summary-icon"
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
      <span
        class="repo-name"
        data-testid="toolbar-repo-name"
        title={switcherTooltip}
        aria-label={repoSummary.hasRepo ? `当前仓库：${repoSummary.repoName}` : '当前未打开本地仓库'}
      >
        {repoSummary.repoName}
      </span>
      <svg
        class="summary-chevron"
        viewBox="0 0 12 12"
        fill="none"
        stroke="currentColor"
        stroke-width="1.5"
        stroke-linecap="round"
        stroke-linejoin="round"
        aria-hidden="true"
      >
        <path d="M3 4.5 6 7.5 9 4.5" />
      </svg>
    </button>
  {:else}
    <span
      class={['repo-identity', !repoSummary.hasRepo && 'repo-identity-empty']}
      title={repoTooltip}
    >
      <svg
        class="summary-icon"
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
      <span
        class="repo-name"
        data-testid="toolbar-repo-name"
        title={repoTooltip}
        aria-label={repoSummary.hasRepo ? `当前仓库：${repoSummary.repoName}` : '当前未打开本地仓库'}
      >
        {repoSummary.repoName}
      </span>
    </span>
  {/if}

  {#if !repoSummary.hasRepo}
    <span
      class="repo-empty-badge"
      data-testid="toolbar-empty-badge"
      title="当前尚未打开本地 Git 仓库"
      aria-label="空仓状态：未打开仓库"
    >
      未打开
    </span>
  {/if}

  {#if repoSummary.headLabel}
    <span
      class={[
        'repo-head-badge',
        repoSummary.headKind === 'Detached' && 'repo-head-badge-warning',
        repoSummary.headKind === 'Unborn' && 'repo-head-badge-unborn',
      ]}
      data-testid="toolbar-head-badge"
      data-head-kind={repoSummary.headKind ?? 'Normal'}
      title={headStatusTooltip}
      aria-label={headStatusTooltip}
    >
      {#if repoSummary.headKind === 'Detached'}
        <svg
          class="badge-icon"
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
      {:else}
        <svg
          class="badge-icon"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.5"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <circle cx="4.5" cy="3.75" r="1.5" />
          <circle cx="4.5" cy="12.25" r="1.5" />
          <circle cx="11.5" cy="6" r="1.5" />
          <path d="M4.5 5.25v5.5" />
          <path d="M11.5 7.5c0 2-1.2 2.75-3.5 2.75H4.5" />
        </svg>
      {/if}
      <span class="badge-prefix">{headKindPrefix}</span>
      {#if slashedHeadSegments}
        <span
          class="badge-value badge-value-slashed"
          data-slashed="true"
        ><span class="badge-segment-prefix">{slashedHeadSegments.prefix}</span><span class="badge-segment-leaf">{slashedHeadSegments.leaf}</span></span>
      {:else}
        <span class="badge-value">{displayHeadValue}</span>
      {/if}
    </span>
  {/if}

  {#if repoSummary.operationLabel}
    <span
      class="repo-op-badge"
      data-testid="toolbar-operation-badge"
      role="status"
      title={`仓库存在进行中的操作：${repoSummary.operationLabel}`}
      aria-label={`进行中的操作：${repoSummary.operationLabel}`}
    >
      <span class="badge-prefix">进行中</span>
      <span class="badge-value">{repoSummary.operationLabel}</span>
    </span>
  {/if}

  {#if repoSummary.conflictCount > 0}
    <span
      class="repo-conflict-badge"
      data-testid="toolbar-conflict-badge"
      role="status"
      title={`当前存在 ${repoSummary.conflictCount} 个冲突文件，请解决并暂存后继续`}
      aria-label={`存在 ${repoSummary.conflictCount} 个冲突文件`}
    >
      <svg
        class="badge-icon"
        viewBox="0 0 16 16"
        fill="none"
        stroke="currentColor"
        stroke-width="1.6"
        stroke-linecap="round"
        stroke-linejoin="round"
        aria-hidden="true"
      >
        <circle cx="8" cy="8" r="6" />
        <path d="M8 5v3.25" />
        <circle cx="8" cy="10.9" r="0.65" fill="currentColor" stroke="none" />
      </svg>
      <span class="conflict-label">冲突 {repoSummary.conflictCount}</span>
    </span>
  {/if}
</div>

<style>
  .toolbar-repo-summary {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    row-gap: var(--space-1);
    column-gap: var(--toolbar-group-gap);
    min-width: min(var(--toolbar-summary-min-width), 100%);
    max-width: 100%;
    flex: 0 1 auto;
  }

  .repo-identity {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    /* 直接使用确定长度而非 min(..., 100%)，避免不定宽 .toolbar-repo-summary 在 Flex 一阶段固有宽测算中忽略子项下限、二阶段扩张窃宽（UI-1） */
    min-width: var(--toolbar-repo-min-width);
    max-width: var(--toolbar-repo-max-width);
    /* 保持与外层 --toolbar-summary-min-width 一致的收缩预算：宽松时完整容纳短仓库名，紧张或超长仓名时允许自身省略防溢出 */
    flex: 0 1 auto;
    color: var(--text-primary);
  }

  .repo-identity-empty {
    color: var(--text-muted);
  }

  .repo-identity-trigger {
    height: var(--control-height);
    padding: 0 var(--space-1-5);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    font: inherit;
    cursor: pointer;
    box-sizing: border-box;
  }

  .repo-identity-trigger:hover {
    background: var(--bg-surface-hover);
    border-color: var(--border-subtle);
    color: var(--text-primary);
  }

  .repo-identity-trigger:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .summary-chevron {
    width: 12px;
    height: 12px;
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .summary-icon {
    width: var(--toolbar-summary-icon-size);
    height: var(--toolbar-summary-icon-size);
    flex-shrink: 0;
    color: var(--text-secondary);
  }

  .repo-identity-empty .summary-icon {
    color: var(--text-muted);
  }

  .repo-name {
    min-width: 0;
    font-family: var(--font-sans);
    font-size: var(--font-size-md);
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .repo-empty-badge,
  .repo-head-badge,
  .repo-op-badge,
  .repo-conflict-badge {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    height: var(--control-height-sm);
    padding: 0 var(--space-1-5);
    border-radius: var(--radius-sm);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    white-space: nowrap;
  }

  .repo-empty-badge {
    display: var(--toolbar-decorative-display);
    background: var(--bg-segment);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .repo-head-badge {
    background: var(--bg-surface);
    color: var(--text-primary);
    border: var(--space-hairline) solid var(--border-subtle);
    min-width: var(--toolbar-head-min-width);
    max-width: var(--toolbar-head-max-width);
    /* 在空间受限时以更高权重先于仓库名收缩，最大化保留短仓库名完整显示 */
    flex: 0 2 auto;
  }

  .repo-head-badge-warning {
    background: var(--bg-surface);
    color: var(--text-primary);
    border: var(--space-hairline) solid var(--sidebar-detached-border);
  }

  .repo-head-badge-warning .badge-icon,
  .repo-head-badge-warning .badge-prefix {
    color: var(--status-warning-text);
  }

  .repo-op-badge {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border: var(--space-hairline) solid transparent;
    min-width: var(--toolbar-op-min-width);
    max-width: var(--toolbar-op-max-width);
    flex: 0 2 auto;
    overflow: hidden;
    box-sizing: border-box;
  }

  .repo-head-badge-unborn {
    background: var(--bg-selected);
    color: var(--accent-primary);
    border-color: transparent;
  }

  .repo-conflict-badge {
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-weight: 600;
    min-width: var(--toolbar-conflict-min-width);
    max-width: var(--toolbar-conflict-max-width);
    flex: 0 1 auto;
    overflow: hidden;
    box-sizing: border-box;
  }

  .conflict-label {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  /* 常规已开仓且无状态徽章时，由生产 CSS 显式绑定父容器与短仓名确定最小宽度（128 + 4 + 82 = 214px），确保短仓名在宽屏与 1280px 下不被压断（UI-1 / P2-04） */
  .toolbar-repo-summary-normal {
    min-width: min(var(--toolbar-summary-normal-min-width), 100%);
  }

  .toolbar-repo-summary-normal .repo-identity {
    min-width: var(--toolbar-normal-repo-min-width);
  }

  .toolbar-repo-summary-normal .repo-head-badge {
    min-width: var(--toolbar-normal-head-min-width);
    /* 收紧常规分支徽章左右内边距与内部间距，确保压至 82px 下限时完整展示「分支 main」不截断 */
    padding: 0 var(--space-1);
    gap: var(--space-half);
  }

  /* Bookmarks 视图下工具栏右侧空间充裕（无 Ref/Amend 胶囊），放宽仓库名上限使短仓名与中等仓名完整展示，超长仓名仍保留省略与 title */
  .toolbar-repo-summary-relaxed .repo-identity {
    max-width: var(--toolbar-bookmarks-repo-max-width);
  }

  /* 当操作徽章或冲突徽章同时出现时，同步对齐父容器与四项子元素最小宽预算，避免 1280px nowrap 下父容器低于四合一需求（P2-04） */
  .toolbar-repo-summary-with-both-status {
    min-width: min(var(--toolbar-summary-status-min-width), 100%);
  }

  .toolbar-repo-summary-with-status .repo-identity {
    min-width: var(--toolbar-status-repo-min-width);
  }

  .toolbar-repo-summary-with-status .repo-head-badge {
    min-width: var(--toolbar-status-head-min-width);
  }

  /* 1280px 常规宽窗下四项并存时收拢纯装饰图标与常规分支重复前缀，把有效宽度留给仓库名与分支名文字（完整语义保留在 title / aria-label） */
  @media (max-width: 1320px) {
    .toolbar-repo-summary-with-both-status .repo-op-badge,
    .toolbar-repo-summary-with-both-status .repo-conflict-badge {
      padding: 0 var(--space-1);
    }

    .toolbar-repo-summary-with-both-status .repo-identity .summary-icon,
    .toolbar-repo-summary-with-both-status .repo-head-badge .badge-icon,
    .toolbar-repo-summary-with-both-status
      .repo-head-badge:not(.repo-head-badge-warning)
      .badge-prefix,
    .toolbar-repo-summary-with-both-status .repo-op-badge .badge-prefix,
    .toolbar-repo-summary-with-both-status .repo-conflict-badge .badge-icon {
      display: none;
    }
  }

  .badge-icon {
    width: var(--toolbar-badge-icon-size);
    height: var(--toolbar-badge-icon-size);
    flex-shrink: 0;
  }

  .badge-prefix {
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 600;
    opacity: 0.85;
    flex-shrink: 0;
  }

  .badge-value {
    min-width: 0;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 500;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .badge-value-slashed {
    display: inline-flex;
    align-items: baseline;
    flex: 0 1 auto;
    min-width: 0;
    max-width: 100%;
    overflow: hidden;
    text-overflow: clip;
  }

  .badge-segment-prefix {
    flex: 0 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .badge-segment-leaf {
    flex: 0 0 auto;
    min-width: 0;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  /* 常规宽窗遵循 --toolbar-wrap 保持单行不折行，窄窗回退 wrap */
  .toolbar-repo-summary {
    flex-wrap: var(--toolbar-wrap);
  }
</style>
