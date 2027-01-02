<script lang="ts">
  // 远端管理对话框五模式表单与预览体（12D.3）：Add / Edit / Rename / Delete / Prune
  import type { RemoteEntry, RemoteUrlEntry } from '$lib/ipc';
  import type { RemotePruneExecutionResult } from '../../app/remote-operations';
  import {
    formatRemoteSourceScopeLabel,
    type RemoteAddValidationResult,
    type RemoteDialogRequest,
    type RemoteEditValidationResult,
    type RemoteRenameValidationResult,
  } from './remotes-model';

  interface RemoteDialogBodyProps {
    request: RemoteDialogRequest;
    targetRemote: RemoteEntry | null;
    fetchEntries: readonly RemoteUrlEntry[];
    explicitPushEntries: readonly RemoteUrlEntry[];
    selectedFetchEntry: RemoteUrlEntry | null;
    selectedPushEntry: RemoteUrlEntry | null;
    isBlocked: boolean;
    isEffectiveBusy: boolean;
    addName: string;
    addFetchUrl: string;
    addPushUrl: string;
    addValidation: RemoteAddValidationResult;
    editFetchUrl: string;
    editPushUrl: string;
    resetPushToInherited: boolean;
    editValidation: RemoteEditValidationResult | null;
    renameNewName: string;
    renameValidation: RemoteRenameValidationResult | null;
    pruneProgressMessage: string | null;
    pruneAuthWaiting: boolean;
    pruneAuthPromptHint: string | null;
    pruneResult: RemotePruneExecutionResult | null;
    onPrimaryInputMount?: (el: HTMLInputElement | null) => void;
    onAddNameChange: (val: string) => void;
    onAddFetchUrlChange: (val: string) => void;
    onAddPushUrlChange: (val: string) => void;
    onSelectFetchSlot: (entryId: string) => void;
    onEditFetchUrlChange: (val: string) => void;
    onSelectPushSlot: (entryId: string) => void;
    onEditPushUrlChange: (val: string) => void;
    onResetPushChange: (checked: boolean) => void;
    onRenameNewNameChange: (val: string) => void;
  }

  let {
    request,
    targetRemote,
    fetchEntries,
    explicitPushEntries,
    selectedFetchEntry,
    selectedPushEntry,
    isBlocked,
    isEffectiveBusy,
    addName,
    addFetchUrl,
    addPushUrl,
    addValidation,
    editFetchUrl,
    editPushUrl,
    resetPushToInherited,
    editValidation,
    renameNewName,
    renameValidation,
    pruneProgressMessage,
    pruneAuthWaiting,
    pruneAuthPromptHint,
    pruneResult,
    onPrimaryInputMount = undefined,
    onAddNameChange,
    onAddFetchUrlChange,
    onAddPushUrlChange,
    onSelectFetchSlot,
    onEditFetchUrlChange,
    onSelectPushSlot,
    onEditPushUrlChange,
    onResetPushChange,
    onRenameNewNameChange,
  }: RemoteDialogBodyProps = $props();
</script>

