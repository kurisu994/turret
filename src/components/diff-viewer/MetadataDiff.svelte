<script module lang="ts">
  // 纯元数据变更（ModeOnly / RenameOnly）及混合改动元信息格式化与结构化描述纯逻辑
  import type { DiffBasis, DiffKind, DiffResponse } from '$lib/ipc';

  /** MetadataDiff 组件入参契约 */
  export interface MetadataDiffProps {
    /** 当前渲染的元数据变更 Diff 响应 */
    diff: DiffResponse;
  }

  /** 元数据变更卡片的结构化展示描述 */
  export interface MetadataChangeDescription {
    /** Diff 载体类型 */
    kind: DiffKind;
    /** 卡片主标题 */
    title: string;
    /** 中文变更说明文案 */
    summary: string;
    /** 类型徽标文案 */
    badgeLabel: string;
    /** 当前对比基准展示文案 */
    basisLabel: string;
    /** 是否发生路径重命名 */
    hasPathChange: boolean;
    /** 是否发生文件权限位变更 */
    hasModeChange: boolean;
    /** 是否为“同 blob 同时重命名与权限变更”的复合纯元数据变更 */
    isCompoundMetadata: boolean;
    /** 是否伴随实际文件内容变化（用于区分纯元数据与混合改动） */
    hasContentChange: boolean;
    /** 格式化后的路径变更文本（如 `a.txt → b.txt`），无路径变更时为 null */
    pathChangeText: string | null;
    /** 格式化后的权限变更文本（如 `100644（普通文件） → 100755（可执行文件）`） */
    modeChangeText: string | null;
    /** 旧文件权限可读标签 */
    oldModeLabel: string;
    /** 新文件权限可读标签 */
    newModeLabel: string;
    /** 旧路径 */
    oldPath: string | null;
    /** 新路径 */
    newPath: string | null;
    /** 当前用于展示的文件路径 */
    displayPath: string;
    /** 内容是否 100% 相同（无文本内容差异） */
    contentIdentical: boolean;
    /** 变更特征标签列表 */
    tags: string[];
  }

  /** 判定 DiffResponse 是否包含路径重命名（旧/新路径均非空且不同） */
  function hasDiffPathChange(diff: DiffResponse): boolean {
    return (
      diff.oldPath !== null &&
      diff.newPath !== null &&
      diff.oldPath.length > 0 &&
      diff.newPath.length > 0 &&
      diff.oldPath !== diff.newPath
    );
  }

  /** 判定 DiffResponse 是否包含 Git 文件权限位变化 */
  function hasDiffModeChange(diff: DiffResponse): boolean {
    return (
      (diff.oldMode !== null || diff.newMode !== null) &&
      diff.oldMode !== diff.newMode
    );
  }

  /**
   * 判定 DiffResponse 是否属于纯元数据变更（单一 ModeOnly / RenameOnly，或同 blob 同时改名+chmod 复合纯元数据）：
   * 排除包含实际文本内容差异、摘要截断或 ignoreWhitespace 隐藏改动的场景。
   */
  export function isPureMetadataDiff(diff: DiffResponse): boolean {
    if (diff.kind === 'ModeOnly' || diff.kind === 'RenameOnly') {
      return true;
    }
    return (
      diff.kind === 'Text' &&
      !diff.ignoreWhitespace &&
      !diff.summaryOnly &&
      diff.hunkCount === 0 &&
      diff.lines.length === 0 &&
      diff.chunks.length === 0 &&
      diff.contentText === null &&
      hasDiffPathChange(diff) &&
      hasDiffModeChange(diff)
    );
  }

  /** 判定 DiffResponse 是否为“同 blob 同时重命名与权限变更”的复合纯元数据变更 */
  export function isCompoundPureMetadataDiff(diff: DiffResponse): boolean {
    return isPureMetadataDiff(diff) && hasDiffPathChange(diff) && hasDiffModeChange(diff);
  }

  /** 将 Git 八进制文件权限模式映射为可读中文标签 */
  export function formatGitModeLabel(mode: string | null): string {
    if (mode === null) {
      return '无';
    }
    const normalized = mode.trim();
    if (normalized.length === 0) {
      return '无';
    }
    switch (normalized) {
      case '100644':
        return '100644（普通文件）';
      case '100755':
        return '100755（可执行文件）';
      case '120000':
        return '120000（符号链接）';
      case '160000':
        return '160000（Git 子模块）';
      default:
        return normalized;
    }
  }

  /** 将 DiffBasis 格式化为带英文原名与语义范围的中文基准标签 */
  function formatBasisLabel(basis: DiffBasis): string {
    switch (basis) {
      case 'Unstaged':
        return 'Unstaged（Index → 工作区）';
      case 'Staged':
        return 'Staged（HEAD → Index）';
      case 'Commit':
        return 'Commit（提交快照）';
    }
  }

  /** 从 DiffResponse 提取路径、权限及内容状态，生成结构化元数据变更描述 */
  export function describeMetadataChange(diff: DiffResponse): MetadataChangeDescription {
    const displayPath = diff.displayPath.length > 0 ? diff.displayPath : diff.repoPath;
    const oldPath = diff.oldPath !== null && diff.oldPath.length > 0 ? diff.oldPath : null;
    const newPath = diff.newPath !== null && diff.newPath.length > 0 ? diff.newPath : null;

    const hasPathChange = oldPath !== null && newPath !== null && oldPath !== newPath;
    const hasAnyMode = diff.oldMode !== null || diff.newMode !== null;
    const hasModeChange = hasAnyMode && diff.oldMode !== diff.newMode;

    const oldModeLabel = formatGitModeLabel(diff.oldMode);
    const newModeLabel = formatGitModeLabel(diff.newMode);
    const modeChangeText = hasAnyMode ? `${oldModeLabel} → ${newModeLabel}` : null;
    const pathChangeText =
      hasPathChange
        ? `${oldPath} → ${newPath}`
        : diff.kind === 'RenameOnly' && (oldPath !== null || newPath !== null)
          ? `${oldPath ?? '无'} → ${newPath ?? '无'}`
          : null;

    const basisLabel = formatBasisLabel(diff.basis);
    const tags: string[] = [];
    const pureMetadata = isPureMetadataDiff(diff);
    const compoundMetadata = isCompoundPureMetadataDiff(diff);

    // 复合纯元数据变更（同 blob 同时重命名 + chmod，无内容差异）：无论 kind 为 RenameOnly/ModeOnly/兜底零文本均统一呈现双维度信息
    if (compoundMetadata) {
      tags.push('100% 相同内容');
      tags.push('纯重命名');
      tags.push('权限同步变更');
      tags.push(`${diff.oldMode ?? '无'} → ${diff.newMode ?? '无'}`);

      return {
        kind: diff.kind,
        title: '纯文件重命名与权限变更',
        summary:
          '文件内容 100% 相同，无文本内容差异，仅文件路径重命名且权限位同步变更，不生成虚假文本 Hunk。',
        badgeLabel: '纯重命名 · 权限变更',
        basisLabel,
        hasPathChange: true,
        hasModeChange: true,
        isCompoundMetadata: true,
        hasContentChange: false,
        pathChangeText,
        modeChangeText,
        oldModeLabel,
        newModeLabel,
        oldPath,
        newPath,
        displayPath,
        contentIdentical: true,
        tags,
      };
    }

    if (pureMetadata && diff.kind === 'ModeOnly') {
      tags.push('无文本内容差异');
      if (hasModeChange) {
        tags.push(`${diff.oldMode ?? '无'} → ${diff.newMode ?? '无'}`);
      }

      return {
        kind: diff.kind,
        title: '文件权限变更',
        summary: '仅文件权限变更，无文本内容差异。文件原始字节保持不变，不生成虚假文本 Hunk。',
        badgeLabel: '仅权限变更',
        basisLabel,
        hasPathChange,
        hasModeChange,
        isCompoundMetadata: false,
        hasContentChange: false,
        pathChangeText,
        modeChangeText,
        oldModeLabel,
        newModeLabel,
        oldPath,
        newPath,
        displayPath,
        contentIdentical: true,
        tags,
      };
    }

    if (pureMetadata && diff.kind === 'RenameOnly') {
      tags.push('100% 相同内容');
      tags.push('纯重命名');

      return {
        kind: diff.kind,
        title: '纯文件重命名',
        summary: '文件内容 100% 相同，无文本内容差异，仅文件路径发生纯重命名，不生成虚假文本 Hunk。',
        badgeLabel: '纯重命名',
        basisLabel,
        hasPathChange,
        hasModeChange,
        isCompoundMetadata: false,
        hasContentChange: false,
        pathChangeText,
        modeChangeText,
        oldModeLabel,
        newModeLabel,
        oldPath,
        newPath,
        displayPath,
        contentIdentical: true,
        tags,
      };
    }

    // 混合改动场景（例如重命名同时修改内容、图片修改同时改权限等）：如实标注内容与元数据均变化
    tags.push('包含内容变更');
    if (hasPathChange) {
      tags.push('路径已重命名');
    }
    if (hasModeChange) {
      tags.push('权限已变更');
    }

    const title =
      hasPathChange && hasModeChange
        ? '内容修改（伴随重命名与权限变更）'
        : hasPathChange
          ? '重命名并伴随内容修改'
          : hasModeChange
            ? '内容修改并伴随权限变更'
            : '文件元数据摘要';

    const badgeLabel =
      hasPathChange && hasModeChange
        ? '混合变更 · 重命名与权限'
        : hasPathChange
          ? '混合变更 · 重命名'
          : hasModeChange
            ? '混合变更 · 权限变更'
            : '元数据摘要';

    return {
      kind: diff.kind,
      title,
      summary: '该文件同时包含实际内容变化与元数据变更，请在对应内容差异视图中检视具体改动。',
      badgeLabel,
      basisLabel,
      hasPathChange,
      hasModeChange,
      isCompoundMetadata: false,
      hasContentChange: true,
      pathChangeText,
      modeChangeText,
      oldModeLabel,
      newModeLabel,
      oldPath,
      newPath,
      displayPath,
      contentIdentical: false,
      tags,
    };
  }
