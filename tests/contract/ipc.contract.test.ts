import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import {
  DEFAULT_DIFF_THRESHOLDS,
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  MIN_MIDDLE_WIDTH,
  MIN_RIGHT_PANEL_WIDTH,
  MIN_SIDEBAR_WIDTH,
  MIN_WINDOW_WIDTH,
  SPLITTER_TOTAL_WIDTH,
  appBootstrap,
  buildAiConfigClearActionId,
  classifyAiEndpointBindingError,
  extractActiveAiConfigVersion,
  extractAiConfigConflictKind,
  invokeAiSecretStatus,
  invokeCommand,
  isCommandError,
  parseAiConfigMutationResponse,
  parseAiSecretStatusResponse,
  parseAppBootstrapResponse,
  parseOpenInEditorResult,
  repoOpenInEditor,
  resolveLayoutColumnWidths,
  setIpcTransportAdapter,
  validateOpenInEditorRequest,
  type ActionDispatchReturnValue,
  type AiCommitMode,
  type AiConfigAuthorityState,
  type AiGenerateCommitRequest,
  type AiSecretStatusProbeResult,
  type AllowedActions,
  type AppBootstrapResponse,
  type CommandError,
  type CommitRequest,
  type DiffBasis,
  type DiffChunkSlice,
  type DiffKind,
  type DiffLine,
  type DiffLineKind,
  type DiffRequest,
  type DiffResponse,
  type DiffThresholds,
  type DiffTruncatedReason,
  type FileChangeStatus,
  type FileStatusEntry,
  type HeadKind,
  type ImageDiffMetadata,
  type ImageSideMetadata,
  type IpcCommandResult,
  type IpcEventEnvelope,
  type IpcJsonValue,
  type IpcStreamFrame,
  type LayoutSnapshot,
  type PingRequest,
  type PingResponse,
  type PlatformTarget,
  type RepoOperationKind,
  type RepoSnapshot,
  type StagePathsRequest,
  type UnstagePathsRequest,
  type WindowKind,
} from '$lib/ipc';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const FIXTURES_DIR = path.resolve(__dirname, '../fixtures/contracts');

const PLATFORM_TARGETS: readonly PlatformTarget[] = ['windows', 'macos', 'linux'];
const WINDOW_KINDS: readonly WindowKind[] = ['main', 'bookmarks'];
const HEAD_KINDS: readonly HeadKind[] = ['Normal', 'Unborn', 'Detached'];
const REPO_OPERATION_KINDS: readonly RepoOperationKind[] = [
  'None',
  'Merging',
  'Rebasing',
  'CherryPicking',
  'Reverting',
];
const FILE_CHANGE_STATUSES: readonly FileChangeStatus[] = [
  'Unmodified',
  'Untracked',
  'Added',
  'Modified',
  'Deleted',
  'Renamed',
  'Copied',
  'TypeChanged',
  'Conflicted',
];
const DIFF_BASES: readonly DiffBasis[] = ['Unstaged', 'Staged', 'Commit'];
const DIFF_KINDS: readonly DiffKind[] = [
  'Text',
  'Image',
  'ModeOnly',
  'RenameOnly',
  'Binary',
];
const DIFF_TRUNCATED_REASONS: readonly DiffTruncatedReason[] = [
  'MaxLines',
  'MaxBytes',
  'MaxLineChars',
];
const DIFF_LINE_KINDS: readonly DiffLineKind[] = [
  'Context',
  'Addition',
  'Deletion',
  'NoNewline',
];
const AI_COMMIT_MODES: readonly AiCommitMode[] = ['normal', 'amend'];

// 全量 66 个注册 IPC 命令的精确 wire 参数键映射（M1.0 13 个 + M1.1 23 个 + M1.2 Wave 2A 4 个 + Wave 3A 11 个 + Wave 4A 12 个 + M2 Wave 1A 3 个）
const EXPECTED_COMMAND_ARG_KEYS: Readonly<Record<string, readonly string[]>> = {
  ping: ['request'],
  app_bootstrap: [],
  repo_open: ['path'],
  repo_get_snapshot: ['repoId'],
  repo_stage_paths: ['request'],
  repo_unstage_paths: ['request'],
  repo_commit: ['request'],
  repo_get_diff: ['request'],
  ai_generate_commit_message: ['request', 'onEvent'],
  ai_cancel_generation: ['requestId'],
  layout_save: ['layout'],
  layout_load: ['repoId', 'windowKind'],
  action_dispatch: ['actionId', 'repoId'],
  repo_close: ['repoId'],
  bookmarks_list: [],
  bookmarks_mutate: ['request'],
  window_focus_or_open_repo: ['request'],
  repo_list_refs: ['request'],
  repo_list_history: ['request'],
  repo_get_commit_detail: ['request'],
  repo_get_amend_baseline: ['request'],
  repo_init: ['request'],
  repo_clone: ['request', 'onEvent'],
  repo_clone_cancel: ['request'],
  repo_fetch: ['request', 'onEvent'],
  repo_pull: ['request', 'onEvent'],
  repo_push: ['request', 'onEvent'],
  repo_branch_create: ['request'],
  repo_branch_rename: ['request'],
  repo_branch_delete: ['request'],
  repo_checkout_ref: ['request'],
  repo_merge_branch: ['request'],
  repo_rebase_branch: ['request'],
  repo_get_identity: ['request'],
  repo_set_identity: ['request'],
  repo_open_in_editor: ['request'],
  repo_apply_hunk: ['request'],
  repo_prepare_discard_files: ['request'],
  repo_discard_files: ['request'],
  repo_append_gitignore: ['request'],
  repo_list_stashes: ['request'],
  repo_get_stash_detail: ['request'],
  repo_stash_save: ['request'],
  repo_stash_apply: ['request'],
  repo_stash_pop: ['request'],
  repo_stash_drop: ['request'],
  repo_revert_commit: ['request'],
  repo_revert_continue: ['request'],
  repo_revert_abort: ['request'],
  repo_reset_commit: ['request'],
  repo_force_push_with_lease: ['request', 'onEvent'],
  repo_list_remotes: ['request'],
  repo_remote_add: ['request'],
  repo_remote_set_url: ['request'],
  repo_remote_rename: ['request'],
  repo_remote_delete: ['request'],
  repo_remote_prune: ['request', 'onEvent'],
  repo_list_tags: ['request'],
  repo_tag_create: ['request'],
  repo_tag_delete_local: ['request'],
  repo_tag_push: ['request', 'onEvent'],
  repo_prepare_tag_delete_remote: ['request'],
  repo_tag_delete_remote: ['request', 'onEvent'],
  repo_get_undo_state: ['request'],
  repo_preview_undo: ['request'],
  repo_execute_undo: ['request'],
};

// 全量 66 个注册 IPC 命令的计划实现波次映射
const EXPECTED_COMMAND_WAVES: Readonly<Record<string, string>> = {
  ping: '10P',
  app_bootstrap: '10P',
  repo_open: '10B.1',
  repo_get_snapshot: '10B.1',
  repo_stage_paths: '10C.1',
  repo_unstage_paths: '10C.1',
  repo_commit: '10D.2',
  repo_get_diff: '10E.1',
  ai_generate_commit_message: '10E.2',
  ai_cancel_generation: '10E.2',
  layout_save: '10F.1',
  layout_load: '10F.1',
  action_dispatch: '10F.1',
  repo_close: '11A.1',
  bookmarks_list: '11A.1',
  bookmarks_mutate: '11A.1',
  window_focus_or_open_repo: '11A.1',
  repo_list_refs: '11A.2',
  repo_list_history: '11A.2',
  repo_get_commit_detail: '11A.2',
  repo_get_amend_baseline: '11A.2',
  repo_init: '11A.3',
  repo_clone: '11A.3',
  repo_clone_cancel: '11A.3',
  repo_fetch: '11B.4',
  repo_pull: '11B.4',
  repo_push: '11B.4',
  repo_branch_create: '11C.1',
  repo_branch_rename: '11C.1',
  repo_branch_delete: '11C.1',
  repo_checkout_ref: '11C.1',
  repo_merge_branch: '11C.1',
  repo_rebase_branch: '11C.1',
  repo_get_identity: '11D.3',
  repo_set_identity: '11D.3',
  repo_open_in_editor: '11B.2',
  repo_apply_hunk: '12B.2',
  repo_prepare_discard_files: '12A.2',
  repo_discard_files: '12A.2',
  repo_append_gitignore: '12A.2',
  repo_list_stashes: '12A.1',
  repo_get_stash_detail: '12A.1',
  repo_stash_save: '12B.2',
  repo_stash_apply: '12B.2',
  repo_stash_pop: '12B.2',
  repo_stash_drop: '12B.2',
  repo_revert_commit: '12C.1',
  repo_revert_continue: '12C.1',
  repo_revert_abort: '12C.1',
  repo_reset_commit: '12C.1',
  repo_force_push_with_lease: '12C.1',
  repo_list_remotes: '12D.2',
  repo_remote_add: '12D.1',
  repo_remote_set_url: '12D.1',
  repo_remote_rename: '12D.1',
  repo_remote_delete: '12D.1',
  repo_remote_prune: '12D.1',
  repo_list_tags: '12D.2',
  repo_tag_create: '12E.1',
  repo_tag_delete_local: '12E.1',
  repo_tag_push: '12E.1',
  repo_prepare_tag_delete_remote: '12E.1',
  repo_tag_delete_remote: '12E.1',
  repo_get_undo_state: '20A.2',
  repo_preview_undo: '20A.2',
  repo_execute_undo: '20B.1',
};

