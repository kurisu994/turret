import fs from 'node:fs';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
  IPC_COMMANDS,
  createOperationIpcChannel,
  setIpcTransportAdapter,
  type IpcTransportAdapter,
  type RepoSnapshot,
  type SyncOperationResponse,
  type SyncStreamFrame,
} from '../../src/lib/ipc';
import {
  RESET_MODES,
  STASH_DROP_STATUSES,
  STASH_FILE_SOURCES,
  isResetMode,
  isStashDropStatus,
  isStashFileSource,
  repoForcePushWithLease,
  repoGetStashDetail,
  repoListStashes,
  repoResetCommit,
  repoRevertAbort,
  repoRevertCommit,
  repoRevertContinue,
  repoStashApply,
  repoStashDrop,
  repoStashPop,
  repoStashSave,
  validateForcePushWithLeaseRequest,
  validateResetCommitRequest,
  validateRevertAbortRequest,
  validateRevertCommitRequest,
  validateRevertContinueRequest,
  validateStashApplyRequest,
  validateStashDetailRequest,
  validateStashDropRequest,
  validateStashListRequest,
  validateStashPopRequest,
  validateStashSaveRequest,
  type ForcePushWithLeaseRequest,
  type ResetCommitRequest,
  type ResetCommitResponse,
  type RevertAbortRequest,
  type RevertCommitRequest,
  type RevertCommitResponse,
  type RevertContinueRequest,
  type StashApplyRequest,
  type StashDetailRequest,
  type StashDetailResponse,
  type StashDropRequest,
  type StashEntry,
  type StashListRequest,
  type StashListResponse,
  type StashMutationResponse,
  type StashPopRequest,
  type StashSaveRequest,
  type StashSaveResponse,
} from '../../src/lib/ipc_m12';

const FIXTURE_PATH = path.resolve(
  __dirname,
  '../fixtures/contracts/ipc-commands.json',
);

const SHA1_A = 'a'.repeat(40);
const SHA1_B = 'b'.repeat(40);
const SHA256_C = 'c'.repeat(64);
const SHA256_D = 'd'.repeat(64);
const ZERO_40 = '0'.repeat(40);
const ZERO_64 = '0'.repeat(64);

