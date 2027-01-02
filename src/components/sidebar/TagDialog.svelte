<script lang="ts">
  // 标签管理统一模态对话框（12E.2）：
  // - 承接焦点陷阱、create/delete_local/push/两阶段 delete_remote 状态机、取消保护与提交流程；
  // - 表单体由 TagDialogCreateFields.svelte 与 TagDialogRemoteBody.svelte 分别承载。
  import { onDestroy, untrack } from 'svelte';
  import {
    normalizeCommandError,
    type PrepareTagDeleteRemoteResponse,
    type RemoteEntry,
    type RepoSnapshot,
    type TagEntry,
    type TagKind,
  } from '$lib/ipc';
  import type { RefTreeSnapshot } from '$lib/ipc_m11';
  import { generateUniqueOperationId } from '../../app/operation-id';
  import {
    formatTagWriteCompletedRefreshFailed,
    inspectTagWriteOutcomeError,
    type CreateTagInput,
    type DeleteTagLocalInput,
    type DeleteTagRemoteInput,
    type PrepareDeleteTagRemoteInput,
    type PushTagsInput,
    type TagCreateExecutionResult,
    type TagDeleteLocalExecutionResult,
    type TagDeleteRemoteExecutionResult,
    type TagPushExecutionResult,
  } from '../../app/tag-operation-types';
  import { redactCommandError } from '../toolbar/Activity.redact';
  import {
    captureModalPreviousFocus,
    handleModalTabCycle,
  } from '../shared/modal-focus-trap';
  import TagDialogCreateFields from './TagDialogCreateFields.svelte';
  import TagDialogRemoteBody from './TagDialogRemoteBody.svelte';
  import {
    captureTagCreateTarget,
    captureTagPushBaseline,
    evaluateRemoteDeletePrepareValidity,
    evaluateTagCreateTargetDrift,
    evaluateTagPushDrift,
    retargetTagPushBaselineRemote,
    type FrozenTagCreateTarget,
    type FrozenTagPushBaseline,
  } from './tag-dialog-guards';
  import {
    buildTagCreateTargetOptions,
    isTagEntryReadOnly,
    resolveRemoteSinglePushUrl,
    validateTagCreateDraft,
    type TagDialogRequest,
  } from './tags-model';

  interface TagDialogProps {
    request: TagDialogRequest;
    snapshot?: RepoSnapshot | null;
    refs?: RefTreeSnapshot | null;
    existingTags?: readonly TagEntry[];
    remotes?: readonly RemoteEntry[];
    remotesLoaded?: boolean;
    remotesRevision?: number;
    tagsLoaded?: boolean;
    selectionGeneration?: number;
    dialogOpenToken?: number;
    externalBusy?: boolean;
    needsRecovery?: boolean;
    recoveryReason?: string | null;
    syncRunning?: boolean;
    syncCancelling?: boolean;
    syncProgressMessage?: string | null;
    syncAuthWaiting?: boolean;
    syncAuthPromptHint?: string | null;
    onCreateTag?: (input: CreateTagInput) => Promise<TagCreateExecutionResult>;
    onDeleteTagLocal?: (
      input: DeleteTagLocalInput,
    ) => Promise<TagDeleteLocalExecutionResult>;
    onPushTags?: (input: PushTagsInput) => Promise<TagPushExecutionResult>;
    onPrepareDeleteTagRemote?: (
      input: PrepareDeleteTagRemoteInput,
    ) => Promise<PrepareTagDeleteRemoteResponse>;
    onCancelPrepareDeleteTagRemote?: (operationId: string) => void | Promise<void>;
    onDeleteTagRemote?: (
      input: DeleteTagRemoteInput,
    ) => Promise<TagDeleteRemoteExecutionResult>;
    onCancelSync?: () => void | Promise<void>;
    onClose: () => void;
  }

  let {
    request,
    snapshot = null,
    refs = null,
    existingTags = [],
    remotes = [],
    remotesLoaded = true,
    remotesRevision = undefined,
    tagsLoaded = true,
    selectionGeneration = 0,
    dialogOpenToken = 0,
    externalBusy = false,
    needsRecovery = false,
    recoveryReason = null,
    syncRunning = false,
    syncCancelling = false,
    syncProgressMessage = null,
    syncAuthWaiting = false,
    syncAuthPromptHint = null,
    onCreateTag = undefined,
    onDeleteTagLocal = undefined,
    onPushTags = undefined,
    onPrepareDeleteTagRemote = undefined,
    onCancelPrepareDeleteTagRemote = undefined,
    onDeleteTagRemote = undefined,
    onCancelSync = undefined,
    onClose,
  }: TagDialogProps = $props();

  let dialogEl = $state<HTMLFormElement | null>(null);
  let nameInputEl = $state<HTMLInputElement | null>(null);
  let cancelBtnEl = $state<HTMLButtonElement | null>(null);

  let tagName = $state<string>('');
  let tagKind = $state<TagKind>('Annotated');
  let selectedTargetId = $state<string>('');
  let frozenCreateTarget = $state<FrozenTagCreateTarget | null>(null);
  let hasInitializedCreateTarget = $state<boolean>(false);
  let tagMessage = $state<string>('');
  let tagSign = $state<boolean>(false);
  let tagSigningKey = $state<string>('');

  let selectedRemoteName = $state<string>('');
  let hasInitializedRemoteSelection = $state<boolean>(false);
  let frozenPushBaseline = $state<FrozenTagPushBaseline | null>(null);

  let prepareLoading = $state<boolean>(false);
  let prepareOperationId = $state<string | null>(null);
  let prepareResult = $state<PrepareTagDeleteRemoteResponse | null>(null);
  let preparedRemotesRevision = $state<number | null>(null);
  let prepareError = $state<string | null>(null);
  /** 已观测到漂移并永久作废的远端删除准备操作 ID（同版本下指纹 A->B->A 恢复后也不得重新可提交，W4B-R1-P1-03） */
  let invalidatedPrepareOpId = $state<string | null>(null);
  let invalidatedPrepareReason = $state<string | null>(null);
  /** 远端删除提交异步建通道期间持续保留的准备锚点（避免清空 prepareResult 后中断漂移监听，W4B-R1-P1-03） */
  let inFlightDeletePrepared = $state<PrepareTagDeleteRemoteResponse | null>(null);
  let inFlightPreparedRemotesRevision = $state<number | null>(null);
  let inFlightDeleteDriftReason: string | null = null;

  let submitting = $state<boolean>(false);
  let writeCompletedRefreshFailed = $state<boolean>(false);
  let errorMessage = $state<string | null>(null);
  let partialNotice = $state<string | null>(null);
  let pushResult = $state<TagPushExecutionResult | null>(null);
  let deleteRemoteResult = $state<TagDeleteRemoteExecutionResult | null>(null);

  let isMounted = true;
  let submitSeq = 0;
  let prepareSeq = 0;

  const previousFocus = captureModalPreviousFocus();
  onDestroy(() => {
    isMounted = false;
    submitSeq += 1;
    prepareSeq += 1;
    previousFocus?.restore();
  });

  const repoId = $derived<string | null>(snapshot?.repoId ?? null);
  const existingTagNames = $derived<readonly string[]>(
    existingTags.map((item) => item.name),
  );
  const readOnlyTags = $derived<readonly TagEntry[]>(
    existingTags.filter((item) => isTagEntryReadOnly(item)),
  );
  const createTargetOptions = $derived(
    buildTagCreateTargetOptions(snapshot, refs),
  );
  const lockedPreset = $derived(
    request.mode === 'create' && request.presetTarget?.lockedToCommit === true
      ? request.presetTarget
      : null,
  );
  const createTargetDrift = $derived(
    request.mode === 'create' && lockedPreset === null
      ? evaluateTagCreateTargetDrift(frozenCreateTarget, createTargetOptions)
      : {
          drifted: false,
          kind: 'none' as const,
          reason: null,
          latestOption: null,
        },
  );
  const activeCreateTarget = $derived.by<{
    readonly targetRef: string;
    readonly expectedTargetOid: string;
    readonly displayLabel: string;
  }>(() => {
    if (lockedPreset !== null) {
      return {
        targetRef: lockedPreset.targetRef,
        expectedTargetOid: lockedPreset.expectedTargetOid,
        displayLabel: lockedPreset.displayLabel,
      };
    }
    if (frozenCreateTarget !== null) {
      return {
        targetRef: frozenCreateTarget.targetRef,
        expectedTargetOid: frozenCreateTarget.expectedTargetOid,
        displayLabel: frozenCreateTarget.displayLabel,
      };
    }
    return {
      targetRef: '',
      expectedTargetOid: '',
      displayLabel: '当前仓库尚无可用提交',
    };
  });

  // W4B-R1-P1-01：严格按用户选定的远端名称匹配，原远端消失时绝不自动回退 remotes[0]
  const selectedRemote = $derived<RemoteEntry | null>(
    selectedRemoteName.length > 0
      ? (remotes.find((r) => r.name === selectedRemoteName) ?? null)
      : null,
  );
  const pushTargetResolution = $derived(
    resolveRemoteSinglePushUrl(selectedRemote),
  );
  const pushDrift = $derived(
    request.mode === 'push'
      ? evaluateTagPushDrift({
          baseline: frozenPushBaseline,
          remotes,
          existingTags,
          currentStateVersion: snapshot?.stateVersion ?? null,
          remotesLoaded,
          tagsLoaded,
        })
      : {
          drifted: false,
          kind: 'none' as const,
          reason: null,
          remoteDrifted: false,
          tagsDrifted: false,
          stateVersionDrifted: false,
        },
  );

  const createValidation = $derived(
    validateTagCreateDraft({
      name: tagName,
      kind: tagKind,
      targetRef: activeCreateTarget.targetRef,
      expectedTargetOid: activeCreateTarget.expectedTargetOid,
      message: tagMessage,
      sign: tagSign,
      signingKey: tagSigningKey,
      existingTagNames,
    }),
  );

  const isNetworkSyncRunning = $derived<boolean>(
    (request.mode === 'push' || request.mode === 'delete_remote') &&
      (submitting || syncRunning),
  );
  const isBusyNow = $derived<boolean>(
    submitting || prepareLoading || isNetworkSyncRunning,
  );
  const isWriteBlocked = $derived<boolean>(
    isBusyNow ||
      needsRecovery ||
      writeCompletedRefreshFailed ||
      (externalBusy && !isBusyNow),
  );

  // W4B-R1-P1-03：远端删除预览严格绑定准备阶段版本、远端配置指纹、单调变化代次与唯一有效推送地址，一旦漂移即永久作废；
  // 提交建通道期间经由 activeDeletePrepared 保持零空窗期持续监控，防止 A->B->A 翻转或权威列表失效绕过拦截。
  const activeDeletePrepared = $derived<PrepareTagDeleteRemoteResponse | null>(
    prepareResult ?? inFlightDeletePrepared,
  );

  const evaluatePreparedDriftWithRevision = (
    prepared: PrepareTagDeleteRemoteResponse | null,
    anchoredRevision: number | null,
  ) => {
    if (prepared === null) {
      return { valid: false, invalidatedReason: null };
    }
    if (
      anchoredRevision !== null &&
      remotesRevision !== undefined &&
      remotesRevision !== anchoredRevision
    ) {
      return {
        valid: false,
        invalidatedReason: `远端 "${prepared.remoteName}" 的权威配置已发生变更，原查询预览已永久作废，请重新查询远端。`,
      };
    }
    return evaluateRemoteDeletePrepareValidity({
      prepared,
      repoId,
      tagName: request.mode === 'delete_remote' ? request.tag.name : '',
      selectedRemoteName,
      remotes,
      currentStateVersion: snapshot?.stateVersion ?? null,
      remotesLoaded,
    });
  };

  const rawRemoteDeletePrepareValidity = $derived(
    request.mode === 'delete_remote'
      ? evaluatePreparedDriftWithRevision(prepareResult, preparedRemotesRevision)
      : { valid: false, invalidatedReason: null },
  );

  $effect.pre(() => {
    if (request.mode !== 'delete_remote' || activeDeletePrepared === null) {
      return;
    }
    const isPreparedPending =
      prepareResult !== null &&
      prepareResult.operationId === activeDeletePrepared.operationId;
    const anchoredRev = isPreparedPending
      ? preparedRemotesRevision
      : inFlightPreparedRemotesRevision;
    const validity = evaluatePreparedDriftWithRevision(
      activeDeletePrepared,
      anchoredRev,
    );
    if (!validity.valid) {
      const reason =
        validity.invalidatedReason ??
        '原查询预览因远端配置或状态漂移已永久作废，请重新查询远端。';
      if (
        isPreparedPending &&
        invalidatedPrepareOpId !== activeDeletePrepared.operationId
      ) {
        const opId = activeDeletePrepared.operationId;
        untrack(() => {
          invalidatedPrepareOpId = opId;
          invalidatedPrepareReason = reason;
        });
      }
      if (
        inFlightDeletePrepared !== null &&
        inFlightDeletePrepared.operationId === activeDeletePrepared.operationId &&
        inFlightDeleteDriftReason === null
      ) {
        inFlightDeleteDriftReason = reason;
      }
    }
  });

  const remoteDeletePrepareValidity = $derived(
    request.mode !== 'delete_remote' || prepareResult === null
      ? { valid: false, invalidatedReason: null }
      : invalidatedPrepareOpId === prepareResult.operationId
        ? {
            valid: false,
            invalidatedReason:
              invalidatedPrepareReason ??
              '原查询预览已永久作废，请重新查询远端。',
          }
        : rawRemoteDeletePrepareValidity,
  );

  const isRemoteDeleteStage2Ready = $derived<boolean>(
    request.mode === 'delete_remote' &&
      prepareResult !== null &&
      remoteDeletePrepareValidity.valid,
  );

  const canConfirmRemoteDelete = $derived<boolean>(
    isRemoteDeleteStage2Ready &&
      prepareResult !== null &&
      prepareResult.existsOnRemote &&
      typeof prepareResult.remoteObjectOid === 'string' &&
      prepareResult.remoteObjectOid.length > 0 &&
      !isWriteBlocked &&
      onDeleteTagRemote !== undefined,
  );

  const canSubmit = $derived.by<boolean>(() => {
    if (isWriteBlocked) {
      return false;
    }
    if (request.mode === 'create') {
      if (lockedPreset === null) {
        if (frozenCreateTarget === null || createTargetDrift.drifted) {
          return false;
        }
      }
      return createValidation.ok && onCreateTag !== undefined;
    }
    if (request.mode === 'delete_local') {
      return !isTagEntryReadOnly(request.tag) && onDeleteTagLocal !== undefined;
    }
    if (request.mode === 'push') {
      if (
        frozenPushBaseline === null ||
        pushDrift.drifted ||
        !frozenPushBaseline.resolutionOk ||
        frozenPushBaseline.pushUrl === null ||
        onPushTags === undefined
      ) {
        return false;
      }
      if (request.pushScope === 'single') {
        return (
          frozenPushBaseline.expectedTags.length === 1 &&
          !frozenPushBaseline.hasReadOnlyTags
        );
      }
      return (
        frozenPushBaseline.expectedTags.length > 0 &&
        !frozenPushBaseline.hasReadOnlyTags
      );
    }
    if (request.mode === 'delete_remote') {
      return canConfirmRemoteDelete;
    }
    return false;
  });

  const dialogTitle = $derived.by<string>(() => {
    switch (request.mode) {
      case 'create':
        return '创建标签';
      case 'delete_local':
        return `删除本地标签：${request.tag.name}`;
      case 'push':
        return request.pushScope === 'single'
          ? `推送标签：${request.tag.name}`
          : '推送全部本地标签 (Push Tags)';
      case 'delete_remote':
        return `删除远端标签：${request.tag.name}`;
    }
  });

  // 打开请求、仓库或代次切换时重置表单与两阶段准备态
  let lastInitKey = '';
  $effect(() => {
    const reqIdentity =
      request.mode === 'create'
        ? `create:${request.presetTarget?.expectedTargetOid ?? 'head'}`
        : request.mode === 'push'
          ? request.pushScope === 'single'
            ? `push:single:${request.tag.name}`
            : 'push:all'
          : `${request.mode}:${request.tag.name}:${request.tag.objectOid}`;
    const initKey = `${repoId ?? ''}::${selectionGeneration}::${dialogOpenToken}::${reqIdentity}`;
    if (initKey === lastInitKey) {
      return;
    }
    lastInitKey = initKey;
    untrack(() => {
      submitSeq += 1;
      prepareSeq += 1;
      submitting = false;
      writeCompletedRefreshFailed = false;
      prepareLoading = false;
      prepareOperationId = null;
      prepareResult = null;
      preparedRemotesRevision = null;
      prepareError = null;
      invalidatedPrepareOpId = null;
      invalidatedPrepareReason = null;
      inFlightDeletePrepared = null;
      inFlightPreparedRemotesRevision = null;
      inFlightDeleteDriftReason = null;
      errorMessage = null;
      partialNotice = null;
      pushResult = null;
      deleteRemoteResult = null;

      tagName = '';
      tagKind = 'Annotated';
      const initialTarget =
        request.mode === 'create' && lockedPreset === null
          ? (createTargetOptions[0] ?? null)
          : null;
      selectedTargetId = initialTarget?.id ?? '';
      frozenCreateTarget = captureTagCreateTarget(
        initialTarget,
        snapshot?.stateVersion ?? null,
      );
      hasInitializedCreateTarget = initialTarget !== null;
      tagMessage = '';
      tagSign = false;
      tagSigningKey = '';

      const initialRemote =
        remotesLoaded && remotes.length > 0 ? remotes[0] : null;
      selectedRemoteName = initialRemote?.name ?? '';
      hasInitializedRemoteSelection = initialRemote !== null;
      frozenPushBaseline =
        request.mode === 'push' &&
        initialRemote !== null &&
        (request.pushScope === 'single' || tagsLoaded)
          ? captureTagPushBaseline({
              pushScope: request.pushScope,
              remote: initialRemote,
              singleTag: request.pushScope === 'single' ? request.tag : null,
              existingTags,
              stateVersion: snapshot?.stateVersion ?? null,
            })
          : null;
    });
  });

  // 仅在弹窗初次打开时尚未就绪且此前从未初始化过目标时，完成一次默认目标冻结（已初始化后绝不回退 HEAD）
  $effect(() => {
    if (
      request.mode === 'create' &&
      lockedPreset === null &&
      !hasInitializedCreateTarget &&
      createTargetOptions.length > 0
    ) {
      const firstOpt = createTargetOptions[0];
      const ver = snapshot?.stateVersion ?? null;
      untrack(() => {
        selectedTargetId = firstOpt.id;
        frozenCreateTarget = captureTagCreateTarget(firstOpt, ver);
        hasInitializedCreateTarget = true;
      });
    }
  });

  // 仅在首次尚未选定任何远端且远端列表初次就绪时完成默认选定与基线冻结（一旦选定后绝不自动改选其他远端）
  $effect(() => {
    if (!hasInitializedRemoteSelection && remotesLoaded && remotes.length > 0) {
      const firstRemote = remotes[0];
      untrack(() => {
        selectedRemoteName = firstRemote.name;
        hasInitializedRemoteSelection = true;
      });
    }
  });

  $effect(() => {
    if (
      request.mode === 'push' &&
      frozenPushBaseline === null &&
      hasInitializedRemoteSelection &&
      remotesLoaded &&
      (request.pushScope === 'single' || tagsLoaded)
    ) {
      const matched =
        remotes.find((r) => r.name === selectedRemoteName) ?? null;
      if (matched !== null) {
        const ver = snapshot?.stateVersion ?? null;
        const liveTags = existingTags;
        const scope = request.pushScope;
        const singleTag = scope === 'single' ? request.tag : null;
        untrack(() => {
          frozenPushBaseline = captureTagPushBaseline({
            pushScope: scope,
            remote: matched,
            singleTag,
            existingTags: liveTags,
            stateVersion: ver,
          });
        });
      }
    }
  });

  $effect(() => {
    const target =
      request.mode === 'create' ? (nameInputEl ?? cancelBtnEl) : cancelBtnEl;
    if (target !== null) {
      untrack(() => {
        target.focus?.();
      });
    }
  });

  function requestClose(): void {
    if (isBusyNow) {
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

  function handleCreateTargetChange(nextId: string): void {
    selectedTargetId = nextId;
    const matched =
      createTargetOptions.find((opt) => opt.id === nextId) ?? null;
    if (matched !== null) {
      frozenCreateTarget = captureTagCreateTarget(
        matched,
        snapshot?.stateVersion ?? null,
      );
      hasInitializedCreateTarget = true;
      errorMessage = null;
    }
  }

  function handleReconfirmCreateTarget(): void {
    const latest = createTargetDrift.latestOption;
    if (latest === null) {
      return;
    }
    selectedTargetId = latest.id;
    frozenCreateTarget = captureTagCreateTarget(
      latest,
      snapshot?.stateVersion ?? null,
    );
    hasInitializedCreateTarget = true;
    errorMessage = null;
  }

  function handleRemoteSelectionChange(nextRemote: string): void {
    selectedRemoteName = nextRemote;
    hasInitializedRemoteSelection = true;
    errorMessage = null;
    if (request.mode === 'push') {
      const matched = remotes.find((r) => r.name === nextRemote) ?? null;
      // W4B-R1-P1-01：改选远端仅更新远端配置，严格保留原已确认标签集合与冻结版本号；
      // 若标签集合或状态版本同时发生漂移，仍必须由用户显式点击「重新确认」才能接受新基线。
      if (frozenPushBaseline !== null) {
        frozenPushBaseline = retargetTagPushBaselineRemote(
          frozenPushBaseline,
          matched,
          nextRemote,
        );
      } else if (
        matched !== null &&
        (request.pushScope === 'single' || tagsLoaded)
      ) {
        frozenPushBaseline = captureTagPushBaseline({
          pushScope: request.pushScope,
          remote: matched,
          singleTag: request.pushScope === 'single' ? request.tag : null,
          existingTags,
          stateVersion: snapshot?.stateVersion ?? null,
        });
      }
      pushResult = null;
    } else if (request.mode === 'delete_remote') {
      prepareSeq += 1;
      prepareLoading = false;
      prepareOperationId = null;
      prepareResult = null;
      preparedRemotesRevision = null;
      prepareError = null;
      invalidatedPrepareOpId = null;
      invalidatedPrepareReason = null;
      inFlightDeletePrepared = null;
      inFlightPreparedRemotesRevision = null;
      inFlightDeleteDriftReason = null;
      deleteRemoteResult = null;
    }
  }

  function handleReconfirmPushTarget(): void {
    if (request.mode !== 'push' || selectedRemote === null) {
      return;
    }
    let nextSingleTag: TagEntry | null = null;
    if (request.pushScope === 'single') {
      const liveSingle =
        existingTags.find((item) => item.name === request.tag.name) ?? null;
      if (liveSingle !== null) {
        nextSingleTag = liveSingle;
      } else if (frozenPushBaseline?.trackLiveTagList === true) {
        // 目标标签已被删除，禁止借重新确认复活已删除标签
        return;
      } else {
        nextSingleTag = request.tag;
      }
    }
    frozenPushBaseline = captureTagPushBaseline({
      pushScope: request.pushScope,
      remote: selectedRemote,
      singleTag: nextSingleTag,
      existingTags,
      stateVersion: snapshot?.stateVersion ?? null,
    });
    errorMessage = null;
  }

  /** 两阶段删除远端标签：第一阶段只读查询远端目标标签 OID 与预览信息 */
  async function handlePrepareRemoteDelete(): Promise<void> {
    if (
      request.mode !== 'delete_remote' ||
      selectedRemote === null ||
      !pushTargetResolution.ok ||
      onPrepareDeleteTagRemote === undefined ||
      isBusyNow
    ) {
      return;
    }
    const capturedRepoId = repoId;
    const capturedGen = selectionGeneration;
    const capturedToken = dialogOpenToken;
    const capturedSeq = ++prepareSeq;
    const opId = generateUniqueOperationId('tag-delete-remote-prepare');
    const isCurrentPrepare = (): boolean =>
      isMounted &&
      repoId === capturedRepoId &&
      selectionGeneration === capturedGen &&
      dialogOpenToken === capturedToken &&
      prepareSeq === capturedSeq;

    prepareLoading = true;
    prepareOperationId = opId;
    prepareResult = null;
    preparedRemotesRevision = null;
    prepareError = null;
    invalidatedPrepareOpId = null;
    invalidatedPrepareReason = null;
    inFlightDeletePrepared = null;
    inFlightPreparedRemotesRevision = null;
    inFlightDeleteDriftReason = null;
    deleteRemoteResult = null;
    errorMessage = null;

    try {
      const prepared = await onPrepareDeleteTagRemote({
        repoId: capturedRepoId ?? undefined,
        remoteName: selectedRemote.name,
        tag: request.tag,
        operationId: opId,
      });
      if (!isCurrentPrepare()) {
        return;
      }
      invalidatedPrepareOpId = null;
      invalidatedPrepareReason = null;
      preparedRemotesRevision = remotesRevision ?? null;
      prepareResult = prepared;
    } catch (err) {
      if (!isCurrentPrepare()) {
        return;
      }
      const safeErr = redactCommandError(normalizeCommandError(err));
      prepareError =
        safeErr.code === 'Cancelled'
          ? '已取消远端标签查询，未对远端产生任何写操作。'
          : `[${safeErr.code}] ${safeErr.message}`;
    } finally {
      if (isCurrentPrepare()) {
        prepareLoading = false;
        prepareOperationId = null;
      }
    }
  }

  function handleCancelPrepare(): void {
    const activeOpId = prepareOperationId;
    prepareSeq += 1;
    prepareLoading = false;
    prepareOperationId = null;
    prepareError = '已取消远端标签查询，未对远端产生任何写操作。';
    if (activeOpId !== null && onCancelPrepareDeleteTagRemote !== undefined) {
      void onCancelPrepareDeleteTagRemote(activeOpId);
    }
  }

  async function handleSubmit(event?: Event): Promise<void> {
    event?.preventDefault();
    if (!canSubmit) {
      return;
    }
    const capturedRepoId = repoId;
    const capturedGen = selectionGeneration;
    const capturedToken = dialogOpenToken;
    const capturedSeq = ++submitSeq;
    const isCurrentSubmit = (): boolean =>
      isMounted &&
      repoId === capturedRepoId &&
      selectionGeneration === capturedGen &&
      dialogOpenToken === capturedToken &&
      submitSeq === capturedSeq;

    submitting = true;
    errorMessage = null;
    partialNotice = null;

    try {
      if (request.mode === 'create' && onCreateTag !== undefined) {
        if (lockedPreset === null) {
          const liveDrift = evaluateTagCreateTargetDrift(
            frozenCreateTarget,
            createTargetOptions,
          );
          if (frozenCreateTarget === null || liveDrift.drifted) {
            errorMessage =
              liveDrift.reason ?? '所选目标提交已变化，请重新确认目标后再创建标签。';
            return;
          }
        }
        const res = await onCreateTag({
          repoId: capturedRepoId ?? undefined,
          name: tagName,
          targetRef: activeCreateTarget.targetRef,
          expectedTargetOid: activeCreateTarget.expectedTargetOid,
          ...(lockedPreset === null &&
          frozenCreateTarget !== null &&
          frozenCreateTarget.frozenStateVersion !== null
            ? { expectedStateVersion: frozenCreateTarget.frozenStateVersion }
            : {}),
          kind: tagKind,
          ...(tagKind === 'Annotated'
            ? {
                message: tagMessage,
                sign: tagSign,
                signingKey:
                  tagSign && tagSigningKey.trim().length > 0
                    ? tagSigningKey.trim()
                    : null,
              }
            : {}),
        });
        if (!isCurrentSubmit()) {
          return;
        }
        if (res.refreshFailed) {
          writeCompletedRefreshFailed = true;
          partialNotice =
            res.refreshError ?? '标签已创建，但写后刷新标签列表未完成，请手动刷新恢复。';
        } else {
          onClose();
        }
      } else if (
        request.mode === 'delete_local' &&
        onDeleteTagLocal !== undefined
      ) {
        await onDeleteTagLocal({
          repoId: capturedRepoId ?? undefined,
          tag: request.tag,
          confirmDelete: true,
        });
        if (isCurrentSubmit()) {
          onClose();
        }
      } else if (
        request.mode === 'push' &&
        frozenPushBaseline !== null &&
        frozenPushBaseline.resolutionOk &&
        frozenPushBaseline.pushUrl !== null &&
        onPushTags !== undefined
      ) {
        // W4B-R1-P1-01：提交前同步复核冻结远端与标签集合漂移，严禁使用实时漂移数据覆盖预期值
        const livePushDrift = evaluateTagPushDrift({
          baseline: frozenPushBaseline,
          remotes,
          existingTags,
          currentStateVersion: snapshot?.stateVersion ?? null,
          remotesLoaded,
          tagsLoaded,
        });
        if (livePushDrift.drifted) {
          errorMessage =
            livePushDrift.reason ?? '推送目标已变化，请重新确认后再推送。';
          return;
        }
        const baseline = frozenPushBaseline;
        const expectedPushUrl = baseline.pushUrl;
        if (expectedPushUrl === null) {
          return;
        }
        const res = await onPushTags({
          repoId: capturedRepoId ?? undefined,
          remoteName: baseline.remoteName,
          expectedPushUrl,
          expectedConfigFingerprint: baseline.configFingerprint,
          ...(baseline.frozenStateVersion !== null
            ? { expectedStateVersion: baseline.frozenStateVersion }
            : {}),
          mode:
            request.pushScope === 'single'
              ? { kind: 'single', tagName: request.tag.name }
              : { kind: 'all' },
          tags: baseline.frozenTags,
        });
        if (!isCurrentSubmit()) {
          return;
        }
        pushResult = res;
      } else if (
        request.mode === 'delete_remote' &&
        prepareResult !== null &&
        remoteDeletePrepareValidity.valid &&
        onDeleteTagRemote !== undefined
      ) {
        // W4B-R1-P1-03：提交前同步二次复核远端配置指纹、变化代次与版本，消费预览后仍保留在途漂移监听直至派发结束
        const liveValidity = evaluatePreparedDriftWithRevision(
          prepareResult,
          preparedRemotesRevision,
        );
        if (
          !liveValidity.valid ||
          invalidatedPrepareOpId === prepareResult.operationId
        ) {
          invalidatedPrepareOpId = prepareResult.operationId;
          invalidatedPrepareReason =
            liveValidity.invalidatedReason ??
            invalidatedPrepareReason ??
            '原查询预览已永久作废，请重新查询远端。';
          errorMessage = invalidatedPrepareReason;
          return;
        }
        const consumedPrepared = prepareResult;
        const capturedCurrentRemote = selectedRemote;
        const capturedPreparedRevision =
          preparedRemotesRevision ?? remotesRevision ?? null;
        inFlightDeletePrepared = consumedPrepared;
        inFlightPreparedRemotesRevision = capturedPreparedRevision;
        inFlightDeleteDriftReason = null;
        prepareResult = null;
        preparedRemotesRevision = null;
        invalidatedPrepareOpId = null;
        invalidatedPrepareReason = null;
        try {
          const res = await onDeleteTagRemote({
            repoId: capturedRepoId ?? undefined,
            tag: request.tag,
            prepared: consumedPrepared,
            currentRemote: capturedCurrentRemote,
            checkPreparedStillValid: () => {
              if (inFlightDeleteDriftReason !== null) {
                return inFlightDeleteDriftReason;
              }
              const latestValidity = evaluatePreparedDriftWithRevision(
                consumedPrepared,
                capturedPreparedRevision,
              );
              if (!latestValidity.valid) {
                inFlightDeleteDriftReason =
                  latestValidity.invalidatedReason ??
                  '远端配置或状态在确认期间已漂移，原查询预览已永久作废，请重新查询远端。';
                return inFlightDeleteDriftReason;
              }
              return null;
            },
            confirmDelete: true,
          });
          if (!isCurrentSubmit()) {
            return;
          }
          deleteRemoteResult = res;
        } finally {
          if (
            inFlightDeletePrepared?.operationId === consumedPrepared.operationId
          ) {
            inFlightDeletePrepared = null;
            inFlightPreparedRemotesRevision = null;
            inFlightDeleteDriftReason = null;
          }
        }
      }
    } catch (err) {
      if (!isCurrentSubmit()) {
        return;
      }
      const safeErr = redactCommandError(normalizeCommandError(err));
      const writeInspection = inspectTagWriteOutcomeError(safeErr);
      if (writeInspection.writeSucceededButRefreshFailed) {
        // W4B-R1-P1-06：已确认写入成功但写后重扫失败 -> 展示“操作已完成，刷新失败”，禁止误报失败或重复提交
        const formatted = formatTagWriteCompletedRefreshFailed(
          dialogTitle,
          safeErr,
        );
        writeCompletedRefreshFailed = true;
        partialNotice = `${formatted.title}：${formatted.message} ${formatted.nextStep}`;
        errorMessage = null;
      } else {
        errorMessage = `[${safeErr.code}] ${safeErr.message}`;
      }
    } finally {
      if (isCurrentSubmit()) {
        submitting = false;
      }
    }
  }
</script>

<div class="tag-dialog-layer" data-testid="tag-dialog-layer">
  <button
    type="button"
    class="tag-dialog-backdrop"
    tabindex={-1}
    aria-label={`关闭${dialogTitle}对话框`}
    data-testid="tag-dialog-backdrop"
    disabled={isBusyNow}
    onclick={requestClose}
  ></button>

  <div
    class="tag-dialog-frame"
    role="dialog"
    aria-modal="true"
    aria-labelledby="tag-dialog-title"
  >
    <form
      {@attach (node) => {
        dialogEl = node;
        return () => {
          dialogEl = null;
        };
      }}
      class="tag-dialog"
      data-testid="tag-dialog"
      data-dialog-mode={request.mode}
      data-focus-scope="text_input"
      onsubmit={handleSubmit}
    >
    <header class="tag-dialog-header">
      <h2 id="tag-dialog-title" class="tag-dialog-title">{dialogTitle}</h2>
      <button
        type="button"
        class="tag-dialog-esc"
        data-testid="tag-dialog-close-btn"
        aria-label="关闭对话框"
        disabled={isBusyNow}
        onclick={requestClose}
      >
        Esc
      </button>
    </header>

    <div class="tag-dialog-body">
      {#if needsRecovery}
        <div
          class="tag-alert tag-alert-error"
          role="alert"
          data-testid="tag-dialog-recovery-blocked"
        >
          <strong>仓库当前处于恢复阻断锁：</strong>
          {recoveryReason ?? '请先关闭弹窗并点击顶部「刷新恢复」核对仓库状态后再执行标签写操作。'}
        </div>
      {/if}

      {#if request.mode === 'create'}
        <TagDialogCreateFields
          {lockedPreset}
          {createTargetOptions}
          {frozenCreateTarget}
          {createTargetDrift}
          {tagName}
          {tagKind}
          {selectedTargetId}
          {tagMessage}
          {tagSign}
          {tagSigningKey}
          {createValidation}
          {isWriteBlocked}
          onNameInputMount={(el) => {
            nameInputEl = el;
          }}
          onTagNameChange={(val) => {
            tagName = val;
          }}
          onTargetIdChange={handleCreateTargetChange}
          onReconfirmCreateTarget={handleReconfirmCreateTarget}
          onTagKindChange={(kind) => {
            tagKind = kind;
          }}
          onTagMessageChange={(val) => {
            tagMessage = val;
          }}
          onTagSignChange={(checked) => {
            tagSign = checked;
            if (!checked) {
              tagSigningKey = '';
            }
          }}
          onTagSigningKeyChange={(val) => {
            tagSigningKey = val;
          }}
        />
      {:else}
        <TagDialogRemoteBody
          {request}
          {existingTags}
          {readOnlyTags}
          {remotes}
          {selectedRemoteName}
          {selectedRemote}
          {pushTargetResolution}
          {frozenPushBaseline}
          {pushDrift}
          {remoteDeletePrepareValidity}
          {isBusyNow}
          {isWriteBlocked}
          {isNetworkSyncRunning}
          {syncProgressMessage}
          {syncAuthWaiting}
          {syncAuthPromptHint}
          {pushResult}
          {prepareLoading}
          {prepareError}
          {prepareResult}
          {isRemoteDeleteStage2Ready}
          hasPrepareHandler={onPrepareDeleteTagRemote !== undefined}
          {deleteRemoteResult}
          onRemoteSelectionChange={handleRemoteSelectionChange}
          onReconfirmPushTarget={handleReconfirmPushTarget}
          onPrepareRemoteDelete={() => {
            void handlePrepareRemoteDelete();
          }}
          onCancelPrepare={handleCancelPrepare}
        />
      {/if}

      {#if partialNotice}
        <div
          class="tag-alert tag-alert-warning"
          role="status"
          data-testid="tag-dialog-partial-notice"
        >
          {partialNotice}
        </div>
      {/if}

      {#if errorMessage}
        <div
          class="tag-alert tag-alert-error"
          role="alert"
          data-testid="tag-dialog-error"
        >
          {errorMessage}
        </div>
      {/if}
    </div>

    <footer class="tag-dialog-footer">
      {#if isNetworkSyncRunning && onCancelSync !== undefined}
        <button
          type="button"
          class="tag-btn tag-btn-danger"
          data-testid="tag-sync-cancel-inflight-btn"
          disabled={syncCancelling}
          onclick={() => {
            void onCancelSync?.();
          }}
        >
          {syncCancelling ? '正在取消…' : '取消当前操作'}
        </button>
      {/if}

      <button
        {@attach (node) => {
          cancelBtnEl = node;
          return () => {
            if (cancelBtnEl === node) {
              cancelBtnEl = null;
            }
          };
        }}
        type="button"
        class="tag-btn"
        data-testid="tag-dialog-cancel-btn"
        disabled={isBusyNow}
        onclick={requestClose}
      >
        {pushResult !== null || deleteRemoteResult !== null || partialNotice !== null
          ? '关闭'
          : '取消'}
      </button>

      <button
        type="submit"
        class={[
          'tag-btn',
          request.mode === 'delete_local' || request.mode === 'delete_remote'
            ? 'tag-btn-danger'
            : 'tag-btn-primary',
        ]}
        data-testid="tag-dialog-submit-btn"
        disabled={!canSubmit}
        aria-busy={submitting ? 'true' : undefined}
      >
        {#if submitting}
          正在执行…
        {:else if request.mode === 'create'}
          确认创建标签
        {:else if request.mode === 'delete_local'}
          确认仅删除本地标签
        {:else if request.mode === 'push'}
          {request.pushScope === 'single' ? '确认推送标签' : '确认推送全部标签'}
        {:else}
          确认删除远端标签
        {/if}
      </button>
    </footer>
    </form>
  </div>
</div>

<style>
  .tag-dialog-frame {
    position: relative;
    z-index: 1;
    width: 100%;
    max-width: var(--branch-dialog-max-width);
    max-height: var(--branch-dialog-max-height);
    display: flex;
  }
  .tag-dialog-layer {
    position: fixed;
    inset: 0;
    z-index: 66;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .tag-dialog-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: var(--branch-dialog-backdrop);
    cursor: default;
  }

  .tag-dialog {
    position: relative;
    z-index: 1;
    display: flex;
    flex-direction: column;
    width: 100%;
    max-width: var(--branch-dialog-max-width);
    max-height: var(--branch-dialog-max-height);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    box-shadow: var(--branch-dialog-shadow);
    overflow: hidden;
  }

  .tag-dialog-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .tag-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .tag-dialog-esc {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .tag-dialog-body {
    display: flex;
    flex-direction: column;
    gap: var(--branch-dialog-gap);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    overflow-y: auto;
  }

  .tag-alert {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
  }

  .tag-alert-warning {
    background: var(--branch-notice-warning-bg);
    border-color: var(--branch-notice-warning-border);
    color: var(--branch-notice-warning-text);
  }

  .tag-alert-error {
    background: var(--branch-notice-error-bg);
    border-color: var(--branch-notice-error-border);
    color: var(--branch-notice-error-text);
  }

  .tag-dialog-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    border-top: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
  }

  .tag-btn {
    padding: var(--space-1) var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .tag-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .tag-btn:focus-visible,
  .tag-dialog-esc:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .tag-btn:disabled,
  .tag-dialog-esc:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .tag-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
    font-weight: 600;
  }

  .tag-btn-primary:hover:not(:disabled) {
    background: var(--splitter-active-color);
    border-color: var(--splitter-active-color);
  }

  .tag-btn-danger {
    background: var(--btn-danger-bg);
    border-color: var(--btn-danger-border);
    color: var(--btn-danger-text);
    font-weight: 600;
  }

  .tag-btn-danger:hover:not(:disabled) {
    background: var(--btn-danger-hover-bg);
    border-color: var(--btn-danger-hover-border);
  }
</style>