</script>

<script lang="ts">
  // 纯文件权限变更（ModeOnly）、纯重命名（RenameOnly）及复合纯元数据（同 blob 改名+chmod）展示卡片，绝不生成虚假文本 Hunk
  import { untrack } from 'svelte';

  let { diff }: MetadataDiffProps = $props();

  let copiedTarget = $state<'old' | 'new' | 'current' | null>(null);
  let copyResetTimer: ReturnType<typeof setTimeout> | null = null;

  const description = $derived<MetadataChangeDescription>(describeMetadataChange(diff));

  const showModeRow = $derived<boolean>(
    diff.kind === 'ModeOnly' ||
      description.hasModeChange ||
      description.isCompoundMetadata ||
      (diff.kind === 'RenameOnly' && description.modeChangeText !== null),
  );

  const showPathRow = $derived<boolean>(
    diff.kind === 'RenameOnly' || description.hasPathChange || description.isCompoundMetadata,
  );

  // 切换文件或基准时重置复制状态并清理定时器
  $effect(() => {
    const _key = `${diff.repoId}|${diff.repoPath}|${diff.basis}|${diff.oldPath ?? ''}|${diff.newPath ?? ''}`;
    void _key;
    untrack(() => {
      copiedTarget = null;
      if (copyResetTimer !== null) {
        clearTimeout(copyResetTimer);
        copyResetTimer = null;
      }
    });
    return () => {
      if (copyResetTimer !== null) {
        clearTimeout(copyResetTimer);
        copyResetTimer = null;
      }
    };
  });

  async function copyPathValue(
    target: 'old' | 'new' | 'current',
    value: string | null,
  ): Promise<void> {
    if (value === null || value.length === 0) {
      return;
    }
    if (
      typeof navigator === 'undefined' ||
      navigator.clipboard === undefined ||
      typeof navigator.clipboard.writeText !== 'function'
    ) {
      return;
    }
    try {
      await navigator.clipboard.writeText(value);
      copiedTarget = target;
      if (copyResetTimer !== null) {
        clearTimeout(copyResetTimer);
      }
      copyResetTimer = setTimeout(() => {
        copiedTarget = null;
        copyResetTimer = null;
      }, 1500);
    } catch {
      // 无剪贴板权限或非安全上下文时静默降级，用户仍可直接划选复制
    }
  }
