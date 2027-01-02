<script lang="ts">
  // 侧边栏单条远端配置卡片（12D.3）：展示 Fetch URL、Push URL（区分继承与独立多值）、追踪分支数与快捷操作
  import type { RemoteEntry } from '$lib/ipc';
  import {
    formatRemoteSourceScopeLabel,
    resolveExplicitPushUrlEntries,
    resolveFetchUrlEntries,
  } from './remotes-model';

  interface RemoteItemCardProps {
    remote: RemoteEntry;
    expanded: boolean;
    writeDisabled: boolean;
    hasEditHandler: boolean;
    hasPruneHandler: boolean;
    onToggleDetails: (remoteName: string) => void;
    onEdit: (remote: RemoteEntry) => void;
    onPrune: (remote: RemoteEntry) => void;
    onOpenMenu: (remote: RemoteEntry, clientX: number, clientY: number) => void;
  }

  let {
    remote,
    expanded,
    writeDisabled,
    hasEditHandler,
    hasPruneHandler,
    onToggleDetails,
    onEdit,
    onPrune,
    onOpenMenu,
  }: RemoteItemCardProps = $props();

  const fetchEntries = $derived(resolveFetchUrlEntries(remote));
  const explicitPushEntries = $derived(resolveExplicitPushUrlEntries(remote));

  function handleContextMenu(event: MouseEvent): void {
    event.preventDefault();
    event.stopPropagation();
    onOpenMenu(
      remote,
      typeof event.clientX === 'number' ? event.clientX : 0,
      typeof event.clientY === 'number' ? event.clientY : 0,
    );
  }
</script>

<li
  class="remote-card"
  data-testid={`remote-item-${remote.name}`}
  data-remote-name={remote.name}
  data-push-inherited={remote.pushUrlInherited ? 'true' : 'false'}
  oncontextmenu={handleContextMenu}
