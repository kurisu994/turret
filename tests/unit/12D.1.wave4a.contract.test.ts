import fs from 'node:fs';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
  IPC_COMMANDS,
  createOperationIpcChannel,
  setIpcTransportAdapter,
  type BranchOperationResponse,
  type CommandError,
  type IpcTransportAdapter,
  type RefEntry,
  type RefTreeSnapshot,
  type RepoSnapshot,
  type SyncStreamFrame,
} from '../../src/lib/ipc';
import {
  repoCheckoutRef,
  validateCheckoutRefRequest,
} from '../../src/lib/ipc_m11';
import { createActivityController } from '../../src/components/toolbar/Activity.controller';
import {
  buildCheckoutDialogOptions,
  classifyCheckoutTargetRef,
  type BranchOpDialogState,
} from '../../src/app/branch-dialog-model';
import { createBranchDialogController } from '../../src/app/branch-dialog-controller';
import { createBranchWriteOperations } from '../../src/app/branch-write-operations';
import { createKeyboardFocusController } from '../../src/app/keyboard-focus-controller';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import { registerShellFallbackHandlers } from '../../src/app/shell-action-registration';
import { createShellViewNavigation } from '../../src/app/shell-view-navigation';
import { actionsStore } from '../../src/stores/actions.svelte';
import { createFocusStore } from '../../src/stores/focus.svelte';
import { repoStore } from '../../src/stores/repo.svelte';
import {
  TAG_KINDS,
  TAG_PUSH_REF_STATUSES,
  TAG_SIGNATURE_STATUSES,
  isTagKind,
  isTagPushRefStatus,
  isTagSignatureStatus,
  repoListRemotes,
  repoListTags,
  repoPrepareTagDeleteRemote,
  repoRemoteAdd,
  repoRemoteDelete,
  repoRemotePrune,
  repoRemoteRename,
  repoRemoteSetUrl,
  repoTagCreate,
  repoTagDeleteLocal,
  repoTagDeleteRemote,
  repoTagPush,
  validatePrepareTagDeleteRemoteRequest,
  validateRemoteAddRequest,
  validateRemoteDeleteRequest,
  validateRemoteListRequest,
  validateRemotePruneRequest,
  validateRemoteRenameRequest,
  validateRemoteSetUrlRequest,
  validateTagCreateRequest,
  validateTagDeleteLocalRequest,
  validateTagDeleteRemoteRequest,
  validateTagListRequest,
  validateTagPushRequest,
  type PrepareTagDeleteRemoteRequest,
  type PrepareTagDeleteRemoteResponse,
  type RemoteAddRequest,
  type RemoteEntry,
  type RemoteListResponse,
  type RemoteMutationResponse,
  type RemotePruneRequest,
  type RemotePruneResponse,
  type RemoteSetUrlRequest,
  type TagCreateRequest,
  type TagCreateResponse,
  type TagDeleteLocalResponse,
  type TagDeleteRemoteRequest,
  type TagDeleteRemoteResponse,
  type TagEntry,
  type TagListResponse,
  type TagPushRequest,
  type TagPushResponse,
} from '../../src/lib/ipc_m12';

const FIXTURE_PATH = path.resolve(
  __dirname,
  '../fixtures/contracts/ipc-commands.json',
);

const SHA1_A = 'a'.repeat(40);
const SHA1_B = 'b'.repeat(40);
const SHA256_C = 'c'.repeat(64);
const FP_D = 'd'.repeat(64);
const ENTRY_ID_E = 'e'.repeat(64);
const ZERO_40 = '0'.repeat(40);
const ZERO_64 = '0'.repeat(64);

function makeSampleSnapshot(stateVersion = 9): RepoSnapshot {
  return {
    repoId: 'repo-w4a',
    worktreePath: '/tmp/turret-w4a',
    gitDirPath: '/tmp/turret-w4a/.git',
    stateVersion,
    indexVersion: 2,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: SHA1_A,
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [],
    allowedActions: {
      hasStagedChanges: false,
      canCommit: false,
      canStage: false,
      canUnstage: false,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    },
  };
}

function makeSampleRefTree(stateVersion = 9): RefTreeSnapshot {
  return {
    repoId: 'repo-w4a',
    stateVersion,
    headRef: 'refs/heads/main',
    headOid: SHA1_A,
    dirty: false,
    lastFetchTimestampMs: null,
    localBranches: [],
    remoteBranches: [],
    tags: [],
  };
}

function makeSampleRemoteEntry(name = 'origin'): RemoteEntry {
  return {
    name,
    fetchUrls: ['https://example.com/org/repo.git'],
    pushUrls: ['https://example.com/org/repo.git'],
    pushUrlInherited: true,
    hasRedactedCredentials: false,
    fetchUrlEntries: [
      {
        entryId: ENTRY_ID_E,
        displayUrl: 'https://example.com/org/repo.git',
        hasRedactedCredentials: false,
        sourceScope: 'local',
        editable: true,
      },
    ],
    pushUrlEntries: [],
    configFingerprint: FP_D,
    trackingBranches: [`${name}/main`],
    upstreamLocalBranches: ['main'],
  };
}

function makeSampleTagEntry(name = 'v1.0.0'): TagEntry {
  return {
    name,
    fullName: `refs/tags/${name}`,
    kind: 'Annotated',
    objectOid: SHA1_B,
    targetOid: SHA1_A,
    targetType: 'commit',
    taggerName: 'Turret',
    taggerEmail: 'turret@example.com',
    taggerTimestampMs: 1700000000000,
    subject: 'Release v1.0.0',
    message: 'Release v1.0.0\n\n# kept comment',
    signatureStatus: 'Unsigned',
    signatureDetail: null,
  };
}

afterEach(() => {
  setIpcTransportAdapter(null);
});

