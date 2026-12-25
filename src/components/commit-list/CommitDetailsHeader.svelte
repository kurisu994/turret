<script lang="ts">
  // 提交详情头信息：完整 SHA/复制、ref 徽标、提交说明、作者/提交者与 Parent 选择器
  import type { CommandError } from '$lib/ipc';
  import type {
    CommitDetailResponse,
    CommitParentSummary,
  } from '$lib/ipc_m11';
  import type { CommitRefBadge } from './commit-list-types';
  import type {
    CommitDetailsController,
    CommitParentMode,
  } from './commit-details-types';
  import { formatCommitTimestamp, normalizeCommitOid } from './commit-list-refs';

  let {
    activeDetail,
    copiedSha,
    detailBadges,
    hasDistinctCommitter,
    parentMode,
    resolvedParents,
    activeSelectedParentOid,
    isDetailLoading,
    detailError,
    activeController,
    handleSelectParent,
    handleCopySha,
    handleRetryDetail,
  }: {
    activeDetail: CommitDetailResponse;
    copiedSha: string | null;
    detailBadges: readonly CommitRefBadge[];
    hasDistinctCommitter: boolean;
    parentMode: CommitParentMode;
    resolvedParents: readonly CommitParentSummary[];
    activeSelectedParentOid: string | null;
    isDetailLoading: boolean;
    detailError: CommandError | null;
    activeController: CommitDetailsController | null;
    handleSelectParent: (nextParentOid: string) => void;
    handleCopySha: () => Promise<void>;
    handleRetryDetail: () => void;
  } = $props();
</script>

