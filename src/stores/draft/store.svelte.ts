// 提交草稿 Store 组合层：装配编辑槽位、Amend、AI 流式会话与提交流程子控制器并暴露完整既有接口

import { createAiGenerationRunner } from './ai-generation-runner';
import { createAiStopController } from './ai-stop-controller';
import { createAiStreamProtocol } from './ai-stream-protocol';
import {
  createAiStreamSession,
  type AiStreamSession,
} from './ai-stream-session.svelte';
import { createAmendController } from './amend-controller.svelte';
import { createCommitWorkflow } from './commit-workflow.svelte';
import { createDraftEditorState } from './draft-editor.svelte';
import { createDraftRepoLifecycle } from './draft-repo-lifecycle';
import { normalizeCreateDraftStoreOptions } from './store-config';
import type { CreateDraftStoreOptions, DraftUpdatePatch } from './types';

/** 创建按仓库隔离草稿与提交选项、并严格隔离 AI 流式预览的 Store 实例 */
export function createDraftStore(
  initial?: string | null | CreateDraftStoreOptions,
) {
  const cfg = normalizeCreateDraftStoreOptions(initial);

  // 所有子控制器初始化完成后绑定的只读引用，用于槽位持久化时保护 direct 流式原稿
  let aiSessionRef: AiStreamSession | null = null;

  const editor = createDraftEditorState({
    initialRepoId: cfg.initialRepoId,
    initialIndexVersion: cfg.initialIndexVersion,
    hasInitialHeadOid: cfg.hasInitialHeadOid,
    initialHeadOid: cfg.initialHeadOid,
    initialHeadKind: cfg.initialHeadKind,
    initialWindowId: cfg.initialWindowId,
    initialSubject: cfg.initialSubject,
    initialBody: cfg.initialBody,
    initialDraftRevision: cfg.initialDraftRevision,
    resolvePersistedDraftText: (currentSubject, currentBody) =>
      aiSessionRef !== null
        ? aiSessionRef.resolvePersistedDraftText(currentSubject, currentBody)
        : { subject: currentSubject, body: currentBody },
  });

  // ── 装配 Amend 子控制器 ──
  const amendCtrl = createAmendController({
    defaultAmendBaselineLoader: cfg.defaultAmendBaselineLoader,
    getRepoId: () => editor.repoId,
    getRepoSwitchGeneration: () => editor.repoSwitchGeneration,
    isDisposed: () => editor.disposed,
    getDraftText: () => ({ subject: editor.subject, body: editor.body }),
    getRepoMeta: () => ({
      knownHeadOid: editor.knownHeadOid,
      hasKnownHeadOid: editor.hasKnownHeadOid,
      knownHeadKind: editor.knownHeadKind,
      knownOperationKind: editor.knownOperationKind,
      knownConflictCount: editor.knownConflictCount,
    }),
    setDraftText: (nextSubject, nextBody, bumpRevisionIfChanged) => {
      editor.setDraftText(nextSubject, nextBody, bumpRevisionIfChanged);
    },
    hydrateHeadFromBaseline: (normalizedHeadOid, hasValidHead) => {
      editor.hydrateHeadFromBaseline(normalizedHeadOid, hasValidHead);
    },
    markHeadKindUnborn: () => {
      editor.markHeadKindUnborn();
    },
    persistAllSlots: () => persistAllSlots(),
    invalidateAiPreview: (reason) => aiSession.invalidateExistingPreview(reason),
    notifyHeadOidChanged: (nextHeadOid) => lifecycle.onHeadOidChanged(nextHeadOid),
  });

  // ── 装配 AI 流式会话、协议、停止与传输运行器 ──
  const aiSession = createAiStreamSession({
    storeInstanceId: editor.storeInstanceId,
    initialWindowId: cfg.initialWindowId,
    defaultOnCancelError: cfg.defaultOnCancelError,
    maxRequestHistory: cfg.maxRequestHistory,
    maxSeenRequestIds: cfg.maxSeenRequestIds,
    initialConfirmedAiConfigBinding: cfg.initialConfirmedAiConfigBinding,
    getRepoId: () => editor.repoId,
    getWindowId: () => editor.windowId,
    getRepoSwitchGeneration: () => editor.repoSwitchGeneration,
    isDisposed: () => editor.disposed,
    getDraftSnapshot: () => ({
      subject: editor.subject,
      body: editor.body,
      draftRevision: editor.draftRevision,
    }),
    getRepoStreamContext: () => ({
      knownIndexVersion: editor.knownIndexVersion,
      knownHeadOid: editor.knownHeadOid,
      hasKnownHeadOid: editor.hasKnownHeadOid,
      amend: amendCtrl.amend,
      hasAmendBaselineHead:
        amendCtrl.amendBaseline !== null && amendCtrl.amendBaseline.hasHead,
    }),
    resolveAiBaseOid: (fallbackHeadOid) => amendCtrl.resolveAiBaseOid(fallbackHeadOid),
    isBaseOidMatchingCurrentContext: (candidateBaseOid) =>
      amendCtrl.isBaseOidMatchingCurrentContext(candidateBaseOid),
    bindRepoAndIndexForStream: (targetRepoId, indexVersion) => {
      editor.bindRepoAndIndex(targetRepoId, indexVersion);
      amendCtrl.persistCurrentSlot(editor.repoId);
      commitCtrl.persistCurrentSlot(editor.repoId);
    },
    setDraftTextRaw: (nextSubject, nextBody) =>
      editor.setDraftText(nextSubject, nextBody, false),
    applyAdoptedDraft: (nextSubject, nextBody) => {
      editor.applyDraftPatchRaw(nextSubject, nextBody);
    },
    persistAllSlots: () => persistAllSlots(),
  });
  aiSessionRef = aiSession;

  const aiProtocol = createAiStreamProtocol(aiSession);
  const aiStop = createAiStopController(aiSession, cfg.defaultAiTransport);
  const aiRunner = createAiGenerationRunner(aiSession, aiProtocol, {
    defaultAiTransport: cfg.defaultAiTransport,
    defaultOnCancelError: cfg.defaultOnCancelError,
    defaultTerminalFrameGraceMs: cfg.defaultTerminalFrameGraceMs,
    evaluateAmendAiReadiness: () => amendCtrl.evaluateAmendAiReadiness(),
  });

  // ── 装配 Git 提交与 Hooks 流程子控制器 ──
  const commitCtrl = createCommitWorkflow({
    storeInstanceId: editor.storeInstanceId,
    defaultRefreshSnapshot: cfg.defaultRefreshSnapshot,
    defaultOnSnapshotRefreshed: cfg.defaultOnSnapshotRefreshed,
    getRepoId: () => editor.repoId,
    getRepoSwitchGeneration: () => editor.repoSwitchGeneration,
    getDraftInput: () => ({
      subject: editor.subject,
      body: editor.body,
      amend: amendCtrl.amend,
      noVerify: editor.noVerify,
    }),
    getKnownIndexVersion: () => editor.knownIndexVersion,
    getAmendCommitCheckContext: () => ({
      hasKnownHeadOid: editor.hasKnownHeadOid,
      knownHeadOid: editor.knownHeadOid,
      knownHeadKind: editor.knownHeadKind,
      knownOperationKind: editor.knownOperationKind,
      knownConflictCount: editor.knownConflictCount,
      amendBaseline: amendCtrl.amendBaseline,
      amendBaselineLoading: amendCtrl.amendBaselineLoading,
      amendTargetConfirmationRequired: amendCtrl.amendTargetConfirmationRequired,
      amendDriftedFromHeadOid: amendCtrl.amendDriftedFromHeadOid,
      evaluateReadiness: () => amendCtrl.evaluateAmendReadiness(),
    }),
    persistAllSlots: () => persistAllSlots(),
    syncRepoMetadata: (snapshot) => lifecycle.syncRepoMetadata(snapshot),
    onHeadOidChanged: (nextHeadOid) => lifecycle.onHeadOidChanged(nextHeadOid),
    onIndexVersionChanged: (nextIndexVersion) =>
      lifecycle.onIndexVersionChanged(nextIndexVersion),
    onCommitSucceeded: (nextSnapshot) => {
      // P1-15：提交成功清空草稿前，无论 indexVersion 是否改变，均主动终止并取消在途 AI 会话
      aiProtocol.handleCommitSucceeded();
      editor.resetAfterCommitSuccess(nextSnapshot);
      amendCtrl.resetAfterCommitSuccess();
      lifecycle.onHeadOidChanged(nextSnapshot.headOid);
      lifecycle.onIndexVersionChanged(nextSnapshot.indexVersion);
      persistAllSlots();
    },
  });

  /** 将当前激活仓库在三个领域槽位中的状态统一持久化 */
  function persistAllSlots(): void {
    const activeId = editor.repoId;
    if (activeId === null) {
      return;
    }
    editor.persistCurrentSlot();
    amendCtrl.persistCurrentSlot(activeId);
    commitCtrl.persistCurrentSlot(activeId);
  }

  // ── 装配跨切片仓库生命周期协调器 ──
  const lifecycle = createDraftRepoLifecycle({
    editor,
    amendCtrl,
    aiSession,
    aiProtocol,
    commitCtrl,
    persistAllSlots,
  });

  // ── 文本编辑跨切片协调动作 ──
  function setSubject(value: string): void {
    editor.setSubjectRaw(value);
    amendCtrl.markFieldsModified({ subject: true });
    aiProtocol.onManualEdit({ subject: true });
    persistAllSlots();
  }

  function setBody(value: string): void {
    editor.setBodyRaw(value);
    amendCtrl.markFieldsModified({ body: true });
    aiProtocol.onManualEdit({ body: true });
    persistAllSlots();
  }

  function updateDraft(patch: DraftUpdatePatch): void {
    if (!editor.applyDraftPatchRaw(patch.subject, patch.body)) {
      return;
    }
    amendCtrl.markFieldsModified({
      subject: patch.subject !== undefined,
      body: patch.body !== undefined,
    });
    aiProtocol.onManualEdit({
      subject: patch.subject !== undefined,
      body: patch.body !== undefined,
    });
    persistAllSlots();
  }

  return {
    get repoId() {
      return editor.repoId;
    },
    get activeRepoId() {
      return editor.repoId;
    },
    get windowId() {
      return editor.windowId;
    },
    get repoGeneration() {
      return editor.repoSwitchGeneration;
    },
    get subject() {
      return editor.subject;
    },
    get body() {
      return editor.body;
    },
    get draftRevision() {
      return editor.draftRevision;
    },
    get noVerify() {
      return editor.noVerify;
    },
    get amend() {
      return amendCtrl.amend;
    },
    get amendBaseline() {
      return amendCtrl.amendBaseline;
    },
    get amendBaselineLoading() {
      return amendCtrl.amendBaselineLoading;
    },
    get amendBaselineError() {
      return amendCtrl.amendBaselineError;
    },
    get amendDraftModifiedFields() {
      return amendCtrl.amendDraftModifiedFields;
    },
    get amendTargetConfirmationRequired() {
      return amendCtrl.amendTargetConfirmationRequired;
    },
    get amendDriftedFromHeadOid() {
      return amendCtrl.amendDriftedFromHeadOid;
    },
    get isAmendBaselineReady() {
      return amendCtrl.isAmendBaselineReady;
    },
    get amendNotReadyReason() {
      return amendCtrl.amendNotReadyReason;
    },
    get canAmendMessageOnlyNow() {
      return amendCtrl.canAmendMessageOnlyNow;
    },
    get preAmendDraft() {
      return amendCtrl.preAmendDraft;
    },
    get canAmendCurrentRepo() {
      return amendCtrl.canAmendCurrentRepo;
    },
    get amendDisabledReason() {
      return amendCtrl.amendDisabledReason;
    },
    get effectiveAiBaseOid() {
      return amendCtrl.effectiveAiBaseOid;
    },
    get commitMode() {
      return amendCtrl.commitMode;
    },
    get submitting() {
      return commitCtrl.submitting;
    },
    get activeCommitOperationId() {
      return commitCtrl.activeCommitOperationId;
    },
    get refreshInFlight() {
      return commitCtrl.refreshInFlight;
    },
    get hookLogs() {
      return commitCtrl.hookLogs;
    },
    get lastError() {
      return commitCtrl.lastError;
    },
    get lastCommitError() {
      return commitCtrl.lastError;
    },
    get lastErrorStderr() {
      return commitCtrl.lastErrorStderr;
    },
    get lastFailedSubmittedIndexVersion() {
      return commitCtrl.lastFailedSubmittedIndexVersion;
    },
    get lastFailedLatestIndexVersion() {
      return commitCtrl.lastFailedLatestIndexVersion;
    },
    get knownHeadOid() {
      return editor.knownHeadOid;
    },
    get requiresRefreshReview() {
      return commitCtrl.requiresRefreshReview;
    },
    get pendingLatestVersions() {
      return commitCtrl.pendingLatestVersions;
    },
    get refreshedSnapshot() {
      return commitCtrl.refreshedSnapshot;
    },
    get snapshotAppliedForReview() {
      return commitCtrl.snapshotAppliedForReview;
    },
    get minRequiredStateVersion() {
      return commitCtrl.minRequiredStateVersion;
    },
    get minRequiredIndexVersion() {
      return commitCtrl.minRequiredIndexVersion;
    },
    get subjectLength() {
      return editor.subjectLength;
    },
    get subjectOverLimit() {
      return editor.subjectOverLimit;
    },
    get bodyMaxLineLength() {
      return editor.bodyMaxLineLength;
    },
    get bodyOverLimit() {
      return editor.bodyOverLimit;
    },
    get streamPhase() {
      return aiSession.streamPhase;
    },
    get isGenerating() {
      return aiSession.isGenerating;
    },
    get aiUiState() {
      return aiSession.aiUiState;
    },
    get activeStream() {
      return aiSession.activeStream;
    },
    get activeStreamMeta() {
      return aiSession.activeStreamMeta;
    },
    get activeRequest() {
      return aiSession.activeRequest;
    },
    get activeStreamCommitMode() {
      return aiSession.activeStreamCommitMode;
    },
    get activeStreamBaseOid() {
      return aiSession.activeStreamBaseOid;
    },
    get streamBuffer() {
      return aiSession.streamBuffer;
    },
    get previewSubject() {
      return aiSession.previewSubject;
    },
    get previewBody() {
      return aiSession.previewBody;
    },
    get lastSeq() {
      return aiSession.lastSeq;
    },
    get terminalSeen() {
      return aiSession.terminalSeen;
    },
    get streamError() {
      return aiSession.streamError;
    },
    get streamProgressMessage() {
      return aiSession.streamProgressMessage;
    },
    get preGenerationDraft() {
      return aiSession.preGenerationDraft;
    },
    get manuallyEditedFields() {
      return aiSession.manuallyEditedFields;
    },
    get lastTerminalRecord() {
      return aiSession.registry.lastTerminalRecord;
    },
    get lastCancelError() {
      return aiSession.registry.lastCancelError;
    },
    get lastCancelErrorRequestId() {
      return aiSession.registry.lastCancelErrorRequestId;
    },
    get lastCancelRecord() {
      return aiSession.registry.lastCancelRecord;
    },
    get lastCancelLifecycle() {
      return aiSession.registry.lastCancelLifecycle;
    },
    get cancelLifecycleVersion() {
      return aiSession.registry.cancelLifecycleVersion;
    },
    get discardPreview() {
      return aiSession.discardPreview;
    },
    get activeDispatchState() {
      return aiSession.activeDispatchState;
    },
    get requestTerminalHistorySize() {
      return aiSession.registry.requestTerminalHistorySize;
    },
    get pendingBackendCancelCount() {
      return aiSession.registry.pendingBackendCancelCount;
    },
    get pendingTerminalGraceTimerCount() {
      return aiSession.registry.countPendingTerminalGraceTimers();
    },
    get confirmedAiConfigBinding() {
      return aiSession.confirmedAiConfigBinding;
    },
    get cancelledByManualEdit() {
      return aiSession.cancelledByManualEdit;
    },
    get previewInvalidated() {
      return aiSession.previewInvalidated;
    },
    get previewInvalidReason() {
      return aiSession.previewInvalidReason;
    },
    get streamSessionGeneration() {
      return aiSession.streamSessionGeneration;
    },
    get canAdoptPreview() {
      return aiSession.canAdoptPreview;
    },
    setSubject,
    setBody,
    updateDraft,
    setNoVerify: editor.setNoVerify,
    setAmend: amendCtrl.setAmend,
    toggleAmend: amendCtrl.toggleAmend,
    loadAmendBaseline: amendCtrl.loadAmendBaseline,
    confirmAmendTarget: amendCtrl.confirmAmendTarget,
    isAmendBaselineReadyFor: amendCtrl.isAmendBaselineReadyFor,
    evaluateAmendAiReadiness: amendCtrl.evaluateAmendAiReadiness,
    syncRepoRefs: amendCtrl.syncRepoRefs,
    reverifyAmendPushedRisk: amendCtrl.reverifyAmendPushedRisk,
    clearAmendBaselineError: amendCtrl.clearAmendBaselineError,
    resolveAiBaseOid: amendCtrl.resolveAiBaseOid,
    syncRepoMetadata: lifecycle.syncRepoMetadata,
    setWindowId: lifecycle.setWindowId,
    setConfirmedAiConfigBinding: aiSession.setConfirmedAiConfigBinding,
    issueAiStreamIdentity: aiProtocol.issueAiStreamIdentity,
    beginAiStream: aiProtocol.beginAiStream,
    startAiGeneration: aiRunner.startAiGeneration,
    regenerateAiCommitMessage: aiRunner.regenerateAiCommitMessage,
    createSessionFrameHandler: aiProtocol.createSessionFrameHandler,
    applyStreamFrame: aiProtocol.applyStreamFrame,
    cancelAiStream: aiSession.terminateActiveStream,
    stopAiGeneration: aiStop.stopAiGeneration,
    retryCancelAiGeneration: aiStop.retryCancelAiGeneration,
    getRequestTerminal: (requestId: string) =>
      aiSession.registry.requestTerminals.get(requestId) ?? null,
    getRequestDispatchState: aiSession.registry.getRequestDispatchState,
    isPreviewDiscarded: aiSession.isPreviewDiscarded,
    getCancelStatus: (requestId: string) =>
      aiSession.registry.cancelStatuses.get(requestId) ?? null,
    getCancelLifecycle: (requestId: string) =>
      aiSession.registry.cancelLifecycles.get(requestId) ?? null,
    subscribeAiLifecycle: aiSession.registry.subscribeAiLifecycle,
    adoptAiPreview: aiProtocol.adoptAiPreview,
    acceptPreview: aiProtocol.adoptAiPreview,
    dismissAiPreview: aiProtocol.dismissAiPreview,
    replayStreamFrames: aiProtocol.replayStreamFrames,
    replayStreamFramesJson: aiProtocol.replayStreamFramesJson,
    appendHookLog: commitCtrl.appendHookLog,
    clearHookLogs: commitCtrl.clearHookLogs,
    clearError: commitCtrl.clearError,
    applyRefreshedSnapshot: commitCtrl.applyRefreshedSnapshot,
    acknowledgeSnapshotRefresh: commitCtrl.acknowledgeSnapshotRefresh,
    confirmSnapshotRefresh: commitCtrl.acknowledgeSnapshotRefresh,
    refreshLatestSnapshot: commitCtrl.refreshLatestSnapshot,
    commit: commitCtrl.commit,
    cancelActiveCommit: commitCtrl.cancelActiveCommit,
    switchRepo: lifecycle.resetForRepoSwitch,
    resetForRepoSwitch: lifecycle.resetForRepoSwitch,
    onIndexVersionChanged: lifecycle.onIndexVersionChanged,
    onHeadOidChanged: lifecycle.onHeadOidChanged,
    syncRepoSnapshot: lifecycle.syncRepoSnapshot,
    closeRepo: lifecycle.closeRepo,
    dispose: lifecycle.dispose,
    reset: lifecycle.reset,
  };
}

export type DraftStore = ReturnType<typeof createDraftStore>;
