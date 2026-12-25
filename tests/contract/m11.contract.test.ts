import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import {
  ALLOWED_REPO_IDENTITY_GIT_KEYS,
  CLONE_CLEANUP_STATUSES,
  CLONE_PHASES,
  GPG_SIGN_SETTINGS,
  IDENTITY_VALUE_ORIGINS,
  MAX_HISTORY_PAGE_LIMIT,
  MAX_JS_SAFE_INT,
  MAX_U32,
  MIN_EXPECTED_STATE_VERSION,
  PULL_STRATEGIES,
  REF_KINDS,
  REF_SELECTION_INTENTS,
  REPO_IDENTITY_FIELDS,
  REPO_IDENTITY_FIELD_TO_GIT_KEY,
  REPO_IDENTITY_PATCH_OPS,
  SYNC_AUTH_MODES,
  WINDOW_FOCUS_OUTCOMES,
  isAllowedRepoIdentityGitKey,
  isCloneCleanupStatus,
  isClonePhase,
  isCloneStreamFrame,
  isCloneTerminalFrame,
  isCommandError,
  isGpgSignSetting,
  isIdentityValueOrigin,
  isPullStrategy,
  isRefKind,
  isRefSelectionIntent,
  isRepoIdentityField,
  isRepoIdentityPatchOp,
  isSafeJsInt,
  isSyncAuthMode,
  isSyncStreamFrame,
  isSyncTerminalFrame,
  isValidExpectedStateVersion,
  isValidU32,
  isWindowFocusOutcome,
  parseOpenInEditorResult,
  validateBookmarkStoreSnapshot as validateBookmarkStoreSnapshotContract,
  validateBranchCreateRequest,
  validateCheckoutRefRequest,
  validateCloneRequest,
  validateCloneStreamSequence,
  validateCommitDiffRequest,
  validateCommitHistoryRequest,
  validateFetchRequest,
  validateOpenInEditorRequest,
  validatePullRequest,
  validatePushRequest,
  validateRepoIdentityUpdateRequest,
  validateSyncStreamSequence,
  type AllowedActions,
  type AmendBaselineRequest,
  type AmendBaselineResponse,
  type BookmarkEntry,
  type BookmarkFolder,
  type BookmarkMutationRequest,
  type BookmarkRepoSummary,
  type BookmarkStoreSnapshot,
  type BranchCreateRequest,
  type BranchDeleteRequest,
  type BranchOperationResponse,
  type BranchRenameRequest,
  type CheckoutRefRequest,
  type CloneCancelRequest,
  type CloneCancelResponse,
  type CloneRepoRequest,
  type CloneRepoResponse,
  type CloneStreamFrame,
  type CloneTerminalKind,
  type CommandError,
  type CommitDetailRequest,
  type CommitDetailResponse,
  type CommitFileEntry,
  type CommitHistoryCursor,
  type CommitHistoryPage,
  type CommitHistoryRequest,
  type CommitParentSummary,
  type CommitSummaryEntry,
  type DiffBasis,
  type DiffChunkSlice,
  type DiffKind,
  type DiffLine,
  type DiffLineKind,
  type DiffRequest,
  type DiffResponse,
  type DiffTruncatedReason,
  type FetchRequest,
  type FileChangeStatus,
  type FileStatusEntry,
  type GpgSignFieldPatch,
  type HeadKind,
  type ImageDiffMetadata,
  type ImageSideMetadata,
  type InitRepoRequest,
  type InitRepoResponse,
  type ListRefsRequest,
  type M11ValidationResult,
  type MergeBranchRequest,
  type PullRequest,
  type PushRequest,
  type RebaseBranchRequest,
  type RecentRepoEntry,
  type RefAheadBehind,
  type RefEntry,
  type RefTreeSnapshot,
  type RepoIdentityField,
  type RepoIdentityFieldWriteResult,
  type RepoIdentityGitConfigKey,
  type RepoIdentityGpgSignField,
  type RepoIdentityPatchOp,
  type RepoIdentityRequest,
  type RepoIdentitySnapshot,
  type RepoIdentityStringField,
  type RepoIdentityUpdateRequest,
  type RepoIdentityUpdateResponse,
  type RepoOperationKind,
  type RepoSnapshot,
  type StringFieldPatch,
  type SyncOperationResponse,
  type SyncStreamFrame,
  type WindowFocusRequest,
  type WindowFocusResponse,
} from '$lib/ipc';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const FIXTURES_DIR = path.resolve(__dirname, '../fixtures/contracts');

// 与 Rust wave_11p.rs M11GoldenFixture 100% 锁定的全部 39 个顶层键
const EXPECTED_M11_GOLDEN_KEYS = [
  'version',
  'bookmarkStore',
  'bookmarkMutations',
  'windowFocusRequest',
  'windowFocusResponses',
  'initRepoRequest',
  'initRepoResponse',
  'cloneRequest',
  'cloneFrames',
  'cloneResponse',
  'cloneCancelRequest',
  'cloneCancelResponse',
  'repoIdentityRequest',
  'repoIdentitySnapshot',
  'repoIdentityUpdateRequest',
  'repoIdentityUpdateResponse',
  'listRefsRequest',
  'refTreeSnapshot',
  'branchCreateRequest',
  'branchRenameRequest',
  'branchDeleteRequest',
  'checkoutRefRequest',
  'mergeBranchRequest',
  'rebaseBranchRequest',
  'branchOperationResponse',
  'commitHistoryRequest',
  'commitHistoryPage',
  'commitDetailRequest',
  'commitDetailResponse',
  'amendBaselineRequest',
  'amendBaselineResponse',
  'fetchRequest',
  'pullRequest',
  'pushRequest',
  'syncFrames',
  'syncOperationResponse',
  'commitDiffRequests',
  'commitDiffResponses',
  'invalidTrackUpstreamStartPoints',
  'openInEditorRequests',
  'openInEditorResults',
] as const;

const ROOT_COMMIT_OID = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
const ORIGIN_MAIN_OID = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';
const MAIN_HEAD_OID = 'cccccccccccccccccccccccccccccccccccccccc';
const FEAT_M11_OID = 'dddddddddddddddddddddddddddddddddddddddd';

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
const CLONE_TERMINAL_KINDS: readonly CloneTerminalKind[] = [
  'completed',
  'failed',
  'cancelled',
];
const BOOKMARK_MUTATION_KINDS = [
  'addBookmark',
  'updateBookmark',
  'removeBookmark',
  'createFolder',
  'renameFolder',
  'removeFolder',
  'reorder',
] as const;
const SYNC_FRAME_KINDS = [
  'progress',
  'authWaiting',
  'completed',
  'failed',
  'cancelled',
] as const;