<header class="commit-header" data-testid="commit-details-header">
  <div class="sha-and-badges-row">
    <div class="sha-group">
      <code
        class="full-sha commit-details-selectable"
        data-testid="commit-detail-sha"
        title={activeDetail.commitOid}
      >
        {activeDetail.commitOid}
      </code>
      <button
        type="button"
        class="action-btn"
        data-testid="commit-copy-sha-btn"
        aria-label="复制完整提交 SHA"
        onclick={() => {
          void handleCopySha();
        }}
      >
        {copiedSha === activeDetail.commitOid ? '已复制' : '复制 SHA'}
      </button>
    </div>

    {#if detailBadges.length > 0}
      <div class="detail-badges" data-testid="commit-detail-ref-badges">
        {#each detailBadges as badge (`${badge.kind}:${badge.label}`)}
          <span
            class={[
              'ref-badge',
              badge.kind === 'head' && 'ref-badge-head',
              badge.kind === 'local' && 'ref-badge-local',
              badge.kind === 'remote' && 'ref-badge-remote',
              badge.kind === 'tag' && 'ref-badge-tag',
            ]}
            data-testid="commit-detail-ref-badge"
            data-badge-kind={badge.kind}
            title={badge.raw}
          >
            {badge.label}
          </span>
        {/each}
      </div>
    {/if}
  </div>

  <div class="commit-message-block" data-testid="commit-detail-message">
    <h2
      class="commit-subject commit-details-selectable"
      data-testid="commit-detail-subject"
    >
      {activeDetail.subject.length > 0 ? activeDetail.subject : '(无提交说明)'}
    </h2>
    {#if activeDetail.body.length > 0}
      <pre
        class="commit-body commit-details-selectable"
        data-testid="commit-detail-body"
      >{activeDetail.body}</pre>
    {/if}
  </div>

  <dl class="commit-people-grid" data-testid="commit-detail-people">
    <dt>Author</dt>
    <dd class="commit-details-selectable" data-testid="commit-detail-author">
      <span class="person-name">{activeDetail.authorName}</span>
      {#if activeDetail.authorEmail}
        <span class="person-email">&lt;{activeDetail.authorEmail}&gt;</span>
      {/if}
      <span class="person-time">
        {formatCommitTimestamp(activeDetail.authorTimestampSec)}
      </span>
    </dd>

    <dt>{hasDistinctCommitter ? 'Committer' : 'Committer（同作者）'}</dt>
    <dd class="commit-details-selectable" data-testid="commit-detail-committer">
      <span class="person-name">{activeDetail.committerName}</span>
      {#if activeDetail.committerEmail}
        <span class="person-email">&lt;{activeDetail.committerEmail}&gt;</span>
      {/if}
      <span class="person-time">
        {formatCommitTimestamp(activeDetail.committerTimestampSec)}
      </span>
    </dd>
  </dl>

  <!-- Parent 对比基准选择器：0 父根提交 / 1 父普通提交 / 多父合并提交 -->
  <div
    class="parent-selector-bar"
    data-testid="commit-parent-selector"
    data-parent-mode={parentMode}
  >
    <span class="parent-bar-label">对比父节点</span>

    {#if parentMode === 'root'}
      <span
        class="parent-chip parent-chip-root"
        data-testid="commit-root-parent-label"
      >
        根提交（相对空树）
      </span>
    {:else if parentMode === 'single'}
      {@const singleParent = resolvedParents[0]}
      <span
        class="parent-chip"
        data-testid="commit-single-parent-label"
        data-parent-oid={singleParent.oid}
      >
        <code class="parent-sha">{singleParent.shortOid}</code>
        {#if singleParent.subject}
          <span class="parent-subject">{singleParent.subject}</span>
        {/if}
      </span>
    {:else}
      <div
        class="parent-selector-group"
        role="group"
        aria-label="选择合并提交对比父节点"
        data-testid="commit-parent-selector-group"
      >
        {#each resolvedParents as parent, idx (parent.oid)}
          {@const isParentSelected =
            activeSelectedParentOid !== null &&
            normalizeCommitOid(parent.oid) === normalizeCommitOid(activeSelectedParentOid)}
          <button
            type="button"
            class={['parent-btn', isParentSelected && 'parent-btn-active']}
            data-testid={`commit-parent-option-${idx}`}
            data-parent-oid={parent.oid}
            aria-pressed={isParentSelected}
            onclick={() => handleSelectParent(parent.oid)}
          >
            <span class="parent-index">P{idx + 1}</span>
            <code class="parent-sha">{parent.shortOid}</code>
            {#if parent.subject}
              <span class="parent-subject">{parent.subject}</span>
            {/if}
          </button>
        {/each}
      </div>
    {/if}

    {#if isDetailLoading}
      <span class="inline-status" data-testid="commit-parent-loading" role="status">
        切换父节点中...
      </span>
    {/if}
  </div>

  {#if detailError !== null}
    <div
      class="inline-error-bar"
      data-testid="commit-details-inline-error"
      data-error-code={detailError.code}
      role="alert"
    >
      <span>[{detailError.code}] {detailError.message}</span>
      {#if activeController !== null}
        <button
          type="button"
          class="action-btn"
          data-testid="commit-details-inline-retry-btn"
          onclick={handleRetryDetail}
        >
          重试
        </button>
      {/if}
    </div>
  {/if}
</header>

<style>
  .commit-header {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    background: var(--bg-surface);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .sha-and-badges-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .sha-group {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }

  .full-sha {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    background: var(--bg-panel);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    padding: var(--space-half) var(--space-2);
    word-break: break-all;
  }

  .action-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .action-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .action-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .detail-badges {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .ref-badge {
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .ref-badge-head {
    background: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .ref-badge-local {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .ref-badge-remote {
    background: var(--bg-selected);
    color: var(--text-primary);
    border: var(--space-hairline) solid var(--border-strong);
  }

  .ref-badge-tag {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .commit-message-block {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .commit-subject {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
    word-break: break-word;
  }

  .commit-body {
    margin: 0;
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    border: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    white-space: pre-wrap;
    word-break: break-word;
    max-height: calc(var(--toolbar-height) * 3);
    overflow-y: auto;
  }

  .commit-people-grid {
    display: grid;
    grid-template-columns: var(--meta-label-width) 1fr;
    gap: var(--space-half) var(--space-2);
    margin: 0;
    font-size: var(--font-size-xs);
  }

  .commit-people-grid dt {
    color: var(--text-muted);
    font-weight: 500;
  }

  .commit-people-grid dd {
    margin: 0;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    color: var(--text-primary);
    min-width: 0;
  }

  .person-name {
    font-weight: 500;
  }

  .person-email,
  .person-time {
    font-family: var(--font-mono);
    color: var(--text-muted);
  }

  .parent-selector-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    padding-top: var(--space-1);
    border-top: var(--space-hairline) solid var(--border-subtle);
  }

  .parent-bar-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
    white-space: nowrap;
  }

  .parent-chip {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-sm);
    border: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
    max-width: 100%;
    min-width: 0;
  }

  .parent-chip-root {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
    font-weight: 500;
  }

  .parent-selector-group {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .parent-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
    max-width: 100%;
  }

  .parent-btn:hover {
    background: var(--bg-surface-hover);
  }

  .parent-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .parent-btn-active {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .parent-btn-active .parent-sha,
  .parent-btn-active .parent-subject {
    color: var(--accent-contrast);
  }

  .parent-index {
    font-weight: 600;
    flex-shrink: 0;
  }

  .parent-sha {
    font-family: var(--font-mono);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .parent-subject {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 28ch;
  }

  .inline-status {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .inline-error-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
  }
</style>