>
  <div class="remote-card-header">
    <button
      type="button"
      class="remote-card-toggle"
      data-testid={`remote-toggle-${remote.name}`}
      aria-expanded={expanded}
      title={`展开或收起远端 ${remote.name} 详情`}
      onclick={() => onToggleDetails(remote.name)}
    >
      <svg
        class={['remote-chevron', expanded && 'remote-chevron-expanded']}
        width="11"
        height="11"
        viewBox="0 0 16 16"
        fill="none"
        stroke="currentColor"
        stroke-width="1.6"
        stroke-linecap="round"
        stroke-linejoin="round"
        aria-hidden="true"
      >
        <path d="M6 4l4 4-4 4" />
      </svg>
      <span class="remote-name" data-testid={`remote-name-${remote.name}`}>
        {remote.name}
      </span>
    </button>

    <span
      class="remote-tracking-pill"
      data-testid={`remote-tracking-count-${remote.name}`}
      title={`${remote.trackingBranches.length} 条追踪分支，${remote.upstreamLocalBranches.length} 条本地分支设其为上游`}
    >
      {remote.trackingBranches.length} 分支
    </span>

    <div class="remote-quick-actions">
      {#if hasEditHandler}
        <button
          type="button"
          class="remote-action-chip"
          data-testid={`remote-edit-btn-${remote.name}`}
          title="编辑 Fetch / Push URL"
          disabled={writeDisabled}
          onclick={() => onEdit(remote)}
        >
          编辑
        </button>
      {/if}
      {#if hasPruneHandler}
        <button
          type="button"
          class="remote-action-chip"
          data-testid={`remote-prune-btn-${remote.name}`}
          title="清理失效远端追踪分支 (Prune)"
          disabled={writeDisabled}
          onclick={() => onPrune(remote)}
        >
          Prune
        </button>
      {/if}
      <button
        type="button"
        class="remote-action-chip"
        data-testid={`remote-menu-btn-${remote.name}`}
        aria-haspopup="menu"
        aria-label={`远端 ${remote.name} 更多操作`}
        title="更多远端操作（编辑/重命名/Prune/删除）"
        onclick={(event) => {
          event.stopPropagation();
          const rect = event.currentTarget.getBoundingClientRect?.();
          onOpenMenu(
            remote,
            rect ? rect.left : 0,
            rect ? rect.bottom + 4 : 0,
          );
        }}
      >
        ···
      </button>
    </div>
  </div>

  {#if expanded}
    <div class="remote-card-details" data-testid={`remote-details-${remote.name}`}>
      <div class="remote-url-group" data-testid={`remote-fetch-urls-${remote.name}`}>
        <span class="remote-url-label">
          Fetch{#if remote.fetchUrls.length > 1}（{remote.fetchUrls.length}）{/if}
        </span>
        <div class="remote-url-values">
          {#if fetchEntries.length > 0}
            {#each fetchEntries as urlEntry, idx (urlEntry.entryId)}
              <div
                class="remote-url-row"
                data-testid={`remote-fetch-url-${remote.name}-${idx}`}
              >
                <code class="remote-url-code" title={urlEntry.displayUrl}>
                  {urlEntry.displayUrl}
                </code>
                {#if !urlEntry.editable}
                  <span
                    class="remote-badge remote-badge-readonly"
                    title={`来源：${formatRemoteSourceScopeLabel(urlEntry.sourceScope)}`}
                  >
                    {formatRemoteSourceScopeLabel(urlEntry.sourceScope)}
                  </span>
                {/if}
                {#if urlEntry.hasRedactedCredentials}
                  <span
                    class="remote-badge remote-badge-warn"
                    title="原地址含内嵌凭据或敏感参数，已脱敏展示"
                  >
                    凭据已脱敏
                  </span>
                {/if}
              </div>
            {/each}
          {:else}
            <span class="remote-url-empty">（未配置 Fetch URL）</span>
          {/if}
        </div>
      </div>

      <div class="remote-url-group" data-testid={`remote-push-urls-${remote.name}`}>
        <span class="remote-url-label">
          Push
          {#if remote.pushUrlInherited}
            <span
              class="remote-badge remote-badge-inherited"
              data-testid={`remote-push-inherited-badge-${remote.name}`}
            >
              继承 Fetch
            </span>
          {:else if remote.pushUrls.length > 1}
            <span
              class="remote-badge remote-badge-explicit"
              data-testid={`remote-push-multi-badge-${remote.name}`}
            >
              多值 {remote.pushUrls.length}
            </span>
          {:else}
            <span
              class="remote-badge remote-badge-explicit"
              data-testid={`remote-push-explicit-badge-${remote.name}`}
            >
              独立配置
            </span>
          {/if}
        </span>
        <div class="remote-url-values">
          {#if !remote.pushUrlInherited && explicitPushEntries.length > 0}
            {#each explicitPushEntries as urlEntry, idx (urlEntry.entryId)}
              <div
                class="remote-url-row"
                data-testid={`remote-push-url-${remote.name}-${idx}`}
              >
                <code class="remote-url-code" title={urlEntry.displayUrl}>
                  {urlEntry.displayUrl}
                </code>
                {#if !urlEntry.editable}
                  <span class="remote-badge remote-badge-readonly">
                    {formatRemoteSourceScopeLabel(urlEntry.sourceScope)}
                  </span>
                {/if}
                {#if urlEntry.hasRedactedCredentials}
                  <span class="remote-badge remote-badge-warn">
                    凭据已脱敏
                  </span>
                {/if}
              </div>
            {/each}
          {:else if remote.pushUrls.length > 0}
            {#each remote.pushUrls as pushUrl, idx (`${remote.name}-push-${idx}`)}
              <div
                class="remote-url-row"
                data-testid={`remote-push-url-${remote.name}-${idx}`}
              >
                <code
                  class={[
                    'remote-url-code',
                    remote.pushUrlInherited && 'remote-url-code-muted',
                  ]}
                  title={pushUrl}
                >
                  {pushUrl}
                </code>
              </div>
            {/each}
          {:else}
            <span class="remote-url-empty">（随 Fetch URL 继承）</span>
          {/if}
        </div>
      </div>

      {#if remote.upstreamLocalBranches.length > 0}
        <div
          class="remote-upstream-meta"
          data-testid={`remote-upstream-meta-${remote.name}`}
        >
          上游本地分支：{remote.upstreamLocalBranches.join('、')}
        </div>
      {/if}
    </div>
  {/if}
</li>

<style>
  .remote-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-1-5);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    min-width: 0;
  }

  .remote-card-header {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .remote-card-toggle {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: var(--space-1);
    padding: 0;
    border: none;
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    font-weight: 600;
    text-align: left;
    cursor: pointer;
  }

  .remote-card-toggle:focus-visible,
  .remote-action-chip:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .remote-chevron {
    flex-shrink: 0;
    color: var(--text-muted);
    transition: transform 120ms ease;
  }

  .remote-chevron-expanded {
    transform: rotate(90deg);
  }

  .remote-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--sidebar-remote-accent);
  }

  .remote-tracking-pill {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    background: var(--bg-segment);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-variant-numeric: tabular-nums;
  }

  .remote-quick-actions {
    display: flex;
    align-items: center;
    gap: var(--space-half);
    flex-shrink: 0;
  }

  .remote-action-chip {
    padding: 0 var(--space-1);
    min-height: 18px;
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .remote-action-chip:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    color: var(--text-primary);
  }

  .remote-action-chip:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .remote-card-details {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding-top: var(--space-half);
    border-top: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
  }

  .remote-url-group {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
  }

  .remote-url-label {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    color: var(--text-muted);
    font-weight: 600;
  }

  .remote-url-values {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
  }

  .remote-url-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .remote-url-code {
    flex: 1 1 auto;
    min-width: 0;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .remote-url-code-muted {
    color: var(--text-secondary);
  }

  .remote-url-empty {
    color: var(--text-muted);
  }

  .remote-badge {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    font-weight: 500;
    white-space: nowrap;
  }

  .remote-badge-inherited {
    background: var(--bg-segment);
    color: var(--text-secondary);
  }

  .remote-badge-explicit {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .remote-badge-readonly {
    background: var(--bg-segment);
    color: var(--text-muted);
  }

  .remote-badge-warn {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .remote-upstream-meta {
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    word-break: break-word;
  }
</style>