function loadM11GoldenUnknown(): unknown {
  const fullPath = path.join(FIXTURES_DIR, 'm11-golden.json');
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

function expectBoolean(value: unknown, label: string): boolean {
  expect(typeof value, `${label} must be a boolean`).toBe('boolean');
  if (typeof value !== 'boolean') {
    throw new Error(`${label} must be a boolean`);
  }
  return value;
}

function expectNullableBoolean(value: unknown, label: string): boolean | null {
  if (value === null) {
    return null;
  }
  return expectBoolean(value, label);
}

function expectSafeInt(
  value: unknown,
  label: string,
  min = 0,
  max = MAX_JS_SAFE_INT,
): number {
  expect(typeof value, `${label} must be a number`).toBe('number');
  if (typeof value !== 'number') {
    throw new Error(`${label} must be a number`);
  }
  expect(Number.isSafeInteger(value), `${label} must be a safe integer`).toBe(true);
  expect(
    Math.abs(value),
    `${label} absolute value must be <= MAX_JS_SAFE_INT`,
  ).toBeLessThanOrEqual(MAX_JS_SAFE_INT);
  expect(value, `${label} must be >= ${min}`).toBeGreaterThanOrEqual(min);
  expect(value, `${label} must be <= ${max}`).toBeLessThanOrEqual(max);
  return value;
}

function expectNullableSafeInt(
  value: unknown,
  label: string,
  min = 0,
  max = MAX_JS_SAFE_INT,
): number | null {
  if (value === null) {
    return null;
  }
  return expectSafeInt(value, label, min, max);
}

function expectU32(
  value: unknown,
  label: string,
  min = 0,
  max = MAX_U32,
): number {
  return expectSafeInt(value, label, min, Math.min(max, MAX_U32));
}

function expectNullableU32(
  value: unknown,
  label: string,
  min = 0,
  max = MAX_U32,
): number | null {
  if (value === null) {
    return null;
  }
  return expectU32(value, label, min, max);
}

/** 递归校验整份 JSON 载荷中所有数值均满足 JS 安全整数与 MAX_JS_SAFE_INT 上界约束 */
function assertAllNumbersWithinJsSafeInt(value: unknown, label: string): void {
  if (typeof value === 'number') {
    expect(Number.isSafeInteger(value), `${label} must be a JS safe integer`).toBe(
      true,
    );
    expect(
      Math.abs(value),
      `${label} must satisfy |n| <= MAX_JS_SAFE_INT`,
    ).toBeLessThanOrEqual(MAX_JS_SAFE_INT);
    return;
  }
  if (Array.isArray(value)) {
    value.forEach((item, idx) =>
      assertAllNumbersWithinJsSafeInt(item, `${label}[${idx}]`),
    );
    return;
  }
  if (isRecord(value)) {
    for (const [key, entry] of Object.entries(value)) {
      assertAllNumbersWithinJsSafeInt(entry, `${label}.${key}`);
    }
  }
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

/** 校验 AppError 在金样中严格遵守 Rust skip_serializing_if = "Option::is_none" 契约（不出现 null 占位） */
function validateGoldenCommandError(raw: unknown, label: string): CommandError {
  const obj = expectRecord(raw, label);
  expect(isCommandError(raw), `${label} must satisfy isCommandError`).toBe(true);
  if (!isCommandError(raw)) {
    throw new Error(`${label} is not a valid CommandError`);
  }
  for (const skippedKey of [
    'operationId',
    'latestStateVersion',
    'latestIndexVersion',
  ]) {
    expect(
      obj[skippedKey] !== null,
      `${label}.${skippedKey} must be omitted rather than null for Rust round-trip parity`,
    ).toBe(true);
  }
  return raw;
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
    stateVersion: expectSafeInt(
      obj.stateVersion,
      `${label}.stateVersion`,
      MIN_EXPECTED_STATE_VERSION,
    ),
    indexVersion: expectSafeInt(obj.indexVersion, `${label}.indexVersion`, 0),
    headKind: expectEnum(obj.headKind, HEAD_KINDS, `${label}.headKind`),
    headBranch: expectNullableString(obj.headBranch, `${label}.headBranch`),
    headOid: expectNullableString(obj.headOid, `${label}.headOid`),
    operationKind: expectEnum(
      obj.operationKind,
      REPO_OPERATION_KINDS,
      `${label}.operationKind`,
    ),
    operationStep: expectNullableU32(
      obj.operationStep,
      `${label}.operationStep`,
      0,
    ),
    operationTotal: expectNullableU32(
      obj.operationTotal,
      `${label}.operationTotal`,
      0,
    ),
    conflictCount: expectU32(obj.conflictCount, `${label}.conflictCount`, 0),
    conflictedPaths: expectStringArray(
      obj.conflictedPaths,
      `${label}.conflictedPaths`,
    ),
    files: filesArr.map((item, idx) =>
      validateFileStatusEntry(item, `${label}.files[${idx}]`),
    ),
    allowedActions: validateAllowedActions(
      obj.allowedActions,
      `${label}.allowedActions`,
    ),
  };
}

function validateBookmarkFolder(raw: unknown, label: string): BookmarkFolder {
  const obj = expectRecord(raw, label);
  return {
    id: expectNonEmptyString(obj.id, `${label}.id`),
    name: expectNonEmptyString(obj.name, `${label}.name`),
    parentId: expectNullableString(obj.parentId, `${label}.parentId`),
    sortOrder: expectU32(obj.sortOrder, `${label}.sortOrder`, 0),
  };
}

function validateBookmarkRepoSummary(
  raw: unknown,
  label: string,
): BookmarkRepoSummary | null {
  if (raw === null) {
    return null;
  }
  const obj = expectRecord(raw, label);
  return {
    repoId: expectNullableString(obj.repoId, `${label}.repoId`),
    headRef: expectNullableString(obj.headRef, `${label}.headRef`),
    ahead: expectU32(obj.ahead, `${label}.ahead`, 0),
    behind: expectU32(obj.behind, `${label}.behind`, 0),
    diverged: expectBoolean(obj.diverged, `${label}.diverged`),
    dirty: expectBoolean(obj.dirty, `${label}.dirty`),
    lastFetchTimestampMs: expectNullableSafeInt(
      obj.lastFetchTimestampMs,
      `${label}.lastFetchTimestampMs`,
      0,
    ),
  };
}

function validateBookmarkEntry(raw: unknown, label: string): BookmarkEntry {
  const obj = expectRecord(raw, label);
  return {
    id: expectNonEmptyString(obj.id, `${label}.id`),
    name: expectNonEmptyString(obj.name, `${label}.name`),
    worktreePath: expectNonEmptyString(obj.worktreePath, `${label}.worktreePath`),
    canonicalGitDirPath: expectNonEmptyString(
      obj.canonicalGitDirPath,
      `${label}.canonicalGitDirPath`,
    ),
    folderId: expectNullableString(obj.folderId, `${label}.folderId`),
    sortOrder: expectU32(obj.sortOrder, `${label}.sortOrder`, 0),
    addedAtMs: expectSafeInt(obj.addedAtMs, `${label}.addedAtMs`, 0),
    summary: validateBookmarkRepoSummary(obj.summary, `${label}.summary`),
  };
}

function validateRecentRepoEntry(raw: unknown, label: string): RecentRepoEntry {
  const obj = expectRecord(raw, label);
  return {
    worktreePath: expectNonEmptyString(obj.worktreePath, `${label}.worktreePath`),
    canonicalGitDirPath: expectNonEmptyString(
      obj.canonicalGitDirPath,
      `${label}.canonicalGitDirPath`,
    ),
    displayName: expectNonEmptyString(obj.displayName, `${label}.displayName`),
    lastOpenedAtMs: expectSafeInt(obj.lastOpenedAtMs, `${label}.lastOpenedAtMs`, 0),
  };
}

function validateBookmarkStoreSnapshot(
  raw: unknown,
  label: string,
): BookmarkStoreSnapshot {
  const obj = expectRecord(raw, label);
  return {
    schemaVersion: expectU32(obj.schemaVersion, `${label}.schemaVersion`, 1),
    folders: expectArray(obj.folders, `${label}.folders`).map((item, idx) =>
      validateBookmarkFolder(item, `${label}.folders[${idx}]`),
    ),
    bookmarks: expectArray(obj.bookmarks, `${label}.bookmarks`).map((item, idx) =>
      validateBookmarkEntry(item, `${label}.bookmarks[${idx}]`),
    ),
    recents: expectArray(obj.recents, `${label}.recents`).map((item, idx) =>
      validateRecentRepoEntry(item, `${label}.recents[${idx}]`),
    ),
  };
}

function validateBookmarkMutation(
  raw: unknown,
  label: string,
): BookmarkMutationRequest {
  const obj = expectRecord(raw, label);
  const kind = expectEnum(obj.kind, BOOKMARK_MUTATION_KINDS, `${label}.kind`);
  switch (kind) {
    case 'addBookmark':
      return {
        kind,
        name: expectNonEmptyString(obj.name, `${label}.name`),
        worktreePath: expectNonEmptyString(
          obj.worktreePath,
          `${label}.worktreePath`,
        ),
        folderId: expectNullableString(obj.folderId, `${label}.folderId`),
      };
    case 'updateBookmark':
      return {
        kind,
        bookmarkId: expectNonEmptyString(obj.bookmarkId, `${label}.bookmarkId`),
        name: expectNonEmptyString(obj.name, `${label}.name`),
        folderId: expectNullableString(obj.folderId, `${label}.folderId`),
      };
    case 'removeBookmark':
      return {
        kind,
        bookmarkId: expectNonEmptyString(obj.bookmarkId, `${label}.bookmarkId`),
      };
    case 'createFolder':
      return {
        kind,
        name: expectNonEmptyString(obj.name, `${label}.name`),
        parentId: expectNullableString(obj.parentId, `${label}.parentId`),
      };
    case 'renameFolder':
      return {
        kind,
        folderId: expectNonEmptyString(obj.folderId, `${label}.folderId`),
        name: expectNonEmptyString(obj.name, `${label}.name`),
      };
    case 'removeFolder':
      return {
        kind,
        folderId: expectNonEmptyString(obj.folderId, `${label}.folderId`),
      };
    case 'reorder':
      return {
        kind,
        folderIds: expectStringArray(obj.folderIds, `${label}.folderIds`),
        bookmarkIds: expectStringArray(obj.bookmarkIds, `${label}.bookmarkIds`),
      };
  }
}

function validateWindowFocusRequest(
  raw: unknown,
  label: string,
): WindowFocusRequest {
  const obj = expectRecord(raw, label);
  return {
    path: expectNonEmptyString(obj.path, `${label}.path`),
    preferredWindowLabel: expectNullableString(
      obj.preferredWindowLabel,
      `${label}.preferredWindowLabel`,
    ),
    requestId: expectNonEmptyString(obj.requestId, `${label}.requestId`),
  };
}

function validateWindowFocusResponse(
  raw: unknown,
  label: string,
): WindowFocusResponse {
  const obj = expectRecord(raw, label);
  const outcome = expectEnum(
    obj.outcome,
    WINDOW_FOCUS_OUTCOMES,
    `${label}.outcome`,
  );
  expect(isWindowFocusOutcome(outcome)).toBe(true);
  return {
    outcome,
    windowLabel: expectNonEmptyString(obj.windowLabel, `${label}.windowLabel`),
    repoId: expectNonEmptyString(obj.repoId, `${label}.repoId`),
    canonicalWorktreePath: expectNonEmptyString(
      obj.canonicalWorktreePath,
      `${label}.canonicalWorktreePath`,
    ),
    canonicalGitDirPath: expectNonEmptyString(
      obj.canonicalGitDirPath,
      `${label}.canonicalGitDirPath`,
    ),
    snapshot:
      obj.snapshot === null
        ? null
        : validateRepoSnapshot(obj.snapshot, `${label}.snapshot`),
  };
}

function validateCloneStreamFrame(raw: unknown, label: string): CloneStreamFrame {
  const obj = expectRecord(raw, label);
  expect(
    isCloneStreamFrame(raw),
    `${label} must satisfy runtime guard isCloneStreamFrame`,
  ).toBe(true);
  const kind = expectString(obj.kind, `${label}.kind`);
  const operationId = expectNonEmptyString(
    obj.operationId,
    `${label}.operationId`,
  );
  const seq = expectSafeInt(obj.seq, `${label}.seq`, 1);

  if (kind === 'progress') {
    const phase = expectEnum(obj.phase, CLONE_PHASES, `${label}.phase`);
    expect(isClonePhase(phase)).toBe(true);
    const percent = expectNullableSafeInt(obj.percent, `${label}.percent`, 0, 100);
    const received = expectNullableSafeInt(obj.received, `${label}.received`, 0);
    const total = expectNullableSafeInt(obj.total, `${label}.total`, 1);
    if (total === null) {
      expect(percent, `${label}.percent must be null when total is null`).toBeNull();
    } else if (received !== null) {
      expect(
        received,
        `${label}.received must be <= total`,
      ).toBeLessThanOrEqual(total);
    }
    return {
      kind,
      operationId,
      seq,
      phase,
      percent,
      received,
      total,
      message: expectNullableString(obj.message, `${label}.message`),
    };
  }
  if (kind === 'completed') {
    return {
      kind,
      operationId,
      seq,
      repoId: expectNonEmptyString(obj.repoId, `${label}.repoId`),
      worktreePath: expectNonEmptyString(
        obj.worktreePath,
        `${label}.worktreePath`,
      ),
      canonicalGitDirPath: expectNonEmptyString(
        obj.canonicalGitDirPath,
        `${label}.canonicalGitDirPath`,
      ),
      stateVersion: expectSafeInt(
        obj.stateVersion,
        `${label}.stateVersion`,
        MIN_EXPECTED_STATE_VERSION,
      ),
    };
  }
  if (kind === 'failed') {
    const cleanupStatus = expectEnum(
      obj.cleanupStatus,
      CLONE_CLEANUP_STATUSES,
      `${label}.cleanupStatus`,
    );
    expect(isCloneCleanupStatus(cleanupStatus)).toBe(true);
    return {
      kind,
      operationId,
      seq,
      error: validateGoldenCommandError(obj.error, `${label}.error`),
      cleanupStatus,
      retainedTempPath: expectNullableString(
        obj.retainedTempPath,
        `${label}.retainedTempPath`,
      ),
    };
  }
  if (kind === 'cancelled') {
    const cleanupStatus = expectEnum(
      obj.cleanupStatus,
      CLONE_CLEANUP_STATUSES,
      `${label}.cleanupStatus`,
    );
    expect(isCloneCleanupStatus(cleanupStatus)).toBe(true);
    return {
      kind,
      operationId,
      seq,
      cleanupStatus,
      retainedTempPath: expectNullableString(
        obj.retainedTempPath,
        `${label}.retainedTempPath`,
      ),
    };
  }
  throw new Error(`${label}.kind unexpected variant "${kind}"`);
}

function validateRepoIdentityStringField(
  raw: unknown,
  label: string,
): RepoIdentityStringField {
  const obj = expectRecord(raw, label);
  const origin = expectEnum(
    obj.origin,
    IDENTITY_VALUE_ORIGINS,
    `${label}.origin`,
  );
  expect(isIdentityValueOrigin(origin)).toBe(true);
  return {
    localValue: expectNullableString(obj.localValue, `${label}.localValue`),
    effectiveValue: expectNullableString(
      obj.effectiveValue,
      `${label}.effectiveValue`,
    ),
    origin,
  };
}

function validateRepoIdentityGpgSignField(
  raw: unknown,
  label: string,
): RepoIdentityGpgSignField {
  const obj = expectRecord(raw, label);
  const localSetting = expectEnum(
    obj.localSetting,
    GPG_SIGN_SETTINGS,
    `${label}.localSetting`,
  );
  const origin = expectEnum(
    obj.origin,
    IDENTITY_VALUE_ORIGINS,
    `${label}.origin`,
  );
  expect(isGpgSignSetting(localSetting)).toBe(true);
  expect(isIdentityValueOrigin(origin)).toBe(true);
  return {
    localSetting,
    effectiveEnabled: expectNullableBoolean(
      obj.effectiveEnabled,
      `${label}.effectiveEnabled`,
    ),
    origin,
  };
}

function validateRepoIdentitySnapshot(
  raw: unknown,
  label: string,
): RepoIdentitySnapshot {
  const obj = expectRecord(raw, label);
  return {
    repoId: expectNonEmptyString(obj.repoId, `${label}.repoId`),
    gitDirPath: expectNonEmptyString(obj.gitDirPath, `${label}.gitDirPath`),
    commonGitDirPath: expectNonEmptyString(
      obj.commonGitDirPath,
      `${label}.commonGitDirPath`,
    ),
    sharesGitDir: expectBoolean(obj.sharesGitDir, `${label}.sharesGitDir`),
    configVersion: expectNonEmptyString(
      obj.configVersion,
      `${label}.configVersion`,
    ),
    userName: validateRepoIdentityStringField(obj.userName, `${label}.userName`),
    userEmail: validateRepoIdentityStringField(
      obj.userEmail,
      `${label}.userEmail`,
    ),
    gpgSign: validateRepoIdentityGpgSignField(obj.gpgSign, `${label}.gpgSign`),
  };
}

function validateStringFieldPatch(raw: unknown, label: string): StringFieldPatch {
  const obj = expectRecord(raw, label);
  const op = expectEnum(obj.op, ['keep', 'set', 'clear'] as const, `${label}.op`);
  if (op === 'set') {
    return {
      op: 'set',
      value: expectNonEmptyString(obj.value, `${label}.value`),
    };
  }
  if (op === 'keep') {
    return { op: 'keep' };
  }
  return { op: 'clear' };
}

function validateGpgSignFieldPatch(
  raw: unknown,
  label: string,
): GpgSignFieldPatch {
  const obj = expectRecord(raw, label);
  const op = expectEnum(obj.op, ['keep', 'set', 'clear'] as const, `${label}.op`);
  if (op === 'set') {
    const value = expectEnum(obj.value, GPG_SIGN_SETTINGS, `${label}.value`);
    expect(isGpgSignSetting(value)).toBe(true);
    return { op: 'set', value };
  }
  if (op === 'keep') {
    return { op: 'keep' };
  }
  return { op: 'clear' };
}

function validateRepoIdentityFieldWriteResult(
  raw: unknown,
  label: string,
): RepoIdentityFieldWriteResult {
  const obj = expectRecord(raw, label);
  const field: RepoIdentityField = expectEnum(
    obj.field,
    REPO_IDENTITY_FIELDS,
    `${label}.field`,
  );
  expect(
    isRepoIdentityField(field),
    `${label}.field must satisfy isRepoIdentityField`,
  ).toBe(true);
  const gitConfigKey: RepoIdentityGitConfigKey = expectEnum(
    obj.gitConfigKey,
    ALLOWED_REPO_IDENTITY_GIT_KEYS,
    `${label}.gitConfigKey`,
  );
  expect(
    isAllowedRepoIdentityGitKey(gitConfigKey),
    `${label}.gitConfigKey must be in ALLOWED_REPO_IDENTITY_GIT_KEYS`,
  ).toBe(true);
  expect(gitConfigKey).toBe(REPO_IDENTITY_FIELD_TO_GIT_KEY[field]);
  const requestedOp: RepoIdentityPatchOp = expectEnum(
    obj.requestedOp,
    REPO_IDENTITY_PATCH_OPS,
    `${label}.requestedOp`,
  );
  expect(
    isRepoIdentityPatchOp(requestedOp),
    `${label}.requestedOp must satisfy isRepoIdentityPatchOp`,
  ).toBe(true);
  const succeeded = expectBoolean(obj.succeeded, `${label}.succeeded`);
  const error =
    obj.error === null
      ? null
      : validateGoldenCommandError(obj.error, `${label}.error`);
  if (succeeded) {
    expect(error, `${label}.error must be null when succeeded=true`).toBeNull();
  } else {
    expect(error, `${label}.error must be present when succeeded=false`).not.toBeNull();
  }
  return {
    field,
    gitConfigKey,
    requestedOp,
    succeeded,
    error,
  };
}

function validateRefAheadBehind(
  raw: unknown,
  label: string,
): RefAheadBehind | null {
  if (raw === null) {
    return null;
  }
  const obj = expectRecord(raw, label);
  return {
    ahead: expectU32(obj.ahead, `${label}.ahead`, 0),
    behind: expectU32(obj.behind, `${label}.behind`, 0),
    diverged: expectBoolean(obj.diverged, `${label}.diverged`),
  };
}

function validateRefEntry(raw: unknown, label: string): RefEntry {
  const obj = expectRecord(raw, label);
  const kind = expectEnum(obj.kind, REF_KINDS, `${label}.kind`);
  expect(isRefKind(kind)).toBe(true);
  const trackableBranchName =
    obj.trackableBranchName === undefined
      ? undefined
      : expectNullableString(
          obj.trackableBranchName,
          `${label}.trackableBranchName`,
        );
  return {
    fullName: expectNonEmptyString(obj.fullName, `${label}.fullName`),
    shortName: expectNonEmptyString(obj.shortName, `${label}.shortName`),
    kind,
    targetOid: expectNonEmptyString(obj.targetOid, `${label}.targetOid`),
    isHead: expectBoolean(obj.isHead, `${label}.isHead`),
    upstreamFullName: expectNullableString(
      obj.upstreamFullName,
      `${label}.upstreamFullName`,
    ),
    aheadBehind: validateRefAheadBehind(obj.aheadBehind, `${label}.aheadBehind`),
    remoteName: expectNullableString(obj.remoteName, `${label}.remoteName`),
    ...(trackableBranchName !== undefined ? { trackableBranchName } : {}),
  };
}

function validateRefTreeSnapshot(raw: unknown, label: string): RefTreeSnapshot {
  const obj = expectRecord(raw, label);
  return {
    repoId: expectNonEmptyString(obj.repoId, `${label}.repoId`),
    stateVersion: expectSafeInt(
      obj.stateVersion,
      `${label}.stateVersion`,
      MIN_EXPECTED_STATE_VERSION,
    ),
    headRef: expectNullableString(obj.headRef, `${label}.headRef`),
    headOid: expectNullableString(obj.headOid, `${label}.headOid`),
    dirty: expectBoolean(obj.dirty, `${label}.dirty`),
    lastFetchTimestampMs: expectNullableSafeInt(
      obj.lastFetchTimestampMs,
      `${label}.lastFetchTimestampMs`,
      0,
    ),
    localBranches: expectArray(obj.localBranches, `${label}.localBranches`).map(
      (item, idx) => validateRefEntry(item, `${label}.localBranches[${idx}]`),
    ),
    remoteBranches: expectArray(
      obj.remoteBranches,
      `${label}.remoteBranches`,
    ).map((item, idx) =>
      validateRefEntry(item, `${label}.remoteBranches[${idx}]`),
    ),
    tags: expectArray(obj.tags, `${label}.tags`).map((item, idx) =>
      validateRefEntry(item, `${label}.tags[${idx}]`),
    ),
  };
}

function validateCommitHistoryCursor(
  raw: unknown,
  label: string,
): CommitHistoryCursor {
  const obj = expectRecord(raw, label);
  return {
    lastOid: expectNonEmptyString(obj.lastOid, `${label}.lastOid`),
    lastCommitterTimestampSec: expectSafeInt(
      obj.lastCommitterTimestampSec,
      `${label}.lastCommitterTimestampSec`,
      Number.MIN_SAFE_INTEGER,
    ),
    offset: expectSafeInt(obj.offset, `${label}.offset`, 0),
  };
}

function validateCommitSummaryEntry(
  raw: unknown,
  label: string,
): CommitSummaryEntry {
  const obj = expectRecord(raw, label);
  return {
    oid: expectNonEmptyString(obj.oid, `${label}.oid`),
    shortOid: expectNonEmptyString(obj.shortOid, `${label}.shortOid`),
    subject: expectNonEmptyString(obj.subject, `${label}.subject`),
    authorName: expectNonEmptyString(obj.authorName, `${label}.authorName`),
    authorEmail: expectNonEmptyString(obj.authorEmail, `${label}.authorEmail`),
    authorTimestampSec: expectSafeInt(
      obj.authorTimestampSec,
      `${label}.authorTimestampSec`,
      Number.MIN_SAFE_INTEGER,
    ),
    committerTimestampSec: expectSafeInt(
      obj.committerTimestampSec,
      `${label}.committerTimestampSec`,
      Number.MIN_SAFE_INTEGER,
    ),
    parentOids: expectStringArray(obj.parentOids, `${label}.parentOids`),
    refBadges: expectStringArray(obj.refBadges, `${label}.refBadges`),
    isHead: expectBoolean(obj.isHead, `${label}.isHead`),
    isMerge: expectBoolean(obj.isMerge, `${label}.isMerge`),
    isRoot: expectBoolean(obj.isRoot, `${label}.isRoot`),
  };
}

function validateCommitParentSummary(
  raw: unknown,
  label: string,
): CommitParentSummary {
  const obj = expectRecord(raw, label);
  return {
    oid: expectNonEmptyString(obj.oid, `${label}.oid`),
    shortOid: expectNonEmptyString(obj.shortOid, `${label}.shortOid`),
    subject: expectNonEmptyString(obj.subject, `${label}.subject`),
  };
}

function validateCommitFileEntry(raw: unknown, label: string): CommitFileEntry {
  const obj = expectRecord(raw, label);
  return {
    repoPath: expectNonEmptyString(obj.repoPath, `${label}.repoPath`),
    displayPath: expectNonEmptyString(obj.displayPath, `${label}.displayPath`),
    oldPath: expectNullableString(obj.oldPath, `${label}.oldPath`),
    status: expectEnum(obj.status, FILE_CHANGE_STATUSES, `${label}.status`),
    additions: expectNullableU32(obj.additions, `${label}.additions`, 0),
    deletions: expectNullableU32(obj.deletions, `${label}.deletions`, 0),
  };
}

function validateDiffLine(raw: unknown, label: string): DiffLine {
  const obj = expectRecord(raw, label);
  return {
    kind: expectEnum(obj.kind, DIFF_LINE_KINDS, `${label}.kind`),
    hunkId: expectNonEmptyString(obj.hunkId, `${label}.hunkId`),
    oldLineNumber: expectNullableU32(obj.oldLineNumber, `${label}.oldLineNumber`, 1),
    newLineNumber: expectNullableU32(obj.newLineNumber, `${label}.newLineNumber`, 1),
    content: expectString(obj.content, `${label}.content`),
  };
}

function validateDiffChunkSlice(raw: unknown, label: string): DiffChunkSlice {
  const obj = expectRecord(raw, label);
  return {
    hunkId: expectNonEmptyString(obj.hunkId, `${label}.hunkId`),
    hunkIndex: expectU32(obj.hunkIndex, `${label}.hunkIndex`, 0),
    chunkIndex: expectU32(obj.chunkIndex, `${label}.chunkIndex`, 0),
    totalChunks: expectU32(obj.totalChunks, `${label}.totalChunks`, 1),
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
    width: expectU32(obj.width, `${label}.width`, 0),
    height: expectU32(obj.height, `${label}.height`, 0),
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

function validateDiffRequest(raw: unknown, label: string): DiffRequest {
  const obj = expectRecord(raw, label);
  const request: DiffRequest = {
    repoId: expectNonEmptyString(obj.repoId, `${label}.repoId`),
    repoPath: expectNonEmptyString(obj.repoPath, `${label}.repoPath`),
    basis: expectEnum(obj.basis, DIFF_BASES, `${label}.basis`),
    ignoreWhitespace: expectBoolean(
      obj.ignoreWhitespace,
      `${label}.ignoreWhitespace`,
    ),
    stateVersion: expectSafeInt(
      obj.stateVersion,
      `${label}.stateVersion`,
      MIN_EXPECTED_STATE_VERSION,
    ),
    indexVersion: expectSafeInt(obj.indexVersion, `${label}.indexVersion`, 0),
  };
  if ('requestId' in obj) {
    request.requestId = expectNullableString(obj.requestId, `${label}.requestId`);
  }
  if ('hunkIndex' in obj) {
    request.hunkIndex = expectNullableU32(obj.hunkIndex, `${label}.hunkIndex`, 0);
  }
  if ('chunkIndex' in obj) {
    request.chunkIndex = expectNullableU32(
      obj.chunkIndex,
      `${label}.chunkIndex`,
      0,
    );
  }
  if ('commitOid' in obj) {
    request.commitOid = expectNullableString(obj.commitOid, `${label}.commitOid`);
  }
  if ('parentOid' in obj) {
    request.parentOid = expectNullableString(obj.parentOid, `${label}.parentOid`);
  }
  return request;
}

function validateDiffResponse(raw: unknown, label: string): DiffResponse {
  const obj = expectRecord(raw, label);
  const response: DiffResponse = {
    repoId: expectNonEmptyString(obj.repoId, `${label}.repoId`),
    repoPath: expectNonEmptyString(obj.repoPath, `${label}.repoPath`),
    displayPath: expectNonEmptyString(obj.displayPath, `${label}.displayPath`),
    basis: expectEnum(obj.basis, DIFF_BASES, `${label}.basis`),
    kind: expectEnum(obj.kind, DIFF_KINDS, `${label}.kind`),
    stateVersion: expectSafeInt(
      obj.stateVersion,
      `${label}.stateVersion`,
      MIN_EXPECTED_STATE_VERSION,
    ),
    indexVersion: expectSafeInt(obj.indexVersion, `${label}.indexVersion`, 0),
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
    truncatedReasons: expectArray(
      obj.truncatedReasons,
      `${label}.truncatedReasons`,
    ).map((item, idx) =>
      expectEnum(item, DIFF_TRUNCATED_REASONS, `${label}.truncatedReasons[${idx}]`),
    ),
    oldMode: expectNullableString(obj.oldMode, `${label}.oldMode`),
    newMode: expectNullableString(obj.newMode, `${label}.newMode`),
    oldPath: expectNullableString(obj.oldPath, `${label}.oldPath`),
    newPath: expectNullableString(obj.newPath, `${label}.newPath`),
    hunkCount: expectU32(obj.hunkCount, `${label}.hunkCount`, 0),
    chunkIndex: expectU32(obj.chunkIndex, `${label}.chunkIndex`, 0),
    totalChunks: expectU32(obj.totalChunks, `${label}.totalChunks`, 1),
    offsetLines: expectSafeInt(obj.offsetLines, `${label}.offsetLines`, 0),
    offsetBytes: expectSafeInt(obj.offsetBytes, `${label}.offsetBytes`, 0),
    lines: expectArray(obj.lines, `${label}.lines`).map((item, idx) =>
      validateDiffLine(item, `${label}.lines[${idx}]`),
    ),
    chunks: expectArray(obj.chunks, `${label}.chunks`).map((item, idx) =>
      validateDiffChunkSlice(item, `${label}.chunks[${idx}]`),
    ),
    contentText: expectNullableString(obj.contentText, `${label}.contentText`),
    imageDiff: validateImageDiffMetadata(obj.imageDiff, `${label}.imageDiff`),
  };
  if ('requestId' in obj) {
    response.requestId = expectNullableString(
      obj.requestId,
      `${label}.requestId`,
    );
  }
  if ('commitOid' in obj) {
    response.commitOid = expectNullableString(
      obj.commitOid,
      `${label}.commitOid`,
    );
  }
  if ('parentOid' in obj) {
    response.parentOid = expectNullableString(
      obj.parentOid,
      `${label}.parentOid`,
    );
  }
  return response;
}

function validateSyncStreamFrame(raw: unknown, label: string): SyncStreamFrame {
  const obj = expectRecord(raw, label);
  expect(
    isSyncStreamFrame(raw),
    `${label} must satisfy runtime guard isSyncStreamFrame`,
  ).toBe(true);
  const kind = expectEnum(obj.kind, SYNC_FRAME_KINDS, `${label}.kind`);
  const operationId = expectNonEmptyString(
    obj.operationId,
    `${label}.operationId`,
  );
  const seq = expectSafeInt(obj.seq, `${label}.seq`, 1);

  switch (kind) {
    case 'progress':
      return {
        kind,
        operationId,
        seq,
        phase: expectNonEmptyString(obj.phase, `${label}.phase`),
        percent: expectNullableSafeInt(obj.percent, `${label}.percent`, 0, 100),
        message: expectNullableString(obj.message, `${label}.message`),
      };
    case 'authWaiting':
      return {
        kind,
        operationId,
        seq,
        promptHint: expectNullableString(obj.promptHint, `${label}.promptHint`),
      };
    case 'completed':
      return {
        kind,
        operationId,
        seq,
        stateVersion: expectSafeInt(
          obj.stateVersion,
          `${label}.stateVersion`,
          MIN_EXPECTED_STATE_VERSION,
        ),
      };
    case 'failed':
      return {
        kind,
        operationId,
        seq,
        error: validateGoldenCommandError(obj.error, `${label}.error`),
      };
    case 'cancelled':
      return {
        kind,
        operationId,
        seq,
      };
  }
}

describe('11P Shared M1.1 Golden Contract Fixtures Parity (Rust <-> TypeScript)', () => {
  it('locks all 41 top-level keys of m11-golden.json with version v11P-1 and integer bounds parity', () => {
    expect(MAX_JS_SAFE_INT).toBe(9_007_199_254_740_991);
    expect(MAX_U32).toBe(4_294_967_295);
    expect(MAX_HISTORY_PAGE_LIMIT).toBe(1000);
    expect(MIN_EXPECTED_STATE_VERSION).toBe(1);

    // 数值边界运行时守卫双向对齐断言
    expect(isSafeJsInt(MAX_JS_SAFE_INT)).toBe(true);
    expect(isSafeJsInt(MAX_JS_SAFE_INT + 1)).toBe(false);
    expect(isValidU32(0)).toBe(true);
    expect(isValidU32(MAX_U32)).toBe(true);
    expect(isValidU32(MAX_U32 + 1)).toBe(false);
    expect(isValidExpectedStateVersion(MIN_EXPECTED_STATE_VERSION)).toBe(true);
    expect(isValidExpectedStateVersion(0)).toBe(false);
    expect(isValidExpectedStateVersion(MAX_JS_SAFE_INT + 1)).toBe(false);

    const rawGolden = expectRecord(loadM11GoldenUnknown(), 'm11-golden.json');
    expect(expectNonEmptyString(rawGolden.version, 'm11-golden.version')).toBe(
      'v11P-1',
    );

    const actualKeys = Object.keys(rawGolden);
    const expectedSet = new Set<string>(EXPECTED_M11_GOLDEN_KEYS);
    const actualSet = new Set<string>(actualKeys);

    expect(actualKeys).toHaveLength(41);
    expect([...expectedSet].filter((key) => !actualSet.has(key))).toEqual([]);
    expect([...actualSet].filter((key) => !expectedSet.has(key))).toEqual([]);

    assertAllNumbersWithinJsSafeInt(rawGolden, 'm11-golden');
  });

  it('validates bookmarks, window focus, init, and clone contracts including terminal exclusivity and unknown-total percent guards', () => {
    const rawGolden = expectRecord(loadM11GoldenUnknown(), 'm11-golden.json');

    // 1. 书签快照与全部 7 种变更请求
    const bookmarkStore = validateBookmarkStoreSnapshot(
      rawGolden.bookmarkStore,
      'm11-golden.bookmarkStore',
    );
    expect(validateBookmarkStoreSnapshotContract(bookmarkStore)).toEqual({
      ok: true,
      errors: [],
    });
    expect(bookmarkStore.folders.length).toBeGreaterThanOrEqual(1);
    expect(bookmarkStore.bookmarks.length).toBeGreaterThanOrEqual(1);
    expect(bookmarkStore.recents.length).toBeGreaterThanOrEqual(1);

    const mutationsRaw = expectArray(
      rawGolden.bookmarkMutations,
      'm11-golden.bookmarkMutations',
    );
    const mutations = mutationsRaw.map((item, idx) =>
      validateBookmarkMutation(item, `m11-golden.bookmarkMutations[${idx}]`),
    );
    expect(new Set(mutations.map((m) => m.kind))).toEqual(
      new Set(BOOKMARK_MUTATION_KINDS),
    );

    // 2. 窗口聚焦请求与 3 种互斥结果（OpenedNew / FocusedExisting / ReservedConcurrent）
    validateWindowFocusRequest(
      rawGolden.windowFocusRequest,
      'm11-golden.windowFocusRequest',
    );
    const focusResponsesRaw = expectArray(
      rawGolden.windowFocusResponses,
      'm11-golden.windowFocusResponses',
    );
    expect(focusResponsesRaw).toHaveLength(3);
    const focusResponses = focusResponsesRaw.map((item, idx) =>
      validateWindowFocusResponse(
        item,
        `m11-golden.windowFocusResponses[${idx}]`,
      ),
    );
    expect(focusResponses.map((r) => r.outcome)).toEqual([
      'OpenedNew',
      'FocusedExisting',
      'ReservedConcurrent',
    ]);

    // 3. Init 请求与响应
    const initReqObj = expectRecord(
      rawGolden.initRepoRequest,
      'm11-golden.initRepoRequest',
    );
    const initRepoRequest: InitRepoRequest = {
      targetPath: expectNonEmptyString(
        initReqObj.targetPath,
        'initRepoRequest.targetPath',
      ),
      defaultBranch: expectNullableString(
        initReqObj.defaultBranch,
        'initRepoRequest.defaultBranch',
      ),
      operationId: expectNonEmptyString(
        initReqObj.operationId,
        'initRepoRequest.operationId',
      ),
    };
    expect(initRepoRequest.operationId.length).toBeGreaterThan(0);

    const initResObj = expectRecord(
      rawGolden.initRepoResponse,
      'm11-golden.initRepoResponse',
    );
    const initRepoResponse: InitRepoResponse = {
      repoId: expectNonEmptyString(initResObj.repoId, 'initRepoResponse.repoId'),
      worktreePath: expectNonEmptyString(
        initResObj.worktreePath,
        'initRepoResponse.worktreePath',
      ),
      gitDirPath: expectNonEmptyString(
        initResObj.gitDirPath,
        'initRepoResponse.gitDirPath',
      ),
      defaultBranch: expectNonEmptyString(
        initResObj.defaultBranch,
        'initRepoResponse.defaultBranch',
      ),
      snapshot: validateRepoSnapshot(
        initResObj.snapshot,
        'initRepoResponse.snapshot',
      ),
    };
    expect(initRepoResponse.snapshot.repoId).toBe(initRepoResponse.repoId);

    // 4. Clone 请求、流式帧序列（单终态互斥 + 未知总量不伪造百分比）与终态/取消响应
    const cloneReqObj = expectRecord(
      rawGolden.cloneRequest,
      'm11-golden.cloneRequest',
    );
    const cloneRequest: CloneRepoRequest = {
      remoteUrl: expectNonEmptyString(
        cloneReqObj.remoteUrl,
        'cloneRequest.remoteUrl',
      ),
      targetPath: expectNonEmptyString(
        cloneReqObj.targetPath,
        'cloneRequest.targetPath',
      ),
      branch: expectNullableString(cloneReqObj.branch, 'cloneRequest.branch'),
      authMode: expectEnum(
        cloneReqObj.authMode,
        SYNC_AUTH_MODES,
        'cloneRequest.authMode',
      ),
      operationId: expectNonEmptyString(
        cloneReqObj.operationId,
        'cloneRequest.operationId',
      ),
    };
    expect(isSyncAuthMode(cloneRequest.authMode)).toBe(true);
    expect(validateCloneRequest(cloneRequest)).toEqual({ ok: true, errors: [] });

    const cloneFramesRaw = expectArray(
      rawGolden.cloneFrames,
      'm11-golden.cloneFrames',
    );
    const cloneFrames = cloneFramesRaw.map((item, idx) =>
      validateCloneStreamFrame(item, `m11-golden.cloneFrames[${idx}]`),
    );

    const cloneSeqCheck = validateCloneStreamSequence(cloneFrames);
    expect(cloneSeqCheck).toEqual({ ok: true, errors: [] });

    // 按 operationId 分组校验 3 条流各自覆盖 completed / failed / cancelled 且未知总量绝不伪造百分比
    const groupedClone = new Map<string, CloneStreamFrame[]>();
    for (const frame of cloneFrames) {
      const list = groupedClone.get(frame.operationId) ?? [];
      list.push(frame);
      groupedClone.set(frame.operationId, list);
      if (frame.kind === 'progress' && frame.total === null) {
        expect(
          frame.percent,
          `${frame.operationId}#${frame.seq} must not forge percent when total is null`,
        ).toBeNull();
      }
    }
    expect([...groupedClone.keys()]).toEqual([
      'op-clone-completed',
      'op-clone-failed',
      'op-clone-cancelled',
    ]);
    for (const [opId, stream] of groupedClone.entries()) {
      const terminals = stream.filter((f) => isCloneTerminalFrame(f));
      expect(terminals, `${opId} must have exactly 1 terminal frame`).toHaveLength(
        1,
      );
      expect(
        isCloneTerminalFrame(stream[stream.length - 1]),
        `${opId} terminal frame must be last`,
      ).toBe(true);
    }

    const completedStream = groupedClone.get('op-clone-completed') ?? [];
    expect(completedStream.map((f) => f.kind)).toEqual([
      'progress',
      'progress',
      'completed',
    ]);
    const completedFirst = completedStream[0];
    if (completedFirst?.kind === 'progress') {
      expect(completedFirst.phase).toBe('Preparing');
      expect(completedFirst.percent).toBeNull();
      expect(completedFirst.received).toBeNull();
      expect(completedFirst.total).toBeNull();
    }
    const completedSecond = completedStream[1];
    if (completedSecond?.kind === 'progress') {
      expect(completedSecond.phase).toBe('Receiving');
      expect(completedSecond.percent).toBe(64);
      expect(completedSecond.received).toBe(64);
      expect(completedSecond.total).toBe(100);
    }

    const failedStream = groupedClone.get('op-clone-failed') ?? [];
    expect(failedStream.map((f) => f.kind)).toEqual(['progress', 'failed']);
    const failedFirst = failedStream[0];
    if (failedFirst?.kind === 'progress') {
      expect(failedFirst.percent).toBeNull();
      expect(failedFirst.received).toBe(12);
      expect(failedFirst.total).toBeNull();
    }
    const failedSecond = failedStream[1];
    if (failedSecond?.kind === 'failed') {
      expect(failedSecond.cleanupStatus).toBe('Cleaned');
      expect(failedSecond.retainedTempPath).toBeNull();
    }

    const cancelledStream = groupedClone.get('op-clone-cancelled') ?? [];
    expect(cancelledStream.map((f) => f.kind)).toEqual(['progress', 'cancelled']);
    const cancelledFirst = cancelledStream[0];
    if (cancelledFirst?.kind === 'progress') {
      expect(cancelledFirst.phase).toBe('CheckingOut');
      expect(cancelledFirst.percent).toBe(20);
      expect(cancelledFirst.received).toBe(20);
      expect(cancelledFirst.total).toBe(100);
    }
    const cancelledSecond = cancelledStream[1];
    if (cancelledSecond?.kind === 'cancelled') {
      expect(cancelledSecond.cleanupStatus).toBe('RetainedUncertain');
      expect(cancelledSecond.retainedTempPath).toBe(
        '/tmp/turret-clone-uncertain',
      );
    }

    const cloneResObj = expectRecord(
      rawGolden.cloneResponse,
      'm11-golden.cloneResponse',
    );
    const cloneResponse: CloneRepoResponse = {
      operationId: expectNonEmptyString(
        cloneResObj.operationId,
        'cloneResponse.operationId',
      ),
      terminalKind: expectEnum(
        cloneResObj.terminalKind,
        CLONE_TERMINAL_KINDS,
        'cloneResponse.terminalKind',
      ),
      repoId: expectNullableString(cloneResObj.repoId, 'cloneResponse.repoId'),
      worktreePath: expectNullableString(
        cloneResObj.worktreePath,
        'cloneResponse.worktreePath',
      ),
      cleanupStatus: expectEnum(
        cloneResObj.cleanupStatus,
        CLONE_CLEANUP_STATUSES,
        'cloneResponse.cleanupStatus',
      ),
      retainedTempPath: expectNullableString(
        cloneResObj.retainedTempPath,
        'cloneResponse.retainedTempPath',
      ),
    };
    expect(cloneResponse.terminalKind).toBe('completed');
    expect(cloneResponse.cleanupStatus).toBe('NotNeeded');
    expect(cloneResponse.retainedTempPath).toBeNull();

    const cloneCancelReqObj = expectRecord(
      rawGolden.cloneCancelRequest,
      'm11-golden.cloneCancelRequest',
    );
    const cloneCancelRequest: CloneCancelRequest = {
      operationId: expectNonEmptyString(
        cloneCancelReqObj.operationId,
        'cloneCancelRequest.operationId',
      ),
    };
    expect(cloneCancelRequest.operationId.length).toBeGreaterThan(0);

    const cloneCancelResObj = expectRecord(
      rawGolden.cloneCancelResponse,
      'm11-golden.cloneCancelResponse',
    );
    const cloneCancelResponse: CloneCancelResponse = {
      operationId: expectNonEmptyString(
        cloneCancelResObj.operationId,
        'cloneCancelResponse.operationId',
      ),
      accepted: expectBoolean(
        cloneCancelResObj.accepted,
        'cloneCancelResponse.accepted',
      ),
      alreadyTerminal: expectBoolean(
        cloneCancelResObj.alreadyTerminal,
        'cloneCancelResponse.alreadyTerminal',
      ),
      cleanupStatus: expectEnum(
        cloneCancelResObj.cleanupStatus,
        CLONE_CLEANUP_STATUSES,
        'cloneCancelResponse.cleanupStatus',
      ),
      retainedTempPath: expectNullableString(
        cloneCancelResObj.retainedTempPath,
        'cloneCancelResponse.retainedTempPath',
      ),
    };
    expect(cloneCancelResponse.operationId).toBe(cloneCancelRequest.operationId);

    // P1-07: Clone 取消终帧（op-clone-cancelled）与 cloneCancelResponse 的清理结果必须跨消息完全一致
    expect(cancelledSecond?.kind).toBe('cancelled');
    if (cancelledSecond?.kind === 'cancelled') {
      expect(cloneCancelResponse.operationId).toBe(cancelledSecond.operationId);
      expect(cloneCancelResponse.cleanupStatus).toBe(
        cancelledSecond.cleanupStatus,
      );
      expect(cloneCancelResponse.retainedTempPath).toBe(
        cancelledSecond.retainedTempPath,
      );
      expect(cloneCancelResponse.cleanupStatus).toBe('RetainedUncertain');
      expect(cloneCancelResponse.retainedTempPath).toBe(
        '/tmp/turret-clone-uncertain',
      );
    }
  });

  it('validates RepoIdentity strict 3-key allowlist, tri-state gpgSign, partial patch ops, and partial failure response', () => {
    const rawGolden = expectRecord(loadM11GoldenUnknown(), 'm11-golden.json');

    expect(ALLOWED_REPO_IDENTITY_GIT_KEYS).toEqual([
      'user.name',
      'user.email',
      'commit.gpgSign',
    ]);
    expect(GPG_SIGN_SETTINGS).toEqual(['Inherit', 'Enabled', 'Disabled']);

    const idReqObj = expectRecord(
      rawGolden.repoIdentityRequest,
      'm11-golden.repoIdentityRequest',
    );
    const repoIdentityRequest: RepoIdentityRequest = {
      repoId: expectNonEmptyString(idReqObj.repoId, 'repoIdentityRequest.repoId'),
    };
    expect(repoIdentityRequest.repoId.length).toBeGreaterThan(0);

    const snapshot = validateRepoIdentitySnapshot(
      rawGolden.repoIdentitySnapshot,
      'm11-golden.repoIdentitySnapshot',
    );
    expect(isGpgSignSetting(snapshot.gpgSign.localSetting)).toBe(true);

    const updateReqObj = expectRecord(
      rawGolden.repoIdentityUpdateRequest,
      'm11-golden.repoIdentityUpdateRequest',
    );
    const updateRequest: RepoIdentityUpdateRequest = {
      repoId: expectNonEmptyString(
        updateReqObj.repoId,
        'repoIdentityUpdateRequest.repoId',
      ),
      operationId: expectNonEmptyString(
        updateReqObj.operationId,
        'repoIdentityUpdateRequest.operationId',
      ),
      expectedConfigVersion: expectNonEmptyString(
        updateReqObj.expectedConfigVersion,
        'repoIdentityUpdateRequest.expectedConfigVersion',
      ),
      expectedCommonGitDirPath: expectNonEmptyString(
        updateReqObj.expectedCommonGitDirPath,
        'repoIdentityUpdateRequest.expectedCommonGitDirPath',
      ),
      userName: validateStringFieldPatch(
        updateReqObj.userName,
        'repoIdentityUpdateRequest.userName',
      ),
      userEmail: validateStringFieldPatch(
        updateReqObj.userEmail,
        'repoIdentityUpdateRequest.userEmail',
      ),
      gpgSign: validateGpgSignFieldPatch(
        updateReqObj.gpgSign,
        'repoIdentityUpdateRequest.gpgSign',
      ),
    };
    expect(validateRepoIdentityUpdateRequest(updateRequest)).toEqual({
      ok: true,
      errors: [],
    });
    expect(
      new Set([
        updateRequest.userName.op,
        updateRequest.userEmail.op,
        updateRequest.gpgSign.op,
      ]),
    ).toEqual(new Set(['set', 'clear', 'keep']));

    const updateResObj = expectRecord(
      rawGolden.repoIdentityUpdateResponse,
      'm11-golden.repoIdentityUpdateResponse',
    );
    const resultsRaw = expectArray(
      updateResObj.results,
      'repoIdentityUpdateResponse.results',
    );
    expect(resultsRaw).toHaveLength(3);
    const results = resultsRaw.map((item, idx) =>
      validateRepoIdentityFieldWriteResult(
        item,
        `repoIdentityUpdateResponse.results[${idx}]`,
      ),
    );
    const updateResponse: RepoIdentityUpdateResponse = {
      repoId: expectNonEmptyString(
        updateResObj.repoId,
        'repoIdentityUpdateResponse.repoId',
      ),
      operationId: expectNonEmptyString(
        updateResObj.operationId,
        'repoIdentityUpdateResponse.operationId',
      ),
      allSucceeded: expectBoolean(
        updateResObj.allSucceeded,
        'repoIdentityUpdateResponse.allSucceeded',
      ),
      results,
      snapshot: validateRepoIdentitySnapshot(
        updateResObj.snapshot,
        'repoIdentityUpdateResponse.snapshot',
      ),
    };

    expect(updateResponse.allSucceeded).toBe(false);
    expect(
      updateResponse.results.map((r) => [
        r.field,
        r.gitConfigKey,
        r.requestedOp,
        r.succeeded,
      ]),
    ).toEqual([
      ['userName', 'user.name', 'set', true],
      ['userEmail', 'user.email', 'keep', true],
      ['gpgSign', 'commit.gpgSign', 'clear', false],
    ]);
    expect(updateResponse.results[2].error).not.toBeNull();
  });

  it('validates refs, branch mutations, history cursor/merge/root commits, commit detail, amend baseline, and sync contracts', () => {
    const rawGolden = expectRecord(loadM11GoldenUnknown(), 'm11-golden.json');

    // 1. Refs 与分支操作请求/响应
    const listRefsObj = expectRecord(
      rawGolden.listRefsRequest,
      'm11-golden.listRefsRequest',
    );
    const listRefsRequest: ListRefsRequest = {
      repoId: expectNonEmptyString(listRefsObj.repoId, 'listRefsRequest.repoId'),
    };
    expect(listRefsRequest.repoId.length).toBeGreaterThan(0);

    const refTree = validateRefTreeSnapshot(
      rawGolden.refTreeSnapshot,
      'm11-golden.refTreeSnapshot',
    );
    expect(refTree.localBranches.some((b) => b.upstreamFullName !== null && b.aheadBehind !== null)).toBe(
      true,
    );
    expect(refTree.remoteBranches.length).toBeGreaterThanOrEqual(1);
    expect(refTree.tags.length).toBeGreaterThanOrEqual(1);

    const branchCreateObj = expectRecord(
      rawGolden.branchCreateRequest,
      'm11-golden.branchCreateRequest',
    );
    const branchCreateRequest: BranchCreateRequest = {
      repoId: expectNonEmptyString(branchCreateObj.repoId, 'branchCreateRequest.repoId'),
      name: expectNonEmptyString(branchCreateObj.name, 'branchCreateRequest.name'),
      startPoint: expectNullableString(
        branchCreateObj.startPoint,
        'branchCreateRequest.startPoint',
      ),
      checkoutAfterCreate: expectBoolean(
        branchCreateObj.checkoutAfterCreate,
        'branchCreateRequest.checkoutAfterCreate',
      ),
      trackUpstream:
        branchCreateObj.trackUpstream === undefined
          ? undefined
          : expectBoolean(
              branchCreateObj.trackUpstream,
              'branchCreateRequest.trackUpstream',
            ),
      operationId: expectNonEmptyString(
        branchCreateObj.operationId,
        'branchCreateRequest.operationId',
      ),
      expectedStateVersion: expectSafeInt(
        branchCreateObj.expectedStateVersion,
        'branchCreateRequest.expectedStateVersion',
        MIN_EXPECTED_STATE_VERSION,
      ),
    };
    expect(branchCreateRequest.name.length).toBeGreaterThan(0);
    expect(branchCreateRequest.trackUpstream).toBe(false);
    expect(validateBranchCreateRequest(branchCreateRequest)).toEqual({
      ok: true,
      errors: [],
    });

    // F1 契约正反向校验：trackUpstream 缺省按 false 放行，true 需携带远端起点，非 boolean 必须报错
    const legacyBranchCreate: BranchCreateRequest = {
      repoId: branchCreateRequest.repoId,
      name: branchCreateRequest.name,
      startPoint: branchCreateRequest.startPoint,
      checkoutAfterCreate: branchCreateRequest.checkoutAfterCreate,
      operationId: branchCreateRequest.operationId,
      expectedStateVersion: branchCreateRequest.expectedStateVersion,
    };
    expect(validateBranchCreateRequest(legacyBranchCreate)).toEqual({
      ok: true,
      errors: [],
    });
    expect(
      validateBranchCreateRequest({
        ...legacyBranchCreate,
        startPoint: 'refs/remotes/origin/feature/login',
        trackUpstream: true,
      }),
    ).toEqual({
      ok: true,
      errors: [],
    });
    // P2-01 & P2-03：词法合法的远端起点（含嵌套 HEAD 与含斜杠远端）须放行
    for (const validRemoteStart of [
      'refs/remotes/origin/main',
      'origin/feature/login',
      'refs/remotes/origin/feature/HEAD',
      'origin/feature/HEAD',
      'refs/remotes/team/sub/release/v2',
    ]) {
      expect(
        validateBranchCreateRequest({
          ...legacyBranchCreate,
          startPoint: validRemoteStart,
          trackUpstream: true,
        }),
        `valid trackUpstream startPoint "${validRemoteStart}" must pass`,
      ).toEqual({
        ok: true,
        errors: [],
      });
    }
    // R2-P2-01：直接读取共享金样 m11-golden.json.invalidTrackUpstreamStartPoints（含 Unicode C1 控制字符与 Unicode 空白），
    // 确保 TS 与 Rust 校验共享唯一真值集合且逐条一致拒绝
    const sharedInvalidStartsRaw = expectArray(
      rawGolden.invalidTrackUpstreamStartPoints,
      'm11-golden.invalidTrackUpstreamStartPoints',
    );
    const sharedInvalidStarts = sharedInvalidStartsRaw.map((item, idx) =>
      expectNullableString(
        item,
        `m11-golden.invalidTrackUpstreamStartPoints[${idx}]`,
      ),
    );
    expect(sharedInvalidStarts.length).toBeGreaterThanOrEqual(37);
    expect(sharedInvalidStarts).toContain('origin/a\u0080b');
    expect(sharedInvalidStarts).toContain('origin/a\u0085b');
    expect(sharedInvalidStarts).toContain('origin/a\u009fb');
    expect(sharedInvalidStarts).toContain('origin/a\u00a0b');
    expect(sharedInvalidStarts).toContain('origin/a\u3000b');
    for (const badStart of sharedInvalidStarts) {
      const res = validateBranchCreateRequest({
        ...legacyBranchCreate,
        startPoint: badStart,
        trackUpstream: true,
      });
      expect(
        res.ok,
        `invalid trackUpstream startPoint ${JSON.stringify(badStart)} must be rejected`,
      ).toBe(false);
    }
    for (const invalidTrackUpstream of ['yes', 1, null, {}]) {
      const invalidPayload: Record<string, unknown> = {
        ...legacyBranchCreate,
        startPoint: 'refs/remotes/origin/feature/login',
        trackUpstream: invalidTrackUpstream,
      };
      const res: M11ValidationResult = Reflect.apply(
        validateBranchCreateRequest,
        undefined,
        [invalidPayload],
      );
      expect(res.ok).toBe(false);
      expect(res.errors.some((msg: string) => msg.includes('trackUpstream'))).toBe(true);
    }

    const branchRenameObj = expectRecord(
      rawGolden.branchRenameRequest,
      'm11-golden.branchRenameRequest',
    );
    const branchRenameRequest: BranchRenameRequest = {
      repoId: expectNonEmptyString(branchRenameObj.repoId, 'branchRenameRequest.repoId'),
      oldName: expectNonEmptyString(branchRenameObj.oldName, 'branchRenameRequest.oldName'),
      newName: expectNonEmptyString(branchRenameObj.newName, 'branchRenameRequest.newName'),
      operationId: expectNonEmptyString(
        branchRenameObj.operationId,
        'branchRenameRequest.operationId',
      ),
      expectedStateVersion: expectSafeInt(
        branchRenameObj.expectedStateVersion,
        'branchRenameRequest.expectedStateVersion',
        MIN_EXPECTED_STATE_VERSION,
      ),
    };
    expect(branchRenameRequest.oldName).not.toBe(branchRenameRequest.newName);

    const branchDeleteObj = expectRecord(
      rawGolden.branchDeleteRequest,
      'm11-golden.branchDeleteRequest',
    );
    const branchDeleteRequest: BranchDeleteRequest = {
      repoId: expectNonEmptyString(branchDeleteObj.repoId, 'branchDeleteRequest.repoId'),
      name: expectNonEmptyString(branchDeleteObj.name, 'branchDeleteRequest.name'),
      force: expectBoolean(branchDeleteObj.force, 'branchDeleteRequest.force'),
      operationId: expectNonEmptyString(
        branchDeleteObj.operationId,
        'branchDeleteRequest.operationId',
      ),
      expectedStateVersion: expectSafeInt(
        branchDeleteObj.expectedStateVersion,
        'branchDeleteRequest.expectedStateVersion',
        MIN_EXPECTED_STATE_VERSION,
      ),
    };
    expect(branchDeleteRequest.name.length).toBeGreaterThan(0);

    const checkoutObj = expectRecord(
      rawGolden.checkoutRefRequest,
      'm11-golden.checkoutRefRequest',
    );
    const checkoutRefRequest: CheckoutRefRequest = {
      repoId: expectNonEmptyString(checkoutObj.repoId, 'checkoutRefRequest.repoId'),
      targetRef: expectNonEmptyString(
        checkoutObj.targetRef,
        'checkoutRefRequest.targetRef',
      ),
      intent: expectEnum(
        checkoutObj.intent,
        REF_SELECTION_INTENTS,
        'checkoutRefRequest.intent',
      ),
      operationId: expectNonEmptyString(
        checkoutObj.operationId,
        'checkoutRefRequest.operationId',
      ),
      expectedStateVersion: expectSafeInt(
        checkoutObj.expectedStateVersion,
        'checkoutRefRequest.expectedStateVersion',
        MIN_EXPECTED_STATE_VERSION,
      ),
    };
    expect(isRefSelectionIntent(checkoutRefRequest.intent)).toBe(true);
    // P2-10: checkoutRefRequest 写命令意图必须严格为 Checkout
    expect(checkoutRefRequest.intent).toBe('Checkout');
    expect(validateCheckoutRefRequest(checkoutRefRequest)).toEqual({
      ok: true,
      errors: [],
    });

    const mergeObj = expectRecord(
      rawGolden.mergeBranchRequest,
      'm11-golden.mergeBranchRequest',
    );
    const mergeBranchRequest: MergeBranchRequest = {
      repoId: expectNonEmptyString(mergeObj.repoId, 'mergeBranchRequest.repoId'),
      sourceRef: expectNonEmptyString(
        mergeObj.sourceRef,
        'mergeBranchRequest.sourceRef',
      ),
      noFastForward: expectBoolean(
        mergeObj.noFastForward,
        'mergeBranchRequest.noFastForward',
      ),
      operationId: expectNonEmptyString(
        mergeObj.operationId,
        'mergeBranchRequest.operationId',
      ),
      expectedStateVersion: expectSafeInt(
        mergeObj.expectedStateVersion,
        'mergeBranchRequest.expectedStateVersion',
        MIN_EXPECTED_STATE_VERSION,
      ),
    };
    expect(mergeBranchRequest.sourceRef.length).toBeGreaterThan(0);

    const rebaseObj = expectRecord(
      rawGolden.rebaseBranchRequest,
      'm11-golden.rebaseBranchRequest',
    );
    const rebaseBranchRequest: RebaseBranchRequest = {
      repoId: expectNonEmptyString(rebaseObj.repoId, 'rebaseBranchRequest.repoId'),
      ontoRef: expectNonEmptyString(rebaseObj.ontoRef, 'rebaseBranchRequest.ontoRef'),
      operationId: expectNonEmptyString(
        rebaseObj.operationId,
        'rebaseBranchRequest.operationId',
      ),
      expectedStateVersion: expectSafeInt(
        rebaseObj.expectedStateVersion,
        'rebaseBranchRequest.expectedStateVersion',
        MIN_EXPECTED_STATE_VERSION,
      ),
    };
    expect(rebaseBranchRequest.ontoRef.length).toBeGreaterThan(0);

    const branchOpResObj = expectRecord(
      rawGolden.branchOperationResponse,
      'm11-golden.branchOperationResponse',
    );
    const branchOpRes: BranchOperationResponse = {
      operationId: expectNonEmptyString(
        branchOpResObj.operationId,
        'branchOperationResponse.operationId',
      ),
      snapshot: validateRepoSnapshot(
        branchOpResObj.snapshot,
        'branchOperationResponse.snapshot',
      ),
      refs: validateRefTreeSnapshot(
        branchOpResObj.refs,
        'branchOperationResponse.refs',
      ),
    };
    expect(branchOpRes.snapshot.stateVersion).toBe(branchOpRes.refs.stateVersion);

    // 2. 历史游标、合并/普通/根提交与提交详情（P2-04 统一提交图 + P2-05 连续分页游标）
    const historyReqObj = expectRecord(
      rawGolden.commitHistoryRequest,
      'm11-golden.commitHistoryRequest',
    );
    const commitHistoryRequest: CommitHistoryRequest = {
      repoId: expectNonEmptyString(
        historyReqObj.repoId,
        'commitHistoryRequest.repoId',
      ),
      refName: expectNullableString(
        historyReqObj.refName,
        'commitHistoryRequest.refName',
      ),
      cursor:
        historyReqObj.cursor === null
          ? null
          : validateCommitHistoryCursor(
              historyReqObj.cursor,
              'commitHistoryRequest.cursor',
            ),
      limit: expectU32(
        historyReqObj.limit,
        'commitHistoryRequest.limit',
        1,
        MAX_HISTORY_PAGE_LIMIT,
      ),
      requestId: expectNonEmptyString(
        historyReqObj.requestId,
        'commitHistoryRequest.requestId',
      ),
    };
    expect(validateCommitHistoryRequest(commitHistoryRequest)).toEqual({
      ok: true,
      errors: [],
    });
    expect(commitHistoryRequest.cursor).toBeNull();
    expect(commitHistoryRequest.limit).toBe(3);

    const historyPageObj = expectRecord(
      rawGolden.commitHistoryPage,
      'm11-golden.commitHistoryPage',
    );
    const historyPage: CommitHistoryPage = {
      repoId: expectNonEmptyString(
        historyPageObj.repoId,
        'commitHistoryPage.repoId',
      ),
      refName: expectNullableString(
        historyPageObj.refName,
        'commitHistoryPage.refName',
      ),
      requestId: expectNonEmptyString(
        historyPageObj.requestId,
        'commitHistoryPage.requestId',
      ),
      stateVersion: expectSafeInt(
        historyPageObj.stateVersion,
        'commitHistoryPage.stateVersion',
        MIN_EXPECTED_STATE_VERSION,
      ),
      entries: expectArray(
        historyPageObj.entries,
        'commitHistoryPage.entries',
      ).map((item, idx) =>
        validateCommitSummaryEntry(item, `commitHistoryPage.entries[${idx}]`),
      ),
      nextCursor:
        historyPageObj.nextCursor === null
          ? null
          : validateCommitHistoryCursor(
              historyPageObj.nextCursor,
              'commitHistoryPage.nextCursor',
            ),
      hasMore: expectBoolean(historyPageObj.hasMore, 'commitHistoryPage.hasMore'),
    };
    expect(historyPage.entries).toHaveLength(3);
    expect(historyPage.entries.length).toBeLessThanOrEqual(
      commitHistoryRequest.limit,
    );

    // P2-05: 历史游标连续分页不变量（OID 互不重复、输入游标不重出、偏移单调累加不倒退、hasMore 与 nextCursor 逻辑自洽）
    expect(historyPage.requestId).toBe(commitHistoryRequest.requestId);
    expect(historyPage.stateVersion).toBe(refTree.stateVersion);
    const historyOids = historyPage.entries.map((entry) => entry.oid);
    expect(new Set(historyOids).size).toBe(historyOids.length);
    if (commitHistoryRequest.cursor !== null) {
      expect(historyOids).not.toContain(commitHistoryRequest.cursor.lastOid);
    }
    const prevOffset = commitHistoryRequest.cursor?.offset ?? 0;
    expect(historyPage.hasMore).toBe(historyPage.nextCursor !== null);
    expect(historyPage.hasMore).toBe(true);
    expect(historyPage.nextCursor).not.toBeNull();
    if (historyPage.nextCursor !== null) {
      const lastEntry = historyPage.entries[historyPage.entries.length - 1];
      expect(historyPage.nextCursor.lastOid).toBe(lastEntry.oid);
      expect(historyPage.nextCursor.lastCommitterTimestampSec).toBe(
        lastEntry.committerTimestampSec,
      );
      expect(historyPage.nextCursor.offset).toBe(
        prevOffset + historyPage.entries.length,
      );
      expect(historyPage.nextCursor.offset).toBeGreaterThan(prevOffset);
    }

    expect(
      historyPage.entries.some(
        (e) => e.isMerge && !e.isRoot && e.parentOids.length >= 2,
      ),
    ).toBe(true);
    expect(
      historyPage.entries.some(
        (e) => !e.isMerge && !e.isRoot && e.parentOids.length === 1,
      ),
    ).toBe(true);
    expect(
      historyPage.entries.some(
        (e) => e.isRoot && !e.isMerge && e.parentOids.length === 0,
      ),
    ).toBe(true);

    const detailReqObj = expectRecord(
      rawGolden.commitDetailRequest,
      'm11-golden.commitDetailRequest',
    );
    const commitDetailRequest: CommitDetailRequest = {
      repoId: expectNonEmptyString(
        detailReqObj.repoId,
        'commitDetailRequest.repoId',
      ),
      commitOid: expectNonEmptyString(
        detailReqObj.commitOid,
        'commitDetailRequest.commitOid',
      ),
      parentOid: expectNullableString(
        detailReqObj.parentOid,
        'commitDetailRequest.parentOid',
      ),
      requestId: expectNonEmptyString(
        detailReqObj.requestId,
        'commitDetailRequest.requestId',
      ),
    };
    expect(commitDetailRequest.commitOid.length).toBeGreaterThan(0);

    const detailResObj = expectRecord(
      rawGolden.commitDetailResponse,
      'm11-golden.commitDetailResponse',
    );
    const detailResponse: CommitDetailResponse = {
      repoId: expectNonEmptyString(
        detailResObj.repoId,
        'commitDetailResponse.repoId',
      ),
      requestId: expectNonEmptyString(
        detailResObj.requestId,
        'commitDetailResponse.requestId',
      ),
      commitOid: expectNonEmptyString(
        detailResObj.commitOid,
        'commitDetailResponse.commitOid',
      ),
      selectedParentOid: expectNullableString(
        detailResObj.selectedParentOid,
        'commitDetailResponse.selectedParentOid',
      ),
      parentOids: expectStringArray(
        detailResObj.parentOids,
        'commitDetailResponse.parentOids',
      ),
      parents: expectArray(
        detailResObj.parents,
        'commitDetailResponse.parents',
      ).map((item, idx) =>
        validateCommitParentSummary(item, `commitDetailResponse.parents[${idx}]`),
      ),
      subject: expectNonEmptyString(
        detailResObj.subject,
        'commitDetailResponse.subject',
      ),
      body: expectString(detailResObj.body, 'commitDetailResponse.body'),
      authorName: expectNonEmptyString(
        detailResObj.authorName,
        'commitDetailResponse.authorName',
      ),
      authorEmail: expectNonEmptyString(
        detailResObj.authorEmail,
        'commitDetailResponse.authorEmail',
      ),
      authorTimestampSec: expectSafeInt(
        detailResObj.authorTimestampSec,
        'commitDetailResponse.authorTimestampSec',
        Number.MIN_SAFE_INTEGER,
      ),
      committerName: expectNonEmptyString(
        detailResObj.committerName,
        'commitDetailResponse.committerName',
      ),
      committerEmail: expectNonEmptyString(
        detailResObj.committerEmail,
        'commitDetailResponse.committerEmail',
      ),
      committerTimestampSec: expectSafeInt(
        detailResObj.committerTimestampSec,
        'commitDetailResponse.committerTimestampSec',
        Number.MIN_SAFE_INTEGER,
      ),
      refBadges: expectStringArray(
        detailResObj.refBadges,
        'commitDetailResponse.refBadges',
      ),
      files: expectArray(detailResObj.files, 'commitDetailResponse.files').map(
        (item, idx) =>
          validateCommitFileEntry(item, `commitDetailResponse.files[${idx}]`),
      ),
    };
    expect(detailResponse.parents.map((p) => p.oid)).toEqual(
      detailResponse.parentOids,
    );
    expect(detailResponse.files.map((f) => f.status)).toEqual(
      expect.arrayContaining(['Modified', 'Added', 'Renamed']),
    );

    // 3. Amend 基准请求与响应
    const amendReqObj = expectRecord(
      rawGolden.amendBaselineRequest,
      'm11-golden.amendBaselineRequest',
    );
    const amendReq: AmendBaselineRequest = {
      repoId: expectNonEmptyString(
        amendReqObj.repoId,
        'amendBaselineRequest.repoId',
      ),
    };
    expect(amendReq.repoId.length).toBeGreaterThan(0);

    const amendResObj = expectRecord(
      rawGolden.amendBaselineResponse,
      'm11-golden.amendBaselineResponse',
    );
    const amendRes: AmendBaselineResponse = {
      repoId: expectNonEmptyString(
        amendResObj.repoId,
        'amendBaselineResponse.repoId',
      ),
      stateVersion: expectSafeInt(
        amendResObj.stateVersion,
        'amendBaselineResponse.stateVersion',
        MIN_EXPECTED_STATE_VERSION,
      ),
      indexVersion: expectSafeInt(
        amendResObj.indexVersion,
        'amendBaselineResponse.indexVersion',
        0,
      ),
      headOid: expectNonEmptyString(
        amendResObj.headOid,
        'amendBaselineResponse.headOid',
      ),
      parentOids: expectStringArray(
        amendResObj.parentOids,
        'amendBaselineResponse.parentOids',
      ),
      subject: expectNonEmptyString(
        amendResObj.subject,
        'amendBaselineResponse.subject',
      ),
      body: expectString(amendResObj.body, 'amendBaselineResponse.body'),
      isRootCommit: expectBoolean(
        amendResObj.isRootCommit,
        'amendBaselineResponse.isRootCommit',
      ),
      isMergeCommit: expectBoolean(
        amendResObj.isMergeCommit,
        'amendBaselineResponse.isMergeCommit',
      ),
      isPushedToUpstream: expectBoolean(
        amendResObj.isPushedToUpstream,
        'amendBaselineResponse.isPushedToUpstream',
      ),
      upstreamRef: expectNullableString(
        amendResObj.upstreamRef,
        'amendBaselineResponse.upstreamRef',
      ),
      canAmendMessageOnly: expectBoolean(
        amendResObj.canAmendMessageOnly,
        'amendBaselineResponse.canAmendMessageOnly',
      ),
    };
    expect(amendRes.isMergeCommit).toBe(amendRes.parentOids.length > 1);
    expect(amendRes.isRootCommit).toBe(amendRes.parentOids.length === 0);

    // P2-04: 跨消息统一提交图自洽校验（refTreeSnapshot / commitHistoryPage / commitDetailResponse / amendBaselineResponse）
    const mainBranch = refTree.localBranches.find(
      (branch) => branch.fullName === 'refs/heads/main',
    );
    const originMainBranch = refTree.remoteBranches.find(
      (branch) => branch.fullName === 'refs/remotes/origin/main',
    );
    const divergedBranch = refTree.localBranches.find(
      (branch) => branch.fullName === 'refs/heads/feature/diverged',
    );
    expect(originMainBranch?.targetOid).toBe(ORIGIN_MAIN_OID);
    expect(mainBranch?.targetOid).toBe(MAIN_HEAD_OID);
    expect(mainBranch?.isHead).toBe(true);
    expect(mainBranch?.upstreamFullName).toBe('refs/remotes/origin/main');
    expect(mainBranch?.aheadBehind).toEqual({
      ahead: 1,
      behind: 0,
      diverged: false,
    });
    expect(divergedBranch).toBeDefined();
    expect(divergedBranch?.shortName).toBe('feature/diverged');
    expect(divergedBranch?.aheadBehind).toEqual({
      ahead: 2,
      behind: 1,
      diverged: true,
    });

    const entryC = historyPage.entries.find((e) => e.oid === MAIN_HEAD_OID);
    const entryB = historyPage.entries.find((e) => e.oid === ORIGIN_MAIN_OID);
    const entryA = historyPage.entries.find((e) => e.oid === ROOT_COMMIT_OID);
    expect(entryC?.parentOids).toEqual([ORIGIN_MAIN_OID, FEAT_M11_OID]);
    expect(entryC?.refBadges).toEqual(['HEAD -> main']);
    expect(entryB?.refBadges).toEqual(['origin/main']);
    expect(entryA?.refBadges).toEqual(['tag: v1.0.0']);
    expect(detailResponse.commitOid).toBe(MAIN_HEAD_OID);
    expect(detailResponse.selectedParentOid).toBe(ORIGIN_MAIN_OID);
    expect(detailResponse.refBadges).toEqual(['HEAD -> main']);
    expect(amendRes.stateVersion).toBe(refTree.stateVersion);
    expect(amendRes.headOid).toBe(MAIN_HEAD_OID);
    expect(amendRes.parentOids).toEqual([ORIGIN_MAIN_OID, FEAT_M11_OID]);
    expect(amendRes.upstreamRef).toBe('refs/remotes/origin/main');
    expect(amendRes.isPushedToUpstream).toBe(false);

    // 4. Sync 请求（前台交互认证模式 + Pull 策略）、流式帧（全 5 种 kind）与终态响应
    const fetchObj = expectRecord(
      rawGolden.fetchRequest,
      'm11-golden.fetchRequest',
    );
    const fetchRequest: FetchRequest = {
      repoId: expectNonEmptyString(fetchObj.repoId, 'fetchRequest.repoId'),
      remoteName: expectNullableString(
        fetchObj.remoteName,
        'fetchRequest.remoteName',
      ),
      prune: expectBoolean(fetchObj.prune, 'fetchRequest.prune'),
      authMode: expectEnum(
        fetchObj.authMode,
        SYNC_AUTH_MODES,
        'fetchRequest.authMode',
      ),
      operationId: expectNonEmptyString(
        fetchObj.operationId,
        'fetchRequest.operationId',
      ),
      expectedStateVersion: expectSafeInt(
        fetchObj.expectedStateVersion,
        'fetchRequest.expectedStateVersion',
        MIN_EXPECTED_STATE_VERSION,
      ),
    };
    expect(fetchRequest.authMode).toBe('foregroundInteractive');
    expect(isSyncAuthMode(fetchRequest.authMode)).toBe(true);
    expect(validateFetchRequest(fetchRequest)).toEqual({ ok: true, errors: [] });

    const pullObj = expectRecord(rawGolden.pullRequest, 'm11-golden.pullRequest');
    const pullRequest: PullRequest = {
      repoId: expectNonEmptyString(pullObj.repoId, 'pullRequest.repoId'),
      remoteName: expectNullableString(
        pullObj.remoteName,
        'pullRequest.remoteName',
      ),
      branchName: expectNullableString(
        pullObj.branchName,
        'pullRequest.branchName',
      ),
      strategy: expectEnum(
        pullObj.strategy,
        PULL_STRATEGIES,
        'pullRequest.strategy',
      ),
      authMode: expectEnum(
        pullObj.authMode,
        SYNC_AUTH_MODES,
        'pullRequest.authMode',
      ),
      operationId: expectNonEmptyString(
        pullObj.operationId,
        'pullRequest.operationId',
      ),
      expectedStateVersion: expectSafeInt(
        pullObj.expectedStateVersion,
        'pullRequest.expectedStateVersion',
        MIN_EXPECTED_STATE_VERSION,
      ),
    };
    expect(pullRequest.strategy).toBe('rebase');
    expect(pullRequest.authMode).toBe('foregroundInteractive');
    expect(isPullStrategy(pullRequest.strategy)).toBe(true);
    expect(validatePullRequest(pullRequest)).toEqual({ ok: true, errors: [] });

    const pushObj = expectRecord(rawGolden.pushRequest, 'm11-golden.pushRequest');
    const pushRequest: PushRequest = {
      repoId: expectNonEmptyString(pushObj.repoId, 'pushRequest.repoId'),
      remoteName: expectNullableString(
        pushObj.remoteName,
        'pushRequest.remoteName',
      ),
      branchName: expectNullableString(
        pushObj.branchName,
        'pushRequest.branchName',
      ),
      setUpstream: expectBoolean(pushObj.setUpstream, 'pushRequest.setUpstream'),
      publish: expectBoolean(pushObj.publish, 'pushRequest.publish'),
      authMode: expectEnum(
        pushObj.authMode,
        SYNC_AUTH_MODES,
        'pushRequest.authMode',
      ),
      operationId: expectNonEmptyString(
        pushObj.operationId,
        'pushRequest.operationId',
      ),
      expectedStateVersion: expectSafeInt(
        pushObj.expectedStateVersion,
        'pushRequest.expectedStateVersion',
        MIN_EXPECTED_STATE_VERSION,
      ),
    };
    // P1-08: 前台 publish 必须使用 foregroundInteractive 认证模式
    expect(pushRequest.publish).toBe(true);
    expect(pushRequest.authMode).toBe('foregroundInteractive');
    expect(validatePushRequest(pushRequest)).toEqual({ ok: true, errors: [] });

    const syncFramesRaw = expectArray(
      rawGolden.syncFrames,
      'm11-golden.syncFrames',
    );
    const syncFrames = syncFramesRaw.map((item, idx) =>
      validateSyncStreamFrame(item, `m11-golden.syncFrames[${idx}]`),
    );
    expect(validateSyncStreamSequence(syncFrames)).toEqual({
      ok: true,
      errors: [],
    });
    expect(new Set(syncFrames.map((f) => f.kind))).toEqual(
      new Set(SYNC_FRAME_KINDS),
    );

    const syncByOp = new Map<string, SyncStreamFrame[]>();
    for (const frame of syncFrames) {
      const list = syncByOp.get(frame.operationId) ?? [];
      list.push(frame);
      syncByOp.set(frame.operationId, list);
    }
    expect([...syncByOp.keys()]).toEqual([
      'op-sync-completed',
      'op-sync-failed',
      'op-sync-cancelled',
    ]);
    for (const [opId, stream] of syncByOp.entries()) {
      let lastSeq = -1;
      for (const frame of stream) {
        expect(frame.seq, `${opId} seq must strictly increase`).toBeGreaterThan(
          lastSeq,
        );
        lastSeq = frame.seq;
      }
      const terminals = stream.filter((f) => isSyncTerminalFrame(f));
      expect(terminals, `${opId} must have at most 1 terminal`).toHaveLength(1);
      expect(
        isSyncTerminalFrame(stream[stream.length - 1]),
        `${opId} terminal frame must be at end`,
      ).toBe(true);
    }

    const syncResObj = expectRecord(
      rawGolden.syncOperationResponse,
      'm11-golden.syncOperationResponse',
    );
    const syncResponse: SyncOperationResponse = {
      operationId: expectNonEmptyString(
        syncResObj.operationId,
        'syncOperationResponse.operationId',
      ),
      snapshot: validateRepoSnapshot(
        syncResObj.snapshot,
        'syncOperationResponse.snapshot',
      ),
      refs: validateRefTreeSnapshot(
        syncResObj.refs,
        'syncOperationResponse.refs',
      ),
      rejectedNonFastForward: expectBoolean(
        syncResObj.rejectedNonFastForward,
        'syncOperationResponse.rejectedNonFastForward',
      ),
      hasConflicts: expectBoolean(
        syncResObj.hasConflicts,
        'syncOperationResponse.hasConflicts',
      ),
      diagnosticOutput: expectString(
        syncResObj.diagnosticOutput,
        'syncOperationResponse.diagnosticOutput',
      ),
    };
    expect(syncResponse.snapshot.stateVersion).toBe(
      syncResponse.refs.stateVersion,
    );
  });

  it('validates commitDiffRequests and commitDiffResponses for merge Parent 1/Parent 2 switching and root empty-tree diff', () => {
    const rawGolden = expectRecord(loadM11GoldenUnknown(), 'm11-golden.json');
    const requestsRaw = expectArray(
      rawGolden.commitDiffRequests,
      'm11-golden.commitDiffRequests',
    );
    const responsesRaw = expectArray(
      rawGolden.commitDiffResponses,
      'm11-golden.commitDiffResponses',
    );

    expect(requestsRaw).toHaveLength(3);
    expect(responsesRaw).toHaveLength(3);

    const requests = requestsRaw.map((item, idx) =>
      validateDiffRequest(item, `m11-golden.commitDiffRequests[${idx}]`),
    );
    const responses = responsesRaw.map((item, idx) =>
      validateDiffResponse(item, `m11-golden.commitDiffResponses[${idx}]`),
    );

    // 全部 3 条提交 Diff 请求必须通过 validateCommitDiffRequest 校验，并与响应一一对应
    for (let i = 0; i < 3; i += 1) {
      const req = requests[i];
      const res = responses[i];
      expect(req.basis).toBe('Commit');
      expect(res.basis).toBe('Commit');
      expect(validateCommitDiffRequest(req)).toEqual({ ok: true, errors: [] });

      expect(res.repoId).toBe(req.repoId);
      expect(res.repoPath).toBe(req.repoPath);
      expect(res.stateVersion).toBe(req.stateVersion);
      expect(res.indexVersion).toBe(req.indexVersion);
      expect(res.requestId).toBe(req.requestId);
      expect(res.ignoreWhitespace).toBe(req.ignoreWhitespace);
      expect(res.commitOid).toBe(req.commitOid);
      expect(res.parentOid).toBe(req.parentOid);
      expect(res.totalLines).toBe(res.lines.length);
      expect(res.totalBytes).toBe(
        res.lines.reduce(
          (sum, line) => sum + Buffer.byteLength(line.content, 'utf8'),
          0,
        ),
      );
      expect(res.maxLineChars).toBe(
        res.lines.reduce((max, line) => Math.max(max, line.content.length), 0),
      );
    }

    // [0] 与 [1]: 同一合并提交同一文件在 Parent 1 vs Parent 2 间切换，响应内容/指纹/Hunk 必须明显区分
    const [p1Req, p2Req, rootReq] = requests;
    const [p1Res, p2Res, rootRes] = responses;

    expect(p1Req.repoPath).toBe('src/lib/ipc.ts');
    expect(p1Req.commitOid).toBe(MAIN_HEAD_OID);
    expect(p1Req.parentOid).toBe(ORIGIN_MAIN_OID);

    expect(p2Req.repoPath).toBe('src/lib/ipc.ts');
    expect(p2Req.commitOid).toBe(MAIN_HEAD_OID);
    expect(p2Req.parentOid).toBe(FEAT_M11_OID);

    expect(p1Res.sourceFingerprint).not.toBe(p2Res.sourceFingerprint);
    expect(p1Res.lines).not.toEqual(p2Res.lines);
    expect(p1Res.lines[0]?.hunkId).not.toBe(p2Res.lines[0]?.hunkId);

    // [2]: 根提交相对空树（parentOid: null）的新增文件语义
    expect(rootReq.repoPath).toBe('README.md');
    expect(rootReq.commitOid).toBe(ROOT_COMMIT_OID);
    expect(rootReq.parentOid).toBeNull();
    expect(rootRes.commitOid).toBe(ROOT_COMMIT_OID);
    expect(rootRes.parentOid).toBeNull();
    expect(rootRes.oldMode).toBeNull();
    expect(rootRes.newMode).toBe('100644');
    expect(rootRes.lines.length).toBeGreaterThan(0);
    for (const line of rootRes.lines) {
      expect(line.kind).toBe('Addition');
      expect(line.oldLineNumber).toBeNull();
      expect(line.newLineNumber).not.toBeNull();
    }
  });

  it('validates openInEditorRequests and openInEditorResults from shared m11-golden.json without trimming whitespace or breaking gitraw/POSIX paths', () => {
    const rawGolden = expectRecord(loadM11GoldenUnknown(), 'm11-golden.json');
    const requestsRaw = expectArray(
      rawGolden.openInEditorRequests,
      'm11-golden.openInEditorRequests',
    );
    const resultsRaw = expectArray(
      rawGolden.openInEditorResults,
      'm11-golden.openInEditorResults',
    );

    expect(requestsRaw).toHaveLength(4);
    expect(resultsRaw).toHaveLength(4);

    for (let i = 0; i < requestsRaw.length; i += 1) {
      const reqObj = expectRecord(
        requestsRaw[i],
        `m11-golden.openInEditorRequests[${i}]`,
      );
      expect(validateOpenInEditorRequest(reqObj)).toEqual({
        ok: true,
        errors: [],
      });

      const req = {
        repoId: expectNonEmptyString(
          reqObj.repoId,
          `m11-golden.openInEditorRequests[${i}].repoId`,
        ),
        path: expectNonEmptyString(
          reqObj.path,
          `m11-golden.openInEditorRequests[${i}].path`,
        ),
      };
      const parsedRes = parseOpenInEditorResult(resultsRaw[i], req);
      expect(parsedRes.repoId).toBe(req.repoId);
      expect(parsedRes.path).toBe(req.path);
    }

    const firstReq = expectRecord(requestsRaw[0], 'openInEditorRequests[0]');
    expect(firstReq.path).toBe(' src/冲突 文件 .ts ');
    const secondReq = expectRecord(requestsRaw[1], 'openInEditorRequests[1]');
    expect(secondReq.path).toBe('gitraw:20');
    const thirdReq = expectRecord(requestsRaw[2], 'openInEditorRequests[2]');
    expect(thirdReq.path).toBe('gitraw:lit:gitraw:conflict.txt');
    const fourthReq = expectRecord(requestsRaw[3], 'openInEditorRequests[3]');
    expect(fourthReq.path).toBe('docs/file\\\\name.txt');
  });
});