function makeSampleSnapshot(stateVersion = 7): RepoSnapshot {
  return {
    repoId: 'repo-1',
    worktreePath: '/tmp/turret-demo',
    gitDirPath: '/tmp/turret-demo/.git',
    stateVersion,
    indexVersion: 3,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: SHA1_B,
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

function makeSampleStashEntry(): StashEntry {
  return {
    stashOid: SHA1_A,
    index: 0,
    refName: 'stash@{0}',
    branchName: 'main',
    message: 'save-note',
    timestampMs: 1700000000000,
    baseCommitOid: SHA1_B,
    hasUntracked: true,
    hasIndexChanges: true,
    fileCount: 2,
  };
}

afterEach(() => {
  setIpcTransportAdapter(null);
});

describe('12C.1 M1.2 Wave 3A IPC Contract & Thin Wrappers', () => {
  it('aligns all 11 Wave 3A commands in ipc-commands.json and strictly excludes Cherry-pick', () => {
    const raw = JSON.parse(fs.readFileSync(FIXTURE_PATH, 'utf8')) as {
      version: string;
      commands: Array<{
        name: string;
        implementedInWave: string;
        argKeys: string[];
      }>;
    };

    expect(raw.commands).toHaveLength(63);
    const byName = new Map(raw.commands.map((c) => [c.name, c]));

    // 绝对排除任何 Cherry-pick 发起命令
    expect(
      raw.commands.some((c) => c.name.toLowerCase().includes('cherry_pick')),
    ).toBe(false);
    expect(
      Object.values(IPC_COMMANDS).some((c) =>
        c.toLowerCase().includes('cherry_pick'),
      ),
    ).toBe(false);

    const expectedWave3A: Array<[string, string, string[]]> = [
      ['repo_list_stashes', '12A.1', ['request']],
      ['repo_get_stash_detail', '12A.1', ['request']],
      ['repo_stash_save', '12B.2', ['request']],
      ['repo_stash_apply', '12B.2', ['request']],
      ['repo_stash_pop', '12B.2', ['request']],
      ['repo_stash_drop', '12B.2', ['request']],
      ['repo_revert_commit', '12C.1', ['request']],
      ['repo_revert_continue', '12C.1', ['request']],
      ['repo_revert_abort', '12C.1', ['request']],
      ['repo_reset_commit', '12C.1', ['request']],
      ['repo_force_push_with_lease', '12C.1', ['request', 'onEvent']],
    ];

    for (const [name, wave, argKeys] of expectedWave3A) {
      expect(byName.get(name)).toEqual({
        name,
        implementedInWave: wave,
        argKeys,
      });
    }

    expect(RESET_MODES).toEqual(['Soft', 'Mixed', 'Hard']);
    expect(isResetMode('Soft')).toBe(true);
    expect(isResetMode('Mixed')).toBe(true);
    expect(isResetMode('Hard')).toBe(true);
    expect(isResetMode('Keep')).toBe(false);

    expect(STASH_DROP_STATUSES).toEqual([
      'NotRequested',
      'Dropped',
      'Preserved',
      'Uncertain',
    ]);
    expect(isStashDropStatus('Dropped')).toBe(true);
    expect(isStashDropStatus('Unknown')).toBe(false);

    expect(STASH_FILE_SOURCES).toEqual(['Worktree', 'IndexOnly', 'Untracked']);
    expect(isStashFileSource('Worktree')).toBe(true);
    expect(isStashFileSource('IndexOnly')).toBe(true);
    expect(isStashFileSource('Untracked')).toBe(true);
    expect(isStashFileSource('Other')).toBe(false);
  });

  it('validates Stash read/write requests with optional booleans, strict tokens and non-zero OIDs', () => {
    const listReq: StashListRequest = { repoId: 'repo-1' };
    expect(validateStashListRequest(listReq).ok).toBe(true);
    expect(validateStashListRequest({ repoId: '' }).ok).toBe(false);
    expect(validateStashListRequest({ repoId: ' repo-1' }).ok).toBe(false);
    expect(validateStashListRequest({ repoId: 'repo-1', extra: 1 }).ok).toBe(
      false,
    );

    const detailReq: StashDetailRequest = {
      repoId: 'repo-1',
      expectedStashOid: SHA1_A,
      previewPath: 'src/lib.rs',
    };
    expect(validateStashDetailRequest(detailReq).ok).toBe(true);
    expect(
      validateStashDetailRequest({ ...detailReq, expectedStashOid: SHA256_C })
        .ok,
    ).toBe(true);
    for (const badOid of [
      '',
      'stash@{0}',
      '1234567',
      'z'.repeat(40),
      'HEAD',
      ZERO_40,
      ZERO_64,
    ]) {
      expect(
        validateStashDetailRequest({ ...detailReq, expectedStashOid: badOid })
          .ok,
      ).toBe(false);
    }
    expect(
      validateStashDetailRequest({
        ...detailReq,
        previewPath: '../escape.txt',
      }).ok,
    ).toBe(false);
    // W3A-R3-P1-13：previewSource 枚举校验及与 previewPath 的配对约束
    expect(
      validateStashDetailRequest({
        ...detailReq,
        previewSource: 'IndexOnly',
      }).ok,
    ).toBe(true);
    expect(
      validateStashDetailRequest({
        ...detailReq,
        previewSource: 'InvalidSource',
      }).ok,
    ).toBe(false);
    expect(
      validateStashDetailRequest({
        repoId: 'repo-1',
        expectedStashOid: SHA1_A,
        previewSource: 'IndexOnly',
      }).ok,
    ).toBe(false);

    // W3A-P1-15：StashSaveRequest 省略 includeUntracked 与 keepIndex 与 Rust #[serde(default)] 对称合法
    const saveDefaulted: StashSaveRequest = {
      repoId: 'repo-1',
      operationId: 'op-save-default',
      expectedStateVersion: 1,
      expectedIndexVersion: 1,
    };
    expect(validateStashSaveRequest(saveDefaulted).ok).toBe(true);

    const saveReq: StashSaveRequest = {
      repoId: 'repo-1',
      message: '临时保存',
      includeUntracked: true,
      keepIndex: false,
      operationId: 'op-save-1',
      expectedStateVersion: 1,
      expectedIndexVersion: 1,
    };
    expect(validateStashSaveRequest(saveReq).ok).toBe(true);
    expect(
      validateStashSaveRequest({ ...saveReq, message: 'bad\nline' }).ok,
    ).toBe(false);
    expect(
      validateStashSaveRequest({ ...saveReq, operationId: ' op-save-1 ' }).ok,
    ).toBe(false);
    expect(
      validateStashSaveRequest({ ...saveReq, expectedStateVersion: 0 }).ok,
    ).toBe(false);

    const applyReq: StashApplyRequest = {
      repoId: 'repo-1',
      expectedStashOid: SHA1_A,
      restoreIndex: false,
      operationId: 'op-apply-1',
      expectedStateVersion: 2,
      expectedIndexVersion: 1,
    };
    const popReq: StashPopRequest = {
      repoId: 'repo-1',
      expectedStashOid: SHA1_A,
      restoreIndex: true,
      operationId: 'op-pop-1',
      expectedStateVersion: 2,
      expectedIndexVersion: 1,
    };
    const dropReq: StashDropRequest = {
      repoId: 'repo-1',
      expectedStashOid: SHA1_A,
      operationId: 'op-drop-1',
      expectedStateVersion: 2,
      expectedIndexVersion: 1,
    };
    expect(validateStashApplyRequest(applyReq).ok).toBe(true);
    expect(validateStashPopRequest(popReq).ok).toBe(true);
    expect(validateStashDropRequest(dropReq).ok).toBe(true);
    expect(
      validateStashDropRequest({ ...dropReq, expectedStashOid: ZERO_40 }).ok,
    ).toBe(false);
  });

  it('validates Revert, Reset and ForcePushWithLease rejecting zero OIDs, path remotes and whitespace opIds', () => {
    const revertReq: RevertCommitRequest = {
      repoId: 'repo-1',
      targetCommitOid: SHA1_A,
      expectedHeadOid: SHA1_B,
      mainline: 1,
      noCommit: false,
      operationId: 'op-rev-1',
      expectedStateVersion: 3,
    };
    expect(validateRevertCommitRequest(revertReq).ok).toBe(true);
    expect(validateRevertCommitRequest({ ...revertReq, mainline: 0 }).ok).toBe(
      false,
    );
    expect(
      validateRevertCommitRequest({ ...revertReq, expectedHeadOid: ZERO_40 })
        .ok,
    ).toBe(false);

    const contReq: RevertContinueRequest = {
      repoId: 'repo-1',
      operationId: 'op-rev-cont',
      expectedStateVersion: 4,
      expectedIndexVersion: 2,
    };
    const abortReq: RevertAbortRequest = {
      repoId: 'repo-1',
      operationId: 'op-rev-abort',
      expectedStateVersion: 4,
    };
    expect(validateRevertContinueRequest(contReq).ok).toBe(true);
    expect(validateRevertAbortRequest(abortReq).ok).toBe(true);

    const resetReq: ResetCommitRequest = {
      repoId: 'repo-1',
      targetCommitOid: SHA1_A,
      mode: 'Hard',
      expectedHeadOid: SHA1_B,
      operationId: 'op-reset-1',
      expectedStateVersion: 5,
      expectedIndexVersion: 2,
    };
    expect(validateResetCommitRequest(resetReq).ok).toBe(true);
    expect(
      validateResetCommitRequest({ ...resetReq, mode: 'Unknown' }).ok,
    ).toBe(false);
    expect(
      validateResetCommitRequest({ ...resetReq, targetCommitOid: ZERO_64 }).ok,
    ).toBe(false);

    const forcePushReq: ForcePushWithLeaseRequest = {
      repoId: 'repo-1',
      remoteName: 'origin',
      expectedPushUrl: 'https://example.com/team/repo.git',
      localBranch: 'feature/lease',
      expectedLocalOid: SHA1_B,
      remoteRef: 'refs/heads/feature/lease',
      expectedRemoteOid: SHA1_A,
      authMode: 'foregroundInteractive',
      operationId: 'op-fpush-1',
      expectedStateVersion: 6,
    };
    expect(validateForcePushWithLeaseRequest(forcePushReq).ok).toBe(true);
    expect(
      validateForcePushWithLeaseRequest({
        ...forcePushReq,
        expectedLocalOid: SHA256_C,
        expectedRemoteOid: SHA256_D,
      }).ok,
    ).toBe(true);

    // W3A-P1-11：严格拒绝缺失、null、空串、短 OID、非 hex 与 40/64 位全零 OID
    for (const badOid of [
      '',
      'abc1234',
      'z'.repeat(40),
      ZERO_40,
      ZERO_64,
      null,
      undefined,
    ]) {
      expect(
        validateForcePushWithLeaseRequest({
          ...forcePushReq,
          expectedRemoteOid: badOid,
        }).ok,
      ).toBe(false);
      expect(
        validateForcePushWithLeaseRequest({
          ...forcePushReq,
          expectedLocalOid: badOid,
        }).ok,
      ).toBe(false);
    }

    // W3A-P0-07：拒绝本地路径、`.` 与 URL 冒充远端别名，拒绝缺失/带空白 expectedPushUrl
    for (const badRemote of [
      '--upload-pack=evil',
      '.',
      '..',
      './remote.git',
      '/tmp/remote.git',
      'file:///tmp/remote.git',
      'https://evil.example/repo.git',
    ]) {
      expect(
        validateForcePushWithLeaseRequest({
          ...forcePushReq,
          remoteName: badRemote,
        }).ok,
      ).toBe(false);
    }
    for (const badUrl of [
      '',
      '   ',
      ' https://example.com/a.git',
      'a\nb',
      'https://alice:secret@example.com/a.git',
      'https://alice@example.com/a.git',
      'ssh://alice:secret@example.com/a.git',
      'helper::https://alice:secret@example.com/a.git',
      'https://example.com/a.git?access_token=secret123',
      'https://example.com/a.git?token=secret123',
      'https://example.com/a.git?api_key=secret123',
      'https://example.com/a.git?password=secret123',
      'https://example.com/a.git?auth=secret123',
      'https://example.com/a.git?sig=secret123',
      'https://example.com/a.git?access%5Ftoken=secret123',
      'https://example.com/a.git#access_token=secret123',
      'https://CORP\\alice:secret@example.com/a.git',
      'https://CORP\\alice@example.com/a.git',
      'ssh://CORP\\alice:secret@example.com/a.git',
      'alice:secret@github.com:org/repo.git',
      'CORP\\alice:secret@github.com:org/repo.git',
    ]) {
      expect(
        validateForcePushWithLeaseRequest({
          ...forcePushReq,
          expectedPushUrl: badUrl,
        }).ok,
      ).toBe(false);
    }
    for (const okUrl of [
      'https://example.com/team/repo.git',
      'https://example.com/team/repo.git?ref=main&depth=1',
      'https://example.com/@scope/repo.git',
      'ssh://git@github.com/org/repo.git',
      'git@github.com:org/repo.git',
      'file:///tmp/user@host/bare.git',
    ]) {
      expect(
        validateForcePushWithLeaseRequest({
          ...forcePushReq,
          expectedPushUrl: okUrl,
        }).ok,
      ).toBe(true);
    }
    expect(
      validateForcePushWithLeaseRequest({
        ...forcePushReq,
        operationId: ' op-fpush-1',
      }).ok,
    ).toBe(false);

    // 拒绝非 refs/heads/ 目标与非法分支名
    for (const badRef of [
      '',
      'main',
      'refs/tags/v1.0.0',
      'refs/remotes/origin/main',
      'refs/heads/+main',
      'refs/heads/main:refs/heads/other',
      'refs/heads/*',
      '--force',
    ]) {
      expect(
        validateForcePushWithLeaseRequest({
          ...forcePushReq,
          remoteRef: badRef,
        }).ok,
      ).toBe(false);
    }
  });

  it('verifies realistic bidirectional DTO responses, frozen snapshots, and strict OperationIpcChannel guards', async () => {
    const snap = makeSampleSnapshot(8);
    const entry = makeSampleStashEntry();
    const responsesByCommand: Record<string, unknown> = {
      repo_list_stashes: {
        repoId: 'repo-1',
        stateVersion: 8,
        stashes: [entry],
      } satisfies StashListResponse,
      repo_get_stash_detail: {
        repoId: 'repo-1',
        stateVersion: 8,
        entry,
        files: [
          {
            repoPath: 'a.txt',
            displayPath: 'a.txt',
            status: 'Modified',
            isUntracked: false,
            isIndexOnly: true,
            additions: 2,
            deletions: 1,
          },
        ],
        preview: {
          repoPath: 'a.txt',
          displayPath: 'a.txt',
          isUntracked: false,
          isIndexOnly: true,
          isBinary: false,
          truncated: false,
          diffText: '@@ -1 +1 @@\n-old\n+new',
          totalLines: 3,
        },
      } satisfies StashDetailResponse,
      repo_stash_save: {
        operationId: 'op-s-save',
        snapshot: snap,
        createdStashOid: SHA1_A,
        identityUncertain: false,
        createdEntry: entry,
      } satisfies StashSaveResponse,
      repo_stash_apply: {
        operationId: 'op-s-apply',
        snapshot: snap,
        targetStashOid: SHA1_A,
        hasConflicts: false,
        stashPreserved: true,
        stashDropped: false,
        dropStatus: 'NotRequested',
        preservationUncertain: false,
      } satisfies StashMutationResponse,
      repo_stash_pop: {
        operationId: 'op-s-pop',
        snapshot: snap,
        targetStashOid: SHA1_A,
        hasConflicts: false,
        stashPreserved: false,
        stashDropped: true,
        dropStatus: 'Dropped',
        preservationUncertain: false,
      } satisfies StashMutationResponse,
      repo_stash_drop: {
        operationId: 'op-s-drop',
        snapshot: snap,
        targetStashOid: SHA1_A,
        hasConflicts: false,
        stashPreserved: false,
        stashDropped: true,
        dropStatus: 'Dropped',
        preservationUncertain: false,
      } satisfies StashMutationResponse,
      repo_revert_commit: {
        operationId: 'op-rev',
        snapshot: snap,
        hasConflicts: false,
        createdCommitOid: SHA1_B,
      } satisfies RevertCommitResponse,
      repo_revert_continue: {
        operationId: 'op-rev-cont',
        snapshot: snap,
        hasConflicts: false,
        createdCommitOid: SHA1_B,
      } satisfies RevertCommitResponse,
      repo_revert_abort: {
        operationId: 'op-rev-abort',
        snapshot: snap,
        hasConflicts: false,
        createdCommitOid: null,
      } satisfies RevertCommitResponse,
      repo_reset_commit: {
        operationId: 'op-reset',
        snapshot: snap,
        previousHeadOid: SHA1_B,
        newHeadOid: SHA1_A,
        mode: 'Mixed',
      } satisfies ResetCommitResponse,
      repo_force_push_with_lease: {
        operationId: 'op-fpush',
        snapshot: snap,
        refs: {
          repoId: 'repo-1',
          stateVersion: 8,
          headRef: 'refs/heads/main',
          headOid: SHA1_B,
          dirty: false,
          lastFetchTimestampMs: null,
          localBranches: [],
          remoteBranches: [],
          tags: [],
        },
        rejectedNonFastForward: false,
        hasConflicts: false,
        diagnosticOutput: '',
        refreshFailed: false,
        refreshError: null,
      } satisfies SyncOperationResponse,
    };

    const calls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const mockAdapter: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        // 模拟异步调度窗口，用于验证调用方篡改原对象不会影响已冻结请求快照
        await Promise.resolve();
        calls.push({ command, args });
        const payload = responsesByCommand[command];
        return JSON.parse(JSON.stringify(payload)) as T;
      },
    };
    setIpcTransportAdapter(mockAdapter);

    const listReq: StashListRequest = { repoId: 'repo-1' };
    const detailReq: StashDetailRequest = {
      repoId: 'repo-1',
      expectedStashOid: SHA1_A,
      previewPath: 'a.txt',
      previewSource: 'IndexOnly',
    };
    // 省略 includeUntracked / keepIndex，验证封装补齐 false
    const saveReq: StashSaveRequest = {
      repoId: 'repo-1',
      message: 'save-note',
      operationId: 'op-s-save',
      expectedStateVersion: 1,
      expectedIndexVersion: 1,
    };
    const applyReq: StashApplyRequest = {
      repoId: 'repo-1',
      expectedStashOid: SHA1_A,
      restoreIndex: false,
      operationId: 'op-s-apply',
      expectedStateVersion: 2,
      expectedIndexVersion: 1,
    };
    const popReq: StashPopRequest = {
      repoId: 'repo-1',
      expectedStashOid: SHA1_A,
      restoreIndex: false,
      operationId: 'op-s-pop',
      expectedStateVersion: 2,
      expectedIndexVersion: 1,
    };
    const dropReq: StashDropRequest = {
      repoId: 'repo-1',
      expectedStashOid: SHA1_A,
      operationId: 'op-s-drop',
      expectedStateVersion: 2,
      expectedIndexVersion: 1,
    };
    const revReq: RevertCommitRequest = {
      repoId: 'repo-1',
      targetCommitOid: SHA1_A,
      expectedHeadOid: SHA1_B,
      noCommit: false,
      operationId: 'op-rev',
      expectedStateVersion: 3,
    };
    const revContReq: RevertContinueRequest = {
      repoId: 'repo-1',
      operationId: 'op-rev-cont',
      expectedStateVersion: 4,
    };
    const revAbortReq: RevertAbortRequest = {
      repoId: 'repo-1',
      operationId: 'op-rev-abort',
      expectedStateVersion: 4,
    };
    const resetReq: ResetCommitRequest = {
      repoId: 'repo-1',
      targetCommitOid: SHA1_A,
      mode: 'Mixed',
      expectedHeadOid: SHA1_B,
      operationId: 'op-reset',
      expectedStateVersion: 5,
      expectedIndexVersion: 2,
    };
    const fpushReq: ForcePushWithLeaseRequest = {
      repoId: 'repo-1',
      remoteName: 'origin',
      expectedPushUrl: 'https://example.com/team/repo.git',
      localBranch: 'main',
      expectedLocalOid: SHA1_B,
      remoteRef: 'refs/heads/main',
      expectedRemoteOid: SHA1_A,
      authMode: 'nonInteractive',
      operationId: 'op-fpush',
      expectedStateVersion: 6,
    };

    const channel = await createOperationIpcChannel<SyncStreamFrame>(
      'op-fpush',
      () => {},
    );

    const listResp = await repoListStashes(listReq);
    expect(listResp.stashes[0]?.hasIndexChanges).toBe(true);
    const detailResp = await repoGetStashDetail(detailReq);
    expect(detailResp.files[0]?.isIndexOnly).toBe(true);
    expect(detailResp.preview?.isIndexOnly).toBe(true);
    const saveResp = await repoStashSave(saveReq);
    expect(saveResp.createdStashOid).toBe(SHA1_A);
    expect(saveResp.identityUncertain).toBe(false);
    const applyResp = await repoStashApply(applyReq);
    expect(applyResp.dropStatus).toBe('NotRequested');
    const popResp = await repoStashPop(popReq);
    expect(popResp.dropStatus).toBe('Dropped');
    const dropResp = await repoStashDrop(dropReq);
    expect(dropResp.stashDropped).toBe(true);
    const revResp = await repoRevertCommit(revReq);
    expect(revResp.createdCommitOid).toBe(SHA1_B);
    const revContResp = await repoRevertContinue(revContReq);
    expect(revContResp.createdCommitOid).toBe(SHA1_B);
    const revAbortResp = await repoRevertAbort(revAbortReq);
    expect(revAbortResp.createdCommitOid).toBeNull();
    const resetResp = await repoResetCommit(resetReq);
    expect(resetResp.newHeadOid).toBe(SHA1_A);

    // W3A-P1-15：验证调用后同步篡改原始可变 request 不会影响实际发送的确认快照
    const mutableFpush: ForcePushWithLeaseRequest = { ...fpushReq };
    const fpushPromise = repoForcePushWithLease(mutableFpush, channel);
    mutableFpush.remoteName = 'tampered';
    mutableFpush.expectedRemoteOid = SHA1_B;
    const fpushResp = await fpushPromise;
    expect(fpushResp.rejectedNonFastForward).toBe(false);
    expect(fpushResp.operationId).toBe('op-fpush');

    const sentFpushCall = calls.find(
      (c) => c.command === 'repo_force_push_with_lease',
    );
    expect(sentFpushCall?.args?.request).toEqual(fpushReq);
    expect(Object.isFrozen(sentFpushCall?.args?.request)).toBe(true);

    const sentSaveCall = calls.find((c) => c.command === 'repo_stash_save');
    expect(sentSaveCall?.args?.request).toEqual({
      ...saveReq,
      includeUntracked: false,
      keepIndex: false,
    });

    // W3A-P1-15：严格校验通道操作身份、终态与关闭门禁（全部零底层 IPC 调用）
    const countBefore = calls.length;

    const wrongOpChannel = await createOperationIpcChannel<SyncStreamFrame>(
      'op-other',
      () => {},
    );
    await expect(
      repoForcePushWithLease(fpushReq, wrongOpChannel),
    ).rejects.toMatchObject({
      code: 'InvalidInput',
      details: { reason: 'mismatched_channel_operation_id' },
    });
    wrongOpChannel.close();

    // 已经进入终态（isTerminal=true）的通道必须被拒绝复用
    const terminalChannel = await createOperationIpcChannel<SyncStreamFrame>(
      'op-fpush',
      () => {},
    );
    terminalChannel.emitLocal?.({
      kind: 'completed',
      operationId: 'op-fpush',
      seq: 1,
      stateVersion: 8,
    });
    expect(terminalChannel.isTerminal).toBe(true);
    await expect(
      repoForcePushWithLease(fpushReq, terminalChannel),
    ).rejects.toMatchObject({
      code: 'InvalidInput',
      details: { reason: 'terminal_on_event_channel' },
    });
    terminalChannel.close();

    channel.close();
    await expect(
      repoForcePushWithLease(fpushReq, channel),
    ).rejects.toMatchObject({ code: 'InvalidInput' });

    await expect(
      repoStashDrop({ ...dropReq, expectedStashOid: ZERO_40 }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });

    // W3A-R2-P1-11：外部 beforeInvoke 回调内关闭、取消、进入终态或更换底层 Channel/onmessage 后，即便返回 true 也必须零底层 IPC 调用！
    const beforeInvokeOrder: string[] = [];

    const closeInCbCh = await createOperationIpcChannel<SyncStreamFrame>(
      'op-fpush',
      () => {},
    );
    await expect(
      repoForcePushWithLease(fpushReq, closeInCbCh, {
        beforeInvoke: () => {
          beforeInvokeOrder.push('close');
          closeInCbCh.close();
          return true;
        },
      }),
    ).rejects.toMatchObject({
      code: 'Cancelled',
      details: { abortedBeforeInvoke: true },
    });

    const cancelInCbCh = await createOperationIpcChannel<SyncStreamFrame>(
      'op-fpush',
      () => {},
    );
    await expect(
      repoForcePushWithLease(fpushReq, cancelInCbCh, {
        beforeInvoke: () => {
          beforeInvokeOrder.push('cancel');
          cancelInCbCh.cancel();
          return true;
        },
      }),
    ).rejects.toMatchObject({
      code: 'Cancelled',
      details: { abortedBeforeInvoke: true },
    });

    const terminalInCbCh = await createOperationIpcChannel<SyncStreamFrame>(
      'op-fpush',
      () => {},
    );
    await expect(
      repoForcePushWithLease(fpushReq, terminalInCbCh, {
        beforeInvoke: () => {
          beforeInvokeOrder.push('terminal');
          terminalInCbCh.emitLocal?.({
            kind: 'completed',
            operationId: 'op-fpush',
            seq: 1,
            stateVersion: 8,
          });
          return true;
        },
      }),
    ).rejects.toMatchObject({
      code: 'Cancelled',
      details: { abortedBeforeInvoke: true },
    });
    terminalInCbCh.close();

    // 在回调内替换 onEvent.rawChannel 引用（模拟底层 Channel 被调包）-> 必须拦截且 0 IPC 调用
    const swapRawCh = await createOperationIpcChannel<SyncStreamFrame>(
      'op-fpush',
      () => {},
    );
    const mutableChannelRef = swapRawCh as { rawChannel: unknown };
    await expect(
      repoForcePushWithLease(fpushReq, swapRawCh, {
        beforeInvoke: () => {
          beforeInvokeOrder.push('swapRaw');
          mutableChannelRef.rawChannel = {
            operationId: 'op-fpush',
            onmessage: () => {},
          };
          return true;
        },
      }),
    ).rejects.toMatchObject({
      code: 'Cancelled',
      details: { abortedBeforeInvoke: true },
    });
    swapRawCh.close();

    // 在回调内篡改 rawChannel.onmessage -> 必须拦截且 0 IPC 调用
    const swapOnMsgCh = await createOperationIpcChannel<SyncStreamFrame>(
      'op-fpush',
      () => {},
    );
    const rawMsgObj = swapOnMsgCh.rawChannel as { onmessage: () => void };
    await expect(
      repoForcePushWithLease(fpushReq, swapOnMsgCh, {
        beforeInvoke: () => {
          beforeInvokeOrder.push('swapOnMessage');
          rawMsgObj.onmessage = () => {};
          return true;
        },
      }),
    ).rejects.toMatchObject({
      code: 'Cancelled',
      details: { abortedBeforeInvoke: true },
    });
    swapOnMsgCh.close();

    expect(beforeInvokeOrder).toEqual([
      'close',
      'cancel',
      'terminal',
      'swapRaw',
      'swapOnMessage',
    ]);
    expect(calls).toHaveLength(countBefore);

    // W3A-R2-P1-11：Unicode 空白与 U+FEFF（BOM）前后端严格逐码点统一校验
    for (const badUnicodeToken of [
      '\uFEFF',
      '\uFEFFop-1',
      'op-1\uFEFF',
      'op-\uFEFF1',
      '\u00A0op-1',
      'op-1\u3000',
      '\u0085op-1',
    ]) {
      expect(
        validateStashListRequest({ repoId: badUnicodeToken }).ok,
      ).toBe(false);
      expect(
        validateForcePushWithLeaseRequest({
          ...fpushReq,
          operationId: badUnicodeToken,
        }).ok,
      ).toBe(false);
    }
    for (const badUnicodeUrl of [
      '\uFEFF',
      '\uFEFFhttps://example.com/a.git',
      'https://example.com/a.git\uFEFF',
      'https://example.com/\uFEFFa.git',
      '\u00A0https://example.com/a.git',
      'https://example.com/a.git\u3000',
      '\u0085https://example.com/a.git',
      'https://alice:secret@example.com/a.git',
      'http://alice:secret@example.com/a.git',
      'https://ghp_token123@github.com/org/repo.git',
      'https://alice@example.com/a.git',
      'ssh://alice:secret@example.com/a.git',
      'helper::https://alice:secret@example.com/a.git',
    ]) {
      expect(
        validateForcePushWithLeaseRequest({
          ...fpushReq,
          expectedPushUrl: badUnicodeUrl,
        }).ok,
      ).toBe(false);
    }
    for (const okPushUrl of [
      'https://example.com/team/repo.git',
      'https://example.com/@scope/repo.git',
      'ssh://git@github.com/org/repo.git',
      'git@github.com:org/repo.git',
      'file:///tmp/user@host/bare.git',
    ]) {
      expect(
        validateForcePushWithLeaseRequest({
          ...fpushReq,
          expectedPushUrl: okPushUrl,
        }).ok,
      ).toBe(true);
    }
    await expect(
      createOperationIpcChannel<SyncStreamFrame>('\uFEFFop-1', () => {}),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    await expect(
      createOperationIpcChannel<SyncStreamFrame>('\uFEFF', () => {}),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
  });
});
