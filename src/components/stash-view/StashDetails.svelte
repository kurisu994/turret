<script lang="ts">
  // Stash 详情与单文件 Diff 预览面板（12B.4）：
  // - 展示摘要、文件列表、Worktree / IndexOnly 双源预览切换、大 Diff 截断与空预览/二进制中文提示；
  // - Apply / Pop / Drop 仅在选中项与已加载详情严格匹配且无加载中/加载错误时开放，杜绝选中项与详情错位误操作；
  // - 准确区分冲突态、备份保留三态与 Apply/Pop 语义，透传写后诊断，所有异步回调按仓库+代次+条目+操作序号隔离。
  import { onDestroy, untrack } from 'svelte';
  import {
    normalizeCommandError,
    type CommandError,
    type StashDetailResponse,
    type StashEntry,
    type StashFileEntry,
    type StashFileSource,
  } from '$lib/ipc';
  import { redactCommandError } from '../toolbar/Activity.redact';
  import type {
    ApplyOrPopStashInput,
    DropStashInput,
    StashMutationExecutionResult,
  } from '../../app/stash-operations';
  import StashDropConfirmDialog from './StashDropConfirmDialog.svelte';
  import {
    evaluateStashPreviewSourceOptions,
    formatStashDisplayMessage,
    formatStashFileStatusShort,
    formatStashSourceLabel,
    formatStashTimestamp,
    formatStashTruncatedReasons,
    getStashFileRowKey,
    parseStashDiffPreviewLines,
    resolveStashFileSource,
  } from './stash-model';

  interface StashDetailsProps {
    repoId: string | null;
    /** 当前仓库选择代次（用于关仓重开同仓或切仓时作废旧异步操作提示） */
    selectionGeneration?: number;
    selectedEntry: StashEntry | null;
    detail: StashDetailResponse | null;
    loading?: boolean;
    error?: CommandError | null;
    selectedPreviewPath?: string | null;
    selectedPreviewSource?: StashFileSource | null;
    isWriteBlocked?: boolean;
    writeBlockedReason?: string | null;
    /** 当前仓库是否处于恢复阻断锁（同步透传给 Drop 确认框防恢复锁建立后可继续提交） */
    needsRecovery?: boolean;
    recoveryReason?: string | null;
    /** 外部是否存在其他在途仓库操作 */
    externalBusy?: boolean;
    onSelectPreviewFile: (repoPath: string, source: StashFileSource) => void;
    onSwitchPreviewSource: (source: 'Worktree' | 'IndexOnly') => void;
    onRetryDetail?: () => void;
    onApplyStash?: (
      input: ApplyOrPopStashInput,
    ) => Promise<StashMutationExecutionResult | void>;
    onPopStash?: (
      input: ApplyOrPopStashInput,
    ) => Promise<StashMutationExecutionResult | void>;
    onDropStash?: (
      input: DropStashInput,
    ) => Promise<StashMutationExecutionResult | void>;
    onOpenWorkingCopy?: () => void;
    onDropDialogOpenChange?: (open: boolean) => void;
  }

  let {
    repoId,
    selectionGeneration = 0,
    selectedEntry,
    detail,
    loading = false,
    error = null,
    selectedPreviewPath = null,
    selectedPreviewSource = null,
    isWriteBlocked = false,
    writeBlockedReason = null,
    needsRecovery = false,
    recoveryReason = null,
    externalBusy = false,
    onSelectPreviewFile,
    onSwitchPreviewSource,
    onRetryDetail = undefined,
    onApplyStash = undefined,
    onPopStash = undefined,
    onDropStash = undefined,
    onOpenWorkingCopy = undefined,
    onDropDialogOpenChange = undefined,
  }: StashDetailsProps = $props();

  let restoreIndex = $state<boolean>(false);
  let pendingAction = $state<'apply' | 'pop' | 'drop' | null>(null);
  let dropConfirmTarget = $state<StashEntry | null>(null);
  let dropDialogError = $state<string | null>(null);
  let popDropWarningTitle = $state<string | null>(null);
  let popDropWarningText = $state<string | null>(null);
  let conflictWarningText = $state<string | null>(null);
  let diagnosticNoticeText = $state<string | null>(null);
  let actionErrorText = $state<string | null>(null);
  const isIndexOnlyDiagnosticNotice = $derived<boolean>(
    diagnosticNoticeText !== null &&
      (diagnosticNoticeText.includes('第二父') ||
        diagnosticNoticeText.includes('IndexOnly') ||
        diagnosticNoticeText.includes('独有暂存') ||
        diagnosticNoticeText.includes('暂存区独有')),
  );
  let lastScopeKey: string | null = null;
  let isMounted = true;
  let actionOpSeq = 0;

  // W3B-R1-P1-10：组件卸载（例如打开 Drop 确认框期间切换视图）时必须立即同步重置全局 stashDropDialogOpen
  onDestroy(() => {
    isMounted = false;
    actionOpSeq += 1;
    if (dropConfirmTarget !== null) {
      dropConfirmTarget = null;
      onDropDialogOpenChange?.(false);
    }
  });

  // W3B-R1-P1-01：仅当详情与当前仓库及选中 Stash OID 严格匹配时才视为有效详情，严禁旧条目详情顶替新选中条目
  const isDetailMatched = $derived<boolean>(
    repoId !== null &&
      selectedEntry !== null &&
      detail !== null &&
      detail.repoId === repoId &&
      detail.entry.stashOid.toLowerCase() ===
        selectedEntry.stashOid.toLowerCase(),
  );
  const matchedDetail = $derived<StashDetailResponse | null>(
    isDetailMatched ? detail : null,
  );
  const activeEntry = $derived<StashEntry | null>(
    matchedDetail?.entry ?? selectedEntry,
  );

  // 切仓、会话代次变更或切换选中 Stash 条目时立即递增操作序号并清理瞬态提示与确认弹窗，防跨会话/跨条目污染
  $effect(() => {
    const scopeKey = `${repoId ?? ''}::${selectionGeneration}::${selectedEntry?.stashOid ?? ''}`;
    if (lastScopeKey !== null && lastScopeKey !== scopeKey) {
      untrack(() => {
        actionOpSeq += 1;
        pendingAction = null;
        if (dropConfirmTarget !== null) {
          dropConfirmTarget = null;
          onDropDialogOpenChange?.(false);
        }
        dropDialogError = null;
        popDropWarningTitle = null;
        popDropWarningText = null;
        conflictWarningText = null;
        diagnosticNoticeText = null;
        actionErrorText = null;
      });
    }
    lastScopeKey = scopeKey;
  });

  const sourceOptions = $derived(
    evaluateStashPreviewSourceOptions(
      matchedDetail,
      selectedPreviewPath,
      selectedPreviewSource,
    ),
  );

  const parsedDiffLines = $derived(
    parseStashDiffPreviewLines(matchedDetail?.preview),
  );

  // W3B-R1-P1-01：Apply / Pop / Drop 仅在选中项与已加载详情严格匹配、无加载中且无加载错误时开放
  const actionsDisabled = $derived<boolean>(
    selectedEntry === null ||
      matchedDetail === null ||
      loading ||
      error !== null ||
      repoId === null ||
      isWriteBlocked ||
      needsRecovery ||
      externalBusy ||
      pendingAction !== null,
  );

  const disabledHint = $derived<string | undefined>(
    needsRecovery
      ? (recoveryReason ??
          writeBlockedReason ??
          '当前仓库处于写后待恢复状态，请先刷新恢复')
      : isWriteBlocked || externalBusy
        ? (writeBlockedReason ??
            '当前写入口已锁定，请等待操作完成或先手动刷新恢复')
        : pendingAction !== null
          ? '正在执行 Stash 写操作，请稍候'
          : loading
            ? '正在加载所选 Stash 详情，加载完成后可操作'
            : error !== null
              ? '所选 Stash 详情加载失败，请先重试加载核对后再操作'
              : selectedEntry !== null && matchedDetail === null
                ? '所选 Stash 详情尚未就绪，暂不可执行写操作'
                : undefined,
  );

  async function handleApplyOrPop(kind: 'apply' | 'pop'): Promise<void> {
    if (
      actionsDisabled ||
      selectedEntry === null ||
      matchedDetail === null ||
      repoId === null
    ) {
      return;
    }
    const handler = kind === 'pop' ? onPopStash : onApplyStash;
    if (handler === undefined) {
      return;
    }
    const targetEntry = matchedDetail.entry;
    const capturedOid = targetEntry.stashOid;
    const capturedRepoId = repoId;
    const capturedGen = selectionGeneration;
    const capturedOpSeq = ++actionOpSeq;

    const isStillCurrentAction = (): boolean =>
      isMounted &&
      repoId === capturedRepoId &&
      selectionGeneration === capturedGen &&
      selectedEntry?.stashOid.toLowerCase() === capturedOid.toLowerCase() &&
      actionOpSeq === capturedOpSeq;

    pendingAction = kind;
    popDropWarningTitle = null;
    popDropWarningText = null;
    conflictWarningText = null;
    diagnosticNoticeText = null;
    actionErrorText = null;

    try {
      const result = await handler({
        repoId: capturedRepoId,
        expectedStashOid: capturedOid,
        refName: targetEntry.refName,
        restoreIndex,
      });
      if (!isStillCurrentAction()) {
        return;
      }
      if (result !== undefined) {
        if (result.hasConflicts) {
          conflictWarningText =
            result.conflictMessage ??
            `${kind === 'pop' ? '弹出' : '应用'} ${targetEntry.refName} 时发生合并冲突，请前往 Working Copy 核对并解决冲突。`;
        }
        if (result.hasDropWarning && result.dropWarningMessage) {
          popDropWarningTitle =
            kind === 'pop'
              ? result.needsRecovery
                ? '注意：Stash 已应用，但自动删除与备份保留状态不确定（需刷新恢复）'
                : '注意：Stash 已应用，但自动删除未完成（原 Stash 仍保留或待核实）'
              : result.backupStatus === 'uncertain'
                ? '注意：Stash 已应用，但原条目保留状态不确定（需刷新恢复）'
                : '注意：Stash 已应用，但原条目当前已不在列表中';
          popDropWarningText = result.dropWarningMessage;
        }
        // W3B-R1-P1-07：冲突、备份风险与写后诊断（含 IndexOnly 第二父独有暂存未恢复提示）独立并列呈现，允许同时成立
        if (result.diagnosticNotice) {
          diagnosticNoticeText = result.diagnosticNotice;
        }
      }
    } catch (err) {
      if (!isStillCurrentAction()) {
        return;
      }
      const safeErr = redactCommandError(normalizeCommandError(err));
      actionErrorText = `[${safeErr.code}] ${safeErr.message}`;
    } finally {
      if (isStillCurrentAction()) {
        pendingAction = null;
      }
    }
  }

  function openDropConfirm(): void {
    if (actionsDisabled || matchedDetail === null) {
      return;
    }
    dropDialogError = null;
    dropConfirmTarget = matchedDetail.entry;
    onDropDialogOpenChange?.(true);
  }

  function closeDropConfirm(): void {
    if (pendingAction === 'drop') {
      return;
    }
    dropConfirmTarget = null;
    dropDialogError = null;
    onDropDialogOpenChange?.(false);
  }

  async function handleConfirmDrop(target: StashEntry): Promise<void> {
    if (
      repoId === null ||
      onDropStash === undefined ||
      pendingAction !== null ||
      needsRecovery ||
      externalBusy
    ) {
      return;
    }
    const capturedRepoId = repoId;
    const capturedGen = selectionGeneration;
    const capturedOid = target.stashOid;
    const capturedOpSeq = ++actionOpSeq;

    const isStillCurrentDrop = (): boolean =>
      isMounted &&
      repoId === capturedRepoId &&
      selectionGeneration === capturedGen &&
      dropConfirmTarget?.stashOid.toLowerCase() === capturedOid.toLowerCase() &&
      actionOpSeq === capturedOpSeq;

    pendingAction = 'drop';
    dropDialogError = null;
    actionErrorText = null;
    try {
      await onDropStash({
        repoId: capturedRepoId,
        expectedStashOid: target.stashOid,
        refName: target.refName,
        confirmDrop: true,
      });
      if (!isStillCurrentDrop()) {
        return;
      }
      dropConfirmTarget = null;
      onDropDialogOpenChange?.(false);
    } catch (err) {
      if (!isStillCurrentDrop()) {
        return;
      }
      const safeErr = redactCommandError(normalizeCommandError(err));
      dropDialogError = `[${safeErr.code}] ${safeErr.message}`;
    } finally {
      if (
        isMounted &&
        repoId === capturedRepoId &&
        selectionGeneration === capturedGen &&
        actionOpSeq === capturedOpSeq
      ) {
        pendingAction = null;
      }
    }
  }

  function isFileSelected(file: StashFileEntry): boolean {
    const fileSource = resolveStashFileSource(file);
    const activePath =
      selectedPreviewPath ??
      matchedDetail?.preview?.repoPath ??
      matchedDetail?.files[0]?.repoPath ??
      null;
    if (activePath !== file.repoPath) {
      return false;
    }
    return sourceOptions.activeSource === fileSource;
  }