function loadJsonUnknown(fileName: string): unknown {
  const fullPath = path.join(FIXTURES_DIR, fileName);
  return JSON.parse(fs.readFileSync(fullPath, 'utf8'));
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function expectRecord(value: unknown, label: string): Record<string, unknown> {
  expect(isRecord(value), `${label} must be an object`).toBe(true);
  if (!isRecord(value)) {
    throw new Error(`${label} must be an object`);
  }
  return value;
}

function expectArray(value: unknown, label: string): unknown[] {
  expect(Array.isArray(value), `${label} must be an array`).toBe(true);
  if (!Array.isArray(value)) {
    throw new Error(`${label} must be an array`);
  }
  return value;
}

function expectString(value: unknown, label: string): string {
  expect(typeof value, `${label} must be a string`).toBe('string');
  if (typeof value !== 'string') {
    throw new Error(`${label} must be a string`);
  }
  return value;
}

function expectNonEmptyString(value: unknown, label: string): string {
  const str = expectString(value, label);
  expect(str.length, `${label} must be non-empty`).toBeGreaterThan(0);
  return str;
}

function expectNullableString(value: unknown, label: string): string | null {
  if (value === null) {
    return null;
  }
  return expectString(value, label);
}

function expectOptionalNullableString(
  value: unknown,
  label: string,
): string | null | undefined {
  if (value === undefined) {
    return undefined;
  }
  return expectNullableString(value, label);
}

function expectBoolean(value: unknown, label: string): boolean {
  expect(typeof value, `${label} must be a boolean`).toBe('boolean');
  if (typeof value !== 'boolean') {
    throw new Error(`${label} must be a boolean`);
  }
  return value;
}

function expectSafeInt(value: unknown, label: string, min = 0): number {
  expect(typeof value, `${label} must be a number`).toBe('number');
  if (typeof value !== 'number') {
    throw new Error(`${label} must be a number`);
  }
  expect(Number.isSafeInteger(value), `${label} must be a safe integer`).toBe(true);
  expect(value, `${label} must be >= ${min}`).toBeGreaterThanOrEqual(min);
  return value;
}

function expectNullableSafeInt(
  value: unknown,
  label: string,
  min = 0,
): number | null {
  if (value === null) {
    return null;
  }
  return expectSafeInt(value, label, min);
}

function expectOptionalNullableSafeInt(
  value: unknown,
  label: string,
  min = 0,
): number | null | undefined {
  if (value === undefined) {
    return undefined;
  }
  return expectNullableSafeInt(value, label, min);
}

function expectFiniteNumber(value: unknown, label: string): number {
  expect(typeof value, `${label} must be a number`).toBe('number');
  if (typeof value !== 'number') {
    throw new Error(`${label} must be a number`);
  }
  expect(Number.isFinite(value), `${label} must be finite`).toBe(true);
  return value;
}

function expectStringArray(value: unknown, label: string): string[] {
  const arr = expectArray(value, label);
  return arr.map((item, idx) => expectString(item, `${label}[${idx}]`));
}

function expectEnum<T extends string>(
  value: unknown,
  allowed: readonly T[],
  label: string,
): T {
  const str = expectString(value, label);
  const matched = allowed.find((candidate) => candidate === str);
  expect(
    matched !== undefined,
    `${label}="${str}" must be one of [${allowed.join(', ')}]`,
  ).toBe(true);
  if (matched === undefined) {
    throw new Error(`${label} invalid enum value "${str}"`);
  }
  return matched;
}

function validateLayoutSnapshot(raw: unknown, label: string): LayoutSnapshot {
  const obj = expectRecord(raw, label);
  const sidebarRatio = expectFiniteNumber(obj.sidebarRatio, `${label}.sidebarRatio`);
  const middleRatio = expectFiniteNumber(obj.middleRatio, `${label}.middleRatio`);
  const rightRatio = expectFiniteNumber(obj.rightRatio, `${label}.rightRatio`);
  expect(sidebarRatio).toBeGreaterThan(0);
  expect(middleRatio).toBeGreaterThan(0);
  expect(rightRatio).toBeGreaterThan(0);
  expect(Math.abs(sidebarRatio + middleRatio + rightRatio - 1.0)).toBeLessThanOrEqual(
    1e-6,
  );

  const composerRatio = expectFiniteNumber(
    obj.workingCopyComposerRatio,
    `${label}.workingCopyComposerRatio`,
  );
  expect(composerRatio).toBeGreaterThan(0);
  expect(composerRatio).toBeLessThan(1);

  return {
    version: expectSafeInt(obj.version, `${label}.version`, 1),
    repoId: expectNullableString(obj.repoId, `${label}.repoId`),
    windowKind: expectEnum(obj.windowKind, WINDOW_KINDS, `${label}.windowKind`),
    displayId: expectNullableString(obj.displayId, `${label}.displayId`),
    x: expectSafeInt(obj.x, `${label}.x`, Number.MIN_SAFE_INTEGER),
    y: expectSafeInt(obj.y, `${label}.y`, Number.MIN_SAFE_INTEGER),
    width: expectSafeInt(obj.width, `${label}.width`, 1),
    height: expectSafeInt(obj.height, `${label}.height`, 1),
    sidebarWidth: expectSafeInt(obj.sidebarWidth, `${label}.sidebarWidth`, 0),
    rightPanelWidth: expectSafeInt(
      obj.rightPanelWidth,
      `${label}.rightPanelWidth`,
      0,
    ),
    sidebarRatio,
    middleRatio,
    rightRatio,
    workingCopyComposerRatio: composerRatio,
  };
}

function validateDiffThresholds(raw: unknown, label: string): DiffThresholds {
  const obj = expectRecord(raw, label);
  return {
    maxDiffLines: expectSafeInt(obj.maxDiffLines, `${label}.maxDiffLines`, 1),
    maxDiffBytes: expectSafeInt(obj.maxDiffBytes, `${label}.maxDiffBytes`, 1),
    maxDiffLineChars: expectSafeInt(
      obj.maxDiffLineChars,
      `${label}.maxDiffLineChars`,
      1,
    ),
    diffChunkMaxLines: expectSafeInt(
      obj.diffChunkMaxLines,
      `${label}.diffChunkMaxLines`,
      1,
    ),
    diffChunkMaxBytes: expectSafeInt(
      obj.diffChunkMaxBytes,
      `${label}.diffChunkMaxBytes`,
      1,
    ),
  };
}

function validateBootstrap(raw: unknown, label: string): AppBootstrapResponse {
  const obj = expectRecord(raw, label);
  const isolatedMode =
    obj.isolatedMode === undefined
      ? undefined
      : expectBoolean(obj.isolatedMode, `${label}.isolatedMode`);
  return {
    appName: expectNonEmptyString(obj.appName, `${label}.appName`),
    appVersion: expectNonEmptyString(obj.appVersion, `${label}.appVersion`),
    platform: expectEnum(obj.platform, PLATFORM_TARGETS, `${label}.platform`),
    arch: expectNonEmptyString(obj.arch, `${label}.arch`),
    appDataDir: expectNonEmptyString(obj.appDataDir, `${label}.appDataDir`),
    defaultLayout: validateLayoutSnapshot(
      obj.defaultLayout,
      `${label}.defaultLayout`,
    ),
    diffThresholds: validateDiffThresholds(
      obj.diffThresholds,
      `${label}.diffThresholds`,
    ),
    gitAvailable: expectBoolean(obj.gitAvailable, `${label}.gitAvailable`),
    gitVersion: expectNullableString(obj.gitVersion, `${label}.gitVersion`),
    ...(isolatedMode !== undefined ? { isolatedMode } : {}),
  };
}

function validateFileStatusEntry(raw: unknown, label: string): FileStatusEntry {
  const obj = expectRecord(raw, label);
  return {
    repoPath: expectNonEmptyString(obj.repoPath, `${label}.repoPath`),
    displayPath: expectNonEmptyString(obj.displayPath, `${label}.displayPath`),
    indexStatus: expectEnum(
      obj.indexStatus,
      FILE_CHANGE_STATUSES,
      `${label}.indexStatus`,
    ),
    worktreeStatus: expectEnum(
      obj.worktreeStatus,
      FILE_CHANGE_STATUSES,
      `${label}.worktreeStatus`,
    ),
    oldPath: expectNullableString(obj.oldPath, `${label}.oldPath`),
    isConflicted: expectBoolean(obj.isConflicted, `${label}.isConflicted`),
  };
}

function validateAllowedActions(raw: unknown, label: string): AllowedActions {
  const obj = expectRecord(raw, label);
  return {
    hasStagedChanges: expectBoolean(
      obj.hasStagedChanges,
      `${label}.hasStagedChanges`,
    ),
    canCommit: expectBoolean(obj.canCommit, `${label}.canCommit`),
    canStage: expectBoolean(obj.canStage, `${label}.canStage`),
    canUnstage: expectBoolean(obj.canUnstage, `${label}.canUnstage`),
    canContinueOperation: expectBoolean(
      obj.canContinueOperation,
      `${label}.canContinueOperation`,
    ),
    canSkipOperation: expectBoolean(
      obj.canSkipOperation,
      `${label}.canSkipOperation`,
    ),
    canAbortOperation: expectBoolean(
      obj.canAbortOperation,
      `${label}.canAbortOperation`,
    ),
    canCreateBranchAtHead: expectBoolean(
      obj.canCreateBranchAtHead,
      `${label}.canCreateBranchAtHead`,
    ),
  };
}

function validateRepoSnapshot(raw: unknown, label: string): RepoSnapshot {
  const obj = expectRecord(raw, label);
  const filesArr = expectArray(obj.files, `${label}.files`);
  return {
    repoId: expectNonEmptyString(obj.repoId, `${label}.repoId`),
    worktreePath: expectNonEmptyString(obj.worktreePath, `${label}.worktreePath`),
    gitDirPath: expectNonEmptyString(obj.gitDirPath, `${label}.gitDirPath`),
    stateVersion: expectSafeInt(obj.stateVersion, `${label}.stateVersion`, 0),
    indexVersion: expectSafeInt(obj.indexVersion, `${label}.indexVersion`, 0),
    headKind: expectEnum(obj.headKind, HEAD_KINDS, `${label}.headKind`),
    headBranch: expectNullableString(obj.headBranch, `${label}.headBranch`),
    headOid: expectNullableString(obj.headOid, `${label}.headOid`),
    operationKind: expectEnum(
      obj.operationKind,
      REPO_OPERATION_KINDS,
      `${label}.operationKind`,
    ),
    operationStep: expectNullableSafeInt(
      obj.operationStep,
      `${label}.operationStep`,
      0,
    ),
    operationTotal: expectNullableSafeInt(
      obj.operationTotal,
      `${label}.operationTotal`,
      0,
    ),
    conflictCount: expectSafeInt(obj.conflictCount, `${label}.conflictCount`, 0),
    conflictedPaths: expectStringArray(
      obj.conflictedPaths,
      `${label}.conflictedPaths`,
    ),
    files: filesArr.map((f, idx) =>
      validateFileStatusEntry(f, `${label}.files[${idx}]`),
    ),
    allowedActions: validateAllowedActions(
      obj.allowedActions,
      `${label}.allowedActions`,
    ),
  };
}

function validateDiffRequest(raw: unknown, label: string): DiffRequest {
  const obj = expectRecord(raw, label);
  return {
    repoId: expectNonEmptyString(obj.repoId, `${label}.repoId`),
    repoPath: expectNonEmptyString(obj.repoPath, `${label}.repoPath`),
    basis: expectEnum(obj.basis, DIFF_BASES, `${label}.basis`),
    ignoreWhitespace: expectBoolean(
      obj.ignoreWhitespace,
      `${label}.ignoreWhitespace`,
    ),
    stateVersion: expectSafeInt(obj.stateVersion, `${label}.stateVersion`, 0),
    indexVersion: expectSafeInt(obj.indexVersion, `${label}.indexVersion`, 0),
    requestId: expectOptionalNullableString(obj.requestId, `${label}.requestId`),
    hunkIndex: expectOptionalNullableSafeInt(obj.hunkIndex, `${label}.hunkIndex`, 0),
    chunkIndex: expectOptionalNullableSafeInt(
      obj.chunkIndex,
      `${label}.chunkIndex`,
      0,
    ),
  };
}

function validateDiffLine(raw: unknown, label: string): DiffLine {
  const obj = expectRecord(raw, label);
  return {
    kind: expectEnum(obj.kind, DIFF_LINE_KINDS, `${label}.kind`),
    hunkId: expectNonEmptyString(obj.hunkId, `${label}.hunkId`),
    oldLineNumber: expectNullableSafeInt(
      obj.oldLineNumber,
      `${label}.oldLineNumber`,
      1,
    ),
    newLineNumber: expectNullableSafeInt(
      obj.newLineNumber,
      `${label}.newLineNumber`,
      1,
    ),
    content: expectString(obj.content, `${label}.content`),
  };
}

function validateDiffChunkSlice(raw: unknown, label: string): DiffChunkSlice {
  const obj = expectRecord(raw, label);
  return {
    hunkId: expectNonEmptyString(obj.hunkId, `${label}.hunkId`),
    hunkIndex: expectSafeInt(obj.hunkIndex, `${label}.hunkIndex`, 0),
    chunkIndex: expectSafeInt(obj.chunkIndex, `${label}.chunkIndex`, 0),
    totalChunks: expectSafeInt(obj.totalChunks, `${label}.totalChunks`, 1),
    offsetLines: expectSafeInt(obj.offsetLines, `${label}.offsetLines`, 0),
    offsetBytes: expectSafeInt(obj.offsetBytes, `${label}.offsetBytes`, 0),
    lineCount: expectSafeInt(obj.lineCount, `${label}.lineCount`, 0),
    byteSize: expectSafeInt(obj.byteSize, `${label}.byteSize`, 0),
  };
}

function validateImageSideMetadata(
  raw: unknown,
  label: string,
): ImageSideMetadata | null {
  if (raw === null) {
    return null;
  }
  const obj = expectRecord(raw, label);
  return {
    fingerprint: expectNonEmptyString(obj.fingerprint, `${label}.fingerprint`),
    previewHandle: expectNullableString(
      obj.previewHandle,
      `${label}.previewHandle`,
    ),
    width: expectSafeInt(obj.width, `${label}.width`, 0),
    height: expectSafeInt(obj.height, `${label}.height`, 0),
    byteSize: expectSafeInt(obj.byteSize, `${label}.byteSize`, 0),
    format: expectNonEmptyString(obj.format, `${label}.format`),
  };
}

function validateImageDiffMetadata(
  raw: unknown,
  label: string,
): ImageDiffMetadata | null {
  if (raw === null) {
    return null;
  }
  const obj = expectRecord(raw, label);
  return {
    oldSide: validateImageSideMetadata(obj.oldSide, `${label}.oldSide`),
    newSide: validateImageSideMetadata(obj.newSide, `${label}.newSide`),
  };
}

function validateDiffResponse(raw: unknown, label: string): DiffResponse {
  const obj = expectRecord(raw, label);
  const reasonsRaw = expectArray(
    obj.truncatedReasons,
    `${label}.truncatedReasons`,
  );
  const linesRaw = expectArray(obj.lines, `${label}.lines`);
  const chunksRaw = expectArray(obj.chunks, `${label}.chunks`);

  return {
    repoId: expectNonEmptyString(obj.repoId, `${label}.repoId`),
    repoPath: expectNonEmptyString(obj.repoPath, `${label}.repoPath`),
    displayPath: expectNonEmptyString(obj.displayPath, `${label}.displayPath`),
    basis: expectEnum(obj.basis, DIFF_BASES, `${label}.basis`),
    kind: expectEnum(obj.kind, DIFF_KINDS, `${label}.kind`),
    stateVersion: expectSafeInt(obj.stateVersion, `${label}.stateVersion`, 0),
    indexVersion: expectSafeInt(obj.indexVersion, `${label}.indexVersion`, 0),
    requestId: expectOptionalNullableString(obj.requestId, `${label}.requestId`),
    ignoreWhitespace: expectBoolean(
      obj.ignoreWhitespace,
      `${label}.ignoreWhitespace`,
    ),
    sourceFingerprint: expectNonEmptyString(
      obj.sourceFingerprint,
      `${label}.sourceFingerprint`,
    ),
    totalLines: expectSafeInt(obj.totalLines, `${label}.totalLines`, 0),
    totalBytes: expectSafeInt(obj.totalBytes, `${label}.totalBytes`, 0),
    maxLineChars: expectSafeInt(obj.maxLineChars, `${label}.maxLineChars`, 0),
    summaryOnly: expectBoolean(obj.summaryOnly, `${label}.summaryOnly`),
    truncatedReasons: reasonsRaw.map((r, idx) =>
      expectEnum(
        r,
        DIFF_TRUNCATED_REASONS,
        `${label}.truncatedReasons[${idx}]`,
      ),
    ),
    oldMode: expectNullableString(obj.oldMode, `${label}.oldMode`),
    newMode: expectNullableString(obj.newMode, `${label}.newMode`),
    oldPath: expectNullableString(obj.oldPath, `${label}.oldPath`),
    newPath: expectNullableString(obj.newPath, `${label}.newPath`),
    hunkCount: expectSafeInt(obj.hunkCount, `${label}.hunkCount`, 0),
    chunkIndex: expectSafeInt(obj.chunkIndex, `${label}.chunkIndex`, 0),
    totalChunks: expectSafeInt(obj.totalChunks, `${label}.totalChunks`, 1),
    offsetLines: expectSafeInt(obj.offsetLines, `${label}.offsetLines`, 0),
    offsetBytes: expectSafeInt(obj.offsetBytes, `${label}.offsetBytes`, 0),
    lines: linesRaw.map((line, idx) =>
      validateDiffLine(line, `${label}.lines[${idx}]`),
    ),
    chunks: chunksRaw.map((chunk, idx) =>
      validateDiffChunkSlice(chunk, `${label}.chunks[${idx}]`),
    ),
    contentText: expectNullableString(obj.contentText, `${label}.contentText`),
    imageDiff: validateImageDiffMetadata(obj.imageDiff, `${label}.imageDiff`),
  };
}

function validateStagePathsRequest(
  raw: unknown,
  label: string,
): StagePathsRequest {
  const obj = expectRecord(raw, label);
  return {
    repoId: expectNonEmptyString(obj.repoId, `${label}.repoId`),
    paths: expectStringArray(obj.paths, `${label}.paths`),
    operationId: expectNonEmptyString(obj.operationId, `${label}.operationId`),
    expectedStateVersion: expectSafeInt(
      obj.expectedStateVersion,
      `${label}.expectedStateVersion`,
      0,
    ),
    expectedIndexVersion: expectSafeInt(
      obj.expectedIndexVersion,
      `${label}.expectedIndexVersion`,
      0,
    ),
  };
}

function validateUnstagePathsRequest(
  raw: unknown,
  label: string,
): UnstagePathsRequest {
  return validateStagePathsRequest(raw, label);
}

function validateCommitRequest(raw: unknown, label: string): CommitRequest {
  const obj = expectRecord(raw, label);
  return {
    repoId: expectNonEmptyString(obj.repoId, `${label}.repoId`),
    subject: expectNonEmptyString(obj.subject, `${label}.subject`),
    body: expectString(obj.body, `${label}.body`),
    amend: expectBoolean(obj.amend, `${label}.amend`),
    noVerify: expectBoolean(obj.noVerify, `${label}.noVerify`),
    operationId: expectNonEmptyString(obj.operationId, `${label}.operationId`),
    expectedStateVersion: expectSafeInt(
      obj.expectedStateVersion,
      `${label}.expectedStateVersion`,
      0,
    ),
    expectedIndexVersion: expectSafeInt(
      obj.expectedIndexVersion,
      `${label}.expectedIndexVersion`,
      0,
    ),
  };
}

function validateCommandError(raw: unknown, label: string): CommandError {
  expect(isCommandError(raw), `${label} must satisfy isCommandError`).toBe(true);
  if (!isCommandError(raw)) {
    throw new Error(`${label} is not a valid CommandError`);
  }
  if (raw.latestStateVersion !== undefined) {
    expectSafeInt(
      raw.latestStateVersion,
      `${label}.latestStateVersion`,
      0,
    );
  }
  if (raw.latestIndexVersion !== undefined) {
    expectSafeInt(
      raw.latestIndexVersion,
      `${label}.latestIndexVersion`,
      0,
    );
  }
  return raw;
}

function validateStreamFrame(raw: unknown, label: string): IpcStreamFrame {
  const obj = expectRecord(raw, label);
  const kind = expectString(obj.kind, `${label}.kind`);
  const operationId = expectNonEmptyString(
    obj.operationId,
    `${label}.operationId`,
  );
  const seq = expectSafeInt(obj.seq, `${label}.seq`, 1);

  if (kind === 'progress') {
    return {
      kind: 'progress',
      operationId,
      requestId: expectOptionalNullableString(obj.requestId, `${label}.requestId`),
      seq,
      phase: expectNonEmptyString(obj.phase, `${label}.phase`),
      percent: expectNullableSafeInt(obj.percent, `${label}.percent`, 0),
      message: expectNullableString(obj.message, `${label}.message`),
    };
  }

  const requestId = expectNonEmptyString(obj.requestId, `${label}.requestId`);

  if (kind === 'delta') {
    return {
      kind: 'delta',
      requestId,
      operationId,
      seq,
      chunk: expectString(obj.chunk, `${label}.chunk`),
    };
  }

  if (kind === 'completed') {
    return {
      kind: 'completed',
      requestId,
      operationId,
      seq,
      stateVersion: expectSafeInt(obj.stateVersion, `${label}.stateVersion`, 0),
    };
  }

  if (kind === 'failed') {
    return {
      kind: 'failed',
      requestId,
      operationId,
      seq,
      error: validateCommandError(obj.error, `${label}.error`),
    };
  }

  if (kind === 'cancelled') {
    return {
      kind: 'cancelled',
      requestId,
      operationId,
      seq,
    };
  }

  throw new Error(`${label}.kind unexpected variant "${kind}"`);
}

function validateEventEnvelope(
  raw: unknown,
  label: string,
): IpcEventEnvelope<Record<string, unknown>> {
  const obj = expectRecord(raw, label);
  return {
    eventName: expectNonEmptyString(obj.eventName, `${label}.eventName`),
    repoId: expectNullableString(obj.repoId, `${label}.repoId`),
    stateVersion: expectNullableSafeInt(
      obj.stateVersion,
      `${label}.stateVersion`,
      0,
    ),
    seq: expectSafeInt(obj.seq, `${label}.seq`, 0),
    payload: expectRecord(obj.payload, `${label}.payload`),
  };
}

function evaluateDiffLimitsTs(lines: number, bytes: number, maxLineChars: number) {
  const reasons: string[] = [];
  if (lines > DEFAULT_DIFF_THRESHOLDS.maxDiffLines) reasons.push('MaxLines');
  if (bytes > DEFAULT_DIFF_THRESHOLDS.maxDiffBytes) reasons.push('MaxBytes');
  if (maxLineChars > DEFAULT_DIFF_THRESHOLDS.maxDiffLineChars) {
    reasons.push('MaxLineChars');
  }
  return { summaryOnly: reasons.length > 0, reasons };
}

function evaluateChunkLimitsTs(lines: number, bytes: number): boolean {
  return (
    lines > DEFAULT_DIFF_THRESHOLDS.diffChunkMaxLines ||
    bytes > DEFAULT_DIFF_THRESHOLDS.diffChunkMaxBytes
  );
}

describe('10P Shared Contract Fixtures Parity (Rust <-> TypeScript)', () => {
  it('matches ipc-commands.json with zero bidirectional diff, exact argKeys and waves for all 66 commands', () => {
    const rawFixture = expectRecord(
      loadJsonUnknown('ipc-commands.json'),
      'ipc-commands.json',
    );
    expect(expectNonEmptyString(rawFixture.version, 'ipc-commands.version')).toBe(
      'v11P-1',
    );
    const commandsRaw = expectArray(
      rawFixture.commands,
      'ipc-commands.commands',
    );
    expect(commandsRaw).toHaveLength(66);

    const parsedCommands = commandsRaw.map((entry, idx) => {
      const obj = expectRecord(entry, `commands[${idx}]`);
      return {
        name: expectNonEmptyString(obj.name, `commands[${idx}].name`),
        implementedInWave: expectNonEmptyString(
          obj.implementedInWave,
          `commands[${idx}].implementedInWave`,
        ),
        argKeys: expectStringArray(obj.argKeys, `commands[${idx}].argKeys`),
      };
    });

    const fixtureNames = new Set(parsedCommands.map((c) => c.name));
    const tsNames = new Set<string>(Object.values(IPC_COMMANDS));
    const expectedNames = new Set<string>(Object.keys(EXPECTED_COMMAND_ARG_KEYS));

    expect(fixtureNames.size).toBe(66);
    expect([...tsNames].filter((n) => !fixtureNames.has(n))).toEqual([]);
    expect([...fixtureNames].filter((n) => !tsNames.has(n))).toEqual([]);
    expect([...expectedNames].filter((n) => !fixtureNames.has(n))).toEqual([]);
    expect([...fixtureNames].filter((n) => !expectedNames.has(n))).toEqual([]);

    for (const cmd of parsedCommands) {
      const expectedKeys = EXPECTED_COMMAND_ARG_KEYS[cmd.name];
      expect(expectedKeys, `missing expected argKeys for ${cmd.name}`).toBeDefined();
      expect(cmd.argKeys, `argKeys mismatch for ${cmd.name}`).toEqual([
        ...expectedKeys,
      ]);

      const expectedWave = EXPECTED_COMMAND_WAVES[cmd.name];
      expect(
        expectedWave,
        `missing expected implementedInWave for ${cmd.name}`,
      ).toBeDefined();
      expect(
        cmd.implementedInWave,
        `implementedInWave mismatch for ${cmd.name}`,
      ).toBe(expectedWave);
    }

    const aiCmd = parsedCommands.find(
      (cmd) => cmd.name === IPC_COMMANDS.AI_GENERATE_COMMIT_MESSAGE,
    );
    expect(aiCmd?.argKeys).toEqual(['request', 'onEvent']);

    for (const streamCommandName of [
      IPC_COMMANDS.REPO_CLONE,
      IPC_COMMANDS.REPO_FETCH,
      IPC_COMMANDS.REPO_PULL,
      IPC_COMMANDS.REPO_PUSH,
      IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE,
      IPC_COMMANDS.REPO_REMOTE_PRUNE,
      IPC_COMMANDS.REPO_TAG_PUSH,
      IPC_COMMANDS.REPO_TAG_DELETE_REMOTE,
    ]) {
      const streamCmd = parsedCommands.find((cmd) => cmd.name === streamCommandName);
      expect(streamCmd?.argKeys, `${streamCommandName} must carry request+onEvent`).toEqual([
        'request',
        'onEvent',
      ]);
    }
  });

  it('matches thresholds.json constants, Unicode scalar semantics, and all boundary samples', () => {
    const rawFixture = expectRecord(
      loadJsonUnknown('thresholds.json'),
      'thresholds.json',
    );
    expectNonEmptyString(rawFixture.version, 'thresholds.version');

    const diffThresholds = validateDiffThresholds(
      rawFixture.diffThresholds,
      'thresholds.diffThresholds',
    );
    expect(DEFAULT_DIFF_THRESHOLDS).toEqual(diffThresholds);

    const semantics = expectRecord(
      rawFixture.charCountSemantics,
      'thresholds.charCountSemantics',
    );
    expectNonEmptyString(semantics.unit, 'charCountSemantics.unit');
    const exampleText = expectString(
      semantics.exampleText,
      'charCountSemantics.exampleText',
    );
    const exampleScalarCount = expectSafeInt(
      semantics.exampleScalarCount,
      'charCountSemantics.exampleScalarCount',
      1,
    );
    const exampleUtf16CodeUnits = expectSafeInt(
      semantics.exampleUtf16CodeUnits,
      'charCountSemantics.exampleUtf16CodeUnits',
      1,
    );
    expect(Array.from(exampleText)).toHaveLength(exampleScalarCount);
    expect(exampleText.length).toBe(exampleUtf16CodeUnits);

    const boundarySamples = expectRecord(
      rawFixture.boundarySamples,
      'thresholds.boundarySamples',
    );
    const diffLimits = expectRecord(
      boundarySamples.diffLimits,
      'boundarySamples.diffLimits',
    );
    for (const key of ['lines', 'bytes', 'lineChars']) {
      const group = expectArray(diffLimits[key], `diffLimits.${key}`);
      expect(group).toHaveLength(3);
      for (const [idx, item] of group.entries()) {
        const sample = expectRecord(item, `diffLimits.${key}[${idx}]`);
        const lines = expectSafeInt(sample.lines, `diffLimits.${key}[${idx}].lines`, 0);
        const bytes = expectSafeInt(sample.bytes, `diffLimits.${key}[${idx}].bytes`, 0);
        const maxLineChars = expectSafeInt(
          sample.maxLineChars,
          `diffLimits.${key}[${idx}].maxLineChars`,
          0,
        );
        const summaryOnly = expectBoolean(
          sample.summaryOnly,
          `diffLimits.${key}[${idx}].summaryOnly`,
        );
        const reasons = expectStringArray(
          sample.reasons,
          `diffLimits.${key}[${idx}].reasons`,
        );

        const evalResult = evaluateDiffLimitsTs(lines, bytes, maxLineChars);
        expect(evalResult.summaryOnly).toBe(summaryOnly);
        expect(evalResult.reasons).toEqual(reasons);
      }
    }

    const chunkLimits = expectRecord(
      boundarySamples.chunkLimits,
      'boundarySamples.chunkLimits',
    );
    for (const key of ['lines', 'bytes']) {
      const group = expectArray(chunkLimits[key], `chunkLimits.${key}`);
      expect(group).toHaveLength(3);
      for (const [idx, item] of group.entries()) {
        const sample = expectRecord(item, `chunkLimits.${key}[${idx}]`);
        const lines = expectSafeInt(sample.lines, `chunkLimits.${key}[${idx}].lines`, 0);
        const bytes = expectSafeInt(sample.bytes, `chunkLimits.${key}[${idx}].bytes`, 0);
        const exceedsChunkLimit = expectBoolean(
          sample.exceedsChunkLimit,
          `chunkLimits.${key}[${idx}].exceedsChunkLimit`,
        );
        expect(evaluateChunkLimitsTs(lines, bytes)).toBe(exceedsChunkLimit);
      }
    }
  });

  it('validates all shared golden DTO payloads from ipc-golden.json with runtime schema & integer bounds', () => {
    const rawGolden = expectRecord(
      loadJsonUnknown('ipc-golden.json'),
      'ipc-golden.json',
    );
    expectNonEmptyString(rawGolden.version, 'ipc-golden.version');

    const defaultLayout = validateLayoutSnapshot(
      rawGolden.defaultLayout,
      'ipc-golden.defaultLayout',
    );
    expect(DEFAULT_MAIN_LAYOUT).toEqual(defaultLayout);

    // 校验三栏比例与 900px/1280px 最小宽度换算不裁切
    const widths1280 = resolveLayoutColumnWidths(defaultLayout, 1280);
    expect(
      widths1280.sidebarWidth +
        widths1280.middleWidth +
        widths1280.rightWidth +
        widths1280.splitterWidth,
    ).toBe(1280);
    expect(widths1280.splitterWidth).toBe(SPLITTER_TOTAL_WIDTH);

    const widths900 = resolveLayoutColumnWidths(defaultLayout, MIN_WINDOW_WIDTH);
    expect(widths900.sidebarWidth).toBeGreaterThanOrEqual(MIN_SIDEBAR_WIDTH);
    expect(widths900.middleWidth).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH);
    expect(widths900.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
    expect(
      widths900.sidebarWidth +
        widths900.middleWidth +
        widths900.rightWidth +
        widths900.splitterWidth,
    ).toBe(MIN_WINDOW_WIDTH);

    const pingReqObj = expectRecord(
      rawGolden.pingRequest,
      'ipc-golden.pingRequest',
    );
    const pingRequest: PingRequest = {
      nonce: expectNonEmptyString(pingReqObj.nonce, 'pingRequest.nonce'),
    };

    const pingResObj = expectRecord(
      rawGolden.pingResponse,
      'ipc-golden.pingResponse',
    );
    const pingResponse: PingResponse = {
      pong: expectNonEmptyString(pingResObj.pong, 'pingResponse.pong'),
      nonce: expectNonEmptyString(pingResObj.nonce, 'pingResponse.nonce'),
      serverTimeMs: expectSafeInt(
        pingResObj.serverTimeMs,
        'pingResponse.serverTimeMs',
        0,
      ),
      platform: expectEnum(
        pingResObj.platform,
        PLATFORM_TARGETS,
        'pingResponse.platform',
      ),
    };
    expect(pingRequest.nonce).toBe(pingResponse.nonce);
    expect(pingResponse.pong).toBe('pong');

    const bootstrap = parseAppBootstrapResponse(rawGolden.bootstrap);
    expect(bootstrap).toEqual(
      validateBootstrap(rawGolden.bootstrap, 'ipc-golden.bootstrap'),
    );
    expect(bootstrap.defaultLayout).toEqual(DEFAULT_MAIN_LAYOUT);
    expect(bootstrap.diffThresholds).toEqual(DEFAULT_DIFF_THRESHOLDS);
    expect(bootstrap.isolatedMode).toBe(false);

    // AppBootstrapResponse.isolatedMode 生产入口正反向契约校验（向后兼容缺省、布尔 true/false、拒绝显式 null 及非布尔类型）
    const bootstrapWithIsolatedTrue = parseAppBootstrapResponse({
      ...expectRecord(rawGolden.bootstrap, 'ipc-golden.bootstrap'),
      isolatedMode: true,
    });
    expect(bootstrapWithIsolatedTrue.isolatedMode).toBe(true);

    const legacyBootstrapRaw: Record<string, unknown> = {
      ...expectRecord(rawGolden.bootstrap, 'ipc-golden.bootstrap'),
    };
    delete legacyBootstrapRaw.isolatedMode;
    const legacyBootstrap = parseAppBootstrapResponse(legacyBootstrapRaw);
    expect(legacyBootstrap.isolatedMode).toBeUndefined();
    expect(Object.prototype.hasOwnProperty.call(legacyBootstrap, 'isolatedMode')).toBe(
      false,
    );

    for (const badIsolatedValue of [null, 'true', 1, {}, []]) {
      expect(
        () =>
          parseAppBootstrapResponse({
            ...legacyBootstrapRaw,
            isolatedMode: badIsolatedValue,
          }),
        `生产解析入口必须拒绝非法 isolatedMode 值：${JSON.stringify(badIsolatedValue)}`,
      ).toThrow();
    }

    const repoSnapshot = validateRepoSnapshot(
      rawGolden.repoSnapshot,
      'ipc-golden.repoSnapshot',
    );
    expect(repoSnapshot.files.length).toBeGreaterThan(0);
    expect(repoSnapshot.allowedActions.hasStagedChanges).toBe(true);
    expect(repoSnapshot.allowedActions.canCommit).toBe(false);

    validateDiffRequest(rawGolden.diffRequest, 'ipc-golden.diffRequest');

    // 摘要模式 diffResponse：summaryOnly=true 时 lines 必须为空，totalChunks 必须为 7
    const summaryDiff = validateDiffResponse(
      rawGolden.diffResponse,
      'ipc-golden.diffResponse',
    );
    expect(summaryDiff.summaryOnly).toBe(true);
    expect(summaryDiff.lines).toEqual([]);
    expect(summaryDiff.totalLines).toBe(3001);
    expect(summaryDiff.totalBytes).toBe(524289);
    expect(summaryDiff.maxLineChars).toBe(2001);
    expect(summaryDiff.totalChunks).toBe(7);
    expect(summaryDiff.truncatedReasons).toEqual([
      'MaxLines',
      'MaxBytes',
      'MaxLineChars',
    ]);
    expect(summaryDiff.chunks).toHaveLength(1);
    expect(summaryDiff.chunks[0].hunkId).toBe('hunk-0');
    expect(summaryDiff.chunks[0].chunkIndex).toBe(0);
    expect(summaryDiff.chunks[0].totalChunks).toBe(7);

    // 独立非摘要正文样本 textDiffResponse：summaryOnly=false，含 3 行正文，totalChunks=1
    const textDiff = validateDiffResponse(
      rawGolden.textDiffResponse,
      'ipc-golden.textDiffResponse',
    );
    expect(textDiff.summaryOnly).toBe(false);
    expect(textDiff.truncatedReasons).toEqual([]);
    expect(textDiff.totalLines).toBe(3);
    expect(textDiff.totalBytes).toBe(72);
    expect(textDiff.maxLineChars).toBe(24);
    expect(textDiff.totalChunks).toBe(1);
    expect(textDiff.lines).toHaveLength(3);
    expect(textDiff.lines.map((l) => l.kind)).toEqual([
      'Context',
      'Deletion',
      'Addition',
    ]);
    for (const line of textDiff.lines) {
      expect(line.hunkId).toBe('hunk-0');
    }
    expect(textDiff.chunks).toEqual([]);

    const imageDiff = validateDiffResponse(
      rawGolden.imageDiffResponse,
      'ipc-golden.imageDiffResponse',
    );
    expect(imageDiff.kind).toBe('Image');
    expect(imageDiff.summaryOnly).toBe(false);
    expect(imageDiff.imageDiff?.oldSide?.width).toBe(128);
    expect(imageDiff.imageDiff?.newSide?.width).toBe(256);

    const writeReqObj = expectRecord(
      rawGolden.writeRequests,
      'ipc-golden.writeRequests',
    );
    validateStagePathsRequest(
      writeReqObj.stagePaths,
      'ipc-golden.writeRequests.stagePaths',
    );
    validateUnstagePathsRequest(
      writeReqObj.unstagePaths,
      'ipc-golden.writeRequests.unstagePaths',
    );
    validateCommitRequest(
      writeReqObj.commit,
      'ipc-golden.writeRequests.commit',
    );

    const aiReqObj = expectRecord(
      rawGolden.aiGenerateCommitRequest,
      'ipc-golden.aiGenerateCommitRequest',
    );
    const aiCommitMode = expectEnum(
      aiReqObj.commitMode,
      AI_COMMIT_MODES,
      'aiGenerateCommitRequest.commitMode',
    );
    expect(aiCommitMode).toBe('normal');
    expectNonEmptyString(
      aiReqObj.repoId,
      'aiGenerateCommitRequest.repoId',
    );
    expectNonEmptyString(
      aiReqObj.requestId,
      'aiGenerateCommitRequest.requestId',
    );
    expectNonEmptyString(
      aiReqObj.operationId,
      'aiGenerateCommitRequest.operationId',
    );
    expectSafeInt(
      aiReqObj.indexVersion,
      'aiGenerateCommitRequest.indexVersion',
      0,
    );
    expectNullableString(
      aiReqObj.baseOid,
      'aiGenerateCommitRequest.baseOid',
    );
    expectSafeInt(
      aiReqObj.draftRevision,
      'aiGenerateCommitRequest.draftRevision',
      0,
    );

    const appErrorsRaw = expectArray(
      rawGolden.appErrors,
      'ipc-golden.appErrors',
    );
    expect(appErrorsRaw).toHaveLength(12);
    for (const [idx, errRaw] of appErrorsRaw.entries()) {
      validateCommandError(errRaw, `ipc-golden.appErrors[${idx}]`);
    }

    const framesRaw = expectArray(
      rawGolden.streamFrames,
      'ipc-golden.streamFrames',
    );
    expect(framesRaw).toHaveLength(5);
    for (const [idx, frameRaw] of framesRaw.entries()) {
      const frame = validateStreamFrame(
        frameRaw,
        `ipc-golden.streamFrames[${idx}]`,
      );
      expect(typeof frame.operationId).toBe('string');
      if (frame.kind !== 'progress') {
        expect(typeof frame.requestId).toBe('string');
      }
    }

    validateEventEnvelope(
      rawGolden.eventEnvelope,
      'ipc-golden.eventEnvelope',
    );
  });
});

describe('R2-NEW-P2-02 / P0-07 / P0-10 IPC Contract Extensions', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
  });

  it('aligns action_dispatch return type with backend Option<serde_json::Value> across null, object, array, and primitive payloads', async () => {
    type ActionDispatchTypeParity =
      IpcCommandResult['action_dispatch'] extends ActionDispatchReturnValue
        ? ActionDispatchReturnValue extends IpcCommandResult['action_dispatch']
          ? true
          : never
        : never;
    const typeParity: ActionDispatchTypeParity = true;
    expect(typeParity).toBe(true);

    const cannedPayloads: readonly ActionDispatchReturnValue[] = [
      null,
      {
        configured: true,
        confirmedConfigVersion: 3,
        boundEndpointFingerprint: 'https://api.openai.com/v1/chat/completions',
        hasBoundEndpoint: true,
        details: {
          account: 'default',
          confirmedConfigVersion: 3,
        },
      },
      ['ok', 1, false, null],
      'acknowledged',
    ];
    let callIndex = 0;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        expect(command).toBe(IPC_COMMANDS.ACTION_DISPATCH);
        expect(typeof args?.actionId).toBe('string');
        const response: unknown = cannedPayloads[callIndex] ?? null;
        callIndex += 1;
        return response as T;
      },
    });

    for (const expectedPayload of cannedPayloads) {
      const actual: ActionDispatchReturnValue = await invokeCommand(
        IPC_COMMANDS.ACTION_DISPATCH,
        {
          actionId: 'contract.test.probe',
          repoId: null,
        },
      );
      const asJsonValue: IpcJsonValue = actual;
      expect(asJsonValue).toEqual(expectedPayload);
    }
    expect(callIndex).toBe(cannedPayloads.length);
  });

  it('strictly validates ai.secret.status configured boolean and rejects malformed, missing, null, or non-boolean payloads', async () => {
    // 1. 合法已配置（已绑定端点 / 未绑定端点）与合法未配置响应（与后端 R2-NEW-P0-01 / P0-07 非敏感元数据协议 100% 对齐）
    const configuredPayload: IpcJsonValue = {
      configured: true,
      confirmedConfigVersion: 5,
      activeConfigVersion: 5,
      boundEndpointFingerprint: 'https://api.openai.com/v1/chat/completions',
      hasBoundEndpoint: true,
      endpointBindingRequired: false,
      details: {
        account: 'default',
        confirmedConfigVersion: 5,
        activeConfigVersion: 5,
        boundEndpointFingerprint: 'https://api.openai.com/v1/chat/completions',
        hasBoundEndpoint: true,
        endpointBindingRequired: false,
      },
    };
    const configuredParsed: AiSecretStatusProbeResult =
      parseAiSecretStatusResponse(configuredPayload);
    expect(configuredParsed).toEqual({
      configured: true,
      confirmedConfigVersion: 5,
      activeConfigVersion: 5,
      boundEndpointFingerprint: 'https://api.openai.com/v1/chat/completions',
      hasBoundEndpoint: true,
      endpointBindingRequired: false,
      error: null,
    });

    // R2-NEW-P0-01：已配置但未绑定端点旧凭据（显式字段与缺省字段推导均准确标记 endpointBindingRequired=true）
    const unboundPayload: IpcJsonValue = {
      configured: true,
      confirmedConfigVersion: 6,
      activeConfigVersion: null,
      boundEndpointFingerprint: null,
      hasBoundEndpoint: false,
      endpointBindingRequired: true,
      details: {
        account: 'default',
        confirmedConfigVersion: 6,
        activeConfigVersion: null,
        boundEndpointFingerprint: null,
        hasBoundEndpoint: false,
        endpointBindingRequired: true,
      },
    };
    expect(parseAiSecretStatusResponse(unboundPayload)).toEqual({
      configured: true,
      confirmedConfigVersion: 6,
      activeConfigVersion: null,
      boundEndpointFingerprint: null,
      hasBoundEndpoint: false,
      endpointBindingRequired: true,
      error: null,
    });
    expect(
      parseAiSecretStatusResponse({
        configured: true,
        confirmedConfigVersion: 6,
        boundEndpointFingerprint: null,
        hasBoundEndpoint: false,
      }),
    ).toEqual({
      configured: true,
      confirmedConfigVersion: 6,
      activeConfigVersion: null,
      boundEndpointFingerprint: null,
      hasBoundEndpoint: false,
      endpointBindingRequired: true,
      error: null,
    });

    const unconfiguredPayload: IpcJsonValue = {
      configured: false,
      confirmedConfigVersion: 5,
      activeConfigVersion: null,
      boundEndpointFingerprint: null,
      hasBoundEndpoint: false,
      endpointBindingRequired: false,
      details: {
        account: 'default',
        confirmedConfigVersion: 5,
        activeConfigVersion: null,
        boundEndpointFingerprint: null,
        hasBoundEndpoint: false,
        endpointBindingRequired: false,
      },
    };
    expect(parseAiSecretStatusResponse(unconfiguredPayload)).toEqual({
      configured: false,
      confirmedConfigVersion: 5,
      activeConfigVersion: null,
      boundEndpointFingerprint: null,
      hasBoundEndpoint: false,
      endpointBindingRequired: false,
      error: null,
    });

    // 2. 经 invokeAiSecretStatus 端到端验证合法响应与旧桩 AuthFailed(keychain_missing) 兼容
    let mockMode:
      | 'configured'
      | 'unbound'
      | 'unconfigured'
      | 'legacy_missing'
      | 'malformed' = 'configured';
    let malformedPayload: unknown = null;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        expect(command).toBe(IPC_COMMANDS.ACTION_DISPATCH);
        expect(args).toEqual({ actionId: 'ai.secret.status', repoId: null });
        if (mockMode === 'configured') {
          const raw: unknown = configuredPayload;
          return raw as T;
        }
        if (mockMode === 'unbound') {
          const raw: unknown = unboundPayload;
          return raw as T;
        }
        if (mockMode === 'unconfigured') {
          const raw: unknown = unconfiguredPayload;
          return raw as T;
        }
        if (mockMode === 'legacy_missing') {
          const err: CommandError = {
            code: 'AuthFailed',
            message: 'AI API key is not configured in system keychain',
            retryable: false,
            details: {
              reason: 'keychain_missing',
              category: 'NotFound',
              confirmedConfigVersion: 7,
            },
          };
          throw err;
        }
        return malformedPayload as T;
      },
    });

    expect(await invokeAiSecretStatus()).toEqual(configuredParsed);

    mockMode = 'unbound';
    expect(await invokeAiSecretStatus()).toEqual({
      configured: true,
      confirmedConfigVersion: 6,
      activeConfigVersion: null,
      boundEndpointFingerprint: null,
      hasBoundEndpoint: false,
      endpointBindingRequired: true,
      error: null,
    });

    mockMode = 'unconfigured';
    expect(await invokeAiSecretStatus()).toEqual({
      configured: false,
      confirmedConfigVersion: 5,
      activeConfigVersion: null,
      boundEndpointFingerprint: null,
      hasBoundEndpoint: false,
      endpointBindingRequired: false,
      error: null,
    });

    mockMode = 'legacy_missing';
    expect(await invokeAiSecretStatus()).toEqual({
      configured: false,
      confirmedConfigVersion: 7,
      activeConfigVersion: null,
      boundEndpointFingerprint: null,
      hasBoundEndpoint: false,
      endpointBindingRequired: false,
      error: null,
    });

    // 3. 畸形响应反例：绝不默认当成 configured=true，一律返回 configured=false + SerializationError
    mockMode = 'malformed';
    const malformedCases: ReadonlyArray<{
      label: string;
      payload: unknown;
      expectedVersion: number | null;
    }> = [
      { label: 'null', payload: null, expectedVersion: null },
      { label: 'undefined', payload: undefined, expectedVersion: null },
      { label: 'boolean true', payload: true, expectedVersion: null },
      { label: 'boolean false', payload: false, expectedVersion: null },
      { label: 'number 1', payload: 1, expectedVersion: null },
      { label: 'string "true"', payload: 'true', expectedVersion: null },
      { label: 'empty array', payload: [], expectedVersion: null },
      { label: 'empty object', payload: {}, expectedVersion: null },
      {
        label: 'missing configured with version',
        payload: { confirmedConfigVersion: 9 },
        expectedVersion: 9,
      },
      {
        label: 'string configured',
        payload: { configured: 'true', confirmedConfigVersion: 9 },
        expectedVersion: 9,
      },
      { label: 'numeric configured', payload: { configured: 1 }, expectedVersion: null },
      { label: 'null configured', payload: { configured: null }, expectedVersion: null },
      {
        label: 'undefined configured',
        payload: { configured: undefined },
        expectedVersion: null,
      },
      { label: 'object configured', payload: { configured: {} }, expectedVersion: null },
      { label: 'array configured', payload: { configured: [true] }, expectedVersion: null },
    ];

    for (const testCase of malformedCases) {
      const directResult = parseAiSecretStatusResponse(testCase.payload);
      expect(
        directResult.configured,
        `parseAiSecretStatusResponse(${testCase.label}) must never default configured=true`,
      ).toBe(false);
      expect(
        directResult.confirmedConfigVersion,
        `parseAiSecretStatusResponse(${testCase.label}) confirmedConfigVersion`,
      ).toBe(testCase.expectedVersion);
      expect(isCommandError(directResult.error)).toBe(true);
      expect(directResult.error?.code).toBe('SerializationError');
      expect(directResult.error?.retryable).toBe(false);

      malformedPayload = testCase.payload;
      const ipcResult = await invokeAiSecretStatus();
      expect(
        ipcResult.configured,
        `invokeAiSecretStatus(${testCase.label}) must never default configured=true`,
      ).toBe(false);
      expect(ipcResult.confirmedConfigVersion).toBe(testCase.expectedVersion);
      expect(isCommandError(ipcResult.error)).toBe(true);
      expect(ipcResult.error?.code).toBe('SerializationError');
    }
  });

  it('validates P0-07 AiGenerateCommitRequest config binding fields and versioned ai.config.clear actionId contract', () => {
    // 1. 不带可选字段时与黄金契约完全兼容
    const minimalReq: AiGenerateCommitRequest = {
      repoId: 'repo-p007',
      requestId: 'ai-req-1',
      operationId: 'op-ai-1',
      indexVersion: 3,
      commitMode: 'normal',
      baseOid: null,
      draftRevision: 1,
    };
    const minimalWire = expectRecord(
      JSON.parse(JSON.stringify(minimalReq)),
      'minimal AiGenerateCommitRequest',
    );
    expect('configVersion' in minimalWire).toBe(false);
    expect('expectedBaseUrl' in minimalWire).toBe(false);
    expect('expectedModel' in minimalWire).toBe(false);

    // 2. 携带完整 P0-07 配置绑定字段时，camelCase 键名与 Rust serde 完全对齐
    const boundReq: AiGenerateCommitRequest = {
      ...minimalReq,
      configVersion: 12,
      expectedBaseUrl: 'https://api.openai.com/v1',
      expectedModel: 'gpt-4o-mini',
    };
    const boundWire = expectRecord(
      JSON.parse(JSON.stringify(boundReq)),
      'bound AiGenerateCommitRequest',
    );
    expect(expectSafeInt(boundWire.configVersion, 'boundReq.configVersion', 1)).toBe(12);
    expect(expectNonEmptyString(boundWire.expectedBaseUrl, 'boundReq.expectedBaseUrl')).toBe(
      'https://api.openai.com/v1',
    );
    expect(expectNonEmptyString(boundWire.expectedModel, 'boundReq.expectedModel')).toBe(
      'gpt-4o-mini',
    );

    // 3. ai.config.clear 版本化、CAS 基线与无版本动作标识契约（P0-07）
    expect(buildAiConfigClearActionId()).toBe('ai.config.clear');
    expect(buildAiConfigClearActionId(null)).toBe('ai.config.clear');
    expect(buildAiConfigClearActionId(1)).toBe('ai.config.clear:{"configVersion":1}');
    expect(buildAiConfigClearActionId(42)).toBe('ai.config.clear:{"configVersion":42}');
    expect(buildAiConfigClearActionId(6, null)).toBe('ai.config.clear:{"configVersion":6}');
    expect(buildAiConfigClearActionId(6, 5)).toBe(
      'ai.config.clear:{"configVersion":6,"expectedBaseConfigVersion":5}',
    );
    expect(buildAiConfigClearActionId(1, 0)).toBe(
      'ai.config.clear:{"configVersion":1,"expectedBaseConfigVersion":0}',
    );

    for (const badVersion of [0, -1, 1.5, Number.NaN, Number.POSITIVE_INFINITY]) {
      let caught: unknown = null;
      try {
        buildAiConfigClearActionId(badVersion);
      } catch (err) {
        caught = err;
      }
      expect(
        isCommandError(caught),
        `buildAiConfigClearActionId(${String(badVersion)}) must throw CommandError`,
      ).toBe(true);
      if (isCommandError(caught)) {
        expect(caught.code).toBe('InvalidInput');
      }
    }

    for (const badBase of [-1, 1.5, Number.NaN, Number.POSITIVE_INFINITY]) {
      let caught: unknown = null;
      try {
        buildAiConfigClearActionId(6, badBase);
      } catch (err) {
        caught = err;
      }
      expect(
        isCommandError(caught),
        `buildAiConfigClearActionId(6, ${String(badBase)}) must throw CommandError`,
      ).toBe(true);
      if (isCommandError(caught)) {
        expect(caught.code).toBe('InvalidInput');
        expect(caught.details).toMatchObject({
          reason: 'invalid_expected_base_config_version',
        });
      }
    }

    let caughtBaseWithoutVer: unknown = null;
    try {
      buildAiConfigClearActionId(null, 5);
    } catch (err) {
      caughtBaseWithoutVer = err;
    }
    expect(isCommandError(caughtBaseWithoutVer)).toBe(true);
    if (isCommandError(caughtBaseWithoutVer)) {
      expect(caughtBaseWithoutVer.code).toBe('InvalidInput');
      expect(caughtBaseWithoutVer.details).toMatchObject({
        reason: 'invalid_config_version',
      });
    }

    // 4. sync / clear 成功返回值与 StaleState 冲突 details 权威水位提取契约（P0-07）
    const syncAuthority: AiConfigAuthorityState = parseAiConfigMutationResponse({
      confirmedConfigVersion: 6,
      activeConfigVersion: 6,
    });
    expect(syncAuthority).toEqual({
      confirmedConfigVersion: 6,
      activeConfigVersion: 6,
      hasActiveConfigVersionField: true,
    });

    const clearAuthority: AiConfigAuthorityState = parseAiConfigMutationResponse({
      confirmedConfigVersion: 7,
      activeConfigVersion: null,
    });
    expect(clearAuthority).toEqual({
      confirmedConfigVersion: 7,
      activeConfigVersion: null,
      hasActiveConfigVersionField: true,
    });

    expect(parseAiConfigMutationResponse(null)).toEqual({
      confirmedConfigVersion: null,
      activeConfigVersion: null,
      hasActiveConfigVersionField: false,
    });

    const staleConflictErr: CommandError = {
      code: 'StaleState',
      message: 'stale config version',
      retryable: false,
      details: {
        reason: 'stale_config_version',
        conflictKind: 'base_version_mismatch',
        latestConfigVersion: 6,
        confirmedConfigVersion: 6,
        activeConfigVersion: 6,
        incomingConfigVersion: 7,
        expectedBaseConfigVersion: 5,
      },
    };
    expect(extractActiveAiConfigVersion(staleConflictErr)).toBe(6);
    expect(extractAiConfigConflictKind(staleConflictErr)).toBe('base_version_mismatch');

    const watermarkConflictErr: CommandError = {
      code: 'StaleState',
      message: 'same version clear rejected',
      retryable: false,
      details: {
        reason: 'stale_config_version',
        conflictKind: 'version_not_greater_than_watermark',
        latestConfigVersion: 6,
        confirmedConfigVersion: 6,
        activeConfigVersion: 6,
        incomingConfigVersion: 6,
        expectedBaseConfigVersion: 5,
      },
    };
    expect(extractAiConfigConflictKind(watermarkConflictErr)).toBe(
      'version_not_greater_than_watermark',
    );

    // 5. R2-NEW-P0-01 后端拒绝未绑定端点与端点不一致错误分类契约
    const missingBindingErr: CommandError = {
      code: 'AuthFailed',
      message: '已保存的 API 密钥尚未绑定 AI 端点，请前往设置页核对 Base URL 并重新保存 API Key 以建立端点绑定',
      retryable: false,
      details: {
        reason: 'ai_endpoint_binding_missing',
        account: 'default',
        configured: true,
        hasBoundEndpoint: false,
        targetEndpointFingerprint: 'https://api.openai.com/v1/chat/completions',
        confirmedConfigVersion: 6,
      },
    };
    expect(classifyAiEndpointBindingError(missingBindingErr)).toBe('missing');

    const mismatchBindingErr: CommandError = {
      code: 'AuthFailed',
      message: '目标端点与保存密钥时绑定的端点不一致',
      retryable: false,
      details: {
        reason: 'ai_endpoint_binding_mismatch',
        account: 'default',
        boundEndpointFingerprint: 'https://private.llm.internal/v1/chat/completions',
        targetEndpointFingerprint: 'https://api.openai.com/v1/chat/completions',
      },
    };
    expect(classifyAiEndpointBindingError(mismatchBindingErr)).toBe('mismatch');
    expect(classifyAiEndpointBindingError(staleConflictErr)).toBeNull();
  });

  it('validates P0-10 LayoutSnapshot concurrency and expectedBase* CAS baseline fields while preserving DEFAULT_MAIN_LAYOUT', async () => {
    // 默认布局快照绝不序列化任何可选并发或基线字段，保证与 ipc-golden.json 零 diff
    const defaultWire = expectRecord(
      JSON.parse(JSON.stringify(DEFAULT_MAIN_LAYOUT)),
      'DEFAULT_MAIN_LAYOUT',
    );
    for (const optionalKey of [
      'writerId',
      'writeEpoch',
      'writeSequence',
      'expectedBaseWriterId',
      'expectedBaseEpoch',
      'expectedBaseSequence',
    ]) {
      expect(
        optionalKey in defaultWire,
        `DEFAULT_MAIN_LAYOUT must omit optional key ${optionalKey}`,
      ).toBe(false);
    }

    // 含 P0-10 基线版本的 LayoutSnapshot camelCase 键名与后端 serde 100% 一致
    const versionedLayout: LayoutSnapshot = {
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-p010',
      writerId: 'window-b',
      writeEpoch: 2,
      writeSequence: 3,
      expectedBaseWriterId: 'window-a',
      expectedBaseEpoch: 1,
      expectedBaseSequence: 1,
    };

    let capturedLayout: unknown = null;
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        expect(command).toBe(IPC_COMMANDS.LAYOUT_SAVE);
        capturedLayout = args?.layout ?? null;
        const empty: unknown = undefined;
        return empty as T;
      },
    });

    await invokeCommand(IPC_COMMANDS.LAYOUT_SAVE, { layout: versionedLayout });
    const wire = expectRecord(
      JSON.parse(JSON.stringify(capturedLayout)),
      'versioned LayoutSnapshot',
    );
    expect(expectNonEmptyString(wire.writerId, 'layout.writerId')).toBe('window-b');
    expect(expectSafeInt(wire.writeEpoch, 'layout.writeEpoch', 1)).toBe(2);
    expect(expectSafeInt(wire.writeSequence, 'layout.writeSequence', 1)).toBe(3);
    expect(
      expectNonEmptyString(wire.expectedBaseWriterId, 'layout.expectedBaseWriterId'),
    ).toBe('window-a');
    expect(expectSafeInt(wire.expectedBaseEpoch, 'layout.expectedBaseEpoch', 1)).toBe(1);
    expect(expectSafeInt(wire.expectedBaseSequence, 'layout.expectedBaseSequence', 1)).toBe(
      1,
    );
  });

  it('validates repo_open_in_editor positive/negative contract rules against shared m11-golden.json without trimming path whitespace', async () => {
    const m11Golden = expectRecord(
      loadJsonUnknown('m11-golden.json'),
      'm11-golden.json',
    );
    const goldenRequests = expectArray(
      m11Golden.openInEditorRequests,
      'm11-golden.openInEditorRequests',
    );
    const goldenResults = expectArray(
      m11Golden.openInEditorResults,
      'm11-golden.openInEditorResults',
    );
    expect(goldenRequests.length).toBeGreaterThanOrEqual(4);
    expect(goldenResults).toHaveLength(goldenRequests.length);

    for (let i = 0; i < goldenRequests.length; i += 1) {
      const reqObj = expectRecord(
        goldenRequests[i],
        `openInEditorRequests[${i}]`,
      );
      expect(validateOpenInEditorRequest(reqObj)).toEqual({
        ok: true,
        errors: [],
      });
      const expectedReq = {
        repoId: expectNonEmptyString(reqObj.repoId, 'repoId'),
        path: expectNonEmptyString(reqObj.path, 'path'),
      };
      const parsed = parseOpenInEditorResult(goldenResults[i], expectedReq);
      expect(parsed.repoId).toBe(expectedReq.repoId);
      expect(parsed.path).toBe(expectedReq.path);
    }

    // 额外覆盖合法 POSIX 含反斜杠冲突文件名与 gitraw 编码路径（绝不误杀）
    for (const validPath of [
      ' src/冲突 文件 .txt ',
      'gitraw:20',
      'gitraw:lit:gitraw:conflict.txt',
      'gitraw:636f6e666c6963742dff2e747874',
      'doc\\\\conflict.md',
      'foo\\',
      'a\\b.txt',
    ]) {
      expect(
        validateOpenInEditorRequest({ repoId: 'repo-f2b', path: validPath }),
        `path ${JSON.stringify(validPath)} should pass`,
      ).toEqual({ ok: true, errors: [] });
    }

    // 反向输入校验：空路径、控制字符、绝对路径、盘符、UNC、.. 穿越、.git 变体、畸形/恶意 gitraw 编码与未知字段均应被拦截
    const invalidInputs: unknown[] = [
      null,
      { repoId: '', path: 'a.txt' },
      { repoId: 'repo-f2b', path: '' },
      { repoId: 'repo-f2b', path: 'a\0b.txt' },
      { repoId: 'repo-f2b', path: 'a\nb.txt' },
      { repoId: 'repo-f2b', path: '/etc/passwd' },
      { repoId: 'repo-f2b', path: '\\\\server\\share\\a.txt' },
      { repoId: 'repo-f2b', path: 'C:\\Windows\\win.ini' },
      { repoId: 'repo-f2b', path: '../outside.txt' },
      { repoId: 'repo-f2b', path: 'a\\..\\outside.txt' },
      { repoId: 'repo-f2b', path: './a.txt' },
      { repoId: 'repo-f2b', path: 'src//a.txt' },
      { repoId: 'repo-f2b', path: '.git/config' },
      { repoId: 'repo-f2b', path: 'sub/.GIT/HEAD' },
      { repoId: 'repo-f2b', path: 'sub/GIT~1/config' },
      { repoId: 'repo-f2b', path: 'gitraw:' },
      { repoId: 'repo-f2b', path: 'gitraw:lit:' },
      { repoId: 'repo-f2b', path: 'gitraw:zz' },
      { repoId: 'repo-f2b', path: 'gitraw:123' },
      // 经 gitraw 十六进制伪装的 NUL / 换行 / ../ / .git/config
      { repoId: 'repo-f2b', path: 'gitraw:610062' },
      { repoId: 'repo-f2b', path: 'gitraw:610a62' },
      { repoId: 'repo-f2b', path: 'gitraw:2e2e2f736563726574' },
      { repoId: 'repo-f2b', path: 'gitraw:2e6769742f636f6e666967' },
      { repoId: 'repo-f2b', path: 'a.txt', extra: true },
    ];
    for (const sample of invalidInputs) {
      expect(validateOpenInEditorRequest(sample).ok).toBe(false);
    }

    const validPath = ' src/冲突 文件 .ts ';
    let capturedCommand: string | null = null;
    let capturedArgs: Record<string, unknown> | undefined;
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        capturedCommand = command;
        capturedArgs = args;
        const payload: unknown = {
          repoId: 'repo-f2b',
          path: validPath,
          opened: true,
        };
        return payload as T;
      },
    });

    const result = await repoOpenInEditor({
      repoId: 'repo-f2b',
      path: validPath,
    });
    expect(capturedCommand).toBe(IPC_COMMANDS.REPO_OPEN_IN_EDITOR);
    expect(capturedArgs).toEqual({
      request: {
        repoId: 'repo-f2b',
        path: validPath,
      },
    });
    expect(result).toEqual({
      repoId: 'repo-f2b',
      path: validPath,
      opened: true,
    });

    // 响应结构反向校验：缺字段、未知字段或路径不匹配一律抛出 SerializationError
    expect(() =>
      parseOpenInEditorResult(
        { repoId: 'repo-f2b', path: validPath.trim(), opened: true },
        { repoId: 'repo-f2b', path: validPath },
      ),
    ).toThrow();
    expect(() =>
      parseOpenInEditorResult({
        repoId: 'repo-f2b',
        path: validPath,
        opened: 'yes',
      }),
    ).toThrow();
  });

  it('P2-02：生产 appBootstrap() 入口严格校验 isolatedMode（允许缺省与布尔值，拒绝显式 null 及非布尔类型）', async () => {
    const rawGolden = expectRecord(
      loadJsonUnknown('ipc-golden.json'),
      'ipc-golden.json',
    );
    const baseBootstrap = expectRecord(
      rawGolden.bootstrap,
      'ipc-golden.bootstrap',
    );

    const invokeWithPayload = async (payload: unknown): Promise<AppBootstrapResponse> => {
      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command !== IPC_COMMANDS.APP_BOOTSTRAP) {
            throw new Error(`未预期的 IPC 命令：${command}`);
          }
          return payload as T;
        },
      });
      return await appBootstrap();
    };

    // 1. 显式布尔 true / false 均正常解析
    const isoTrue = await invokeWithPayload({
      ...baseBootstrap,
      isolatedMode: true,
    });
    expect(isoTrue.isolatedMode).toBe(true);

    const isoFalse = await invokeWithPayload({
      ...baseBootstrap,
      isolatedMode: false,
    });
    expect(isoFalse.isolatedMode).toBe(false);

    // 2. 省略 isolatedMode 的旧版响应保持向后兼容，且输出不凭空补写该键
    const legacyPayload: Record<string, unknown> = { ...baseBootstrap };
    delete legacyPayload.isolatedMode;
    const legacyParsed = await invokeWithPayload(legacyPayload);
    expect(legacyParsed.isolatedMode).toBeUndefined();
    expect(
      Object.prototype.hasOwnProperty.call(legacyParsed, 'isolatedMode'),
    ).toBe(false);

    // 3. 显式 null、字符串、数字、对象与数组均须被生产入口拒绝并抛出 SerializationError
    for (const badVal of [null, 'true', 1, {}, []]) {
      await expect(
        invokeWithPayload({ ...legacyPayload, isolatedMode: badVal }),
        `生产 appBootstrap() 必须拒绝非法 isolatedMode 值：${JSON.stringify(badVal)}`,
      ).rejects.toMatchObject({
        code: 'SerializationError',
      });
    }
  });
});