{#if request.mode === 'add'}
  <p class="remote-dialog-intro">
    新增本地仓库远端配置。留空 Push URL 时将默认继承 Fetch URL；严禁在地址中嵌入明文密码或 Token。
  </p>

  <label class="remote-field">
    <span class="remote-field-label">远端名称（必填）</span>
    <input
      {@attach (node) => {
        onPrimaryInputMount?.(node);
        return () => {
          onPrimaryInputMount?.(null);
        };
      }}
      type="text"
      class="remote-input"
      data-testid="remote-add-name-input"
      placeholder="例如 origin 或 upstream"
      value={addName}
      disabled={isBlocked}
      oninput={(event) => onAddNameChange(event.currentTarget.value)}
    />
    {#if addName.length > 0 && addValidation.nameError}
      <span class="remote-field-error" data-testid="remote-add-name-error">
        {addValidation.nameError}
      </span>
    {/if}
  </label>

  <label class="remote-field">
    <span class="remote-field-label">Fetch URL（必填）</span>
    <input
      type="text"
      class="remote-input remote-input-mono"
      data-testid="remote-add-fetch-url-input"
      placeholder="https://example.com/org/repo.git 或 git@example.com:org/repo.git"
      value={addFetchUrl}
      disabled={isBlocked}
      oninput={(event) => onAddFetchUrlChange(event.currentTarget.value)}
    />
    {#if addFetchUrl.length > 0 && addValidation.fetchUrlError}
      <span class="remote-field-error" data-testid="remote-add-fetch-error">
        {addValidation.fetchUrlError}
      </span>
    {/if}
  </label>

  <label class="remote-field">
    <span class="remote-field-label">独立 Push URL（可选，留空继承 Fetch URL）</span>
    <input
      type="text"
      class="remote-input remote-input-mono"
      data-testid="remote-add-push-url-input"
      placeholder="留空则继承 Fetch URL"
      value={addPushUrl}
      disabled={isBlocked}
      oninput={(event) => onAddPushUrlChange(event.currentTarget.value)}
    />
    {#if addPushUrl.length > 0 && addValidation.pushUrlError}
      <span class="remote-field-error" data-testid="remote-add-push-error">
        {addValidation.pushUrlError}
      </span>
    {/if}
  </label>
{:else if request.mode === 'edit' && targetRemote !== null}
  <p class="remote-dialog-intro">
    按槽位精确更新本地主配置中的 Fetch URL 或 Push URL。非本地配置（全局/外部引入）仅支持只读查看。
  </p>

  {#if fetchEntries.length > 1}
    <label class="remote-field">
      <span class="remote-field-label">目标 Fetch URL 槽位（共 {fetchEntries.length} 条）</span>
      <select
        class="remote-select"
        data-testid="remote-edit-fetch-slot-select"
        value={selectedFetchEntry?.entryId ?? ''}
        disabled={isBlocked}
        onchange={(event) => onSelectFetchSlot(event.currentTarget.value)}
      >
        {#each fetchEntries as entry, idx (entry.entryId)}
          <option value={entry.entryId}>
            #{idx + 1} · {entry.displayUrl}（{formatRemoteSourceScopeLabel(entry.sourceScope)}）
          </option>
        {/each}
      </select>
    </label>
  {/if}

  <label class="remote-field">
    <span class="remote-field-label">
      Fetch URL
      {#if selectedFetchEntry && !selectedFetchEntry.editable}
        <span class="remote-inline-tag">
          {formatRemoteSourceScopeLabel(selectedFetchEntry.sourceScope)}
        </span>
      {/if}
    </span>
    <input
      {@attach (node) => {
        onPrimaryInputMount?.(node);
        return () => {
          onPrimaryInputMount?.(null);
        };
      }}
      type="text"
      class="remote-input remote-input-mono"
      data-testid="remote-edit-fetch-url-input"
      value={editFetchUrl}
      disabled={isBlocked || (selectedFetchEntry !== null && !selectedFetchEntry.editable)}
      oninput={(event) => onEditFetchUrlChange(event.currentTarget.value)}
    />
    {#if editValidation?.fetchUrlError}
      <span class="remote-field-error" data-testid="remote-edit-fetch-error">
        {editValidation.fetchUrlError}
      </span>
    {/if}
  </label>

  <div class="remote-divider"></div>

  {#if !targetRemote.pushUrlInherited && explicitPushEntries.length > 1}
    <label class="remote-field">
      <span class="remote-field-label">
        目标 Push URL 槽位（共 {explicitPushEntries.length} 条显式配置）
      </span>
      <select
        class="remote-select"
        data-testid="remote-edit-push-slot-select"
        value={selectedPushEntry?.entryId ?? ''}
        disabled={isBlocked || resetPushToInherited}
        onchange={(event) => onSelectPushSlot(event.currentTarget.value)}
      >
        {#each explicitPushEntries as entry, idx (entry.entryId)}
          <option value={entry.entryId}>
            #{idx + 1} · {entry.displayUrl}（{formatRemoteSourceScopeLabel(entry.sourceScope)}）
          </option>
        {/each}
      </select>
    </label>
  {/if}

  <label class="remote-field">
    <span class="remote-field-label">
      Push URL
      <span class="remote-inline-tag">
        {targetRemote.pushUrlInherited ? '当前继承自 Fetch' : '当前为独立配置'}
      </span>
    </span>
    <input
      type="text"
      class="remote-input remote-input-mono"
      data-testid="remote-edit-push-url-input"
      placeholder={targetRemote.pushUrlInherited
        ? '输入独立 Push URL 以覆盖继承（留空保持继承）'
        : '编辑当前 Push URL'}
      value={editPushUrl}
      disabled={isBlocked ||
        resetPushToInherited ||
        (selectedPushEntry !== null && !selectedPushEntry.editable)}
      oninput={(event) => onEditPushUrlChange(event.currentTarget.value)}
    />
    {#if editValidation?.pushUrlError}
      <span class="remote-field-error" data-testid="remote-edit-push-error">
        {editValidation.pushUrlError}
      </span>
    {/if}
  </label>

  {#if !targetRemote.pushUrlInherited}
    <label class="remote-checkbox">
      <input
        type="checkbox"
        checked={resetPushToInherited}
        disabled={isBlocked}
        data-testid="remote-edit-reset-push-checkbox"
        onchange={(event) => onResetPushChange(event.currentTarget.checked)}
      />
      <span>清除显式 Push URL 配置，恢复默认继承 Fetch URL</span>
    </label>
  {/if}
{:else if request.mode === 'rename' && targetRemote !== null}
  <p class="remote-dialog-intro">
    重命名远端将同步迁移该远端下的本地追踪分支引用与本地分支上游配置，不会修改远端服务器本身。
  </p>

  <dl class="remote-summary-box" data-testid="remote-rename-impact">
    <div class="remote-summary-row">
      <dt>原远端名称</dt>
      <dd><code>{targetRemote.name}</code></dd>
    </div>
    <div class="remote-summary-row">
      <dt>受影响追踪分支</dt>
      <dd data-testid="remote-rename-tracking-count">
        {targetRemote.trackingBranches.length} 条
        {#if targetRemote.trackingBranches.length > 0}
          <span class="remote-summary-sub">
            （{targetRemote.trackingBranches.slice(0, 5).join('、')}{targetRemote.trackingBranches.length > 5 ? ' 等' : ''}）
          </span>
        {/if}
      </dd>
    </div>
    <div class="remote-summary-row">
      <dt>受影响上游分支</dt>
      <dd data-testid="remote-rename-upstream-list">
        {targetRemote.upstreamLocalBranches.length > 0
          ? targetRemote.upstreamLocalBranches.join('、')
          : '无本地分支关联此远端'}
      </dd>
    </div>
  </dl>

  <label class="remote-field">
    <span class="remote-field-label">新远端名称</span>
    <input
      {@attach (node) => {
        onPrimaryInputMount?.(node);
        return () => {
          onPrimaryInputMount?.(null);
        };
      }}
      type="text"
      class="remote-input"
      data-testid="remote-rename-input"
      value={renameNewName}
      disabled={isBlocked}
      oninput={(event) => onRenameNewNameChange(event.currentTarget.value)}
    />
    {#if renameValidation?.newNameError}
      <span class="remote-field-error" data-testid="remote-rename-error">
        {renameValidation.newNameError}
      </span>
    {/if}
  </label>
{:else if request.mode === 'delete' && targetRemote !== null}
  <div class="remote-alert remote-alert-warning" data-testid="remote-delete-warning">
    <strong>确认删除本地远端配置？</strong>
    此操作仅从当前本地仓库移除远端 <code>{targetRemote.name}</code> 的配置与本地追踪分支，不会删除远端服务器上的仓库或提交。
  </div>

  <dl class="remote-summary-box" data-testid="remote-delete-impact">
    <div class="remote-summary-row">
      <dt>远端名称</dt>
      <dd><code>{targetRemote.name}</code></dd>
    </div>
    <div class="remote-summary-row">
      <dt>Fetch 地址</dt>
      <dd><code>{targetRemote.fetchUrls.join('；') || '无'}</code></dd>
    </div>
    <div class="remote-summary-row">
      <dt>将移除追踪分支</dt>
      <dd data-testid="remote-delete-tracking-list">
        {targetRemote.trackingBranches.length} 条
        {#if targetRemote.trackingBranches.length > 0}
          <span class="remote-summary-sub">
            （{targetRemote.trackingBranches.slice(0, 6).join('、')}{targetRemote.trackingBranches.length > 6 ? ' 等' : ''}）
          </span>
        {/if}
      </dd>
    </div>
    <div class="remote-summary-row">
      <dt>将解除上游关联</dt>
      <dd data-testid="remote-delete-upstream-list">
        {targetRemote.upstreamLocalBranches.length > 0
          ? targetRemote.upstreamLocalBranches.join('、')
          : '无受影响本地分支'}
      </dd>
    </div>
  </dl>
{:else if request.mode === 'prune' && targetRemote !== null}
  <p class="remote-dialog-intro">
    连接远端 <code>{targetRemote.name}</code> 检查并清理本地已失效的远端追踪分支（仅清理该远端追踪分支，绝不触碰本地标签或其他远端）。
  </p>

  <dl class="remote-summary-box" data-testid="remote-prune-scope">
    <div class="remote-summary-row">
      <dt>目标远端</dt>
      <dd><code>{targetRemote.name}</code></dd>
    </div>
    <div class="remote-summary-row">
      <dt>Fetch 地址</dt>
      <dd><code>{targetRemote.fetchUrls.join('；') || '无'}</code></dd>
    </div>
    <div class="remote-summary-row">
      <dt>当前追踪分支</dt>
      <dd>
        {targetRemote.trackingBranches.length} 条
        {#if targetRemote.trackingBranches.length > 0}
          <span class="remote-summary-sub">
            （{targetRemote.trackingBranches.slice(0, 6).join('、')}{targetRemote.trackingBranches.length > 6 ? ' 等' : ''}）
          </span>
        {/if}
      </dd>
    </div>
  </dl>

  {#if isEffectiveBusy}
    <div class="remote-alert remote-alert-info" data-testid="remote-prune-progress">
      <span>
        {pruneAuthWaiting
          ? (pruneAuthPromptHint ?? '正在等待系统凭据助手或 SSH 交互认证完成…')
          : (pruneProgressMessage ?? `正在清理远端 ${targetRemote.name} 的失效追踪分支…`)}
      </span>
    </div>
  {/if}

  {#if pruneResult !== null}
    <div
      class={[
        'remote-alert',
        pruneResult.outcome === 'succeeded'
          ? 'remote-alert-success'
          : pruneResult.outcome === 'failed'
            ? 'remote-alert-error'
            : 'remote-alert-warning',
      ]}
      data-testid="remote-prune-result"
      data-outcome={pruneResult.outcome}
    >
      <strong>{pruneResult.message}</strong>
      {#if pruneResult.prunedTrackingBranches.length > 0}
        <ul class="remote-result-list" data-testid="remote-pruned-branches-list">
          {#each pruneResult.prunedTrackingBranches as branchName (branchName)}
            <li><code>{branchName}</code></li>
          {/each}
        </ul>
      {/if}
      {#if pruneResult.nextStep}
        <div class="remote-alert-next">{pruneResult.nextStep}</div>
      {/if}
    </div>
  {/if}
{/if}

<style>
  .remote-dialog-intro {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    line-height: var(--line-height-base);
  }

  .remote-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    font-size: var(--font-size-xs);
  }

  .remote-field-label {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    color: var(--text-secondary);
    font-weight: 600;
  }

  .remote-inline-tag {
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-segment);
    color: var(--text-muted);
    font-weight: 500;
  }

  .remote-input,
  .remote-select {
    width: 100%;
    padding: var(--space-1-5) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    box-sizing: border-box;
  }

  .remote-input-mono {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .remote-input:focus-visible,
  .remote-select:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .remote-field-error {
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
  }

  .remote-divider {
    height: var(--space-hairline);
    background: var(--border-subtle);
  }

  .remote-checkbox {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
    cursor: pointer;
  }

  .remote-summary-box {
    margin: 0;
    padding: var(--branch-summary-pad-y) var(--branch-summary-pad-x);
    border: var(--space-hairline) solid var(--branch-summary-border);
    border-radius: var(--radius-sm);
    background: var(--branch-summary-bg);
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    font-size: var(--font-size-xs);
  }

  .remote-summary-row {
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
  }

  .remote-summary-row dt {
    width: var(--branch-summary-label-width);
    flex-shrink: 0;
    color: var(--text-muted);
    font-weight: 600;
  }

  .remote-summary-row dd {
    margin: 0;
    min-width: 0;
    flex: 1;
    word-break: break-word;
  }

  .remote-summary-sub {
    color: var(--text-muted);
  }

  .remote-alert {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
  }

  .remote-alert-info {
    background: var(--branch-notice-info-bg);
    border-color: var(--branch-notice-info-border);
    color: var(--branch-notice-info-text);
  }

  .remote-alert-success {
    background: var(--branch-notice-success-bg);
    border-color: var(--branch-notice-success-border);
    color: var(--branch-notice-success-text);
  }

  .remote-alert-warning {
    background: var(--branch-notice-warning-bg);
    border-color: var(--branch-notice-warning-border);
    color: var(--branch-notice-warning-text);
  }

  .remote-alert-error {
    background: var(--branch-notice-error-bg);
    border-color: var(--branch-notice-error-border);
    color: var(--branch-notice-error-text);
  }

  .remote-alert-next {
    font-size: var(--font-size-xs);
    opacity: 0.92;
  }

  .remote-result-list {
    margin: var(--space-half) 0 0;
    padding-left: var(--space-4);
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }
</style>
