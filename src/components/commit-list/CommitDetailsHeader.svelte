<script lang="ts">
  // 提交详情头信息：严格分层呈现 提交身份与引用 → 完整提交说明 → 父节点对比基准，去嵌套边框并适配 900px 窄窗
  import type { CommandError } from '$lib/ipc';
  import type {
    CommitDetailResponse,
    CommitParentSummary,
  } from '$lib/ipc_m11';
  import CommitAuthorAvatar from './CommitAuthorAvatar.svelte';
  import CommitDetailsParentBar from './CommitDetailsParentBar.svelte';
  import type { CommitRefBadge } from './commit-list-types';
  import type {
    CommitDetailsController,
    CommitParentMode,
  } from './commit-details-types';
  import {
    formatCommitIsoTimestamp,
    formatCommitTimestamp,
  } from './commit-list-refs';
  import {
    shouldCollapseCommitBody,
    type CommitShaCopyFeedback,
  } from './commit-details-view-model';

  let {
    activeDetail,
    copyFeedback,
    detailBadges,
    hasDistinctCommitter,
    parentMode,
    resolvedParents,
    activeSelectedParentOid,
    isBodyExpanded,
    isDetailLoading,
    detailError,
    activeController,
    handleSelectParent,
    handleCopySha,
    handleToggleBodyExpand,
    handleRetryDetail,
  }: {
    activeDetail: CommitDetailResponse;
    copyFeedback: CommitShaCopyFeedback;
    detailBadges: readonly CommitRefBadge[];
    hasDistinctCommitter: boolean;
    parentMode: CommitParentMode;
    resolvedParents: readonly CommitParentSummary[];
    activeSelectedParentOid: string | null;
    isBodyExpanded: boolean;
    isDetailLoading: boolean;
    detailError: CommandError | null;
    activeController: CommitDetailsController | null;
    handleSelectParent: (nextParentOid: string) => void;
    handleCopySha: () => Promise<void>;
    handleToggleBodyExpand: () => void;
    handleRetryDetail: () => void;
  } = $props();

  const displayAuthorName = $derived(
    activeDetail.authorName.trim().length > 0 ? activeDetail.authorName : '未知作者',
  );
  const displayCommitterName = $derived(
    activeDetail.committerName.trim().length > 0 ? activeDetail.committerName : '未知提交者',
  );
  const isLongBody = $derived(shouldCollapseCommitBody(activeDetail.body));
  const isBodyVisuallyCollapsed = $derived(isLongBody && !isBodyExpanded);
  const copyBtnLabel = $derived(
    copyFeedback.status === 'copied'
      ? '已复制'
      : copyFeedback.status === 'failed'
        ? '复制失败'
        : '复制 SHA',
  );
</script>

