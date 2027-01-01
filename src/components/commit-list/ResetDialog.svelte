<script lang="ts">
  // Reset 到目标提交确认对话框（12C.2）：
  // - 完整支持 Soft / Mixed（默认）/ Hard 三种模式并准确说明对 HEAD / 暂存区 / 工作区的影响；
  // - Hard 模式强制展示高危警示并冻结被确认的仓库快照基线（分支/HEAD/双版本/代次/模式/目标提交），
  //   任一影响操作范围的字段变化或恢复锁建立时立即撤销确认；
  // - 消费恢复锁与外部忙碌状态，提供 Tab 焦点循环与焦点恢复。
  import { onDestroy, untrack } from 'svelte';
  import type { HeadKind, RepoSnapshot, ResetMode } from '$lib/ipc';
  import type { CommitSummaryEntry } from '$lib/ipc_m11';
  import {
    captureModalPreviousFocus,
    handleModalTabCycle,
  } from '../shared/modal-focus-trap';

  /** Hard Reset 高危确认时在前端冻结的仓库快照基线（仅用于前端提交前一致性核验，绝不发往后端 IPC） */
  export interface ResetHardConfirmationBaseline {
    readonly repoId: string;
    readonly selectionGeneration: number;
    readonly headKind: HeadKind;
    readonly headBranch: string | null;
    readonly headOid: string;
    readonly stateVersion: number;
    readonly indexVersion: number;
    readonly targetCommitOid: string;
    readonly mode: ResetMode;
  }

  export interface ResetDialogConfirmPayload {
    readonly targetCommitOid: string;
    readonly mode: ResetMode;
    readonly confirmHardReset: boolean;
    /** Hard 模式下冻结的被确认仓库快照基线；提交前供编排层二次比对 */
    readonly confirmedBaseline?: ResetHardConfirmationBaseline | null;
  }

  interface ResetDialogProps {
    entry: CommitSummaryEntry;
    snapshot?: RepoSnapshot | null;
    selectionGeneration?: number;
    headOid?: string | null;
    headBranch?: string | null;
    dirtyCount?: number;
    submitting?: boolean;
    externalBusy?: boolean;
    needsRecovery?: boolean;
    recoveryReason?: string | null;
    errorMessage?: string | null;
    onCancel: () => void;
    onConfirm: (payload: ResetDialogConfirmPayload) => void;
  }

  interface ResetModeSpec {
    readonly mode: ResetMode;
    readonly title: string;
    readonly badge: string;
    readonly headImpact: string;
    readonly indexImpact: string;
    readonly worktreeImpact: string;
    readonly danger: boolean;
  }

  const RESET_MODE_SPECS: readonly ResetModeSpec[] = [
    {
      mode: 'Soft',
      title: 'Soft（软重置）',
      badge: '安全',
      headImpact: '移动当前分支 HEAD 至目标提交',
      indexImpact: '保留暂存区全部内容（被撤回提交的差异将停留在暂存区）',
      worktreeImpact: '完全保留工作区文件',
      danger: false,
    },
    {
      mode: 'Mixed',
      title: 'Mixed（混合重置）',
      badge: '默认',
      headImpact: '移动当前分支 HEAD 至目标提交',
      indexImpact:
        '将暂存区重置为目标提交快照（清空既有暂存；仅存在于暂存区且与当前工作区不同的中间版本会丢失）',
      worktreeImpact:
        '保留当前工作区文件现状（改动变为未暂存更改；无法保留被覆盖的暂存区独有版本）',
      danger: false,
    },
    {
      mode: 'Hard',
      title: 'Hard（硬重置）',
      badge: '高危',
      headImpact: '移动当前分支 HEAD 至目标提交',
      indexImpact: '清空并重写暂存区至目标提交快照',
      worktreeImpact: '永久丢弃所有已跟踪文件的未提交工作区修改（不可撤销）',
      danger: true,
    },
  ];

  let {
    entry,
    snapshot = null,
    selectionGeneration = 0,
    headOid = null,
    headBranch = null,
    dirtyCount = 0,
    submitting = false,
    externalBusy = false,
    needsRecovery = false,
    recoveryReason = null,
    errorMessage = null,
    onCancel,
    onConfirm,
  }: ResetDialogProps = $props();

  let selectedMode = $state<ResetMode>('Mixed');
  let confirmHardReset = $state<boolean>(false);
  let hardConfirmationBaseline = $state<ResetHardConfirmationBaseline | null>(
    null,
  );
  let staleHardConfirmNotice = $state<string | null>(null);
  let dialogEl = $state<HTMLFormElement | null>(null);
  let cancelBtnEl = $state<HTMLButtonElement | null>(null);
  let lastTargetOid: string | null = null;
  let lastHardScopeKey: string | null = null;

  const previousFocus = captureModalPreviousFocus();
  onDestroy(() => {
    previousFocus?.restore();
  });

  const effectiveHeadOid = $derived<string | null>(
    snapshot?.headOid ?? headOid,
  );
  const effectiveHeadBranch = $derived<string | null>(
    snapshot?.headBranch ?? headBranch,
  );
  const effectiveDirtyCount = $derived<number>(
    snapshot !== null ? snapshot.files.length : dirtyCount,
  );
  const isBlocked = $derived<boolean>(
    submitting || externalBusy || needsRecovery,
  );
  const isHardMode = $derived<boolean>(selectedMode === 'Hard');

  /** 当前实时快照的 Hard Reset 确认基线（若传入了权威 snapshot，须具备非空有效 HEAD OID） */
  function buildCurrentHardBaseline(): ResetHardConfirmationBaseline | null {
    if (snapshot === null) {
      return null;
    }
    if (snapshot.headKind === 'Unborn' || snapshot.headOid === null) {
      return null;
    }
    return {
      repoId: snapshot.repoId,
      selectionGeneration,
      headKind: snapshot.headKind,
      headBranch: snapshot.headBranch,
      headOid: snapshot.headOid,
      stateVersion: snapshot.stateVersion,
      indexVersion: snapshot.indexVersion,
      targetCommitOid: entry.oid,
      mode: selectedMode,
    };
  }

  function isHardBaselineMatchingCurrent(
    baseline: ResetHardConfirmationBaseline | null,
  ): boolean {
    if (snapshot === null) {
      // 孤立组件渲染未注入完整 snapshot 时，允许仅由复选框确认（受下面 scopeKey 漂移保护）
      return true;
    }
    const current = buildCurrentHardBaseline();
    if (baseline === null || current === null) {
      return false;
    }
    return (
      baseline.repoId === current.repoId &&
      baseline.selectionGeneration === current.selectionGeneration &&
      baseline.headKind === current.headKind &&
      baseline.headBranch === current.headBranch &&
      baseline.headOid === current.headOid &&
      baseline.stateVersion === current.stateVersion &&
      baseline.indexVersion === current.indexVersion &&
      baseline.targetCommitOid === current.targetCommitOid &&
      baseline.mode === current.mode
    );
  }

  const hardScopeKey = $derived<string>(
    snapshot !== null
      ? [
          snapshot.repoId,
          selectionGeneration,
          snapshot.headKind,
          snapshot.headBranch ?? '',
          snapshot.headOid ?? '',
          snapshot.stateVersion,
          snapshot.indexVersion,
          entry.oid,
          selectedMode,
        ].join('|')
      : [
          selectionGeneration,
          headBranch ?? '',
          headOid ?? '',
          dirtyCount,
          entry.oid,
          selectedMode,
        ].join('|'),
  );

  const canSubmit = $derived<boolean>(
    !isBlocked &&
      (!isHardMode ||
        (confirmHardReset &&
          isHardBaselineMatchingCurrent(hardConfirmationBaseline))),
  );

  // 目标提交变化时重置为安全的 Mixed 模式并清空高危确认
  $effect(() => {
    const nextOid = entry.oid;
    if (lastTargetOid !== nextOid) {
      lastTargetOid = nextOid;
      untrack(() => {
        selectedMode = 'Mixed';
        confirmHardReset = false;
        hardConfirmationBaseline = null;
        staleHardConfirmNotice = null;
      });
    }
  });

  // 任一影响 Hard Reset 操作范围的仓库快照字段变化时，立即撤销此前的高危确认并要求重新核对
  $effect(() => {
    const scope = hardScopeKey;
    if (lastHardScopeKey === null) {
      lastHardScopeKey = scope;
      return;
    }
    if (scope !== lastHardScopeKey) {
      lastHardScopeKey = scope;
      untrack(() => {
        if (confirmHardReset || hardConfirmationBaseline !== null) {
          confirmHardReset = false;
          hardConfirmationBaseline = null;
          if (selectedMode === 'Hard') {
            staleHardConfirmNotice =
              '仓库分支、HEAD 或工作区/暂存区状态在确认后已发生变化，已自动撤销 Hard Reset 高危确认，请核对最新状态后重新确认。';
          }
        }
      });
    }
  });

  // 恢复锁生效或发生提交失败时立即清空高危确认，防恢复锁/错误态残留旧授权
  $effect(() => {
    const blockedByRecovery = needsRecovery;
    const err = errorMessage;
    if (blockedByRecovery || err !== null) {
      untrack(() => {
        if (confirmHardReset || hardConfirmationBaseline !== null) {
          confirmHardReset = false;
          hardConfirmationBaseline = null;
        }
      });
    }
  });

  $effect(() => {
    const btn = cancelBtnEl;
    if (btn !== null) {
      untrack(() => {
        btn.focus?.();
      });
    }
  });

  function selectMode(mode: ResetMode): void {
    if (isBlocked) {
      return;
    }
    selectedMode = mode;
    staleHardConfirmNotice = null;
    if (mode !== 'Hard') {
      confirmHardReset = false;
      hardConfirmationBaseline = null;
    }
  }

  function handleHardConfirmToggle(checked: boolean): void {
    if (isBlocked) {
      return;
    }
    staleHardConfirmNotice = null;
    if (!checked) {
      confirmHardReset = false;
      hardConfirmationBaseline = null;
      return;
    }
    const baseline = buildCurrentHardBaseline();
    if (snapshot !== null && baseline === null) {
      confirmHardReset = false;
      hardConfirmationBaseline = null;
      staleHardConfirmNotice = '当前仓库尚无有效 HEAD 提交，无法确认 Hard Reset。';
      return;
    }
    hardConfirmationBaseline = baseline;
    confirmHardReset = true;
  }

  function requestClose(): void {
    if (submitting) {
      return;
    }
    onCancel();
  }

  $effect(() => {
    if (typeof window === 'undefined' || typeof window.addEventListener !== 'function') {
      return;
    }
    const handleKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        requestClose();
        return;
      }
      if (event.key === 'Tab') {
        handleModalTabCycle(event, dialogEl);
      }
    };
    window.addEventListener('keydown', handleKeyDown, true);
    return () => {
      window.removeEventListener('keydown', handleKeyDown, true);
    };
  });

  function handleSubmit(event?: Event): void {
    event?.preventDefault();
    if (isBlocked) {
      return;
    }
    if (selectedMode === 'Hard') {
      if (
        !confirmHardReset ||
        !isHardBaselineMatchingCurrent(hardConfirmationBaseline)
      ) {
        confirmHardReset = false;
        hardConfirmationBaseline = null;
        staleHardConfirmNotice =
          '仓库状态在确认后已变化或尚未完成高危确认，已阻止提交，请核对最新仓库状态后重新确认。';
        return;
      }
    }
    const frozenBaseline =
      selectedMode === 'Hard' ? hardConfirmationBaseline : null;
    // 消耗本次高危确认，防止失败或不确定结果后残留旧勾选
    if (selectedMode === 'Hard') {
      confirmHardReset = false;
      hardConfirmationBaseline = null;
    }
    onConfirm({
      targetCommitOid: entry.oid,
      mode: selectedMode,
      confirmHardReset: selectedMode === 'Hard',
      ...(selectedMode === 'Hard' && frozenBaseline !== null
        ? { confirmedBaseline: frozenBaseline }
        : {}),
    });
  }
