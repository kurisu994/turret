<script lang="ts">
  // 安全 Force-Push with Lease 高危确认对话框（12C.3）：
  // - 清晰展示目标远端、本地分支与提交、远端目标分支、显式 expectedRemoteOid（短/全哈希）与已确认 pushUrl；
  // - 勾选确认时冻结完整推送意图（仓库/代次/版本号/本地分支/本地 OID/远端/Push URL/目标引用/预期远端 OID），
  //   任一字段漂移或恢复锁建立时立即撤销确认，且每次实际提交必然消耗本次确认；
  // - 专门呈现 stale-lease 拒绝、在途取消/部分写入不确定状态（已触发恢复锁）与脱敏错误提示，绝不降级为裸 `--force`。
  import { onDestroy, untrack } from 'svelte';
  import type { RepoSnapshot } from '$lib/ipc';
  import type { RefTreeSnapshot } from '$lib/ipc_m11';
  import type {
    ForcePushLeaseExecutionInput,
    ForcePushLeaseExecutionResult,
  } from '../../app/force-push-operations';
  import {
    captureModalPreviousFocus,
    handleModalTabCycle,
  } from '../shared/modal-focus-trap';
  import {
    buildRemoteHeadRefFromTrustedShortBranch,
    deriveForcePushContextSummary,
    toCanonicalRemoteHeadRef,
    validateForcePushDialogDraft,
    type ForcePushContextSummary,
  } from './force-push-model';

  /** 勾选高危确认时冻结的完整安全强推意图（前端内部一致性校对，绝不透传额外字段到后端 IPC） */
  interface ForcePushFrozenIntent {
    readonly repoId: string;
    readonly selectionGeneration: number;
    readonly stateVersion: number;
    readonly localBranch: string;
    readonly expectedLocalOid: string;
    readonly remoteName: string;
    readonly expectedPushUrl: string;
    readonly remoteRef: string;
    readonly expectedRemoteOid: string;
  }

  interface ForcePushLeaseDialogProps {
    snapshot: RepoSnapshot | null;
    /** 当前仓库选择代次（用于切仓/关仓重开同仓隔离迟到响应） */
    selectionGeneration?: number;
    /** 弹窗打开令牌（用于同仓同代次重开弹窗时隔离旧提交回包） */
    dialogOpenToken?: number;
    refs?: RefTreeSnapshot | null;
    /** 可选已知远端推送地址映射（key 为 remoteName） */
    remotePushUrls?: Readonly<Record<string, string>>;
    /** 可选默认预填的已确认推送地址 */
    initialExpectedPushUrl?: string | null;
    /** 是否正在执行流式安全强推 */
    running?: boolean;
    /** 外部是否有其他仓库写/同步操作在途 */
    externalBusy?: boolean;
    /** 是否正在发送在途取消请求 */
    cancelling?: boolean;
    /** 实时流式进度文案 */
    progressMessage?: string | null;
    /** 是否等待认证交互 */
    authWaiting?: boolean;
    /** 认证等待提示 */
    authPromptHint?: string | null;
    /** 当前仓库是否处于恢复锁状态 */
    needsRecovery?: boolean;
    /** 恢复锁原因 */
    recoveryReason?: string | null;
    /** 恢复锁期间是否允许触发只读 Fetch 核对目标远端 */
    canVerifyRemoteWithFetch?: boolean;
    /** 当前恢复锁绑定的原强推目标远端别名（不确定态核验 Fetch 必须以原强推目标为准，W3B-R1-P1-05） */
    recoveryVerificationRemoteName?: string | null;
    /** 外部执行回调 */
    onExecute: (
      input: ForcePushLeaseExecutionInput,
    ) => Promise<ForcePushLeaseExecutionResult>;
    /** 在途取消当前安全强推 */
    onCancelInFlight?: () => void | Promise<void>;
    /** 关闭对话框回调 */
    onClose: () => void;
    /** 便捷触发 Fetch 核对远端状态（stale-lease 或强推不确定态后） */
    onRequestFetch?: (remoteName?: string | null) => void;
  }

  let {
    snapshot,
    selectionGeneration = 0,
    dialogOpenToken = 0,
    refs = null,
    remotePushUrls = undefined,
    initialExpectedPushUrl = null,
    running = false,
    externalBusy = false,
    cancelling = false,
    progressMessage = null,
    authWaiting = false,
    authPromptHint = null,
    needsRecovery = false,
    recoveryReason = null,
    canVerifyRemoteWithFetch = false,
    recoveryVerificationRemoteName = null,
    onExecute,
    onCancelInFlight = undefined,
    onClose,
    onRequestFetch = undefined,
  }: ForcePushLeaseDialogProps = $props();

  const contextSummary = $derived<ForcePushContextSummary>(
    deriveForcePushContextSummary(snapshot, refs),
  );

  let selectedCandidateId = $state<string>('');
  let remoteName = $state<string>('origin');
  let remoteRefInput = $state<string>('');
  let expectedRemoteOidInput = $state<string>('');
  let expectedPushUrlInput = $state<string>('');
  let confirmed = $state<boolean>(false);
  let frozenIntent = $state<ForcePushFrozenIntent | null>(null);
  let intentDriftNotice = $state<string | null>(null);
  let localSubmitting = $state<boolean>(false);
  let lastOutcome = $state<ForcePushLeaseExecutionResult | null>(null);
  let lastUncertainRemoteName = $state<string | null>(null);
  let localErrorMessage = $state<string | null>(null);
  let dialogEl = $state<HTMLFormElement | null>(null);
  let cancelBtnEl = $state<HTMLButtonElement | null>(null);
  let isMounted = true;
  let submitSeq = 0;

  const previousFocus = captureModalPreviousFocus();
  onDestroy(() => {
    isMounted = false;
    submitSeq += 1;
    previousFocus?.restore();
  });

  const isRunning = $derived<boolean>(running || localSubmitting);
  const isExternallyBlocked = $derived<boolean>(
    needsRecovery || (externalBusy && !isRunning),
  );
  const effectiveLocalBranch = $derived<string>(
    contextSummary.localBranch ?? '',
  );
  const effectiveLocalOid = $derived<string>(
    contextSummary.expectedLocalOid ?? '',
  );
  const canonicalRemoteRef = $derived<string>(
    toCanonicalRemoteHeadRef(remoteRefInput),
  );

  const effectiveRecoveryFetchRemote = $derived<string | null>(
    typeof recoveryVerificationRemoteName === 'string' &&
      recoveryVerificationRemoteName.length > 0
      ? recoveryVerificationRemoteName
      : lastUncertainRemoteName,
  );

  function buildCurrentIntent(): ForcePushFrozenIntent | null {
    if (snapshot === null || effectiveLocalBranch.length === 0 || effectiveLocalOid.length === 0) {
      return null;
    }
    return {
      repoId: snapshot.repoId,
      selectionGeneration,
      stateVersion: snapshot.stateVersion,
      localBranch: effectiveLocalBranch,
      expectedLocalOid: effectiveLocalOid,
      remoteName,
      expectedPushUrl: expectedPushUrlInput,
      remoteRef: canonicalRemoteRef,
      expectedRemoteOid: expectedRemoteOidInput.trim(),
    };
  }

  function isFrozenIntentMatchingCurrent(
    intent: ForcePushFrozenIntent | null,
  ): boolean {
    const current = buildCurrentIntent();
    if (intent === null || current === null) {
      return false;
    }
    return (
      intent.repoId === current.repoId &&
      intent.selectionGeneration === current.selectionGeneration &&
      intent.stateVersion === current.stateVersion &&
      intent.localBranch === current.localBranch &&
      intent.expectedLocalOid === current.expectedLocalOid &&
      intent.remoteName === current.remoteName &&
      intent.expectedPushUrl === current.expectedPushUrl &&
      intent.remoteRef === current.remoteRef &&
      intent.expectedRemoteOid === current.expectedRemoteOid
    );
  }

  function resolveKnownPushUrl(targetRemote: string): string {
    const mapped = remotePushUrls?.[targetRemote];
    if (typeof mapped === 'string' && mapped.trim().length > 0) {
      return mapped.trim();
    }
    if (
      typeof initialExpectedPushUrl === 'string' &&
      initialExpectedPushUrl.trim().length > 0
    ) {
      return initialExpectedPushUrl.trim();
    }
    return '';
  }

  // 切仓、会话代次或弹窗打开令牌变化时立即递增 submitSeq 作废旧在途提交，隔离跨会话迟到回包（W3B-R1-P1-08）
  let lastSessionScopeKey = '';
  $effect(() => {
    const sessionScopeKey = `${snapshot?.repoId ?? ''}::${selectionGeneration}::${dialogOpenToken}`;
    if (sessionScopeKey === lastSessionScopeKey) {
      return;
    }
    lastSessionScopeKey = sessionScopeKey;
    untrack(() => {
      submitSeq += 1;
      localSubmitting = false;
    });
  });

  // 打开或切换仓库 / 会话代次 / 分支 / 候选刷新时初始化默认安全强推目标，并复位高危确认；
  // 当前强推在途提交期间（localSubmitting === true）由事务成功更新远端 OID 时绝不递增 submitSeq 误杀当前提交结果。
  let lastInitializedRepoKey = '';
  $effect(() => {
    const repoKey = `${snapshot?.repoId ?? ''}::${selectionGeneration}::${dialogOpenToken}::${effectiveLocalBranch}::${contextSummary.defaultCandidate?.id ?? ''}::${contextSummary.defaultCandidate?.expectedRemoteOid ?? ''}`;
    if (repoKey === lastInitializedRepoKey) {
      return;
    }
    lastInitializedRepoKey = repoKey;
    untrack(() => {
      if (localSubmitting) {
        return;
      }
      const def = contextSummary.defaultCandidate;
      if (def !== null) {
        selectedCandidateId = def.id;
        remoteName = def.remoteName;
        remoteRefInput = def.remoteRef;
        expectedRemoteOidInput = def.expectedRemoteOid;
        const knownUrl = resolveKnownPushUrl(def.remoteName);
        if (knownUrl.length > 0) {
          expectedPushUrlInput = knownUrl;
        }
      } else {
        selectedCandidateId = '';
        const firstRemote = contextSummary.remoteNames[0] ?? 'origin';
        remoteName = firstRemote;
        remoteRefInput =
          effectiveLocalBranch.length > 0
            ? buildRemoteHeadRefFromTrustedShortBranch(effectiveLocalBranch)
            : '';
        expectedRemoteOidInput = '';
        const knownUrl = resolveKnownPushUrl(firstRemote);
        if (knownUrl.length > 0) {
          expectedPushUrlInput = knownUrl;
        }
      }
      confirmed = false;
      frozenIntent = null;
      intentDriftNotice = null;
      localErrorMessage = null;
      lastOutcome = null;
      lastUncertainRemoteName = null;
    });
  });

  // 监测完整推送意图（含本地提交 OID、状态版本号、目标远端、Push URL、目标引用与预期远端 OID），任一变化立即撤销高危确认
  const fullIntentKey = $derived<string>(
    [
      snapshot?.repoId ?? '',
      selectionGeneration,
      snapshot?.stateVersion ?? '',
      effectiveLocalBranch,
      effectiveLocalOid,
      remoteName,
      expectedPushUrlInput,
      canonicalRemoteRef,
      expectedRemoteOidInput.trim(),
    ].join('|'),
  );
  let lastFullIntentKey: string | null = null;
  $effect(() => {
    const nextKey = fullIntentKey;
    if (lastFullIntentKey === null) {
      lastFullIntentKey = nextKey;
      return;
    }
    if (nextKey !== lastFullIntentKey) {
      lastFullIntentKey = nextKey;
      untrack(() => {
        if (confirmed || frozenIntent !== null) {
          const prevIntent = frozenIntent;
          confirmed = false;
          frozenIntent = null;
          if (
            prevIntent !== null &&
            (prevIntent.expectedLocalOid !== effectiveLocalOid ||
              prevIntent.localBranch !== effectiveLocalBranch ||
              prevIntent.stateVersion !== (snapshot?.stateVersion ?? -1))
          ) {
            intentDriftNotice =
              '本地提交 OID、当前分支或仓库状态在确认后已发生变化，已自动撤销安全强推确认，请核对最新本地提交与远端目标后重新确认。';
          }
        }
      });
    }
  });

  // 恢复锁生效时立即清空旧高危确认
  $effect(() => {
    if (needsRecovery) {
      untrack(() => {
        confirmed = false;
        frozenIntent = null;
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

  function handleSelectCandidate(candidateId: string): void {
    selectedCandidateId = candidateId;
    const matched = contextSummary.candidates.find((c) => c.id === candidateId);
    if (!matched) {
      return;
    }
    remoteName = matched.remoteName;
    remoteRefInput = matched.remoteRef;
    expectedRemoteOidInput = matched.expectedRemoteOid;
    const knownUrl = resolveKnownPushUrl(matched.remoteName);
    if (knownUrl.length > 0) {
      expectedPushUrlInput = knownUrl;
    }
    confirmed = false;
    frozenIntent = null;
    intentDriftNotice = null;
    lastOutcome = null;
    localErrorMessage = null;
  }

  function handleConfirmToggle(checked: boolean): void {
    if (isRunning || isExternallyBlocked) {
      return;
    }
    intentDriftNotice = null;
    if (!checked) {
      confirmed = false;
      frozenIntent = null;
      return;
    }
    if (!draftValidation.ok) {
      confirmed = false;
      frozenIntent = null;
      return;
    }
    const currentIntent = buildCurrentIntent();
    if (currentIntent === null) {
      confirmed = false;
      frozenIntent = null;
      return;
    }
    frozenIntent = currentIntent;
    confirmed = true;
  }

  const draftValidation = $derived(
    snapshot !== null
      ? validateForcePushDialogDraft({
          repoId: snapshot.repoId,
          remoteName,
          expectedPushUrl: expectedPushUrlInput,
          localBranch: effectiveLocalBranch,
          expectedLocalOid: effectiveLocalOid,
          remoteRef: canonicalRemoteRef,
          expectedRemoteOid: expectedRemoteOidInput.trim(),
          expectedStateVersion: snapshot.stateVersion,
        })
      : {
          ok: false,
          errors: ['当前没有已打开的仓库。'],
          hasEmbeddedCredentials: false,
        },
  );

  const canSubmit = $derived<boolean>(
    snapshot !== null &&
      !isRunning &&
      !isExternallyBlocked &&
      confirmed &&
      isFrozenIntentMatchingCurrent(frozenIntent) &&
      draftValidation.ok,
  );

  const expectedRemoteShortOid = $derived<string>(
    expectedRemoteOidInput.trim().length > 0
      ? expectedRemoteOidInput.trim().slice(0, 7)
      : '未指定',
  );

  function requestClose(): void {
    if (isRunning) {
      return;
    }
    onClose();
  }

  $effect(() => {
    if (
      typeof window === 'undefined' ||
      typeof window.addEventListener !== 'function'
    ) {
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

  async function handleSubmit(event?: Event): Promise<void> {
    event?.preventDefault();
    if (snapshot === null || isRunning || isExternallyBlocked) {
      return;
    }
    if (!confirmed || !isFrozenIntentMatchingCurrent(frozenIntent) || !draftValidation.ok) {
      confirmed = false;
      frozenIntent = null;
      intentDriftNotice =
        '推送意图在确认后已变化或未完成完整确认，已阻止本次安全强推，请重新核对后确认。';
      return;
    }

    const intent = frozenIntent!;
    const capturedRepoId = intent.repoId;
    const capturedGen = intent.selectionGeneration;
    const capturedOpenToken = dialogOpenToken;
    const capturedSubmitSeq = ++submitSeq;

    const isCurrentSubmission = (): boolean =>
      isMounted &&
      snapshot?.repoId === capturedRepoId &&
      selectionGeneration === capturedGen &&
      dialogOpenToken === capturedOpenToken &&
      submitSeq === capturedSubmitSeq;

    // W3B-R1-P1-02：每次实际提交都立即消耗本次高危确认，无论后续结果是成功、普通拒绝、部分失败还是异常，均不可免确认重提交
    confirmed = false;
    frozenIntent = null;
    intentDriftNotice = null;
    localSubmitting = true;
    localErrorMessage = null;
    lastOutcome = null;

    try {
      const outcome = await onExecute({
        repoId: intent.repoId,
        remoteName: intent.remoteName,
        expectedPushUrl: intent.expectedPushUrl,
        localBranch: intent.localBranch,
        expectedLocalOid: intent.expectedLocalOid,
        remoteRef: intent.remoteRef,
        expectedRemoteOid: intent.expectedRemoteOid,
        authMode: 'foregroundInteractive',
        confirmed: true,
        expectedSelectionGeneration: intent.selectionGeneration,
        expectedStateVersion: intent.stateVersion,
      });
      if (!isCurrentSubmission()) {
        return;
      }
      lastOutcome = outcome;
      if (
        outcome.outcome === 'cancelled_uncertain' ||
        outcome.outcome === 'uncertain_outcome'
      ) {
        lastUncertainRemoteName = intent.remoteName;
      }

      if (outcome.outcome === 'succeeded') {
        onClose();
        return;
      }
    } catch (err) {
      if (!isCurrentSubmission()) {
        return;
      }
      if (err !== null && typeof err === 'object' && 'message' in err) {
        localErrorMessage = String((err as { message: unknown }).message);
      } else {
        localErrorMessage = String(err);
      }
    } finally {
      if (isCurrentSubmission()) {
        localSubmitting = false;
      }
    }
  }
</script>

<div class="fp-dialog-layer" data-testid="force-push-lease-dialog-layer">
  <button
    type="button"
    class="fp-dialog-backdrop"
    tabindex={-1}
    aria-label="关闭安全强制推送对话框"
    data-testid="force-push-lease-backdrop"
    disabled={isRunning}
    onclick={requestClose}
  ></button>

  <form
    {@attach (node) => {
      dialogEl = node;
      return () => {
        dialogEl = null;
      };
    }}
    class="fp-dialog"
    role="dialog"
    aria-modal="true"
    aria-labelledby="fp-dialog-title"
    aria-describedby="fp-dialog-warning"
    data-testid="force-push-lease-dialog"
    data-running={isRunning ? 'true' : 'false'}
    data-outcome={lastOutcome?.outcome ?? ''}
    data-focus-scope="text_input"
    onsubmit={(event) => void handleSubmit(event)}
  >
    <header class="fp-dialog-header">
      <h2 id="fp-dialog-title" class="fp-dialog-title">
        安全强制推送（Force-Push with Lease）
      </h2>
      <button
        type="button"
        class="fp-dialog-esc-btn"
        data-testid="force-push-close-btn"
        aria-label="关闭安全强制推送对话框"
        disabled={isRunning}
        onclick={requestClose}
      >
        Esc
      </button>
    </header>

    <div class="fp-dialog-body">
      <div
        id="fp-dialog-warning"
        class="fp-danger-callout"
        role="note"
        data-testid="force-push-warning-callout"
      >
        <strong>高危历史改写操作（租约保护）：</strong>
        本操作固定使用
        <code>--force-with-lease=&lt;remoteRef&gt;:&lt;expectedRemoteOid&gt;</code>
        校验远端提交，仅当远端分支仍指向下方预期 OID 时才允许覆盖远端提交历史，<strong>绝不会自动降级为裸 <code>--force</code></strong>。
      </div>

      {#if needsRecovery}
        <div
          class="fp-outcome-banner fp-outcome-warning"
          role="alert"
          data-testid="force-push-recovery-blocked"
        >
          <strong>仓库当前处于恢复阻断锁：</strong>
          {recoveryReason ?? '请先关闭弹窗并点击顶部「刷新恢复」核对远端与本地状态。'}
        </div>
      {/if}

      <dl class="fp-summary-grid">
        <div class="fp-summary-row">
          <dt>本地分支</dt>
          <dd data-testid="force-push-local-branch">
            <code>{effectiveLocalBranch || '未检出分支'}</code>
            {#if effectiveLocalOid}
              <code class="fp-oid-chip">{effectiveLocalOid.slice(0, 7)}</code>
              <span class="fp-full-oid">{effectiveLocalOid}</span>
            {/if}
          </dd>
        </div>

        <div class="fp-summary-row">
          <dt>目标远端</dt>
          <dd data-testid="force-push-remote-target">
            <code>{remoteName || '未指定'}</code>
            <span aria-hidden="true">→</span>
            <code>{canonicalRemoteRef || 'refs/heads/<branch>'}</code>
          </dd>
        </div>

        <div class="fp-summary-row">
          <dt>预期远端 OID</dt>
          <dd data-testid="force-push-expected-remote-oid">
            <code class="fp-oid-chip">{expectedRemoteShortOid}</code>
            {#if expectedRemoteOidInput.trim().length > 0}
              <span class="fp-full-oid" data-testid="force-push-expected-remote-oid-full">
                {expectedRemoteOidInput.trim()}
              </span>
            {:else}
              <span class="fp-missing-hint">
                未找到匹配的远端跟踪分支 OID，请先 Fetch 或手动核对后填写 40/64 位完整哈希。
              </span>
            {/if}
          </dd>
        </div>
      </dl>

      {#if contextSummary.candidates.length > 0}
        <div class="fp-field">
          <label class="fp-label" for="fp-candidate-select">
            选择已跟踪的远端目标分支
          </label>
          <select
            id="fp-candidate-select"
            class="fp-input"
            data-testid="force-push-candidate-select"
            disabled={isRunning}
            value={selectedCandidateId}
            onchange={(event) => handleSelectCandidate(event.currentTarget.value)}
          >
            {#each contextSummary.candidates as candidate (candidate.id)}
              <option value={candidate.id}>
                {candidate.fullRemoteRefName} ({candidate.expectedRemoteOid.slice(0, 7)}){candidate.isUpstream ? ' · 当前上游' : ''}
              </option>
            {/each}
          </select>
        </div>
      {/if}

      <div class="fp-field-row">
        <div class="fp-field">
          <label class="fp-label" for="fp-remote-name-input">远端别名</label>
          <input
            id="fp-remote-name-input"
            class="fp-input"
            type="text"
            data-testid="force-push-remote-input"
            disabled={isRunning}
            value={remoteName}
            oninput={(event) => {
              remoteName = event.currentTarget.value;
              confirmed = false;
            }}
            placeholder="例如：origin"
          />
        </div>

        <div class="fp-field fp-field-wide">
          <label class="fp-label" for="fp-remote-ref-input">
            远端目标引用（<code>refs/heads/&lt;branch&gt;</code>）
          </label>
          <input
            id="fp-remote-ref-input"
            class="fp-input fp-input-mono"
            type="text"
            data-testid="force-push-remote-ref-input"
            disabled={isRunning}
            value={remoteRefInput}
            oninput={(event) => {
              remoteRefInput = event.currentTarget.value;
              confirmed = false;
            }}
            placeholder="refs/heads/main"
          />
        </div>
      </div>

      <div class="fp-field">
        <label class="fp-label" for="fp-expected-oid-input">
          预期远端提交 OID（40/64 位完整十六进制哈希，作为 lease 锁值）
        </label>
        <input
          id="fp-expected-oid-input"
          class="fp-input fp-input-mono"
          type="text"
          data-testid="force-push-expected-oid-input"
          disabled={isRunning}
          value={expectedRemoteOidInput}
          oninput={(event) => {
            expectedRemoteOidInput = event.currentTarget.value;
            confirmed = false;
          }}
          placeholder="请输入 40 位 SHA-1 或 64 位 SHA-256 远端提交哈希"
        />
      </div>

      <div class="fp-field">
        <label class="fp-label" for="fp-expected-url-input">
          已确认的远端推送地址（<code>expectedPushUrl</code>，禁止嵌入明文凭据）
        </label>
        <input
          id="fp-expected-url-input"
          class="fp-input fp-input-mono"
          type="text"
          data-testid="force-push-url-input"
          disabled={isRunning}
          value={expectedPushUrlInput}
          oninput={(event) => {
            expectedPushUrlInput = event.currentTarget.value;
            confirmed = false;
          }}
          placeholder="例如：https://github.com/org/repo.git 或 git@github.com:org/repo.git"
        />
      </div>

      {#if !draftValidation.ok}
        <div
          class="fp-validation-box"
          role="alert"
          data-testid="force-push-validation-error"
          data-credential-blocked={draftValidation.hasEmbeddedCredentials ? 'true' : 'false'}
        >
          {#each draftValidation.errors as errText (errText)}
            <p class="fp-validation-line">{errText}</p>
          {/each}
        </div>
      {/if}

      {#if intentDriftNotice !== null}
        <div
          class="fp-outcome-banner fp-outcome-warning"
          role="alert"
          data-testid="force-push-intent-drift-notice"
        >
          <p class="fp-outcome-copy">{intentDriftNotice}</p>
        </div>
      {/if}

      <label class="fp-confirm-box">
        <input
          type="checkbox"
          checked={confirmed}
          disabled={isRunning || !draftValidation.ok || isExternallyBlocked}
          data-testid="force-push-confirm-checkbox"
          onchange={(event) => {
            handleConfirmToggle(event.currentTarget.checked);
          }}
        />
        <span>
          我已核对本地分支 <code>{effectiveLocalBranch || '?'}</code>（<code>{effectiveLocalOid ? effectiveLocalOid.slice(0, 7) : '?'}</code>）、远端 <code>{remoteName || '?'}</code>、目标分支 <code>{canonicalRemoteRef || '?'}</code> 及预期远端 OID <code>{expectedRemoteShortOid}</code>，知晓此操作可能改写远端历史，确认执行安全强制推送。
        </span>
      </label>

      {#if isRunning}
        <div
          class="fp-progress-box"
          role="status"
          aria-live="polite"
          data-testid="force-push-progress-box"
        >
          <div class="fp-progress-copy">
            <strong>
              {authWaiting
                ? '等待身份认证…'
                : cancelling
                  ? '正在取消安全强制推送…'
                  : '正在执行安全强制推送（Force-Push with Lease）…'}
            </strong>
            <span>
              {authWaiting && authPromptHint
                ? authPromptHint
                : (progressMessage ?? '正在与远端协商 lease 并传输对象…')}
            </span>
          </div>
          {#if onCancelInFlight !== undefined}
            <button
              type="button"
              class="fp-btn fp-btn-danger"
              data-testid="force-push-cancel-btn"
              disabled={cancelling}
              onclick={() => void onCancelInFlight()}
            >
              {cancelling ? '取消中…' : '取消推送'}
            </button>
          {/if}
        </div>
      {/if}

      {#if lastOutcome !== null && lastOutcome.outcome === 'stale_lease'}
        <div
          class="fp-outcome-banner fp-outcome-warning"
          role="alert"
          data-testid="force-push-stale-lease-banner"
        >
          <p class="fp-outcome-title">
            租约已过期（stale-lease）：远端已前进，本次安全强推已被安全拒绝
          </p>
          <p class="fp-outcome-copy">{lastOutcome.message}</p>
          {#if lastOutcome.nextStep}
            <p class="fp-outcome-next">下一步：{lastOutcome.nextStep}</p>
          {/if}
          {#if onRequestFetch !== undefined}
            <button
              type="button"
              class="fp-btn"
              data-testid="force-push-fetch-after-stale-btn"
              onclick={() => {
                onClose();
                onRequestFetch(remoteName.trim() || null);
              }}
            >
              关闭并执行 Fetch 核对远端
            </button>
          {/if}
        </div>
      {:else if lastOutcome !== null && (lastOutcome.outcome === 'cancelled_uncertain' || lastOutcome.outcome === 'uncertain_outcome')}
        <div
          class="fp-outcome-banner fp-outcome-warning"
          role="alert"
          data-testid="force-push-uncertain-banner"
        >
          <p class="fp-outcome-title">
            {lastOutcome.outcome === 'cancelled_uncertain'
              ? '在途取消后远端状态不确定（请以远端实际状态为准）'
              : '安全强制推送结果不确定（远端可能已部分写入，请核对远端实际状态）'}
          </p>
          <p class="fp-outcome-copy">{lastOutcome.message}</p>
          {#if lastOutcome.nextStep}
            <p class="fp-outcome-next">下一步：{lastOutcome.nextStep}</p>
          {/if}
          {#if onRequestFetch !== undefined && (!needsRecovery || canVerifyRemoteWithFetch)}
            <button
              type="button"
              class="fp-btn"
              data-testid="force-push-verify-remote-fetch-btn"
              onclick={() => {
                // W3B-R1-P1-05：不确定态核验 Fetch 必须以原强推目标远端为准，绝不因表单后续修改远端名而切去核验其他远端
                const lockedRemote =
                  effectiveRecoveryFetchRemote ?? (remoteName.trim() || null);
                onClose();
                onRequestFetch(lockedRemote);
              }}
            >
              {effectiveRecoveryFetchRemote
                ? `关闭并执行 Fetch 核对远端 (${effectiveRecoveryFetchRemote})`
                : '关闭并执行 Fetch 核对远端'}
            </button>
          {/if}
        </div>
      {:else if (lastOutcome !== null && lastOutcome.outcome === 'failed') || localErrorMessage !== null}
        <div
          class="fp-outcome-banner fp-outcome-error"
          role="alert"
          data-testid="force-push-error-banner"
        >
          <p class="fp-outcome-title">安全强制推送失败</p>
          <p class="fp-outcome-copy">
            {lastOutcome?.message ?? localErrorMessage}
          </p>
          {#if lastOutcome?.nextStep}
            <p class="fp-outcome-next">下一步：{lastOutcome.nextStep}</p>
          {/if}
        </div>
      {/if}
    </div>

    <footer class="fp-dialog-footer">
      <button
        {@attach (node) => {
          cancelBtnEl = node;
          return () => {
            cancelBtnEl = null;
          };
        }}
        type="button"
        class="fp-btn"
        data-testid="force-push-dismiss-btn"
        disabled={isRunning}
        onclick={requestClose}
      >
        取消
      </button>
      <button
        type="submit"
        class="fp-btn fp-btn-danger"
        data-testid="force-push-submit-btn"
        disabled={!canSubmit}
        aria-busy={isRunning ? 'true' : undefined}
      >
        {isRunning ? '正在推送…' : '确认执行安全强制推送'}
      </button>
    </footer>
  </form>
</div>

<style>
  .fp-dialog-layer {
    position: fixed;
    inset: 0;
    z-index: 69;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .fp-dialog-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: var(--branch-dialog-backdrop);
    cursor: default;
  }

  .fp-dialog {
    position: relative;
    z-index: 1;
    display: flex;
    flex-direction: column;
    width: 100%;
    max-width: calc(var(--branch-dialog-max-width) + 96px);
    max-height: var(--branch-dialog-max-height);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    box-shadow: var(--branch-dialog-shadow);
    overflow: hidden;
  }

  .fp-dialog-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .fp-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .fp-dialog-esc-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .fp-dialog-body {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    overflow-y: auto;
  }

  .fp-danger-callout {
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-risk-high-border);
    border-radius: var(--radius-sm);
    background: var(--branch-risk-high-bg);
    color: var(--branch-risk-high-text);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
  }

  .fp-summary-grid {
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

  .fp-summary-row {
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
  }

  .fp-summary-row dt {
    width: var(--branch-summary-label-width);
    flex-shrink: 0;
    color: var(--text-muted);
    font-weight: 600;
  }

  .fp-summary-row dd {
    margin: 0;
    min-width: 0;
    flex: 1;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    word-break: break-word;
  }

  .fp-oid-chip {
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-selected);
    color: var(--accent-primary);
    font-family: var(--font-mono);
    font-weight: 600;
  }

  .fp-full-oid {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    word-break: break-all;
  }

  .fp-missing-hint {
    color: var(--status-warning-text);
  }

  .fp-field-row {
    display: flex;
    gap: var(--space-2);
  }

  .fp-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
    flex: 1;
  }

  .fp-field-wide {
    flex: 2;
  }

  .fp-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .fp-input {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
  }

  .fp-input-mono {
    font-family: var(--font-mono);
  }

  .fp-input:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
    border-color: var(--accent-primary);
  }

  .fp-validation-box {
    padding: var(--space-1-5) var(--space-2);
    border: var(--space-hairline) solid var(--branch-notice-warning-border);
    border-radius: var(--radius-sm);
    background: var(--branch-notice-warning-bg);
    color: var(--branch-notice-warning-text);
    font-size: var(--font-size-xs);
  }

  .fp-validation-line {
    margin: 0;
    line-height: var(--line-height-base);
  }

  .fp-confirm-box {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-risk-high-border);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-primary);
    line-height: var(--line-height-base);
    cursor: pointer;
  }

  .fp-progress-box {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-notice-info-border);
    border-radius: var(--radius-sm);
    background: var(--branch-notice-info-bg);
    color: var(--branch-notice-info-text);
    font-size: var(--font-size-xs);
  }

  .fp-progress-copy {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
  }

  .fp-outcome-banner {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--space-1);
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
  }

  .fp-outcome-warning {
    border: var(--space-hairline) solid var(--branch-notice-warning-border);
    background: var(--branch-notice-warning-bg);
    color: var(--branch-notice-warning-text);
  }

  .fp-outcome-error {
    border: var(--space-hairline) solid var(--branch-notice-error-border);
    background: var(--branch-notice-error-bg);
    color: var(--branch-notice-error-text);
  }

  .fp-outcome-title,
  .fp-outcome-copy,
  .fp-outcome-next {
    margin: 0;
    word-break: break-word;
  }

  .fp-outcome-title {
    font-weight: 700;
  }

  .fp-outcome-next {
    color: var(--text-primary);
  }

  .fp-dialog-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    border-top: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
  }

  .fp-btn {
    padding: var(--space-1) var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    font-weight: 500;
    cursor: pointer;
    flex-shrink: 0;
  }

  .fp-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .fp-btn:focus-visible,
  .fp-dialog-esc-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .fp-btn:disabled,
  .fp-dialog-esc-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .fp-btn-danger {
    background: var(--btn-danger-bg);
    border-color: var(--btn-danger-border);
    color: var(--btn-danger-text);
    font-weight: 600;
  }

  .fp-btn-danger:hover:not(:disabled) {
    background: var(--btn-danger-hover-bg);
    border-color: var(--btn-danger-hover-border);
  }
</style>