describe('12D/12E M1.2 Wave 4A Remotes & Tags IPC Contract & Thin Wrappers', () => {
  it('aligns all 11 Wave 4A commands in ipc-commands.json with zero Cherry-pick entry', () => {
    const raw = JSON.parse(fs.readFileSync(FIXTURE_PATH, 'utf8')) as {
      version: string;
      commands: Array<{
        name: string;
        implementedInWave: string;
        argKeys: string[];
      }>;
    };

    expect(raw.commands).toHaveLength(66);
    const byName = new Map(raw.commands.map((c) => [c.name, c]));

    expect(
      raw.commands.some((c) => c.name.toLowerCase().includes('cherry_pick')),
    ).toBe(false);
    expect(
      Object.values(IPC_COMMANDS).some((c) =>
        c.toLowerCase().includes('cherry_pick'),
      ),
    ).toBe(false);

    const expectedWave4A: Array<[string, string, string[]]> = [
      ['repo_list_remotes', '12D.2', ['request']],
      ['repo_remote_add', '12D.1', ['request']],
      ['repo_remote_set_url', '12D.1', ['request']],
      ['repo_remote_rename', '12D.1', ['request']],
      ['repo_remote_delete', '12D.1', ['request']],
      ['repo_remote_prune', '12D.1', ['request', 'onEvent']],
      ['repo_list_tags', '12D.2', ['request']],
      ['repo_tag_create', '12E.1', ['request']],
      ['repo_tag_delete_local', '12E.1', ['request']],
      ['repo_tag_push', '12E.1', ['request', 'onEvent']],
      ['repo_prepare_tag_delete_remote', '12E.1', ['request']],
      ['repo_tag_delete_remote', '12E.1', ['request', 'onEvent']],
    ];

    for (const [name, wave, argKeys] of expectedWave4A) {
      expect(byName.get(name)).toEqual({
        name,
        implementedInWave: wave,
        argKeys,
      });
    }

    expect(TAG_KINDS).toEqual(['Lightweight', 'Annotated']);
    expect(isTagKind('Lightweight')).toBe(true);
    expect(isTagKind('Annotated')).toBe(true);
    expect(isTagKind('Signed')).toBe(false);

    expect(TAG_SIGNATURE_STATUSES).toEqual([
      'Unsigned',
      'SignedValid',
      'SignedInvalid',
      'SignedUntrusted',
      'SignedUnknownKey',
      'Unverified',
    ]);
    expect(isTagSignatureStatus('SignedValid')).toBe(true);
    expect(isTagSignatureStatus('Unknown')).toBe(false);

    expect(TAG_PUSH_REF_STATUSES).toEqual([
      'Created',
      'Updated',
      'Deleted',
      'UpToDate',
      'Rejected',
      'Failed',
      'Unknown',
    ]);
    expect(isTagPushRefStatus('Rejected')).toBe(true);
    expect(isTagPushRefStatus('Unknown')).toBe(true);
    expect(isTagPushRefStatus('Skipped')).toBe(false);
  });

  it('validates Remotes requests symmetrically with Rust backend rules', () => {
    expect(validateRemoteListRequest({ repoId: 'repo-w4a' }).ok).toBe(true);
    expect(validateRemoteListRequest({ repoId: '' }).ok).toBe(false);
    expect(validateRemoteListRequest({ repoId: 'repo-w4a', extra: 1 }).ok).toBe(
      false,
    );

    const validAdd: RemoteAddRequest = {
      repoId: 'repo-w4a',
      name: 'upstream',
      fetchUrl: 'https://github.com/org/repo.git',
      pushUrl: 'git@github.com:org/repo.git',
      operationId: 'op-rem-add',
      expectedStateVersion: 1,
    };
    expect(validateRemoteAddRequest(validAdd).ok).toBe(true);
    expect(
      validateRemoteAddRequest({
        ...validAdd,
        fetchUrl: 'ssh://git@github.com/org/repo.git',
      }).ok,
    ).toBe(true);

    // 拒绝参数注入、非法远端名与内嵌凭据 URL
    for (const badName of [
      '',
      '-origin',
      'origin ',
      'refs/remotes/origin',
      'origin..bad',
      'origin.lock',
      'https://example.com/a.git',
      'HEAD',
    ]) {
      expect(
        validateRemoteAddRequest({ ...validAdd, name: badName }).ok,
        `remote name "${badName}" must fail`,
      ).toBe(false);
    }

    for (const badUrl of [
      '',
      ' https://example.com/a.git',
      '-uhttps://example.com/a.git',
      'https://user:pass@example.com/a.git',
      'https://token@example.com/a.git',
      'https://example.com/a.git?access_token=tok123',
      'https://example.com/a.git?sig=secret_sig',
      'https://example.com/a.git?auth=secret_auth',
      'https://example.com/a.git?sas=secret_sas',
      'alice:secret@github.com:org/repo.git',
      'https://example.com/a.git\nmalicious',
    ]) {
      expect(
        validateRemoteAddRequest({ ...validAdd, fetchUrl: badUrl }).ok,
        `remote url "${badUrl}" must fail`,
      ).toBe(false);
    }

    // SetUrl：强校验 expectedConfigFingerprint、可选 entryId、互斥与至少一项变更
    const validReset: RemoteSetUrlRequest = {
      repoId: 'repo-w4a',
      name: 'origin',
      resetPushUrlToInherited: true,
      expectedConfigFingerprint: FP_D,
      expectedPushUrl: 'https://push.example.com/repo.git',
      operationId: 'op-rem-set',
      expectedStateVersion: 2,
    };
    expect(validateRemoteSetUrlRequest(validReset).ok).toBe(true);
    expect(
      validateRemoteSetUrlRequest({
        ...validReset,
        expectedConfigFingerprint: ZERO_64,
      }).ok,
    ).toBe(false);
    expect(
      validateRemoteSetUrlRequest({
        ...validReset,
        expectedConfigFingerprint: 'short',
      }).ok,
    ).toBe(false);
    expect(
      validateRemoteSetUrlRequest({
        ...validReset,
        targetFetchUrlEntryId: ENTRY_ID_E,
      }).ok,
    ).toBe(false);
    expect(
      validateRemoteSetUrlRequest({
        ...validReset,
        resetPushUrlToInherited: false,
        fetchUrl: 'https://example.com/new.git',
        targetFetchUrlEntryId: ENTRY_ID_E,
      }).ok,
    ).toBe(true);
    expect(
      validateRemoteSetUrlRequest({
        ...validReset,
        resetPushUrlToInherited: false,
      }).ok,
    ).toBe(false);
    expect(
      validateRemoteSetUrlRequest({
        ...validReset,
        pushUrl: 'https://push2.example.com/repo.git',
      }).ok,
    ).toBe(false);

    // Rename：禁止同名 + 必填指纹
    expect(
      validateRemoteRenameRequest({
        repoId: 'repo-w4a',
        oldName: 'origin',
        newName: 'primary',
        expectedConfigFingerprint: FP_D,
        operationId: 'op-rem-ren',
        expectedStateVersion: 2,
      }).ok,
    ).toBe(true);
    expect(
      validateRemoteRenameRequest({
        repoId: 'repo-w4a',
        oldName: 'origin',
        newName: 'origin',
        expectedConfigFingerprint: FP_D,
        operationId: 'op-rem-ren-same',
        expectedStateVersion: 2,
      }).ok,
    ).toBe(false);
    expect(
      validateRemoteRenameRequest({
        repoId: 'repo-w4a',
        oldName: 'origin',
        newName: 'primary',
        operationId: 'op-rem-ren-nofp',
        expectedStateVersion: 2,
      }).ok,
    ).toBe(false);

    expect(
      validateRemoteDeleteRequest({
        repoId: 'repo-w4a',
        name: 'upstream',
        expectedConfigFingerprint: FP_D,
        operationId: 'op-rem-del',
        expectedStateVersion: 2,
      }).ok,
    ).toBe(true);
    expect(
      validateRemoteDeleteRequest({
        repoId: 'repo-w4a',
        name: 'upstream',
        operationId: 'op-rem-del-nofp',
        expectedStateVersion: 2,
      }).ok,
    ).toBe(false);

    expect(
      validateRemotePruneRequest({
        repoId: 'repo-w4a',
        name: 'origin',
        expectedConfigFingerprint: FP_D,
        authMode: 'nonInteractive',
        operationId: 'op-rem-prune',
        expectedStateVersion: 2,
      }).ok,
    ).toBe(true);
    expect(
      validateRemotePruneRequest({
        repoId: 'repo-w4a',
        name: 'origin',
        expectedConfigFingerprint: FP_D,
        authMode: 'invalidMode',
        operationId: 'op-rem-prune-bad',
        expectedStateVersion: 2,
      }).ok,
    ).toBe(false);
  });

  it('validates Tags requests symmetrically with Rust backend rules', () => {
    expect(validateTagListRequest({ repoId: 'repo-w4a' }).ok).toBe(true);
    expect(
      validateTagListRequest({ repoId: 'repo-w4a', verifySignatures: true }).ok,
    ).toBe(true);
    expect(
      validateTagListRequest({ repoId: 'repo-w4a', verifySignatures: 'yes' })
        .ok,
    ).toBe(false);

    // W4A-R1-P1-08：refs/tags/* 标签检出必须强制携带确认目标 OID（省略或 null 均拒绝），普通分支检出保持可选兼容
    expect(
      validateCheckoutRefRequest({
        repoId: 'repo-w4a',
        targetRef: 'refs/tags/v1.0.0',
        intent: 'Checkout',
        operationId: 'op-co-tag',
        expectedStateVersion: 2,
        expectedTargetOid: SHA1_A,
      }).ok,
    ).toBe(true);
    expect(
      validateCheckoutRefRequest({
        repoId: 'repo-w4a',
        targetRef: 'refs/tags/v1.0.0',
        intent: 'Checkout',
        operationId: 'op-co-tag-omit',
        expectedStateVersion: 2,
      }).ok,
    ).toBe(false);
    expect(
      validateCheckoutRefRequest({
        repoId: 'repo-w4a',
        targetRef: 'refs/tags/v1.0.0',
        intent: 'Checkout',
        operationId: 'op-co-tag-null',
        expectedStateVersion: 2,
        expectedTargetOid: null,
      }).ok,
    ).toBe(false);
    expect(
      validateCheckoutRefRequest({
        repoId: 'repo-w4a',
        targetRef: 'refs/tags/v1.0.0',
        intent: 'Checkout',
        operationId: 'op-co-tag-bad',
        expectedStateVersion: 2,
        expectedTargetOid: ZERO_40,
      }).ok,
    ).toBe(false);
    expect(
      validateCheckoutRefRequest({
        repoId: 'repo-w4a',
        targetRef: 'refs/heads/main',
        intent: 'Checkout',
        operationId: 'op-co-branch-compat',
        expectedStateVersion: 2,
      }).ok,
    ).toBe(true);

    // W4A-R2-P1-05：准备删除远端标签只读探针请求对称校验
    const validPrepDelRem: PrepareTagDeleteRemoteRequest = {
      repoId: 'repo-w4a',
      remoteName: 'origin',
      tagName: 'v1.0.0',
      operationId: 'op-prep-del-rem-1',
    };
    expect(validatePrepareTagDeleteRemoteRequest(validPrepDelRem).ok).toBe(true);
    expect(
      validatePrepareTagDeleteRemoteRequest({
        ...validPrepDelRem,
        authMode: 'foregroundInteractive',
      }).ok,
    ).toBe(true);
    expect(
      validatePrepareTagDeleteRemoteRequest({
        ...validPrepDelRem,
        extraKey: true,
      }).ok,
    ).toBe(false);
    expect(
      validatePrepareTagDeleteRemoteRequest({
        ...validPrepDelRem,
        remoteName: '-origin',
      }).ok,
    ).toBe(false);
    expect(
      validatePrepareTagDeleteRemoteRequest({
        ...validPrepDelRem,
        tagName: 'refs/tags/v1.0.0',
      }).ok,
    ).toBe(false);
    expect(
      validatePrepareTagDeleteRemoteRequest({
        ...validPrepDelRem,
        authMode: 'badMode',
      }).ok,
    ).toBe(false);

    const validLight: TagCreateRequest = {
      repoId: 'repo-w4a',
      name: 'v1.0.0',
      targetRef: 'HEAD',
      expectedTargetOid: SHA1_A,
      kind: 'Lightweight',
      operationId: 'op-tag-light',
      expectedStateVersion: 1,
    };
    expect(validateTagCreateRequest(validLight).ok).toBe(true);
    expect(
      validateTagCreateRequest({ ...validLight, expectedTargetOid: undefined })
        .ok,
    ).toBe(false);
    expect(
      validateTagCreateRequest({ ...validLight, message: 'nope' }).ok,
    ).toBe(false);
    expect(validateTagCreateRequest({ ...validLight, sign: true }).ok).toBe(
      false,
    );
    expect(
      validateTagCreateRequest({ ...validLight, expectedTargetOid: ZERO_40 })
        .ok,
    ).toBe(false);

    const validSignedAnn: TagCreateRequest = {
      repoId: 'repo-w4a',
      name: 'release/v2.0.0',
      targetRef: SHA256_C,
      expectedTargetOid: SHA256_C,
      kind: 'Annotated',
      message: 'Release v2.0.0\n\n# kept comment\tline2',
      sign: true,
      signingKey: '/tmp/key.pub',
      operationId: 'op-tag-ann',
      expectedStateVersion: 2,
    };
    expect(validateTagCreateRequest(validSignedAnn).ok).toBe(true);
    expect(
      validateTagCreateRequest({ ...validSignedAnn, message: '   ' }).ok,
    ).toBe(false);
    expect(
      validateTagCreateRequest({ ...validSignedAnn, message: 'bad\0msg' }).ok,
    ).toBe(false);
    expect(
      validateTagCreateRequest({ ...validSignedAnn, sign: false }).ok,
    ).toBe(false);
    expect(
      validateTagCreateRequest({ ...validSignedAnn, signingKey: '-uBad' }).ok,
    ).toBe(false);

    for (const badTag of [
      '',
      '-v1',
      '+v1',
      'refs/tags/v1',
      'HEAD',
      'v1..v2',
      'v1:v2',
      'v1.lock',
    ]) {
      expect(
        validateTagCreateRequest({ ...validLight, name: badTag }).ok,
        `tag name "${badTag}" must fail`,
      ).toBe(false);
    }

    expect(
      validateTagDeleteLocalRequest({
        repoId: 'repo-w4a',
        name: 'v1.0.0',
        expectedObjectOid: SHA1_B,
        operationId: 'op-tdel',
        expectedStateVersion: 3,
      }).ok,
    ).toBe(true);
    expect(
      validateTagDeleteLocalRequest({
        repoId: 'repo-w4a',
        name: 'v1.0.0',
        operationId: 'op-tdel-no-oid',
        expectedStateVersion: 3,
      }).ok,
    ).toBe(false);

    expect(
      validateTagPushRequest({
        repoId: 'repo-w4a',
        remoteName: 'origin',
        expectedPushUrl: 'https://example.com/org/repo.git',
        mode: { kind: 'single', tagName: 'v1.0.0' },
        expectedTags: [{ tagName: 'v1.0.0', objectOid: SHA1_B }],
        authMode: 'foregroundInteractive',
        operationId: 'op-tpush-1',
        expectedStateVersion: 3,
      }).ok,
    ).toBe(true);
    expect(
      validateTagPushRequest({
        repoId: 'repo-w4a',
        remoteName: 'origin',
        expectedPushUrl: 'https://example.com/org/repo.git',
        mode: { kind: 'all' },
        expectedTags: [
          { tagName: 'v1.0.0', objectOid: SHA1_B },
          { tagName: 'v2.0.0', objectOid: SHA1_A },
        ],
        authMode: 'nonInteractive',
        operationId: 'op-tpush-all',
        expectedStateVersion: 3,
      }).ok,
    ).toBe(true);
    // W4A-R1-P1-15 共用负例：kind=all 附带 tagName 必须被拒绝
    expect(
      validateTagPushRequest({
        repoId: 'repo-w4a',
        remoteName: 'origin',
        expectedPushUrl: 'https://example.com/org/repo.git',
        mode: { kind: 'all', tagName: 'v1.0.0' },
        expectedTags: [{ tagName: 'v1.0.0', objectOid: SHA1_B }],
        authMode: 'nonInteractive',
        operationId: 'op-tpush-bad',
        expectedStateVersion: 3,
      }).ok,
    ).toBe(false);
    expect(
      validateTagPushRequest({
        repoId: 'repo-w4a',
        remoteName: 'origin',
        expectedPushUrl: 'https://example.com/org/repo.git',
        mode: { kind: 'all' },
        expectedTags: [],
        authMode: 'nonInteractive',
        operationId: 'op-tpush-empty',
        expectedStateVersion: 3,
      }).ok,
    ).toBe(false);
    expect(
      validateTagPushRequest({
        repoId: 'repo-w4a',
        remoteName: 'origin',
        expectedPushUrl: 'https://example.com/org/repo.git',
        mode: { kind: 'single', tagName: 'v1.0.0' },
        expectedTags: [{ tagName: 'v2.0.0', objectOid: SHA1_B }],
        authMode: 'nonInteractive',
        operationId: 'op-tpush-mismatch',
        expectedStateVersion: 3,
      }).ok,
    ).toBe(false);

    expect(
      validateTagDeleteRemoteRequest({
        repoId: 'repo-w4a',
        remoteName: 'origin',
        expectedPushUrl: 'https://example.com/org/repo.git',
        tagName: 'v1.0.0',
        expectedRemoteObjectOid: SHA1_B,
        authMode: 'nonInteractive',
        operationId: 'op-tdel-rem',
        expectedStateVersion: 3,
      }).ok,
    ).toBe(true);
    expect(
      validateTagDeleteRemoteRequest({
        repoId: 'repo-w4a',
        remoteName: 'origin',
        expectedPushUrl: 'https://user:secret@example.com/org/repo.git',
        tagName: 'v1.0.0',
        expectedRemoteObjectOid: SHA1_B,
        authMode: 'nonInteractive',
        operationId: 'op-tdel-rem-cred',
        expectedStateVersion: 3,
      }).ok,
    ).toBe(false);
    expect(
      validateTagDeleteRemoteRequest({
        repoId: 'repo-w4a',
        remoteName: 'origin',
        expectedPushUrl: 'https://example.com/org/repo.git',
        tagName: 'v1.0.0',
        expectedRemoteObjectOid: ZERO_40,
        authMode: 'nonInteractive',
        operationId: 'op-tdel-rem-zero',
        expectedStateVersion: 3,
      }).ok,
    ).toBe(false);
  });

  it('invokes all 11 thin wrappers with frozen payloads and enforces OperationIpcChannel binding on streaming commands', async () => {
    const calls: Array<{ command: string; args?: Record<string, unknown> }> =
      [];
    const adapter: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>) {
        calls.push({ command, args });
        if (command === IPC_COMMANDS.REPO_LIST_REMOTES) {
          const resp: RemoteListResponse = {
            repoId: 'repo-w4a',
            stateVersion: 9,
            remotes: [makeSampleRemoteEntry()],
          };
          return resp as T;
        }
        if (
          command === IPC_COMMANDS.REPO_REMOTE_ADD ||
          command === IPC_COMMANDS.REPO_REMOTE_SET_URL ||
          command === IPC_COMMANDS.REPO_REMOTE_RENAME ||
          command === IPC_COMMANDS.REPO_REMOTE_DELETE
        ) {
          const resp: RemoteMutationResponse = {
            operationId: 'op-rem',
            snapshot: makeSampleSnapshot(10),
            remotes: [makeSampleRemoteEntry('upstream')],
            affectedRemoteName: 'upstream',
            removedTrackingBranches: [],
            affectedUpstreamBranches: [],
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_REMOTE_PRUNE) {
          const resp: RemotePruneResponse = {
            operationId: 'op-prune-1',
            remoteName: 'origin',
            snapshot: makeSampleSnapshot(10),
            refs: makeSampleRefTree(10),
            remotes: [makeSampleRemoteEntry()],
            prunedTrackingBranches: ['origin/stale'],
            diagnosticOutput: '',
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_LIST_TAGS) {
          const resp: TagListResponse = {
            repoId: 'repo-w4a',
            stateVersion: 9,
            tags: [makeSampleTagEntry()],
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_TAG_CREATE) {
          const resp: TagCreateResponse = {
            operationId: 'op-tag-create',
            snapshot: makeSampleSnapshot(10),
            createdTagName: 'v1.0.0',
            createdTag: makeSampleTagEntry(),
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_TAG_DELETE_LOCAL) {
          const resp: TagDeleteLocalResponse = {
            operationId: 'op-tag-del-local',
            snapshot: makeSampleSnapshot(10),
            deletedTagName: 'v1.0.0',
            deletedObjectOid: SHA1_B,
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_TAG_PUSH) {
          const resp: TagPushResponse = {
            operationId: 'op-tag-push-1',
            remoteName: 'origin',
            snapshot: makeSampleSnapshot(10),
            refs: makeSampleRefTree(10),
            refResults: [
              {
                tagName: 'v1.0.0',
                remoteRef: 'refs/tags/v1.0.0',
                status: 'Created',
                reason: '[new tag]',
              },
            ],
            allSucceeded: true,
            hasRejected: false,
            diagnosticOutput: '',
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_PREPARE_TAG_DELETE_REMOTE) {
          const resp: PrepareTagDeleteRemoteResponse = {
            repoId: 'repo-w4a',
            operationId: 'op-prep-tag-del-rem-1',
            remoteName: 'origin',
            tagName: 'v1.0.0',
            remoteRef: 'refs/tags/v1.0.0',
            pushUrl: 'https://example.com/org/repo.git',
            displayPushUrl: 'https://example.com/org/repo.git',
            existsOnRemote: true,
            remoteObjectOid: SHA1_B,
            peeledTargetOid: SHA1_A,
            targetType: 'commit',
            configFingerprint: FP_D,
            stateVersion: 9,
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_TAG_DELETE_REMOTE) {
          const resp: TagDeleteRemoteResponse = {
            operationId: 'op-tag-del-rem-1',
            remoteName: 'origin',
            tagName: 'v1.0.0',
            remoteRef: 'refs/tags/v1.0.0',
            deleted: true,
            refResult: {
              tagName: 'v1.0.0',
              remoteRef: 'refs/tags/v1.0.0',
              status: 'Deleted',
              reason: '[deleted]',
            },
            snapshot: makeSampleSnapshot(10),
            refs: makeSampleRefTree(10),
            diagnosticOutput: '',
          };
          return resp as T;
        }
        throw new Error(`Unexpected command: ${command}`);
      },
    };
    setIpcTransportAdapter(adapter);

    await repoListRemotes({ repoId: 'repo-w4a' });
    await repoRemoteAdd({
      repoId: 'repo-w4a',
      name: 'upstream',
      fetchUrl: 'https://example.com/upstream.git',
      operationId: 'op-add',
      expectedStateVersion: 9,
    });
    await repoRemoteSetUrl({
      repoId: 'repo-w4a',
      name: 'upstream',
      resetPushUrlToInherited: true,
      expectedConfigFingerprint: FP_D,
      operationId: 'op-set',
      expectedStateVersion: 9,
    });
    await repoRemoteRename({
      repoId: 'repo-w4a',
      oldName: 'upstream',
      newName: 'backup',
      expectedConfigFingerprint: FP_D,
      operationId: 'op-ren',
      expectedStateVersion: 9,
    });
    await repoRemoteDelete({
      repoId: 'repo-w4a',
      name: 'backup',
      expectedConfigFingerprint: FP_D,
      operationId: 'op-del',
      expectedStateVersion: 9,
    });

    const pruneChannel = await createOperationIpcChannel<SyncStreamFrame>(
      'op-prune-1',
      () => {},
    );
    const pruneReq: RemotePruneRequest = {
      repoId: 'repo-w4a',
      name: 'origin',
      expectedConfigFingerprint: FP_D,
      authMode: 'nonInteractive',
      operationId: 'op-prune-1',
      expectedStateVersion: 9,
    };
    const pruneResp = await repoRemotePrune(pruneReq, pruneChannel);
    expect(pruneResp.prunedTrackingBranches).toEqual(['origin/stale']);
    pruneChannel.close();

    await repoListTags({ repoId: 'repo-w4a', verifySignatures: true });
    await repoTagCreate({
      repoId: 'repo-w4a',
      name: 'v1.0.0',
      targetRef: 'HEAD',
      expectedTargetOid: SHA1_A,
      kind: 'Annotated',
      message: 'Release v1.0.0',
      sign: false,
      operationId: 'op-tag-create',
      expectedStateVersion: 9,
    });
    await repoTagDeleteLocal({
      repoId: 'repo-w4a',
      name: 'v1.0.0',
      expectedObjectOid: SHA1_B,
      operationId: 'op-tag-del-local',
      expectedStateVersion: 9,
    });

    const pushChannel = await createOperationIpcChannel<SyncStreamFrame>(
      'op-tag-push-1',
      () => {},
    );
    const pushReq: TagPushRequest = {
      repoId: 'repo-w4a',
      remoteName: 'origin',
      expectedPushUrl: 'https://example.com/org/repo.git',
      mode: { kind: 'single', tagName: 'v1.0.0' },
      expectedTags: [{ tagName: 'v1.0.0', objectOid: SHA1_B }],
      authMode: 'nonInteractive',
      operationId: 'op-tag-push-1',
      expectedStateVersion: 9,
    };
    const pushResp = await repoTagPush(pushReq, pushChannel);
    expect(pushResp.allSucceeded).toBe(true);
    pushChannel.close();

    const prepDelRemResp = await repoPrepareTagDeleteRemote({
      repoId: 'repo-w4a',
      remoteName: 'origin',
      tagName: 'v1.0.0',
      operationId: 'op-prep-tag-del-rem-1',
      authMode: 'nonInteractive',
    });
    expect(prepDelRemResp.existsOnRemote).toBe(true);
    expect(prepDelRemResp.remoteObjectOid).toBe(SHA1_B);
    expect(prepDelRemResp.pushUrl).toBe('https://example.com/org/repo.git');

    const delRemChannel = await createOperationIpcChannel<SyncStreamFrame>(
      'op-tag-del-rem-1',
      () => {},
    );
    const delRemReq: TagDeleteRemoteRequest = {
      repoId: 'repo-w4a',
      remoteName: 'origin',
      expectedPushUrl: prepDelRemResp.pushUrl,
      tagName: 'v1.0.0',
      expectedRemoteObjectOid: prepDelRemResp.remoteObjectOid ?? SHA1_B,
      authMode: 'nonInteractive',
      operationId: 'op-tag-del-rem-1',
      expectedStateVersion: prepDelRemResp.stateVersion,
    };
    const delRemResp = await repoTagDeleteRemote(delRemReq, delRemChannel);
    expect(delRemResp.deleted).toBe(true);
    delRemChannel.close();

    expect(calls.map((c) => c.command)).toEqual([
      IPC_COMMANDS.REPO_LIST_REMOTES,
      IPC_COMMANDS.REPO_REMOTE_ADD,
      IPC_COMMANDS.REPO_REMOTE_SET_URL,
      IPC_COMMANDS.REPO_REMOTE_RENAME,
      IPC_COMMANDS.REPO_REMOTE_DELETE,
      IPC_COMMANDS.REPO_REMOTE_PRUNE,
      IPC_COMMANDS.REPO_LIST_TAGS,
      IPC_COMMANDS.REPO_TAG_CREATE,
      IPC_COMMANDS.REPO_TAG_DELETE_LOCAL,
      IPC_COMMANDS.REPO_TAG_PUSH,
      IPC_COMMANDS.REPO_PREPARE_TAG_DELETE_REMOTE,
      IPC_COMMANDS.REPO_TAG_DELETE_REMOTE,
    ]);

    // 通道 operationId 不匹配与已关闭通道均须在发送前拒绝（0 IPC）
    const mismatchChannel = await createOperationIpcChannel<SyncStreamFrame>(
      'other-op',
      () => {},
    );
    const countBefore = calls.length;
    await expect(
      repoRemotePrune(pruneReq, mismatchChannel),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    await expect(repoTagPush(pushReq, mismatchChannel)).rejects.toMatchObject({
      code: 'InvalidInput',
    });
    await expect(
      repoTagDeleteRemote(delRemReq, mismatchChannel),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    mismatchChannel.close();

    const closedChannel = await createOperationIpcChannel<SyncStreamFrame>(
      'op-tag-push-1',
      () => {},
    );
    closedChannel.close();
    await expect(repoTagPush(pushReq, closedChannel)).rejects.toMatchObject({
      code: 'InvalidInput',
    });
    expect(calls.length).toBe(countBefore);
  });

  it('W4A-R1-P1-08: binds confirmed peeled targetOid in real sidebar tag checkout caller and rejects missing expectedTargetOid', async () => {
    const dispatchedCheckouts: Array<{
      ref: string;
      options?: { rethrowError?: boolean; expectedTargetOid?: string | null };
    }> = [];

    const nav = createShellViewNavigation({
      getActiveView: () => 'history',
      setActiveView: () => {},
      setNotice: () => {},
      getHistoryRefName: () => null,
      setHistoryRefName: () => {},
      setSelectedCommitOid: () => {},
      getRepoRefs: () => null,
      loadRefsForActiveRepo: async () => null,
      executeCheckoutRef: async (ref, options) => {
        dispatchedCheckouts.push({ ref, options });
        return null;
      },
      getSelectedFilePath: () => null,
      setSelectedFilePath: () => {},
      setDiffBasis: () => {},
      isStagedStatus: () => false,
      isUnstagedStatus: () => false,
      setThemeModeState: () => {},
    });

    const tagEntry: RefEntry = {
      fullName: 'refs/tags/v1.2.3',
      shortName: 'v1.2.3',
      kind: 'Tag',
      targetOid: SHA1_A,
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
      trackableBranchName: null,
    };
    nav.handleSidebarCheckoutRef({
      entry: tagEntry,
      refName: 'refs/tags/v1.2.3',
      shortName: 'v1.2.3',
      intent: 'Checkout',
      source: 'double_click',
    });

    const branchEntry: RefEntry = {
      fullName: 'refs/heads/main',
      shortName: 'main',
      kind: 'LocalBranch',
      targetOid: SHA1_B,
      isHead: true,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
      trackableBranchName: null,
    };
    nav.handleSidebarCheckoutRef({
      entry: branchEntry,
      refName: 'refs/heads/main',
      shortName: 'main',
      intent: 'Checkout',
      source: 'double_click',
    });

    expect(dispatchedCheckouts).toEqual([
      {
        ref: 'refs/tags/v1.2.3',
        options: { rethrowError: false, expectedTargetOid: SHA1_A },
      },
      {
        ref: 'refs/heads/main',
        options: { rethrowError: false },
      },
    ]);

    // 直接调用 repoCheckoutRef 传入缺少 expectedTargetOid 的标签请求，必须在发送前拒绝（0 IPC）
    const calls: string[] = [];
    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        calls.push(command);
        throw new Error(`Unexpected IPC call: ${command}`);
      },
    });
    await expect(
      repoCheckoutRef({
        repoId: 'repo-w4a',
        targetRef: 'refs/tags/v1.2.3',
        intent: 'Checkout',
        operationId: 'op-co-tag-missing-oid',
        expectedStateVersion: 2,
      }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    expect(calls).toEqual([]);
  });

  it('W4A-R1-P1-08: Checkout dialog (native menu & shortcut) binds expectedTargetOid for tags, preserves local branch priority, and requires refresh when tag targetOid is missing', async () => {
    const repoId = 'repo-w4a-checkout-dialog';
    const commitMain = SHA1_A;
    const commitReleaseBranch = SHA1_B;
    const commitReleaseTag = '1'.repeat(40);
    const commitOnlyTag = '2'.repeat(40);

    const makeRefEntry = (overrides: Partial<RefEntry>): RefEntry => ({
      fullName: 'refs/heads/main',
      shortName: 'main',
      kind: 'LocalBranch',
      targetOid: commitMain,
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
      trackableBranchName: null,
      ...overrides,
    });

    const baseSnap: RepoSnapshot = {
      ...makeSampleSnapshot(11),
      repoId,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: commitMain,
    };

    let activeRefs: RefTreeSnapshot | null = {
      ...makeSampleRefTree(11),
      repoId,
      headRef: 'refs/heads/main',
      headOid: commitMain,
      localBranches: [
        makeRefEntry({
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: commitMain,
          isHead: true,
        }),
        makeRefEntry({
          fullName: 'refs/heads/release',
          shortName: 'release',
          kind: 'LocalBranch',
          targetOid: commitReleaseBranch,
          isHead: false,
        }),
      ],
      remoteBranches: [],
      tags: [
        makeRefEntry({
          fullName: 'refs/tags/release',
          shortName: 'release',
          kind: 'Tag',
          targetOid: commitReleaseTag,
        }),
        makeRefEntry({
          fullName: 'refs/tags/v2.0.0',
          shortName: 'v2.0.0',
          kind: 'Tag',
          targetOid: commitOnlyTag,
        }),
        makeRefEntry({
          fullName: 'refs/tags/v-broken-oid',
          shortName: 'v-broken-oid',
          kind: 'Tag',
          targetOid: ZERO_40,
        }),
      ],
    };

    repoStore.reset();
    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(baseSnap, { generation: gen });

    const invokedRequests: Array<{
      command: string;
      args?: Record<string, unknown>;
    }> = [];
    let currentStateVersion = 11;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        invokedRequests.push({ command, args });
        if (command === IPC_COMMANDS.REPO_CHECKOUT_REF) {
          currentStateVersion += 1;
          const req = (args?.request ?? {}) as {
            operationId?: string;
            targetRef?: string;
            expectedTargetOid?: string;
          };
          const isTag = req.targetRef?.startsWith('refs/tags/') === true;
          const nextSnap: RepoSnapshot = {
            ...baseSnap,
            stateVersion: currentStateVersion,
            headKind: isTag ? 'Detached' : 'Normal',
            headBranch: isTag ? null : 'release',
            headOid: req.expectedTargetOid ?? commitReleaseBranch,
          };
          const resp: BranchOperationResponse = {
            operationId: req.operationId ?? 'op-co',
            snapshot: nextSnap,
            refs: {
              ...(activeRefs ?? makeSampleRefTree(currentStateVersion)),
              stateVersion: currentStateVersion,
              headRef: isTag ? null : 'refs/heads/release',
              headOid: nextSnap.headOid,
            },
          };
          return resp as T;
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    });

    const activity = createActivityController({ activeRepoId: repoId });
    activity.syncRepoSnapshot?.(baseSnap, { setActive: true });
    const opState = createRepoOperationState();
    let activeDialog: BranchOpDialogState | null = null;

    const writeOps = createBranchWriteOperations({
      activityController: activity,
      sanitizeToolbarError: (e: CommandError) => e,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      repoOperationState: opState,
      setNotice: () => {},
      getHistoryRefName: () => null,
      setHistoryRefName: () => {},
      clearSelectedCommitOid: () => {},
      applyTransactionalRepoAndRefs: ({ snapshot }) => {
        repoStore.applySnapshot(snapshot, { generation: gen });
        return { snapshotApplied: true, refsApplied: true };
      },
      loadRefsForActiveRepo: async () => activeRefs,
      rescanRepoSnapshot: async () => repoStore.snapshot ?? baseSnap,
      switchToWorkingCopyView: () => {},
      closeAllBranchDialogs: () => {
        activeDialog = null;
      },
      clearBranchDefaultStartPoint: () => {},
    });

    const dialogCtrl = createBranchDialogController({
      guardBranchRecoveryBlocked: () => false,
      isAnyOperationBusy: () => false,
      isCanNewBranchNow: () => true,
      isCanCreateBranchFromExplicitRefNow: () => true,
      isCanCheckoutBranchNow: () => true,
      getActiveRepoRefs: () => activeRefs,
      getActiveLocalBranchNames: () =>
        activeRefs?.localBranches.map((b) => b.shortName) ?? [],
      getBranchOpDialog: () => activeDialog,
      setBranchOpDialog: (next) => {
        activeDialog = next;
      },
      getBranchCreateOpenToken: () => 0,
      resetBranchCreateDialogState: () => {},
      openBranchCreateDialogState: () => 1,
      setNotice: () => {},
      switchToWorkingCopyView: () => {},
      sanitizeToolbarError: (e) => e,
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      executeRenameBranch: async () => null,
      executeDeleteBranch: async () => null,
      executeMergeOrRebaseBranch: async () => ({
        ok: false,
        conflictTakeover: false,
      }),
      executeCheckoutRef: writeOps.executeCheckoutRef,
    });

    const makeFakeSubmitEvent = (): SubmitEvent =>
      ({ preventDefault: () => {} }) as SubmitEvent;

    // 1. 纯模型与分类校验：buildCheckoutDialogOptions 附带 targetOid，同名本地分支优先于同名标签
    const opts = buildCheckoutDialogOptions(activeRefs);
    const localRelease = classifyCheckoutTargetRef({
      targetRef: 'release',
      checkoutOptions: opts,
      headBranch: 'main',
      headKind: 'Normal',
      headOid: commitMain,
    });
    expect(localRelease.category).toBe('local');
    expect(localRelease.fullRef).toBe('refs/heads/release');
    expect(localRelease.targetOid).toBe(commitReleaseBranch);

    const exactTagRelease = classifyCheckoutTargetRef({
      targetRef: 'refs/tags/release',
      checkoutOptions: opts,
      headBranch: 'main',
      headKind: 'Normal',
      headOid: commitMain,
    });
    expect(exactTagRelease.category).toBe('tag');
    expect(exactTagRelease.fullRef).toBe('refs/tags/release');
    expect(exactTagRelease.targetOid).toBe(commitReleaseTag);

    // 2. 原生菜单动作（branch.checkout）打开 Checkout 弹窗，选中 refs/tags/release 提交 -> 携带 expectedTargetOid 通过校验并送达 IPC
    const unregisterShell = registerShellFallbackHandlers({
      getDiffViewMode: () => 'unified',
      setDiffViewMode: () => {},
      getIgnoreWhitespace: () => false,
      setIgnoreWhitespace: () => {},
      getSidebarVisible: () => true,
      setSidebarVisible: () => {},
      getSettingsOpen: () => false,
      setSettingsOpen: () => {},
      getRepoIdentitySaving: () => false,
      getOpenQuicklyOpen: () => false,
      openOpenQuicklyPanel: () => {},
      closeOpenQuicklyPanel: () => {},
      getShellNotice: () => null,
      setShellNotice: () => {},
      getSelectedFileEntry: () => null,
      getIsAnyOperationBusy: () => false,
      isModalOpen: () => activeDialog !== null,
      isWorkingCopyWriteBlocked: () => false,
      isSyncWriteBlocked: () => false,
      getActivePullStrategy: () => 'merge',
      getStageablePaths: () => [],
      getUnstageablePaths: () => [],
      switchToWorkingCopyView: () => {},
      switchToHistoryView: () => {},
      switchToBookmarksView: () => {},
      handleToggleAmendAction: async () => {},
      handleCommitAction: async () => {},
      runStageOrUnstagePaths: async () => {},
      runRepoOperationExit: async () => {},
      runSyncFetch: async () => {},
      runSyncPull: async () => {},
      runSyncPush: async () => {},
      openNewBranchDialog: () => {},
      openCheckoutBranchDialog: dialogCtrl.openCheckoutBranchDialog,
      openCloneDialogFromAction: () => {},
      minimizeNativeWindow: async () => {},
      flushAndCloseNativeWindow: async () => {},
    });

    const getDialog = (): BranchOpDialogState | null => activeDialog;

    try {
      const checkoutMenuHandler = actionsStore.getHandler('branch.checkout');
      expect(checkoutMenuHandler).toBeDefined();
      await checkoutMenuHandler?.({
        focusScope: 'working_copy',
        isTextInputFocused: false,
        hasRepo: true,
        hasSelection: false,
        hasStagedChanges: false,
        hasUnstagedChanges: false,
        hasActiveOperation: false,
        hasUpstream: false,
        isBusy: false,
      });
      const menuDialog = getDialog();
      expect(menuDialog?.kind).toBe('checkout');
      if (menuDialog?.kind === 'checkout') {
        activeDialog = { ...menuDialog, targetRef: 'refs/tags/release' };
      }
      await dialogCtrl.handleBranchOpDialogSubmit(makeFakeSubmitEvent());
      expect(getDialog()).toBeNull();
      expect(invokedRequests).toHaveLength(1);
      expect(invokedRequests[0].command).toBe(IPC_COMMANDS.REPO_CHECKOUT_REF);
      expect(invokedRequests[0].args?.request).toMatchObject({
        repoId,
        targetRef: 'refs/tags/release',
        intent: 'Checkout',
        expectedTargetOid: commitReleaseTag,
      });

      // 3. 键盘快捷键（Cmd+Shift+B）打开 Checkout 弹窗，手输无同名本地分支的短标签名 v2.0.0 -> 自动规范为 refs/tags/v2.0.0 并携带 targetOid
      const focusStore = createFocusStore();
      const kbCtrl = createKeyboardFocusController({
        focusStore,
        isModalOpen: () => getDialog() !== null,
        getKeyboardPlatform: () => 'macos',
        getActiveView: () => 'working_copy',
        getActiveToolbarController: () => null,
        getSelectedFileEntry: () => null,
        getAllowMessageOnlyAmendNow: () => false,
        getHasUpstream: () => false,
        getIsAnyOperationBusy: () => false,
        getCanFetchNow: () => true,
        getCanPullNow: () => true,
        getCanPushNow: () => true,
        getCanNewBranchNow: () => true,
        getCanCheckoutBranchNow: () => true,
        getCanCommitNow: () => false,
        getCanAiGenerateNow: () => false,
        getActivePullStrategy: () => 'merge',
        runSyncFetch: async () => {},
        runSyncPull: async () => {},
        runSyncPush: async () => {},
        openCloneDialogFromAction: () => {},
        switchToWorkingCopyView: () => {},
        switchToBookmarksView: () => {},
        switchToHistoryView: () => {},
        openNewBranchDialog: () => {},
        openCheckoutBranchDialog: dialogCtrl.openCheckoutBranchDialog,
        handleToggleAmendAction: async () => {},
        handleCommitAction: async () => {},
      });

      let shortcutPrevented = false;
      const fakeKeyEvent = {
        key: 'B',
        code: 'KeyB',
        metaKey: true,
        ctrlKey: false,
        altKey: false,
        shiftKey: true,
        get defaultPrevented() {
          return shortcutPrevented;
        },
        preventDefault() {
          shortcutPrevented = true;
        },
      } as KeyboardEvent;
      expect(
        kbCtrl.handleM11ShellShortcutFallback(fakeKeyEvent, 'working_copy', false),
      ).toBe(true);
      expect(shortcutPrevented).toBe(true);
      const shortcutDialog = getDialog();
      expect(shortcutDialog?.kind).toBe('checkout');
      if (shortcutDialog?.kind === 'checkout') {
        activeDialog = { ...shortcutDialog, targetRef: 'v2.0.0' };
      }
      await dialogCtrl.handleBranchOpDialogSubmit(makeFakeSubmitEvent());
      expect(getDialog()).toBeNull();
      expect(invokedRequests).toHaveLength(2);
      expect(invokedRequests[1].args?.request).toMatchObject({
        repoId,
        targetRef: 'refs/tags/v2.0.0',
        intent: 'Checkout',
        expectedTargetOid: commitOnlyTag,
      });

      // 4. 保留同名本地分支优先语义：手输短名 release 走本地分支（不附加标签 expectedTargetOid）
      dialogCtrl.openCheckoutBranchDialog();
      const localDialog = getDialog();
      expect(localDialog?.kind).toBe('checkout');
      if (localDialog?.kind === 'checkout') {
        activeDialog = { ...localDialog, targetRef: 'release' };
      }
      await dialogCtrl.handleBranchOpDialogSubmit(makeFakeSubmitEvent());
      expect(getDialog()).toBeNull();
      expect(invokedRequests).toHaveLength(3);
      const localReq = invokedRequests[2].args?.request as Record<string, unknown>;
      expect(localReq.targetRef).toBe('release');
      expect(localReq.expectedTargetOid).toBeUndefined();

      // 5. 同名本地分支 release 已是当前 HEAD 时：输入短名 release 被拦截为 already_head（0 IPC），而显式选 refs/tags/release 仍可携带标签 OID 检出
      activeRefs = {
        ...activeRefs,
        headRef: 'refs/heads/release',
        headOid: commitReleaseBranch,
        localBranches: activeRefs.localBranches.map((b) => ({
          ...b,
          isHead: b.shortName === 'release',
        })),
      };
      const countBeforeSameHead = invokedRequests.length;
      dialogCtrl.openCheckoutBranchDialog();
      const sameHeadDialog = getDialog();
      if (sameHeadDialog?.kind === 'checkout') {
        activeDialog = { ...sameHeadDialog, targetRef: 'release' };
      }
      await dialogCtrl.handleBranchOpDialogSubmit(makeFakeSubmitEvent());
      expect(invokedRequests).toHaveLength(countBeforeSameHead);
      const afterSameHeadDialog = getDialog();
      expect(afterSameHeadDialog?.kind).toBe('checkout');

      if (afterSameHeadDialog?.kind === 'checkout') {
        activeDialog = { ...afterSameHeadDialog, targetRef: 'refs/tags/release' };
      }
      await dialogCtrl.handleBranchOpDialogSubmit(makeFakeSubmitEvent());
      expect(getDialog()).toBeNull();
      expect(invokedRequests).toHaveLength(countBeforeSameHead + 1);
      expect(invokedRequests.at(-1)?.args?.request).toMatchObject({
        targetRef: 'refs/tags/release',
        expectedTargetOid: commitReleaseTag,
      });

      // 6. 目标标签在快照中缺失或 OID 无效（全零）时：弹窗要求刷新（StaleState），零 IPC 调用
      const countBeforeMissing = invokedRequests.length;
      for (const missingTarget of ['refs/tags/v-not-in-snapshot', 'refs/tags/v-broken-oid']) {
        dialogCtrl.openCheckoutBranchDialog();
        const missingDialog = getDialog();
        if (missingDialog?.kind === 'checkout') {
          activeDialog = { ...missingDialog, targetRef: missingTarget };
        }
        await dialogCtrl.handleBranchOpDialogSubmit(makeFakeSubmitEvent());
        expect(invokedRequests).toHaveLength(countBeforeMissing);
        const rejectedDialog = getDialog();
        expect(rejectedDialog?.kind).toBe('checkout');
        if (rejectedDialog?.kind === 'checkout') {
          expect(rejectedDialog.submitting).toBe(false);
          expect(rejectedDialog.error?.code).toBe('StaleState');
          expect(rejectedDialog.error?.message).toContain('刷新');
        }
      }
    } finally {
      unregisterShell();
      activity.dispose();
      repoStore.reset();
    }
  });

  it('W4A-R5-P1-02: 非 UTF-8 标签不可写列表身份被生产校验器拒绝，同 OID 真实 U+FFFD 标签正常可推', () => {
    const sharedOid = SHA1_A;
    const nonUtf8Entry = makeSampleTagEntry('[non-utf8:v-\\xe9]');
    nonUtf8Entry.objectOid = sharedOid;
    nonUtf8Entry.targetOid = sharedOid;
    const genuineFffdEntry = makeSampleTagEntry('v-\uFFFD');
    genuineFffdEntry.objectOid = sharedOid;
    genuineFffdEntry.targetOid = sharedOid;

    expect(nonUtf8Entry.name).not.toBe(genuineFffdEntry.name);
    expect(nonUtf8Entry.fullName).not.toBe(genuineFffdEntry.fullName);

    const nonUtf8Push = validateTagPushRequest({
      repoId: 'repo-1',
      remoteName: 'origin',
      expectedPushUrl: 'https://example.com/repo.git',
      mode: { kind: 'single', tagName: nonUtf8Entry.name },
      expectedTags: [
        { tagName: nonUtf8Entry.name, objectOid: nonUtf8Entry.objectOid },
      ],
      authMode: 'nonInteractive',
      operationId: 'op-r7-nonutf8-push',
      expectedStateVersion: 1,
    });
    expect(nonUtf8Push.ok).toBe(false);
    expect(nonUtf8Push.errors.some((msg) => msg.includes('tagName'))).toBe(
      true,
    );

    expect(
      validateTagDeleteLocalRequest({
        repoId: 'repo-1',
        name: nonUtf8Entry.name,
        expectedObjectOid: nonUtf8Entry.objectOid,
        operationId: 'op-r7-nonutf8-del-local',
        expectedStateVersion: 1,
      }).ok,
    ).toBe(false);
    expect(
      validatePrepareTagDeleteRemoteRequest({
        repoId: 'repo-1',
        remoteName: 'origin',
        tagName: nonUtf8Entry.name,
        operationId: 'op-r7-nonutf8-prep',
        authMode: 'nonInteractive',
      }).ok,
    ).toBe(false);
    expect(
      validateTagDeleteRemoteRequest({
        repoId: 'repo-1',
        remoteName: 'origin',
        expectedPushUrl: 'https://example.com/repo.git',
        tagName: nonUtf8Entry.name,
        expectedRemoteObjectOid: nonUtf8Entry.objectOid,
        authMode: 'nonInteractive',
        operationId: 'op-r7-nonutf8-del-remote',
        expectedStateVersion: 1,
      }).ok,
    ).toBe(false);

    const genuineFffdPush = validateTagPushRequest({
      repoId: 'repo-1',
      remoteName: 'origin',
      expectedPushUrl: 'https://example.com/repo.git',
      mode: { kind: 'single', tagName: genuineFffdEntry.name },
      expectedTags: [
        {
          tagName: genuineFffdEntry.name,
          objectOid: genuineFffdEntry.objectOid,
        },
      ],
      authMode: 'nonInteractive',
      operationId: 'op-r7-fffd-push',
      expectedStateVersion: 1,
    });
    expect(genuineFffdPush.ok).toBe(true);
    expect(Array.from(new TextEncoder().encode(genuineFffdEntry.name))).toEqual([
      0x76, 0x2d, 0xef, 0xbf, 0xbd,
    ]);
  });
});