</script>

<div class="reset-dialog-layer" data-testid="reset-dialog-layer">
  <button
    type="button"
    class="reset-dialog-backdrop"
    tabindex={-1}
    aria-label="关闭 Reset 对话框"
    data-testid="reset-dialog-backdrop"
    disabled={submitting}
    onclick={requestClose}
  ></button>

  <form
    {@attach (node) => {
      dialogEl = node;
      return () => {
        dialogEl = null;
      };
    }}
    class="reset-dialog"
    role="dialog"
    aria-modal="true"
    aria-labelledby="reset-dialog-title"
    aria-describedby="reset-dialog-desc"
    data-testid="reset-dialog"
    data-target-oid={entry.oid}
    data-selected-mode={selectedMode}
    data-focus-scope="text_input"
    onsubmit={handleSubmit}
  >
    <header class="reset-dialog-header">
      <h2 id="reset-dialog-title" class="reset-dialog-title">
        Reset 当前分支到此提交
      </h2>
      <button
        type="button"
        class="reset-dialog-esc-btn"
        data-testid="reset-dialog-close-btn"
        aria-label="关闭 Reset 对话框"
        disabled={submitting}
        onclick={requestClose}
      >
        Esc
      </button>
    </header>

    <div id="reset-dialog-desc" class="reset-dialog-body">
      <dl class="reset-dialog-summary">
        <div class="reset-dialog-row">
          <dt>目标提交</dt>
          <dd data-testid="reset-target-oid">
            <code>{entry.shortOid}</code>
            <span>{entry.subject || '(无提交说明)'}</span>
          </dd>
        </div>
        {#if effectiveHeadBranch}
          <div class="reset-dialog-row">
            <dt>当前分支</dt>
            <dd><code>{effectiveHeadBranch}</code></dd>
          </div>
        {/if}
        {#if effectiveHeadOid}
          <div class="reset-dialog-row">
            <dt>当前 HEAD</dt>
            <dd><code>{effectiveHeadOid.slice(0, 7)}</code></dd>
          </div>
        {/if}
      </dl>

      {#if needsRecovery}
        <div
          class="reset-dialog-error"
          role="alert"
          data-testid="reset-recovery-blocked"
        >
          <strong>仓库当前处于恢复阻断锁：</strong>
          {recoveryReason ?? '请先关闭弹窗并点击顶部「刷新恢复」核对仓库状态后再执行 Reset。'}
        </div>
      {/if}

      <fieldset class="reset-mode-fieldset" data-testid="reset-mode-group">
        <legend class="reset-mode-legend">选择 Reset 模式</legend>
        <div class="reset-mode-list">
          {#each RESET_MODE_SPECS as spec (spec.mode)}
            {@const checked = selectedMode === spec.mode}
            <label
              class={[
                'reset-mode-card',
                checked && 'reset-mode-card-active',
                spec.danger && 'reset-mode-card-danger',
              ]}
              data-testid={`reset-mode-card-${spec.mode.toLowerCase()}`}
            >
              <div class="reset-mode-card-head">
                <input
                  type="radio"
                  name="reset-mode"
                  value={spec.mode}
                  {checked}
                  disabled={isBlocked}
                  data-testid={`reset-mode-${spec.mode.toLowerCase()}`}
                  onchange={() => selectMode(spec.mode)}
                />
                <strong class="reset-mode-title">{spec.title}</strong>
                <span
                  class={[
                    'reset-mode-badge',
                    spec.danger && 'reset-mode-badge-danger',
                  ]}
                >
                  {spec.badge}
                </span>
              </div>
              <ul class="reset-mode-impacts">
                <li><strong>HEAD：</strong>{spec.headImpact}</li>
                <li><strong>暂存区：</strong>{spec.indexImpact}</li>
                <li><strong>工作区：</strong>{spec.worktreeImpact}</li>
              </ul>
            </label>
          {/each}
        </div>
      </fieldset>

      {#if isHardMode}
        <div
          class="reset-hard-warning"
          role="alert"
          data-testid="reset-hard-warning"
        >
          <p class="reset-hard-warning-title">
            高危不可逆操作警示（Hard Reset）
          </p>
          <p class="reset-hard-warning-copy">
            执行 <code>git reset --hard</code> 会立即覆盖并永久丢弃所有已跟踪文件的未提交暂存区与工作区修改{effectiveDirtyCount > 0 ? `（当前工作区共有 ${effectiveDirtyCount} 项未提交变更）` : ''}。未跟踪文件不会被删除，但被覆盖的已跟踪改动无法自动找回。
          </p>
          {#if staleHardConfirmNotice !== null}
            <p
              class="reset-hard-stale-notice"
              role="alert"
              data-testid="reset-hard-stale-notice"
            >
              {staleHardConfirmNotice}
            </p>
          {/if}
          <label class="reset-hard-confirm-label">
            <input
              type="checkbox"
              checked={confirmHardReset}
              disabled={isBlocked}
              data-testid="reset-hard-confirm-checkbox"
              onchange={(event) => {
                handleHardConfirmToggle(event.currentTarget.checked);
              }}
            />
            <span>
              我已知晓 Hard Reset 会永久丢弃已跟踪文件的未提交修改，确认继续执行。
            </span>
          </label>
        </div>
      {/if}

      {#if errorMessage}
        <div
          class="reset-dialog-error"
          role="alert"
          data-testid="reset-dialog-error"
        >
          {errorMessage}
        </div>
      {/if}
    </div>

    <footer class="reset-dialog-footer">
      <button
        {@attach (node) => {
          cancelBtnEl = node;
          return () => {
            cancelBtnEl = null;
          };
        }}
        type="button"
        class="reset-btn"
        data-testid="reset-cancel-btn"
        disabled={submitting}
        onclick={requestClose}
      >
        取消
      </button>
      <button
        type="submit"
        class={[
          'reset-btn',
          isHardMode ? 'reset-btn-danger' : 'reset-btn-primary',
        ]}
        data-testid="reset-confirm-btn"
        disabled={!canSubmit}
        aria-busy={submitting ? 'true' : undefined}
      >
        {submitting
          ? `正在执行 Reset (${selectedMode})…`
          : isHardMode
            ? `确认执行高危 Hard Reset → ${entry.shortOid}`
            : `确认执行 Reset (${selectedMode})`}
      </button>
    </footer>
  </form>
</div>

<style>
  .reset-dialog-layer {
    position: fixed;
    inset: 0;
    z-index: 67;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .reset-dialog-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: var(--branch-dialog-backdrop);
    cursor: default;
  }

  .reset-dialog {
    position: relative;
    z-index: 1;
    display: flex;
    flex-direction: column;
    width: 100%;
    max-width: calc(var(--branch-dialog-max-width) + 48px);
    max-height: var(--branch-dialog-max-height);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    box-shadow: var(--branch-dialog-shadow);
    overflow: hidden;
  }

  .reset-dialog-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .reset-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .reset-dialog-esc-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .reset-dialog-body {
    display: flex;
    flex-direction: column;
    gap: var(--branch-dialog-gap);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    overflow-y: auto;
  }

  .reset-dialog-summary {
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

  .reset-dialog-row {
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
  }

  .reset-dialog-row dt {
    width: var(--branch-summary-label-width);
    flex-shrink: 0;
    color: var(--text-muted);
    font-weight: 600;
  }

  .reset-dialog-row dd {
    margin: 0;
    min-width: 0;
    flex: 1;
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1);
    word-break: break-word;
  }

  .reset-mode-fieldset {
    margin: 0;
    padding: 0;
    border: none;
    display: flex;
    flex-direction: column;
    gap: var(--space-1-5);
  }

  .reset-mode-legend {
    padding: 0;
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .reset-mode-list {
    display: flex;
    flex-direction: column;
    gap: var(--space-1-5);
  }

  .reset-mode-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    cursor: pointer;
  }

  .reset-mode-card-active {
    border-color: var(--accent-primary);
    background: var(--bg-selected);
  }

  .reset-mode-card-danger.reset-mode-card-active {
    border-color: var(--branch-risk-high-border);
    background: var(--branch-risk-high-bg);
  }

  .reset-mode-card-head {
    display: flex;
    align-items: center;
    gap: var(--space-1-5);
  }

  .reset-mode-title {
    font-size: var(--font-size-sm);
    color: var(--text-primary);
  }

  .reset-mode-badge {
    margin-left: auto;
    padding: 0 var(--space-1-5);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    background: var(--bg-panel);
  }

  .reset-mode-badge-danger {
    border-color: var(--branch-risk-high-border);
    color: var(--branch-risk-high-text);
    background: var(--branch-risk-high-bg);
    font-weight: 600;
  }

  .reset-mode-impacts {
    margin: 0;
    padding-left: var(--space-4);
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    line-height: var(--line-height-base);
  }

  .reset-hard-warning {
    display: flex;
    flex-direction: column;
    gap: var(--space-1-5);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-risk-high-border);
    border-radius: var(--radius-sm);
    background: var(--branch-risk-high-bg);
    color: var(--branch-risk-high-text);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
  }

  .reset-hard-warning-title {
    margin: 0;
    font-weight: 700;
  }

  .reset-hard-warning-copy {
    margin: 0;
    color: var(--text-primary);
  }

  .reset-hard-stale-notice {
    margin: 0;
    padding: var(--space-1) var(--space-1-5);
    border: var(--space-hairline) solid var(--branch-notice-warning-border);
    border-radius: var(--radius-sm);
    background: var(--branch-notice-warning-bg);
    color: var(--branch-notice-warning-text);
    font-weight: 600;
  }

  .reset-hard-confirm-label {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    font-weight: 600;
    color: var(--branch-risk-high-text);
    cursor: pointer;
  }

  .reset-dialog-error {
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-notice-error-border);
    border-radius: var(--radius-sm);
    background: var(--branch-notice-error-bg);
    color: var(--branch-notice-error-text);
    font-size: var(--font-size-xs);
  }

  .reset-dialog-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    border-top: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
  }

  .reset-btn {
    padding: var(--space-1) var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    font-weight: 500;
    cursor: pointer;
  }

  .reset-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .reset-btn:focus-visible,
  .reset-dialog-esc-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .reset-btn:disabled,
  .reset-dialog-esc-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .reset-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
    font-weight: 600;
  }

  .reset-btn-primary:hover:not(:disabled) {
    background: var(--accent-hover);
    border-color: var(--accent-hover);
  }

  .reset-btn-danger {
    background: var(--btn-danger-bg);
    border-color: var(--btn-danger-border);
    color: var(--btn-danger-text);
    font-weight: 600;
  }

  .reset-btn-danger:hover:not(:disabled) {
    background: var(--btn-danger-hover-bg);
    border-color: var(--btn-danger-hover-border);
  }
</style>