</script>

<div class="metadata-diff-scroll" data-testid="metadata-diff-scroll">
  <article
    class="metadata-diff-card"
    data-testid="metadata-diff-card"
    data-metadata-kind={diff.kind}
    data-metadata-compound={description.isCompoundMetadata ? 'true' : 'false'}
    data-basis={diff.basis}
    aria-label="文件元数据变更卡片"
  >
    <header class="metadata-header">
      <div class="metadata-title-group">
        <h3 class="metadata-title" data-testid="metadata-diff-title">{description.title}</h3>
        <span
          class={[
            'metadata-kind-badge',
            diff.kind === 'ModeOnly' && !description.isCompoundMetadata && 'metadata-kind-badge-mode',
            (diff.kind === 'RenameOnly' || description.isCompoundMetadata) &&
              'metadata-kind-badge-rename',
          ]}
          data-testid="metadata-diff-badge"
        >
          {description.badgeLabel}
        </span>
      </div>
      <span class="metadata-basis-badge" data-testid="metadata-diff-basis">
        {description.basisLabel}
      </span>
    </header>

    <p class="metadata-summary" data-testid="metadata-diff-summary">
      {description.summary}
    </p>

    {#if description.tags.length > 0}
      <ul class="metadata-tag-list" data-testid="metadata-diff-tags" aria-label="元数据变更特性">
        {#each description.tags as tag (tag)}
          <li class="metadata-tag">{tag}</li>
        {/each}
      </ul>
    {/if}

    <dl class="metadata-detail-grid">
      {#if showPathRow}
        <div class="metadata-detail-row">
          <dt class="metadata-label">路径变更</dt>
          <dd
            class="metadata-value metadata-value-highlight metadata-value-path"
            data-testid="metadata-diff-path-change"
          >
            <div class="metadata-path-entry">
              <span
                class="metadata-path-segment diff-content"
                data-testid="metadata-diff-old-path"
                data-allow-contextmenu="true"
                title={description.oldPath ?? undefined}
              >{description.oldPath ?? '无'}</span>
              {#if description.oldPath !== null}
                <button
                  type="button"
                  class="metadata-copy-btn"
                  data-testid="metadata-diff-copy-old-path"
                  aria-label="复制旧文件路径"
                  title="复制完整旧路径"
                  onclick={() => copyPathValue('old', description.oldPath)}
                >
                  {copiedTarget === 'old' ? '已复制' : '复制'}
                </button>
              {/if}
            </div>
            <span class="metadata-arrow" aria-hidden="true">→</span>
            <div class="metadata-path-entry">
              <span
                class="metadata-path-segment diff-content"
                data-testid="metadata-diff-new-path"
                data-allow-contextmenu="true"
                title={description.newPath ?? undefined}
              >{description.newPath ?? '无'}</span>
              {#if description.newPath !== null}
                <button
                  type="button"
                  class="metadata-copy-btn"
                  data-testid="metadata-diff-copy-new-path"
                  aria-label="复制新文件路径"
                  title="复制完整新路径"
                  onclick={() => copyPathValue('new', description.newPath)}
                >
                  {copiedTarget === 'new' ? '已复制' : '复制'}
                </button>
              {/if}
            </div>
          </dd>
        </div>
      {:else}
        <div class="metadata-detail-row">
          <dt class="metadata-label">文件路径</dt>
          <dd class="metadata-value metadata-value-path" data-testid="metadata-diff-current-path">
            <div class="metadata-path-entry">
              <span
                class="metadata-path-segment diff-content"
                data-allow-contextmenu="true"
                title={description.displayPath}
              >{description.displayPath}</span>
              <button
                type="button"
                class="metadata-copy-btn"
                data-testid="metadata-diff-copy-path"
                aria-label="复制文件路径"
                title="复制完整路径"
                onclick={() => copyPathValue('current', description.displayPath)}
              >
                {copiedTarget === 'current' ? '已复制' : '复制'}
              </button>
            </div>
          </dd>
        </div>
      {/if}

      {#if showModeRow}
        <div class="metadata-detail-row">
          <dt class="metadata-label">
            {description.hasModeChange ? '权限变更' : '文件权限'}
          </dt>
          <dd
            class={['metadata-value', description.hasModeChange && 'metadata-value-mode']}
            data-testid="metadata-diff-mode-change"
          >
            <span
              class="metadata-mode-segment diff-content"
              data-testid="metadata-diff-old-mode"
              data-allow-contextmenu="true"
            >{description.oldModeLabel}</span>
            <span class="metadata-arrow" aria-hidden="true">→</span>
            <span
              class="metadata-mode-segment diff-content"
              data-testid="metadata-diff-new-mode"
              data-allow-contextmenu="true"
            >{description.newModeLabel}</span>
          </dd>
        </div>
      {/if}

      <div class="metadata-detail-row">
        <dt class="metadata-label">对比基准</dt>
        <dd class="metadata-value" data-testid="metadata-diff-basis-detail">
          {description.basisLabel}
        </dd>
      </div>

      <div class="metadata-detail-row">
        <dt class="metadata-label">内容状态</dt>
        <dd class="metadata-value" data-testid="metadata-diff-content-state">
          {#if description.contentIdentical}
            {#if description.isCompoundMetadata}
              100% 相同内容（纯重命名并伴随权限变更，无文本内容差异）
            {:else if diff.kind === 'RenameOnly'}
              100% 相同内容（纯重命名，无文本内容差异）
            {:else}
              仅文件权限变更，无文本内容差异
            {/if}
          {:else}
            包含内容变更（非纯元数据卡片）
          {/if}
        </dd>
      </div>
    </dl>
  </article>
</div>

<style>
  .metadata-diff-scroll {
    display: flex;
    flex-direction: column;
    flex: 1 1 auto;
    min-height: 0;
    min-width: 0;
    width: 100%;
    height: 100%;
    overflow-y: auto;
    overflow-x: hidden;
    overscroll-behavior: contain;
    box-sizing: border-box;
    padding: var(--space-3);
  }

  .metadata-diff-card {
    display: flex;
    flex-direction: column;
    flex-shrink: 0;
    gap: var(--space-3);
    width: 100%;
    min-width: 0;
    box-sizing: border-box;
    margin: 0;
    padding: var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
  }

  .metadata-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    min-width: 0;
    padding-bottom: var(--space-2);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .metadata-title-group {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }

  .metadata-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
    overflow-wrap: anywhere;
  }

  .metadata-kind-badge,
  .metadata-basis-badge {
    display: inline-flex;
    align-items: center;
    max-width: 100%;
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    border: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: normal;
    overflow-wrap: anywhere;
  }

  .metadata-kind-badge-mode {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-color: var(--border-strong);
  }

  .metadata-kind-badge-rename {
    background: var(--bg-selected);
    color: var(--text-primary);
    border-color: var(--accent-primary);
  }

  .metadata-summary {
    margin: 0;
    color: var(--text-secondary);
    font-size: var(--font-size-sm);
    overflow-wrap: anywhere;
  }

  .metadata-tag-list {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1);
    list-style: none;
    margin: 0;
    padding: 0;
    min-width: 0;
  }

  .metadata-tag {
    max-width: 100%;
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-sm);
    border: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    overflow-wrap: anywhere;
  }

  .metadata-detail-grid {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    margin: 0;
    padding: var(--space-2);
    min-width: 0;
    border-radius: var(--radius-sm);
    border: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
  }

  .metadata-detail-row {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    gap: var(--space-1) var(--space-3);
    min-width: 0;
  }

  .metadata-label {
    flex: 0 0 var(--meta-label-width);
    min-width: 0;
    color: var(--text-muted);
    font-weight: 500;
    font-size: var(--font-size-xs);
    padding-top: var(--space-half);
  }

  .metadata-value {
    flex: 1 1 calc(var(--meta-label-width) * 2);
    min-width: 0;
    max-width: 100%;
    margin: 0;
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    gap: var(--space-1);
    font-family: var(--font-mono);
    font-size: var(--font-size-sm);
    color: var(--text-primary);
    overflow-wrap: anywhere;
    word-break: break-word;
    user-select: text;
    -webkit-user-select: text;
  }

  .metadata-value-path {
    flex-direction: column;
    align-items: stretch;
  }

  .metadata-value-highlight {
    color: var(--text-primary);
    font-weight: 600;
  }

  .metadata-value-mode {
    color: var(--status-warning-text);
    font-weight: 600;
  }

  .metadata-path-entry {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    gap: var(--space-1);
    min-width: 0;
    max-width: 100%;
  }

  .metadata-path-segment,
  .metadata-mode-segment {
    flex: 1 1 auto;
    min-width: 0;
    max-width: 100%;
    padding: var(--space-half) var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    white-space: normal;
    overflow-wrap: anywhere;
    word-break: break-word;
    user-select: text;
    -webkit-user-select: text;
  }

  .metadata-copy-btn {
    flex: 0 0 auto;
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-sm);
    border: var(--space-hairline) solid var(--border-strong);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
  }

  .metadata-copy-btn:hover {
    background: var(--bg-surface-hover);
    color: var(--text-primary);
  }

  .metadata-copy-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .metadata-arrow {
    color: var(--text-muted);
    font-weight: 600;
    flex-shrink: 0;
    align-self: flex-start;
    padding: var(--space-half) 0;
  }
</style>
