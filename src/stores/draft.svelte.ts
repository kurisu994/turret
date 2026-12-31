// 提交草稿、Amend 基准、AI 流式预览与 AiControls 控制器公开入口（100% 保持既有具名与类型导出）

import { createDraftStore, type DraftStore } from './draft/store.svelte';

export {
  SUBJECT_SOFT_LIMIT,
  BODY_LINE_SOFT_LIMIT,
  NO_VERIFY_SCOPE_NOTE,
  REPO_COMMIT_HOOK_OUTPUT_EVENT,
  MAX_AI_REQUEST_TERMINALS,
  MAX_SEEN_REQUEST_IDS,
  DEFAULT_TERMINAL_FRAME_GRACE_MS,
  DEFAULT_DRAFT_WINDOW_ID,
  AI_GENERATE_ACTION_ID,
} from './draft/types';

export type {
  AppError,
  CommitHookOutputEvent,
  AiConfirmedConfigBinding,
  AiStreamPhase,
  AiStreamTerminalKind,
  AiStreamApplyMode,
  AiControlsUiState,
  AiShortcutPlatform,
  DraftUpdatePatch,
  DraftCommitParams,
  PendingLatestVersions,
  CommitExecutor,
  SnapshotRefreshOutcome,
  SnapshotRefresher,
  SnapshotApplier,
  DraftCommitStartContext,
  DraftCommitSettledContext,
  CommitOperationCanceller,
  DraftCommitOptions,
  DraftCommitResult,
  ParsedFenceLine,
  ParsedCommitPreview,
  AmendBaselineLoader,
  PreAmendDraftBackup,
  AmendBaselineState,
  SetAmendOptions,
  AmendToggleResult,
  CreateDraftStoreOptions,
  AmendDraftModifiedFields,
  AmendSnapshotCheckTarget,
  ConfirmAmendTargetOptions,
  SyncRepoRefsOptions,
  AmendPushedRiskEvaluation,
} from './draft/types';

export type {
  DomFocusElementLike,
  AiKeyboardEventLike,
  AiDraftSnapshot,
  AiManuallyEditedFields,
  AiConfigurationReadiness,
  ResolvedDomFocusContext,
  AiStreamCancelReason,
  AiStreamIdentity,
  AiActiveStreamMetadata,
  AiStreamTerminalRecord,
  AiCancelAttemptStatus,
  AiRequestDispatchState,
  AiCancelLifecyclePhase,
  AiCancelLifecycleEvent,
  AiStopGenerationResult,
  AiCancelStatusRecord,
  AiCancelRetryResult,
  AiCancelErrorContext,
  AiCancelErrorCallback,
  AiStreamFrameContext,
  AiStreamCancelCallback,
  AiGenerationTransport,
  StartAiGenerationParams,
  StartAiGenerationOptions,
  StopAiGenerationOptions,
  AiGenerationSkipReason,
  AiGenerationOutcome,
  AiGenerationHandle,
} from './draft/ai-types';

export {
  countCodePoints,
  computeBodyMaxLineLength,
  parseFenceLine,
  stripOuterMarkdownFence,
  parseCommitMessagePreview,
  parseCommitMessage,
  extractErrorStderr,
  extractHookLogLines,
  getCommitErrorGuidance,
} from './draft/commit-message';

export {
  isIpcStreamFrame,
  invokeRepoCommit,
  invokeRepoGetSnapshot,
  invokeRepoGetAmendBaseline,
  invokeAiGenerateCommitMessage,
  invokeAiCancelGeneration,
  invokeCancelOperation,
  syncDispatchedAiConfigVersionFloor,
  invokeSyncAiRuntimeConfig,
  invokeClearAiRuntimeConfig,
  invokeCancelRepoAiGenerations,
  defaultAiGenerationTransport,
} from './draft/ipc-adapter';
export type { AiRuntimeConfigSyncPayload } from './draft/ipc-adapter';

export {
  formatUpstreamRefLabel,
  buildAmendPushedWarningMessage,
  evaluateAmendPushedRiskFromRefs,
  deriveAmendBaselineState,
  getAmendUnavailableReason,
} from './draft/amend-baseline';

export { sanitizeAiErrorMessage, sanitizeAiError } from './draft/ai-redaction';
export { getAiErrorGuidance, evaluateAiConfigurationReadiness } from './draft/ai-readiness';
export { resolveDomFocusContext } from './draft/dom-focus';

export {
  detectAiShortcutPlatform,
  getAiGenerateShortcutLabel,
  formatAiKeyboardEventShortcut,
  matchesAiGenerateShortcut,
} from './draft/ai-shortcuts';

export { createDraftStore, type DraftStore } from './draft/store.svelte';

/** 全局默认提交草稿与流式预览 Store 单例 */
export const draftStore: DraftStore = createDraftStore();

export {
  createAiControlsController,
  type AiControlsController,
  type AiControlsControllerSource,
  type AiControlsShortcutResult,
} from './draft/ai-controls-controller';