<header class="commit-header" data-testid="commit-details-header">
  <!-- 层次 1：提交身份与引用（本地确定性头像、作者/提交者分层、引用徽标与完整可复制 SHA） -->
  <section
    class="header-section identity-section"
    data-testid="commit-detail-identity-section"
    aria-label="提交身份与引用"
  >
    <div class="identity-primary-row" data-testid="commit-detail-people">
      <div class="identity-avatar-slot">
        <CommitAuthorAvatar authorName={activeDetail.authorName} />
      </div>

      <div class="identity-people-col">
        <div
          class="person-row person-row-author commit-details-selectable"
          data-testid="commit-detail-author"
        >
          <span class="person-name">{displayAuthorName}</span>
          {#if activeDetail.authorEmail}
            <span class="person-email">&lt;{activeDetail.authorEmail}&gt;</span>
          {/if}
          <time
            class="person-time"
            datetime={formatCommitIsoTimestamp(activeDetail.authorTimestampSec)}
          >
            {formatCommitTimestamp(activeDetail.authorTimestampSec)}
          </time>
          {#if !hasDistinctCommitter}
            <span
              class="same-committer-note"
              data-testid="commit-detail-committer"
              data-committer-distinct="false"
            >
              同提交者
            </span>
          {/if}
        </div>

        {#if hasDistinctCommitter}
          <div
            class="person-row person-row-committer commit-details-selectable"
            data-testid="commit-detail-committer"
            data-committer-distinct="true"
          >
            <span class="committer-avatar-slot">
              <CommitAuthorAvatar authorName={activeDetail.committerName} />
            </span>
            <span class="person-role-label">提交者</span>
            <span class="person-name">{displayCommitterName}</span>
            {#if activeDetail.committerEmail}
              <span class="person-email">&lt;{activeDetail.committerEmail}&gt;</span>
            {/if}
            <time
              class="person-time"
              datetime={formatCommitIsoTimestamp(activeDetail.committerTimestampSec)}
            >
              {formatCommitTimestamp(activeDetail.committerTimestampSec)}
            </time>
          </div>
        {/if}
      </div>
    </div>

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
          class={[
            'copy-sha-btn',
            copyFeedback.status === 'copied' && 'copy-sha-btn-copied',
            copyFeedback.status === 'failed' && 'copy-sha-btn-failed',
          ]}
          data-testid="commit-copy-sha-btn"
          data-copy-state={copyFeedback.status}
          aria-label="复制完整提交 SHA"
          title="复制完整提交 SHA"
          onclick={() => {
            void handleCopySha();
          }}
        >
          {#if copyFeedback.status === 'copied'}
            <svg
              class="btn-icon"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.75"
              stroke-linecap="round"
              stroke-linejoin="round"
              aria-hidden="true"
            >
              <path d="M3.25 8.5 6.5 11.75 12.75 4.5" />
            </svg>
          {:else if copyFeedback.status === 'failed'}
            <svg
              class="btn-icon"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.6"
              stroke-linecap="round"
              stroke-linejoin="round"
              aria-hidden="true"
            >
              <circle cx="8" cy="8" r="5.75" />
              <path d="M8 5v3.25M8 10.75h.01" />
            </svg>
          {:else}
            <svg
              class="btn-icon"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
              aria-hidden="true"
            >
              <rect x="5.5" y="5.5" width="7.5" height="8" rx="1.25" />
              <path d="M10.5 5.5V3.75A1.25 1.25 0 0 0 9.25 2.5H4.25A1.25 1.25 0 0 0 3 3.75v6A1.25 1.25 0 0 0 4.25 11H5.5" />
            </svg>
          {/if}
          <span>{copyBtnLabel}</span>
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

    <!-- 无障碍状态播报区：常驻 DOM 与无障碍树，空闲态视觉隐藏且脱离流，复制成功或失败时恢复流内可见反馈 -->
    <div
      class={[
        'copy-status-live',
        copyFeedback.status === 'idle' && 'copy-status-idle',
        copyFeedback.status === 'copied' && 'copy-status-copied',
        copyFeedback.status === 'failed' && 'copy-status-failed',
      ]}
      data-testid="commit-copy-sha-status"
      data-copy-state={copyFeedback.status}
      role="status"
      aria-live="polite"
    >
      {copyFeedback.message}
    </div>
  </section>

  <!-- 层次 2：完整提交说明（系统无衬线字体、去输入框边框、长正文支持按需折叠不挤压 Diff） -->
  <section
    class="header-section commit-message-block"
    data-testid="commit-detail-message"
    aria-label="完整提交说明"
  >
    <h2
      class="commit-subject commit-details-selectable"
      data-testid="commit-detail-subject"
    >
      {activeDetail.subject.length > 0 ? activeDetail.subject : '(无提交说明)'}
    </h2>
    {#if activeDetail.body.length > 0}
      <div
        class={[
          'commit-body',
          'commit-details-selectable',
          isBodyVisuallyCollapsed && 'commit-body-collapsed',
        ]}
        data-testid="commit-detail-body"
        data-body-collapsed={isBodyVisuallyCollapsed ? 'true' : 'false'}
      >
        {activeDetail.body}
      </div>
      {#if isLongBody}
        <button
          type="button"
          class="body-toggle-btn"
          data-testid="commit-body-toggle-btn"
          aria-expanded={isBodyExpanded}
          onclick={handleToggleBodyExpand}
        >
          {isBodyExpanded ? '收起说明' : '展开完整说明'}
        </button>
      {/if}
    {/if}
  </section>

  <!-- 层次 3：父节点对比基准（0 父根提交 / 1 父普通提交 / 多父合并提交切换） -->
  <CommitDetailsParentBar
    mode={parentMode}
    parents={resolvedParents}
    selectedParentOid={activeSelectedParentOid}
    isLoading={isDetailLoading}
    onSelectParent={handleSelectParent}
  />

  {#if detailError !== null}
    <div
      class="inline-error-bar"
      data-testid="commit-details-inline-error"
      data-error-code={detailError.code}
      role="alert"
    >
      <span class="inline-error-text">[{detailError.code}] {detailError.message}</span>
      {#if activeController !== null}
        <button
          type="button"
          class="inline-retry-btn"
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
    gap: var(--details-section-gap);
    padding: var(--details-pad-y) var(--details-pad-x);
    background: var(--details-header-bg);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
    min-width: 0;
    overflow: hidden;
  }

  .header-section {
    display: flex;
    flex-direction: column;
    gap: var(--space-1-5);
    min-width: 0;
  }

  .identity-section {
    position: relative;
  }

  .header-section + .header-section {
    padding-top: var(--details-section-gap);
    border-top: var(--space-hairline) solid var(--details-divider-color);
  }

  .identity-primary-row {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    min-width: 0;
  }

  .identity-avatar-slot {
    --commit-avatar-size: var(--details-avatar-size);
    --commit-avatar-font-size: var(--details-avatar-font-size);
    display: inline-flex;
    flex-shrink: 0;
    padding-top: var(--space-half);
  }

  .committer-avatar-slot {
    --commit-avatar-size: var(--details-committer-avatar-size);
    --commit-avatar-font-size: var(--details-committer-avatar-font-size);
    display: inline-flex;
    flex-shrink: 0;
  }

  .identity-people-col {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    min-width: 0;
    flex: 1;
  }

  .person-row {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--space-half) var(--space-1-5);
    min-width: 0;
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
  }

  .person-row-author {
    font-size: var(--font-size-sm);
    color: var(--text-primary);
  }

  .person-row-committer {
    align-items: center;
    color: var(--text-secondary);
  }

  .person-role-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-muted);
    white-space: nowrap;
  }

  .person-name {
    font-weight: 600;
    color: var(--text-primary);
    overflow-wrap: anywhere;
  }

  .person-row-committer .person-name {
    font-weight: 500;
    color: var(--text-secondary);
  }

  .person-email {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    overflow-wrap: anywhere;
  }

  .person-time {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    white-space: nowrap;
  }

  .same-committer-note {
    padding: 0 var(--space-1-5);
    border-radius: var(--radius-pill);
    background: var(--bg-segment);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    white-space: nowrap;
  }

  .sha-and-badges-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1-5) var(--space-2);
    min-width: 0;
  }

  .sha-group {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5);
    min-width: 0;
    max-width: 100%;
  }

  .full-sha {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    background: var(--details-sha-bg);
    border-radius: var(--radius-sm);
    padding: var(--space-half) var(--space-1-5);
    overflow-wrap: anywhere;
    word-break: break-all;
    max-width: 100%;
  }

  .copy-sha-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .copy-sha-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    color: var(--text-primary);
    border-color: var(--border-strong);
  }

  .copy-sha-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .copy-sha-btn-copied {
    background: var(--details-copy-success-bg);
    color: var(--details-copy-success-text);
    border-color: transparent;
  }

  .copy-sha-btn-failed {
    background: var(--details-copy-error-bg);
    color: var(--details-copy-error-text);
    border-color: transparent;
  }

  .btn-icon {
    width: var(--details-icon-size);
    height: var(--details-icon-size);
    flex-shrink: 0;
  }

  .copy-status-live {
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    overflow-wrap: anywhere;
  }

  .copy-status-idle {
    position: absolute;
    width: var(--space-hairline);
    height: var(--space-hairline);
    padding: 0;
    margin: 0;
    border: 0;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }

  .copy-status-copied {
    color: var(--details-copy-success-text);
  }

  .copy-status-failed {
    color: var(--details-copy-error-text);
  }

  .detail-badges {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
    max-width: 100%;
  }

  .ref-badge {
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    line-height: 1.2;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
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
  }

  .ref-badge-tag {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .commit-subject {
    margin: 0;
    font-family: var(--font-sans);
    font-size: var(--font-size-md);
    font-weight: 600;
    line-height: var(--line-height-base);
    color: var(--text-primary);
    overflow-wrap: anywhere;
    word-break: break-word;
  }

  .commit-body {
    margin: 0;
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    word-break: break-word;
    max-height: var(--details-body-expanded-max-height);
    overflow-y: auto;
  }

  .commit-body-collapsed {
    max-height: var(--details-body-collapsed-max-height);
    overflow: hidden;
  }

  .body-toggle-btn {
    align-self: flex-start;
    padding: var(--space-half) var(--space-1);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--accent-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
  }

  .body-toggle-btn:hover {
    background: var(--bg-surface-hover);
  }

  .body-toggle-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .inline-error-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1-5) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
  }

  .inline-error-text {
    min-width: 0;
    overflow-wrap: anywhere;
  }

  .inline-retry-btn {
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

  .inline-retry-btn:hover {
    background: var(--bg-surface-hover);
  }

  .inline-retry-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }
</style>