</script>

<section
  class="stash-details-root"
  data-testid="stash-details-root"
  data-stash-oid={activeEntry?.stashOid ?? ''}
  aria-label="Stash 详情与文件预览"
  inert={dropConfirmTarget !== null ? true : undefined}
  aria-hidden={dropConfirmTarget !== null ? 'true' : undefined}
>
  {#if activeEntry === null}
    <div class="stash-details-empty" data-testid="stash-details-empty">
      <p class="stash-details-empty-title">选择一条 Stash 查看详情与文件差异</p>
      <p class="stash-details-empty-desc">
        在左侧列表选中任意 Stash 后，可检视变更文件、切换 Worktree / IndexOnly 预览并执行 Apply、Pop 或 Drop。
      </p>
    </div>
  {:else}
    <header class="stash-details-header" data-testid="stash-details-header">
      <div class="stash-header-top">
        <div class="stash-header-title-group">
          <code class="stash-header-selector" data-testid="stash-detail-selector">
            {activeEntry.refName}
          </code>
          <h3 class="stash-header-message" data-testid="stash-detail-message">
            {formatStashDisplayMessage(activeEntry)}
          </h3>
        </div>
        <div class="stash-header-badges">
          {#if activeEntry.branchName}
            <span class="stash-badge stash-badge-branch">
              {activeEntry.branchName}
            </span>
          {/if}
          {#if activeEntry.hasIndexChanges}
            <span
              class="stash-badge stash-badge-index"
              data-testid="stash-detail-index-only-badge"
            >
              含第二父独有暂存
            </span>
          {/if}
          {#if activeEntry.hasUntracked}
            <span class="stash-badge stash-badge-untracked">
              含未跟踪文件
            </span>
          {/if}
        </div>
      </div>

      <div class="stash-header-meta">
        <span>OID: <code>{activeEntry.stashOid.slice(0, 12)}</code></span>
        <span aria-hidden="true">·</span>
        <span>基线提交: <code>{activeEntry.baseCommitOid.slice(0, 7)}</code></span>
        <span aria-hidden="true">·</span>
        <span>{activeEntry.fileCount} 个文件</span>
        <span aria-hidden="true">·</span>
        <time>{formatStashTimestamp(activeEntry.timestampMs)}</time>
      </div>

      <div class="stash-action-bar" data-testid="stash-action-bar">
        <label class="stash-restore-index-label" for="stash-restore-index-checkbox">
          <input
            id="stash-restore-index-checkbox"
            type="checkbox"
            data-testid="stash-restore-index-checkbox"
            checked={restoreIndex}
            disabled={actionsDisabled}
            onchange={(e) => {
              restoreIndex = e.currentTarget.checked;
            }}
          />
          <span>恢复暂存区（<code>--index</code>）</span>
        </label>

        <div class="stash-action-buttons">
          <button
            type="button"
            class="stash-act-btn stash-act-btn-primary"
            data-testid="stash-apply-btn"
            disabled={actionsDisabled || onApplyStash === undefined}
            aria-disabled={actionsDisabled || onApplyStash === undefined ? 'true' : undefined}
            aria-busy={pendingAction === 'apply' ? 'true' : undefined}
            title={disabledHint ?? '应用此 Stash 到工作区并保留原条目'}
            onclick={() => void handleApplyOrPop('apply')}
          >
            {pendingAction === 'apply' ? '应用中…' : '应用 (Apply)'}
          </button>
          <button
            type="button"
            class="stash-act-btn"
            data-testid="stash-pop-btn"
            disabled={actionsDisabled || onPopStash === undefined}
            aria-disabled={actionsDisabled || onPopStash === undefined ? 'true' : undefined}
            aria-busy={pendingAction === 'pop' ? 'true' : undefined}
            title={disabledHint ?? '应用此 Stash，无冲突时自动移除原条目'}
            onclick={() => void handleApplyOrPop('pop')}
          >
            {pendingAction === 'pop' ? '弹出中…' : '弹出 (Pop)'}
          </button>
          <button
            type="button"
            class="stash-act-btn stash-act-btn-danger"
            data-testid="stash-drop-btn"
            disabled={actionsDisabled || onDropStash === undefined}
            aria-disabled={actionsDisabled || onDropStash === undefined ? 'true' : undefined}
            aria-busy={pendingAction === 'drop' ? 'true' : undefined}
            title={disabledHint ?? '永久删除此 Stash（需二次确认）'}
            onclick={openDropConfirm}
          >
            删除 (Drop)…
          </button>
        </div>
      </div>
    </header>

    {#if popDropWarningText !== null}
      <div
        class="stash-feedback-banner stash-feedback-warning"
        role="alert"
        data-testid="stash-pop-drop-error-banner"
      >
        <div class="stash-feedback-copy">
          <strong>
            {popDropWarningTitle ??
              '注意：Stash 备份状态异常，请核对工作区与 Stash 列表'}
          </strong>
          <p>{popDropWarningText}</p>
        </div>
        <button
          type="button"
          class="stash-act-btn"
          data-testid="stash-pop-drop-warning-dismiss"
          onclick={() => {
            popDropWarningTitle = null;
            popDropWarningText = null;
          }}
        >
          关闭
        </button>
      </div>
    {/if}

    {#if diagnosticNoticeText !== null}
      <div
        class="stash-feedback-banner stash-feedback-warning"
        role={isIndexOnlyDiagnosticNotice ? 'alert' : 'status'}
        data-testid="stash-diagnostic-notice-banner"
        data-index-only-warning={isIndexOnlyDiagnosticNotice ? 'true' : 'false'}
      >
        <div class="stash-feedback-copy">
          <strong>
            {isIndexOnlyDiagnosticNotice
              ? '写后核验提示（IndexOnly 暂存区独有内容未恢复）'
              : '写后核验提示'}
          </strong>
          <p>{diagnosticNoticeText}</p>
        </div>
        <button
          type="button"
          class="stash-act-btn"
          data-testid="stash-diagnostic-notice-dismiss"
          onclick={() => {
            diagnosticNoticeText = null;
          }}
        >
          关闭
        </button>
      </div>
    {/if}

    {#if conflictWarningText !== null}
      <div
        class="stash-feedback-banner stash-feedback-warning"
        role="alert"
        data-testid="stash-mutation-conflict-banner"
      >
        <div class="stash-feedback-copy">
          <strong>应用 Stash 发生合并冲突</strong>
          <p>{conflictWarningText}</p>
        </div>
        {#if onOpenWorkingCopy !== undefined}
          <button
            type="button"
            class="stash-act-btn stash-act-btn-primary"
            data-testid="stash-conflict-goto-wc-btn"
            onclick={onOpenWorkingCopy}
          >
            前往 Working Copy 解决
          </button>
        {/if}
      </div>
    {/if}

    {#if actionErrorText !== null}
      <div
        class="stash-feedback-banner stash-feedback-error"
        role="alert"
        data-testid="stash-action-error-banner"
      >
        <span class="stash-feedback-copy">{actionErrorText}</span>
        <button
          type="button"
          class="stash-act-btn"
          onclick={() => {
            actionErrorText = null;
          }}
        >
          关闭
        </button>
      </div>
    {/if}

    {#if error !== null}
      <div
        class="stash-feedback-banner stash-feedback-error"
        role="alert"
        data-testid="stash-detail-error"
        data-error-code={error.code}
      >
        <span class="stash-feedback-copy">
          加载 Stash 详情失败 [{error.code}]：{error.message}
        </span>
        {#if onRetryDetail !== undefined}
          <button
            type="button"
            class="stash-act-btn"
            data-testid="stash-detail-retry-btn"
            onclick={onRetryDetail}
          >
            重试
          </button>
        {/if}
      </div>
    {/if}

    {#if loading && matchedDetail === null}
      <div
        class="stash-details-empty"
        role="status"
        aria-live="polite"
        data-testid="stash-detail-loading"
      >
        <p class="stash-details-empty-title">正在加载 Stash 文件与差异预览…</p>
      </div>
    {:else if matchedDetail !== null}
      <div class="stash-detail-workspace">
        <section class="stash-files-pane" aria-label="Stash 文件列表">
          <div class="stash-pane-bar">
            <span class="stash-pane-title">变更文件（{matchedDetail.files.length}）</span>
          </div>
          {#if matchedDetail.files.length === 0}
            <p class="stash-pane-empty" data-testid="stash-files-empty">
              该 Stash 未包含可展示的文件变更记录。
            </p>
          {:else}
            <ul class="stash-files-list" data-testid="stash-files-list">
              {#each matchedDetail.files as file (getStashFileRowKey(file))}
                {@const source = resolveStashFileSource(file)}
                {@const selected = isFileSelected(file)}
                <li>
                  <button
                    type="button"
                    class={['stash-file-row', selected && 'stash-file-row-selected']}
                    data-testid="stash-file-row"
                    data-file-path={file.repoPath}
                    data-file-source={source}
                    aria-pressed={selected}
                    onclick={() => onSelectPreviewFile(file.repoPath, source)}
                  >
                    <span class="stash-file-status" data-status={file.status}>
                      {formatStashFileStatusShort(file.status)}
                    </span>
                    <span class="stash-file-path" title={file.displayPath}>
                      {file.displayPath}
                    </span>
                    <span
                      class={[
                        'stash-file-source-tag',
                        source === 'IndexOnly' && 'stash-file-source-index',
                        source === 'Untracked' && 'stash-file-source-untracked',
                      ]}
                      data-testid="stash-file-source-tag"
                    >
                      {formatStashSourceLabel(source)}
                    </span>
                    {#if typeof file.additions === 'number' || typeof file.deletions === 'number'}
                      <span class="stash-file-stats">
                        {#if typeof file.additions === 'number'}
                          <span class="stat-add">+{file.additions}</span>
                        {/if}
                        {#if typeof file.deletions === 'number'}
                          <span class="stat-del">-{file.deletions}</span>
                        {/if}
                      </span>
                    {/if}
                  </button>
                </li>
              {/each}
            </ul>
          {/if}
        </section>

        <section class="stash-preview-pane" aria-label="Stash 文件差异预览">
          <div class="stash-pane-bar stash-preview-bar">
            <span class="stash-pane-title" data-testid="stash-preview-path">
              {matchedDetail.preview?.displayPath ?? selectedPreviewPath ?? '文件 Diff 预览'}
            </span>

            {#if sourceOptions.canToggleWorktreeAndIndexOnly}
              <div
                class="stash-source-switcher"
                role="group"
                aria-label="Stash 预览来源切换"
                data-testid="stash-preview-source-switcher"
                data-active-source={sourceOptions.activeSource}
              >
                <button
                  type="button"
                  class={[
                    'stash-source-btn',
                    sourceOptions.activeSource === 'Worktree' && 'stash-source-btn-active',
                  ]}
                  data-testid="stash-preview-source-worktree"
                  aria-pressed={sourceOptions.activeSource === 'Worktree'}
                  disabled={loading}
                  onclick={() => onSwitchPreviewSource('Worktree')}
                >
                  工作区 (Worktree)
                </button>
                <button
                  type="button"
                  class={[
                    'stash-source-btn',
                    sourceOptions.activeSource === 'IndexOnly' && 'stash-source-btn-active',
                  ]}
                  data-testid="stash-preview-source-index-only"
                  aria-pressed={sourceOptions.activeSource === 'IndexOnly'}
                  disabled={loading}
                  onclick={() => onSwitchPreviewSource('IndexOnly')}
                >
                  独有暂存 (IndexOnly)
                </button>
              </div>
            {/if}
          </div>

          {#if loading}
            <div class="stash-preview-state" role="status" data-testid="stash-preview-loading">
              正在加载文件差异预览…
            </div>
          {:else if matchedDetail.preview === null || matchedDetail.preview === undefined}
            <div class="stash-preview-state" data-testid="stash-preview-empty">
              请选择上方文件以查看差异预览；当前未返回预览内容。
            </div>
          {:else if matchedDetail.preview.isBinary}
            <div class="stash-preview-state" data-testid="stash-preview-binary">
              该文件为二进制内容，暂不支持文本 Diff 预览。
            </div>
          {:else}
            {#if matchedDetail.preview.truncated}
              <div
                class="stash-truncated-banner"
                role="note"
                data-testid="stash-preview-truncated-banner"
              >
                大 Diff 预览已截断（{formatStashTruncatedReasons(matchedDetail.preview.truncatedReasons)}；总计 {matchedDetail.preview.totalLines} 行），仅展示前段内容以保障界面响应流畅。
              </div>
            {/if}

            {#if parsedDiffLines.length === 0}
              <div class="stash-preview-state" data-testid="stash-preview-no-diff">
                当前预览来源（{formatStashSourceLabel(sourceOptions.activeSource)}）下该文件无文本差异内容。
              </div>
            {:else}
              <div
                class="stash-diff-content diff-content"
                data-testid="stash-preview-diff-content"
                data-preview-source={sourceOptions.activeSource}
              >
                {#each parsedDiffLines as line (line.lineNo)}
                  <div
                    class={[
                      'stash-diff-line',
                      line.kind === 'add' && 'stash-diff-add',
                      line.kind === 'del' && 'stash-diff-del',
                      line.kind === 'hunk' && 'stash-diff-hunk',
                      line.kind === 'meta' && 'stash-diff-meta',
                    ]}
                  >
                    <span class="stash-diff-lineno">{line.lineNo}</span>
                    <span class="stash-diff-text">{line.text}</span>
                  </div>
                {/each}
              </div>
            {/if}
          {/if}
        </section>
      </div>
    {/if}
  {/if}
</section>

{#if dropConfirmTarget !== null}
  <StashDropConfirmDialog
    entry={dropConfirmTarget}
    submitting={pendingAction === 'drop'}
    {externalBusy}
    {needsRecovery}
    {recoveryReason}
    errorMessage={dropDialogError}
    onCancel={closeDropConfirm}
    onConfirm={(target) => void handleConfirmDrop(target)}
  />
{/if}

<style>
  .stash-details-root {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    min-width: 0;
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
  }

  .stash-details-empty {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--space-1);
    padding: var(--space-4);
    text-align: center;
    color: var(--text-muted);
  }

  .stash-details-empty-title {
    margin: 0;
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .stash-details-empty-desc {
    margin: 0;
    font-size: var(--font-size-xs);
    max-width: 340px;
    line-height: var(--line-height-base);
  }

  .stash-details-header {
    display: flex;
    flex-direction: column;
    gap: var(--space-1-5);
    padding: var(--details-pad-y) var(--details-pad-x);
    background: var(--details-header-bg);
    border-bottom: var(--space-hairline) solid var(--details-divider-color);
    flex-shrink: 0;
  }

  .stash-header-top {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .stash-header-title-group {
    display: flex;
    align-items: center;
    gap: var(--space-1-5);
    min-width: 0;
    flex: 1;
  }

  .stash-header-selector {
    padding: var(--space-half) var(--space-1-5);
    border-radius: var(--radius-sm);
    background: var(--details-sha-bg);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 700;
    flex-shrink: 0;
  }

  .stash-header-message {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .stash-header-badges {
    display: inline-flex;
    flex-wrap: wrap;
    gap: var(--space-1);
  }

  .stash-badge {
    padding: 0 var(--space-1-5);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .stash-badge-branch {
    background: var(--status-success-bg);
    color: var(--status-success-text);
    font-family: var(--font-mono);
  }

  .stash-badge-index {
    background: var(--details-hint-pill-bg);
    color: var(--details-hint-pill-text);
  }

  .stash-badge-untracked {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .stash-header-meta {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    font-variant-numeric: tabular-nums;
  }

  .stash-header-meta code {
    font-family: var(--font-mono);
    color: var(--text-secondary);
  }

  .stash-action-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding-top: var(--space-1);
    border-top: var(--space-hairline) solid var(--border-subtle);
  }

  .stash-restore-index-label {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1-5);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    cursor: pointer;
  }

  .stash-action-buttons {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5);
  }

  .stash-act-btn {
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .stash-act-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .stash-act-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .stash-act-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .stash-act-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .stash-act-btn-primary:hover:not(:disabled) {
    background: var(--accent-primary);
    opacity: 0.92;
  }

  .stash-act-btn-danger {
    border-color: var(--status-error-text);
    color: var(--status-error-text);
  }

  .stash-act-btn-danger:hover:not(:disabled) {
    background: var(--status-error-bg);
  }

  .stash-feedback-banner {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2) var(--details-pad-x);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .stash-feedback-warning {
    background: var(--branch-notice-warning-bg);
    border-bottom-color: var(--branch-notice-warning-border);
    color: var(--branch-notice-warning-text);
  }

  .stash-feedback-error {
    background: var(--branch-notice-error-bg);
    border-bottom-color: var(--branch-notice-error-border);
    color: var(--branch-notice-error-text);
  }

  .stash-feedback-copy {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .stash-feedback-copy p {
    margin: 0;
    line-height: var(--line-height-base);
    word-break: break-word;
  }

  .stash-detail-workspace {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  .stash-files-pane {
    display: flex;
    flex-direction: column;
    max-height: var(--details-files-max-height);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    overflow: hidden;
    flex-shrink: 0;
  }

  .stash-pane-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1-5) var(--details-pad-x);
    background: var(--bg-surface);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .stash-pane-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
    font-family: var(--font-mono);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .stash-pane-empty {
    margin: 0;
    padding: var(--space-3) var(--details-pad-x);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .stash-files-list {
    list-style: none;
    margin: 0;
    padding: 0;
    overflow-y: auto;
  }

  .stash-file-row {
    display: flex;
    align-items: center;
    gap: var(--space-1-5);
    width: 100%;
    min-height: var(--details-file-row-min-height);
    padding: var(--space-1) var(--details-pad-x);
    border: none;
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    text-align: left;
    cursor: pointer;
    box-sizing: border-box;
  }

  .stash-file-row:hover {
    background: var(--bg-surface-hover);
  }

  .stash-file-row-selected,
  .stash-file-row-selected:hover {
    background: var(--bg-selected);
  }

  .stash-file-status {
    width: var(--wc-status-col-width);
    text-align: center;
    font-weight: 700;
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .stash-file-path {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .stash-file-source-tag {
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-segment);
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .stash-file-source-index {
    background: var(--details-hint-pill-bg);
    color: var(--details-hint-pill-text);
  }

  .stash-file-source-untracked {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .stash-file-stats {
    display: inline-flex;
    gap: var(--space-1);
    font-variant-numeric: tabular-nums;
    flex-shrink: 0;
  }

  .stat-add {
    color: var(--diff-add-text);
  }

  .stat-del {
    color: var(--diff-del-text);
  }

  .stash-preview-pane {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  .stash-source-switcher {
    display: inline-flex;
    align-items: center;
    gap: var(--space-half);
    padding: var(--space-half);
    border-radius: var(--radius-sm);
    background: var(--bg-segment);
  }

  .stash-source-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
  }

  .stash-source-btn-active {
    background: var(--bg-elevated);
    border-color: var(--border-subtle);
    color: var(--text-primary);
    font-weight: 600;
  }

  .stash-truncated-banner {
    padding: var(--space-1-5) var(--details-pad-x);
    background: var(--details-large-diff-bg);
    border-bottom: var(--space-hairline) solid var(--details-large-diff-border);
    color: var(--details-large-diff-accent);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .stash-preview-state {
    flex: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--space-4);
    text-align: center;
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }

  .stash-diff-content {
    flex: 1;
    min-height: 0;
    overflow: auto;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    line-height: 1.5;
    user-select: text;
    -webkit-user-select: text;
  }

  .stash-diff-line {
    display: flex;
    padding: 0 var(--space-2);
    white-space: pre;
  }

  .stash-diff-lineno {
    width: 40px;
    padding-right: var(--space-2);
    text-align: right;
    color: var(--text-muted);
    user-select: none;
    flex-shrink: 0;
    font-variant-numeric: tabular-nums;
  }

  .stash-diff-text {
    flex: 1;
    min-width: 0;
  }

  .stash-diff-add {
    background: var(--diff-add-bg);
    color: var(--diff-add-text);
  }

  .stash-diff-del {
    background: var(--diff-del-bg);
    color: var(--diff-del-text);
  }

  .stash-diff-hunk {
    background: var(--bg-surface);
    color: var(--accent-primary);
    font-weight: 600;
  }

  .stash-diff-meta {
    color: var(--text-muted);
  }
</style>
