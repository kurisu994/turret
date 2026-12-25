import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import {
  ALLOWED_REPO_IDENTITY_GIT_KEYS,
  CLONE_CLEANUP_STATUSES,
  CLONE_PHASES,
  GPG_SIGN_SETTINGS,
  IDENTITY_VALUE_ORIGINS,
  IPC_COMMANDS,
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
  bookmarksList,
  bookmarksMutate,
  createOperationIpcChannel,
  getActiveIpcChannelCount,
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
  repoBranchCreate,
  repoBranchDelete,
  repoBranchRename,
  repoCheckoutRef,
  repoClone,
  repoCloneCancel,
  repoClose,
  repoFetch,
  repoGetAmendBaseline,
  repoGetCommitDetail,
  repoGetIdentity,
  repoInit,
  repoListHistory,
  repoListRefs,
  repoMergeBranch,
  repoPull,
  repoPush,
  repoRebaseBranch,
  repoSetIdentity,
  setIpcTransportAdapter,
  validateBookmarkEntry,
  validateBookmarkFolder,
  validateBookmarkStoreSnapshot,
  validateCheckoutRefRequest,
  validateCloneRequest,
  validateCloneStreamSequence,
  validateCommitDiffRequest,
  validateCommitHistoryRequest,
  validateFetchRequest,
  validateHistoryRequest,
  validatePullRequest,
  validatePushRequest,
  validateRepoIdentityUpdateRequest,
  validateSyncStreamSequence,
  windowFocusOrOpenRepo,
  type AmendBaselineRequest,
  type AmendBaselineResponse,
  type BookmarkEntry,
  type BookmarkFolder,
  type BookmarkMutationRequest,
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
  type CommandError,
  type CommitDetailRequest,
  type CommitDetailResponse,
  type CommitHistoryPage,
  type CommitHistoryRequest,
  type DiffRequest,
  type DiffResponse,
  type FetchRequest,
  type InitRepoRequest,
  type InitRepoResponse,
  type IpcChannelLike,
  type ListRefsRequest,
  type MergeBranchRequest,
  type OpenInEditorRequest,
  type OpenInEditorResult,
  type OperationIpcChannel,
  type PullRequest,
  type PushRequest,
  type RebaseBranchRequest,
  type RefTreeSnapshot,
  type RepoIdentityRequest,
  type RepoIdentitySnapshot,
  type RepoIdentityUpdateRequest,
  type RepoIdentityUpdateResponse,
  type RepoSnapshot,
  type SyncOperationResponse,
  type SyncStreamFrame,
  type WindowFocusRequest,
  type WindowFocusResponse,
} from '../../src/lib/ipc';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const M11_GOLDEN_PATH = path.resolve(
  __dirname,
  '../fixtures/contracts/m11-golden.json',
);

const OVER_MAX_JS_SAFE_INT = MAX_JS_SAFE_INT + 1;
const OVER_MAX_U32 = MAX_U32 + 1;

interface M11GoldenBundle {
  version: string;
  bookmarkStore: BookmarkStoreSnapshot;
  bookmarkMutations: BookmarkMutationRequest[];
  windowFocusRequest: WindowFocusRequest;
  windowFocusResponses: WindowFocusResponse[];
  initRepoRequest: InitRepoRequest;
  initRepoResponse: InitRepoResponse;
  cloneRequest: CloneRepoRequest;
  cloneFrames: CloneStreamFrame[];
  cloneResponse: CloneRepoResponse;
  cloneCancelRequest: CloneCancelRequest;
  cloneCancelResponse: CloneCancelResponse;
  repoIdentityRequest: RepoIdentityRequest;
  repoIdentitySnapshot: RepoIdentitySnapshot;
  repoIdentityUpdateRequest: RepoIdentityUpdateRequest;
  repoIdentityUpdateResponse: RepoIdentityUpdateResponse;
  listRefsRequest: ListRefsRequest;
  refTreeSnapshot: RefTreeSnapshot;
  branchCreateRequest: BranchCreateRequest;
  branchRenameRequest: BranchRenameRequest;
  branchDeleteRequest: BranchDeleteRequest;
  checkoutRefRequest: CheckoutRefRequest;
  mergeBranchRequest: MergeBranchRequest;
  rebaseBranchRequest: RebaseBranchRequest;
  branchOperationResponse: BranchOperationResponse;
  commitHistoryRequest: CommitHistoryRequest;
  commitHistoryPage: CommitHistoryPage;
  commitDetailRequest: CommitDetailRequest;
  commitDetailResponse: CommitDetailResponse;
  amendBaselineRequest: AmendBaselineRequest;
  amendBaselineResponse: AmendBaselineResponse;
  fetchRequest: FetchRequest;
  pullRequest: PullRequest;
  pushRequest: PushRequest;
  syncFrames: SyncStreamFrame[];
  syncOperationResponse: SyncOperationResponse;
  commitDiffRequests: DiffRequest[];
  commitDiffResponses: DiffResponse[];
  invalidTrackUpstreamStartPoints: (string | null)[];
  openInEditorRequests: OpenInEditorRequest[];
  openInEditorResults: OpenInEditorResult[];
}

const M11_GOLDEN: M11GoldenBundle = JSON.parse(
  fs.readFileSync(M11_GOLDEN_PATH, 'utf8'),
);

/** 断言异步或同步调用以结构化 CommandError(code: 'InvalidInput') 失败 */
async function expectInvalidInputError(
  invoke: () => Promise<unknown>,
): Promise<CommandError> {
  let caught: unknown;
  try {
    await invoke();
  } catch (err) {
    caught = err;
  }
  expect(
    isCommandError(caught),
    `expected CommandError(InvalidInput), received: ${String(caught)}`,
  ).toBe(true);
  if (!isCommandError(caught)) {
    throw new Error(`Expected CommandError, received: ${String(caught)}`);
  }
  expect(caught.code).toBe('InvalidInput');
  return caught;
}

afterEach(() => {
  setIpcTransportAdapter(null);
});

describe('11P Frozen Constants & Strict Runtime Guards', () => {
  it('exposes exact frozen constants, integer boundary guards, and rejects incomplete stream frames', () => {
    expect(MAX_JS_SAFE_INT).toBe(9_007_199_254_740_991);
    expect(MAX_U32).toBe(4_294_967_295);
    expect(MAX_HISTORY_PAGE_LIMIT).toBe(1000);
    expect(MIN_EXPECTED_STATE_VERSION).toBe(1);

    expect(ALLOWED_REPO_IDENTITY_GIT_KEYS).toEqual([
      'user.name',
      'user.email',
      'commit.gpgSign',
    ]);
    expect(REPO_IDENTITY_FIELDS).toEqual(['userName', 'userEmail', 'gpgSign']);
    expect(REPO_IDENTITY_PATCH_OPS).toEqual(['keep', 'set', 'clear']);
    expect(REPO_IDENTITY_FIELD_TO_GIT_KEY).toEqual({
      userName: 'user.name',
      userEmail: 'user.email',
      gpgSign: 'commit.gpgSign',
    });
    expect(CLONE_PHASES).toEqual([
      'Preparing',
      'Enumerating',
      'Counting',
      'Compressing',
      'Receiving',
      'Resolving',
      'CheckingOut',
      'Verifying',
      'Delivering',
      'CleaningUp',
    ]);
    expect(SYNC_AUTH_MODES).toEqual([
      'foregroundInteractive',
      'nonInteractive',
    ]);
    expect(PULL_STRATEGIES).toEqual(['merge', 'rebase']);

    // 整数边界守卫正负例
    expect(isSafeJsInt(0)).toBe(true);
    expect(isSafeJsInt(MAX_JS_SAFE_INT)).toBe(true);
    expect(isSafeJsInt(-MAX_JS_SAFE_INT)).toBe(true);
    expect(isSafeJsInt(OVER_MAX_JS_SAFE_INT)).toBe(false);
    expect(isSafeJsInt(-OVER_MAX_JS_SAFE_INT)).toBe(false);
    expect(isSafeJsInt(1.5)).toBe(false);
    expect(isSafeJsInt(Number.NaN)).toBe(false);

    expect(isValidU32(0)).toBe(true);
    expect(isValidU32(MAX_U32)).toBe(true);
    expect(isValidU32(OVER_MAX_U32)).toBe(false);
    expect(isValidU32(-1)).toBe(false);
    expect(isValidU32(1.5)).toBe(false);

    expect(isValidExpectedStateVersion(MIN_EXPECTED_STATE_VERSION)).toBe(true);
    expect(isValidExpectedStateVersion(MAX_JS_SAFE_INT)).toBe(true);
    expect(isValidExpectedStateVersion(0)).toBe(false);
    expect(isValidExpectedStateVersion(-1)).toBe(false);
    expect(isValidExpectedStateVersion(OVER_MAX_JS_SAFE_INT)).toBe(false);

    // 单仓身份允许键/字段/补丁操作白名单守卫
    for (const key of ALLOWED_REPO_IDENTITY_GIT_KEYS) {
      expect(isAllowedRepoIdentityGitKey(key)).toBe(true);
    }
    for (const forbidden of [
      'core.sshCommand',
      'credential.helper',
      'user.signingkey',
      'commit.gpgsign',
      '',
      null,
      42,
    ]) {
      expect(isAllowedRepoIdentityGitKey(forbidden)).toBe(false);
    }

    for (const field of REPO_IDENTITY_FIELDS) {
      expect(isRepoIdentityField(field)).toBe(true);
    }
    expect(isRepoIdentityField('userSigningKey')).toBe(false);

    for (const op of REPO_IDENTITY_PATCH_OPS) {
      expect(isRepoIdentityPatchOp(op)).toBe(true);
    }
    expect(isRepoIdentityPatchOp('replace')).toBe(false);

    // 枚举守卫全覆盖（正例与反例）
    for (const phase of CLONE_PHASES) {
      expect(isClonePhase(phase)).toBe(true);
    }
    expect(isClonePhase('receiving')).toBe(false);
    expect(isClonePhase(null)).toBe(false);

    for (const status of CLONE_CLEANUP_STATUSES) {
      expect(isCloneCleanupStatus(status)).toBe(true);
    }
    expect(isCloneCleanupStatus('cleaned')).toBe(false);

    for (const outcome of WINDOW_FOCUS_OUTCOMES) {
      expect(isWindowFocusOutcome(outcome)).toBe(true);
    }
    expect(isWindowFocusOutcome('openedNew')).toBe(false);

    for (const setting of GPG_SIGN_SETTINGS) {
      expect(isGpgSignSetting(setting)).toBe(true);
    }
    expect(isGpgSignSetting('true')).toBe(false);

    for (const origin of IDENTITY_VALUE_ORIGINS) {
      expect(isIdentityValueOrigin(origin)).toBe(true);
    }
    expect(isIdentityValueOrigin('Worktree')).toBe(false);

    for (const kind of REF_KINDS) {
      expect(isRefKind(kind)).toBe(true);
    }
    expect(isRefKind('Branch')).toBe(false);

    for (const intent of REF_SELECTION_INTENTS) {
      expect(isRefSelectionIntent(intent)).toBe(true);
    }
    expect(isRefSelectionIntent('checkout')).toBe(false);

    for (const mode of SYNC_AUTH_MODES) {
      expect(isSyncAuthMode(mode)).toBe(true);
    }
    expect(isSyncAuthMode('interactive')).toBe(false);

    for (const strategy of PULL_STRATEGIES) {
      expect(isPullStrategy(strategy)).toBe(true);
    }
    expect(isPullStrategy('ff-only')).toBe(false);

    // 全部合法金样 Clone / Sync 帧必须通过对应完整帧与终态帧守卫
    for (const frame of M11_GOLDEN.cloneFrames) {
      expect(isCloneStreamFrame(frame)).toBe(true);
      expect(isCloneTerminalFrame(frame)).toBe(frame.kind !== 'progress');
    }
    for (const frame of M11_GOLDEN.syncFrames) {
      expect(isSyncStreamFrame(frame)).toBe(true);
      expect(isSyncTerminalFrame(frame)).toBe(
        frame.kind !== 'progress' && frame.kind !== 'authWaiting',
      );
    }

    // P2-03：残缺帧（含 { kind: 'completed' } 等）必须被 4 个流式帧守卫一律拒绝
    const incompleteFrames: readonly unknown[] = [
      { kind: 'completed' },
      { kind: 'failed' },
      { kind: 'cancelled' },
      { kind: 'progress' },
      { kind: 'authWaiting' },
      { kind: 'completed', operationId: 'op-1', seq: 1 },
      { kind: 'failed', operationId: 'op-1', seq: 1 },
      { kind: 'cancelled', operationId: 'op-1', seq: 0 },
      { kind: 'cancelled', operationId: '', seq: 1 },
      null,
      undefined,
      [],
      'completed',
    ];
    for (const broken of incompleteFrames) {
      expect(isCloneStreamFrame(broken)).toBe(false);
      expect(isCloneTerminalFrame(broken)).toBe(false);
      expect(isSyncStreamFrame(broken)).toBe(false);
      expect(isSyncTerminalFrame(broken)).toBe(false);
    }
  });
});

describe('11P createOperationIpcChannel Real Replay of All 13 Golden Clone/Sync Frames', () => {
  it('replays all 13 golden frames with exact per-op counts, drops bad/out-of-order seq & foreign opId, locks single terminal, and releases active count on close()', async () => {
    expect(M11_GOLDEN.cloneFrames).toHaveLength(7);
    expect(M11_GOLDEN.syncFrames).toHaveLength(6);
    expect(
      M11_GOLDEN.cloneFrames.length + M11_GOLDEN.syncFrames.length,
    ).toBe(13);

    const baselineActiveCount = getActiveIpcChannelCount();

    // 非法构造入参必须拒绝且不泄漏活跃计数
    await expectInvalidInputError(() =>
      createOperationIpcChannel<CloneStreamFrame>('', () => {}),
    );
    await expectInvalidInputError(() =>
      createOperationIpcChannel<CloneStreamFrame>('   ', () => {}),
    );
    await expectInvalidInputError(() =>
      createOperationIpcChannel<CloneStreamFrame>('op\ninvalid', () => {}),
    );
    await expectInvalidInputError(() =>
      Reflect.apply(createOperationIpcChannel, undefined, ['op-valid', null]),
    );
    expect(getActiveIpcChannelCount()).toBe(baselineActiveCount);

    const cloneOpIds = [
      'op-clone-completed',
      'op-clone-failed',
      'op-clone-cancelled',
    ] as const;
    const syncOpIds = [
      'op-sync-completed',
      'op-sync-failed',
      'op-sync-cancelled',
    ] as const;

    const cloneReceived = new Map<string, CloneStreamFrame[]>();
    const syncReceived = new Map<string, SyncStreamFrame[]>();
    const cloneChannels = new Map<
      string,
      OperationIpcChannel<CloneStreamFrame>
    >();
    const syncChannels = new Map<
      string,
      OperationIpcChannel<SyncStreamFrame>
    >();

    try {
      for (const opId of cloneOpIds) {
        const list: CloneStreamFrame[] = [];
        cloneReceived.set(opId, list);
        const ch = await createOperationIpcChannel<CloneStreamFrame>(
          opId,
          (frame) => list.push(frame),
        );
        expect(ch.boundOperationId).toBe(opId);
        expect(ch.isClosed).toBe(false);
        expect(ch.isTerminal).toBe(false);
        cloneChannels.set(opId, ch);
      }

      for (const opId of syncOpIds) {
        const list: SyncStreamFrame[] = [];
        syncReceived.set(opId, list);
        const ch = await createOperationIpcChannel<SyncStreamFrame>(
          opId,
          (frame) => list.push(frame),
        );
        expect(ch.boundOperationId).toBe(opId);
        expect(ch.isClosed).toBe(false);
        expect(ch.isTerminal).toBe(false);
        syncChannels.set(opId, ch);
      }

      expect(getActiveIpcChannelCount()).toBe(baselineActiveCount + 6);

      // 1. 广播全部 7 条 Clone 金样帧到全部 3 个通道，并穿插重复/乱序/非法 seq、异 operationId 与终态后追帧
      for (const frame of M11_GOLDEN.cloneFrames) {
        for (const ch of cloneChannels.values()) {
          ch.emitLocal(frame);
        }
        // 紧随合法帧重放相同 seq（重复 seq 丢弃）与非法 seq（0 / -1 / 越界）
        const ownerChannel = cloneChannels.get(frame.operationId);
        ownerChannel?.emitLocal({ ...frame });
        ownerChannel?.emitLocal({ ...frame, seq: 0 });
        ownerChannel?.emitLocal({ ...frame, seq: -1 });
        ownerChannel?.emitLocal({ ...frame, seq: OVER_MAX_JS_SAFE_INT });
        ownerChannel?.emitLocal({
          ...frame,
          operationId: 'op-clone-foreign',
          seq: frame.seq + 100,
        });
        if (frame.seq > 1) {
          // 乱序回退 seq（seq - 1）必须丢弃
          ownerChannel?.emitLocal({ ...frame, seq: frame.seq - 1 });
        }
      }

      // 全部 3 条 Clone 通道到达终态后必须锁定，拒绝重复终态与迟到进度帧
      for (const opId of cloneOpIds) {
        const ch = cloneChannels.get(opId);
        expect(ch?.isTerminal).toBe(true);
        ch?.emitLocal({
          kind: 'failed',
          operationId: opId,
          seq: 90,
          error: {
            code: 'Internal',
            message: 'duplicate terminal after lock',
            retryable: false,
            details: null,
          },
          cleanupStatus: 'Cleaned',
          retainedTempPath: null,
        });
        ch?.emitLocal({
          kind: 'progress',
          operationId: opId,
          seq: 91,
          phase: 'CleaningUp',
          percent: null,
          received: null,
          total: null,
          message: 'late progress after terminal',
        });
      }

      // 2. 广播全部 6 条 Sync 金样帧到全部 3 个通道，并验证同样过滤与单终态锁定规则
      for (const frame of M11_GOLDEN.syncFrames) {
        for (const ch of syncChannels.values()) {
          ch.emitLocal(frame);
        }
        const ownerChannel = syncChannels.get(frame.operationId);
        ownerChannel?.emitLocal({ ...frame });
        ownerChannel?.emitLocal({ ...frame, seq: 0 });
        ownerChannel?.emitLocal({ ...frame, seq: OVER_MAX_JS_SAFE_INT });
        ownerChannel?.emitLocal({
          ...frame,
          operationId: 'op-sync-foreign',
          seq: frame.seq + 100,
        });
        if (frame.seq > 1) {
          ownerChannel?.emitLocal({ ...frame, seq: frame.seq - 1 });
        }
      }

      for (const opId of syncOpIds) {
        const ch = syncChannels.get(opId);
        expect(ch?.isTerminal).toBe(true);
        ch?.emitLocal({
          kind: 'cancelled',
          operationId: opId,
          seq: 90,
        });
        ch?.emitLocal({
          kind: 'progress',
          operationId: opId,
          seq: 91,
          phase: 'Fetching',
          percent: 99,
          message: 'late sync progress after terminal',
        });
        ch?.emitLocal({
          kind: 'authWaiting',
          operationId: opId,
          seq: 92,
          promptHint: 'late auth waiting after terminal',
        });
      }

      // 3. 精确断言各 operationId 回调次数与帧内容（总计精确 13 条）
      expect(cloneReceived.get('op-clone-completed')).toEqual(
        M11_GOLDEN.cloneFrames.filter(
          (f) => f.operationId === 'op-clone-completed',
        ),
      );
      expect(cloneReceived.get('op-clone-completed')).toHaveLength(3);

      expect(cloneReceived.get('op-clone-failed')).toEqual(
        M11_GOLDEN.cloneFrames.filter(
          (f) => f.operationId === 'op-clone-failed',
        ),
      );
      expect(cloneReceived.get('op-clone-failed')).toHaveLength(2);

      expect(cloneReceived.get('op-clone-cancelled')).toEqual(
        M11_GOLDEN.cloneFrames.filter(
          (f) => f.operationId === 'op-clone-cancelled',
        ),
      );
      expect(cloneReceived.get('op-clone-cancelled')).toHaveLength(2);

      expect(syncReceived.get('op-sync-completed')).toEqual(
        M11_GOLDEN.syncFrames.filter(
          (f) => f.operationId === 'op-sync-completed',
        ),
      );
      expect(syncReceived.get('op-sync-completed')).toHaveLength(3);

      expect(syncReceived.get('op-sync-failed')).toEqual(
        M11_GOLDEN.syncFrames.filter((f) => f.operationId === 'op-sync-failed'),
      );
      expect(syncReceived.get('op-sync-failed')).toHaveLength(2);

      expect(syncReceived.get('op-sync-cancelled')).toEqual(
        M11_GOLDEN.syncFrames.filter(
          (f) => f.operationId === 'op-sync-cancelled',
        ),
      );
      expect(syncReceived.get('op-sync-cancelled')).toHaveLength(1);

      const totalDelivered =
        [...cloneReceived.values()].reduce((sum, list) => sum + list.length, 0) +
        [...syncReceived.values()].reduce((sum, list) => sum + list.length, 0);
      expect(totalDelivered).toBe(13);

      // 4. 独立验证未达终态通道调用 close() 后立即停止派发、幂等且精确回收活跃通道计数
      const closeCheckFrames: CloneStreamFrame[] = [];
      const closable = await createOperationIpcChannel<CloneStreamFrame>(
        'op-close-lifecycle',
        (frame) => closeCheckFrames.push(frame),
      );
      expect(getActiveIpcChannelCount()).toBe(baselineActiveCount + 7);
      closable.emitLocal({
        kind: 'progress',
        operationId: 'op-close-lifecycle',
        seq: 1,
        phase: 'Preparing',
        percent: null,
        received: null,
        total: null,
        message: 'before close',
      });
      expect(closeCheckFrames).toHaveLength(1);

      closable.close();
      expect(closable.isClosed).toBe(true);
      expect(closable.isDisposed).toBe(true);
      expect(getActiveIpcChannelCount()).toBe(baselineActiveCount + 6);

      // 重复 close() 幂等，不会多减计数，后续 emitLocal 与 onmessage 均被忽略
      closable.close();
      expect(getActiveIpcChannelCount()).toBe(baselineActiveCount + 6);
      const afterCloseFrame: CloneStreamFrame = {
        kind: 'progress',
        operationId: 'op-close-lifecycle',
        seq: 2,
        phase: 'Receiving',
        percent: 50,
        received: 50,
        total: 100,
        message: 'after close',
      };
      closable.emitLocal(afterCloseFrame);
      closable.onmessage(afterCloseFrame);
      expect(closeCheckFrames).toHaveLength(1);
    } finally {
      for (const ch of cloneChannels.values()) {
        ch.close();
        ch.close();
      }
      for (const ch of syncChannels.values()) {
        ch.close();
      }
    }

    expect(getActiveIpcChannelCount()).toBe(baselineActiveCount);
  });
});

describe('11P Sequence, Identity, Diff & Boundary Negative Tests', () => {
  it('validates CloneStreamFrame & SyncStreamFrame sequences and rejects 100%(0/0), received>total, invalid percent, and post-terminal frames', () => {
    // 1. 合法金样帧序全部通过
    expect(validateCloneStreamSequence(M11_GOLDEN.cloneFrames)).toEqual({
      ok: true,
      errors: [],
    });
    expect(validateSyncStreamSequence(M11_GOLDEN.syncFrames)).toEqual({
      ok: true,
      errors: [],
    });

    // 2. 重复终态互斥拒绝（completed 后紧跟 failed）
    const duplicateTerminal: CloneStreamFrame[] = [
      {
        kind: 'completed',
        operationId: 'op-dup',
        seq: 1,
        repoId: 'repo-1',
        worktreePath: '/tmp/repo-1',
        canonicalGitDirPath: '/tmp/repo-1/.git',
        stateVersion: 1,
      },
      {
        kind: 'failed',
        operationId: 'op-dup',
        seq: 2,
        error: {
          code: 'Internal',
          message: 'duplicate terminal',
          retryable: false,
          details: null,
        },
        cleanupStatus: 'Cleaned',
        retainedTempPath: null,
      },
    ];
    const dupRes = validateCloneStreamSequence(duplicateTerminal);
    expect(dupRes.ok).toBe(false);
    expect(dupRes.errors.some((e) => e.includes('duplicate terminal'))).toBe(
      true,
    );

    // 3. 终态后追帧拒绝（cancelled 后再发 progress）
    const postTerminal: CloneStreamFrame[] = [
      {
        kind: 'cancelled',
        operationId: 'op-post',
        seq: 1,
        cleanupStatus: 'Cleaned',
        retainedTempPath: null,
      },
      {
        kind: 'progress',
        operationId: 'op-post',
        seq: 2,
        phase: 'CleaningUp',
        percent: null,
        received: null,
        total: null,
        message: 'late frame',
      },
    ];
    const postRes = validateCloneStreamSequence(postTerminal);
    expect(postRes.ok).toBe(false);
    expect(postRes.errors.some((e) => e.includes('after terminal'))).toBe(true);

    // 4. 未知总量（total === null）伪造百分比拒绝
    const forgedPercent: CloneStreamFrame = {
      kind: 'progress',
      operationId: 'op-forged',
      seq: 1,
      phase: 'Receiving',
      percent: 50,
      received: 10,
      total: null,
      message: 'forged percent',
    };
    expect(isCloneStreamFrame(forgedPercent)).toBe(false);
    const forgedRes = validateCloneStreamSequence([forgedPercent]);
    expect(forgedRes.ok).toBe(false);
    expect(forgedRes.errors.some((e) => e.includes('total === null'))).toBe(
      true,
    );

    // 5. P2-02：拒绝 100% (0/0)（total: 0, percent: 100）、total === 0 与 received > total
    const zeroTotalHundredPercent: CloneStreamFrame = {
      kind: 'progress',
      operationId: 'op-zero-total',
      seq: 1,
      phase: 'Receiving',
      percent: 100,
      received: 0,
      total: 0,
      message: 'Receiving objects: 100% (0/0)',
    };
    expect(isCloneStreamFrame(zeroTotalHundredPercent)).toBe(false);
    expect(validateCloneStreamSequence([zeroTotalHundredPercent]).ok).toBe(
      false,
    );

    const zeroTotalNullPercent: CloneStreamFrame = {
      kind: 'progress',
      operationId: 'op-zero-total-null',
      seq: 1,
      phase: 'Receiving',
      percent: null,
      received: 0,
      total: 0,
      message: 'Receiving objects: (0/0)',
    };
    expect(isCloneStreamFrame(zeroTotalNullPercent)).toBe(false);
    expect(validateCloneStreamSequence([zeroTotalNullPercent]).ok).toBe(false);

    const receivedExceedsTotal: CloneStreamFrame = {
      kind: 'progress',
      operationId: 'op-overflow-received',
      seq: 1,
      phase: 'Receiving',
      percent: 100,
      received: 101,
      total: 100,
      message: 'Receiving objects: 100% (101/100)',
    };
    expect(isCloneStreamFrame(receivedExceedsTotal)).toBe(false);
    expect(validateCloneStreamSequence([receivedExceedsTotal]).ok).toBe(false);

    // 6. 非法 percent（-1 / 101 / 50.5 / NaN）及 seq 越界/乱序拒绝
    for (const badPercent of [-1, 101, 50.5, Number.NaN]) {
      const badCloneProgress: CloneStreamFrame = {
        kind: 'progress',
        operationId: 'op-bad-pct',
        seq: 1,
        phase: 'Receiving',
        percent: badPercent,
        received: 50,
        total: 100,
        message: null,
      };
      expect(isCloneStreamFrame(badCloneProgress)).toBe(false);
      expect(validateCloneStreamSequence([badCloneProgress]).ok).toBe(false);

      const badSyncProgress: SyncStreamFrame = {
        kind: 'progress',
        operationId: 'op-sync-bad-pct',
        seq: 1,
        phase: 'Fetching',
        percent: badPercent,
        message: null,
      };
      expect(isSyncStreamFrame(badSyncProgress)).toBe(false);
      expect(validateSyncStreamSequence([badSyncProgress]).ok).toBe(false);
    }

    const overSafeSeqClone: CloneStreamFrame = {
      kind: 'cancelled',
      operationId: 'op-seq-overflow',
      seq: OVER_MAX_JS_SAFE_INT,
      cleanupStatus: 'Cleaned',
      retainedTempPath: null,
    };
    expect(isCloneStreamFrame(overSafeSeqClone)).toBe(false);
    expect(validateCloneStreamSequence([overSafeSeqClone]).ok).toBe(false);

    const overSafeStateVersionSync: SyncStreamFrame = {
      kind: 'completed',
      operationId: 'op-sync-sv-overflow',
      seq: 1,
      stateVersion: OVER_MAX_JS_SAFE_INT,
    };
    expect(isSyncStreamFrame(overSafeStateVersionSync)).toBe(false);
    expect(validateSyncStreamSequence([overSafeStateVersionSync]).ok).toBe(
      false,
    );
  });

  it('rejects extra unknown fields (userSigningKey & extra patch keys) in RepoIdentityUpdateRequest and repoSetIdentity', async () => {
    expect(
      validateRepoIdentityUpdateRequest(M11_GOLDEN.repoIdentityUpdateRequest),
    ).toEqual({
      ok: true,
      errors: [],
    });

    // 覆盖 gpgSign set 合法三态
    const validAllSet: RepoIdentityUpdateRequest = {
      repoId: 'repo-1',
      operationId: 'op-id-2',
      expectedConfigVersion: 'cfg-v2',
      expectedCommonGitDirPath: '/Users/dev/turret/.git',
      userName: { op: 'set', value: 'Alice' },
      userEmail: { op: 'set', value: 'alice@example.com' },
      gpgSign: { op: 'set', value: 'Disabled' },
    };
    expect(validateRepoIdentityUpdateRequest(validAllSet)).toEqual({
      ok: true,
      errors: [],
    });

    // P1-05：顶层含额外字段 userSigningKey 必须报错
    const withSigningKey = {
      ...validAllSet,
      userSigningKey: 'ABCD1234EF567890',
    };
    // 运行时校验入口接受 unknown，直接传入含多余字段的对象
    const signingKeyRes = validateRepoIdentityUpdateRequest(withSigningKey);
    expect(signingKeyRes.ok).toBe(false);
    expect(
      signingKeyRes.errors.some((e) => e.includes('userSigningKey')),
    ).toBe(true);

    // P1-05：补丁对象含额外字段（keep 携带 value / clear 携带 extra / set 携带多余键）必须报错
    // 经 JSON 往返构造含多余字段的非法补丁对象，模拟外部传入的未知结构
    const extraInKeep: unknown = JSON.parse(JSON.stringify({
      ...validAllSet,
      userName: { op: 'keep', value: 'should-not-exist' },
    }));
    expect(validateRepoIdentityUpdateRequest(extraInKeep as RepoIdentityUpdateRequest).ok).toBe(false);

    // 经 JSON 往返构造含多余字段的非法补丁对象，模拟外部传入的未知结构
    const extraInClear: unknown = JSON.parse(JSON.stringify({
      ...validAllSet,
      userEmail: { op: 'clear', extra: true },
    }));
    expect(validateRepoIdentityUpdateRequest(extraInClear as RepoIdentityUpdateRequest).ok).toBe(false);

    // 经 JSON 往返构造含多余字段的非法补丁对象，模拟外部传入的未知结构
    const extraInSet: unknown = JSON.parse(JSON.stringify({
      ...validAllSet,
      gpgSign: { op: 'set', value: 'Enabled', signingKey: 'KEY-1' },
    }));
    expect(validateRepoIdentityUpdateRequest(extraInSet as RepoIdentityUpdateRequest).ok).toBe(false);

    // 传入 repoSetIdentity 时前置拦截并抛出 CommandError(InvalidInput)，绝不触发底层 invoke
    let invokeCount = 0;
    setIpcTransportAdapter({
      async invoke<T>(): Promise<T> {
        invokeCount += 1;
        throw new Error('前置校验失败用例不应触发底层 invoke');
      },
    });
    await expectInvalidInputError(() => repoSetIdentity(withSigningKey));
    await expectInvalidInputError(() => Reflect.apply(repoSetIdentity, undefined, [extraInKeep]));
    await expectInvalidInputError(() => Reflect.apply(repoSetIdentity, undefined, [extraInClear]));
    await expectInvalidInputError(() => Reflect.apply(repoSetIdentity, undefined, [extraInSet]));
    expect(invokeCount).toBe(0);

    // 拒绝空必填字段与控制字符注入
    const emptyFields: RepoIdentityUpdateRequest = {
      repoId: '   ',
      operationId: '',
      expectedConfigVersion: '',
      expectedCommonGitDirPath: '',
      userName: { op: 'set', value: '   ' },
      userEmail: { op: 'clear' },
      gpgSign: { op: 'keep' },
    };
    const emptyRes = validateRepoIdentityUpdateRequest(emptyFields);
    expect(emptyRes.ok).toBe(false);
    expect(emptyRes.errors.length).toBeGreaterThanOrEqual(5);

    const controlChars: RepoIdentityUpdateRequest = {
      repoId: 'repo-1',
      operationId: 'op-id-ctrl',
      expectedConfigVersion: 'cfg-v2',
      expectedCommonGitDirPath: '/Users/dev/turret/.git',
      userName: { op: 'set', value: 'Alice\n[core]\nsshCommand=evil' },
      userEmail: { op: 'set', value: 'alice\u0000@example.com' },
      gpgSign: { op: 'keep' },
    };
    const ctrlRes = validateRepoIdentityUpdateRequest(controlChars);
    expect(ctrlRes.ok).toBe(false);
    expect(ctrlRes.errors.length).toBeGreaterThanOrEqual(2);
  });

  it('enforces strict onEvent channel validation on repoClone, repoFetch, repoPull, and repoPush', async () => {
    let invokeCount = 0;
    setIpcTransportAdapter({
      async invoke<T>(): Promise<T> {
        invokeCount += 1;
        throw new Error('前置校验失败用例不应触发底层 invoke');
      },
    });

    const closedChannel = await createOperationIpcChannel<CloneStreamFrame>(
      'op-closed-test',
      () => {},
    );
    closedChannel.close();

    const invalidChannels: readonly unknown[] = [
      undefined,
      null,
      '',
      'channel-id',
      123,
      [],
      {},
      { onmessage: 'not-a-function' },
      { rawChannel: null },
      { rawChannel: {} },
      closedChannel,
    ];

    // 缺失 onEvent 参数调用
    await expectInvalidInputError(() =>
      Reflect.apply(repoClone, undefined, [M11_GOLDEN.cloneRequest]),
    );
    await expectInvalidInputError(() =>
      Reflect.apply(repoFetch, undefined, [M11_GOLDEN.fetchRequest]),
    );
    await expectInvalidInputError(() =>
      Reflect.apply(repoPull, undefined, [M11_GOLDEN.pullRequest]),
    );
    await expectInvalidInputError(() =>
      Reflect.apply(repoPush, undefined, [M11_GOLDEN.pushRequest]),
    );

    // 各类空/null/非法/已关闭 onEvent 均抛出 CommandError(InvalidInput)
    for (const badChannel of invalidChannels) {
      await expectInvalidInputError(() =>
        repoClone(
          M11_GOLDEN.cloneRequest,
          badChannel as IpcChannelLike<CloneStreamFrame>,
        ),
      );
      await expectInvalidInputError(() =>
        repoFetch(
          M11_GOLDEN.fetchRequest,
          badChannel as IpcChannelLike<SyncStreamFrame>,
        ),
      );
      await expectInvalidInputError(() =>
        repoPull(
          M11_GOLDEN.pullRequest,
          badChannel as IpcChannelLike<SyncStreamFrame>,
        ),
      );
      await expectInvalidInputError(() =>
        repoPush(
          M11_GOLDEN.pushRequest,
          badChannel as IpcChannelLike<SyncStreamFrame>,
        ),
      );
    }

    expect(invokeCount).toBe(0);
  });

  it('rejects out-of-bounds integers (limit=1001/0, expectedStateVersion=0, sortOrder=MAX_U32+1, >MAX_JS_SAFE_INT), publish+nonInteractive, and BrowseHistory in repoCheckoutRef', async () => {
    let invokeCount = 0;
    setIpcTransportAdapter({
      async invoke<T>(): Promise<T> {
        invokeCount += 1;
        throw new Error('前置校验失败用例不应触发底层 invoke');
      },
    });

    const syncChannel = await createOperationIpcChannel<SyncStreamFrame>(
      'op-sync-boundary',
      () => {},
    );

    try {
      // 1. 历史分页 limit = 1001 / 0 / -1 与游标超过 MAX_JS_SAFE_INT 拒绝（边界 1 与 1000 合法）
      expect(
        validateHistoryRequest({ ...M11_GOLDEN.commitHistoryRequest, limit: 1 })
          .ok,
      ).toBe(true);
      expect(
        validateCommitHistoryRequest({
          ...M11_GOLDEN.commitHistoryRequest,
          limit: MAX_HISTORY_PAGE_LIMIT,
        }).ok,
      ).toBe(true);

      for (const badLimit of [0, -1, MAX_HISTORY_PAGE_LIMIT + 1, 1.5]) {
        const badReq: CommitHistoryRequest = {
          ...M11_GOLDEN.commitHistoryRequest,
          limit: badLimit,
        };
        expect(validateHistoryRequest(badReq).ok).toBe(false);
        expect(validateCommitHistoryRequest(badReq).ok).toBe(false);
        await expectInvalidInputError(() => repoListHistory(badReq));
      }

      const overSafeOffsetHistory: CommitHistoryRequest = {
        ...M11_GOLDEN.commitHistoryRequest,
        cursor: {
          lastOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
          lastCommitterTimestampSec: 1730000100,
          offset: OVER_MAX_JS_SAFE_INT,
        },
      };
      expect(validateHistoryRequest(overSafeOffsetHistory).ok).toBe(false);
      await expectInvalidInputError(() =>
        repoListHistory(overSafeOffsetHistory),
      );

      const overSafeTsHistory: CommitHistoryRequest = {
        ...M11_GOLDEN.commitHistoryRequest,
        cursor: {
          lastOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
          lastCommitterTimestampSec: OVER_MAX_JS_SAFE_INT,
          offset: 3,
        },
      };
      expect(validateHistoryRequest(overSafeTsHistory).ok).toBe(false);
      await expectInvalidInputError(() => repoListHistory(overSafeTsHistory));

      // 2. expectedStateVersion = 0 与 > MAX_JS_SAFE_INT 跨命令拒绝
      for (const badVersion of [0, -1, 1.5, OVER_MAX_JS_SAFE_INT]) {
        const badFetch: FetchRequest = {
          ...M11_GOLDEN.fetchRequest,
          expectedStateVersion: badVersion,
        };
        const badPull: PullRequest = {
          ...M11_GOLDEN.pullRequest,
          expectedStateVersion: badVersion,
        };
        const badPush: PushRequest = {
          ...M11_GOLDEN.pushRequest,
          expectedStateVersion: badVersion,
        };
        const badCheckout: CheckoutRefRequest = {
          ...M11_GOLDEN.checkoutRefRequest,
          expectedStateVersion: badVersion,
        };
        expect(validateFetchRequest(badFetch).ok).toBe(false);
        expect(validatePullRequest(badPull).ok).toBe(false);
        expect(validatePushRequest(badPush).ok).toBe(false);
        expect(validateCheckoutRefRequest(badCheckout).ok).toBe(false);

        await expectInvalidInputError(() => repoFetch(badFetch, syncChannel));
        await expectInvalidInputError(() => repoPull(badPull, syncChannel));
        await expectInvalidInputError(() => repoPush(badPush, syncChannel));
        await expectInvalidInputError(() => repoCheckoutRef(badCheckout));
      }

      // 3. sortOrder = 4294967296 (MAX_U32 + 1) 与 addedAtMs > MAX_JS_SAFE_INT 拒绝
      const validMaxSortFolder: BookmarkFolder = {
        ...M11_GOLDEN.bookmarkStore.folders[0],
        sortOrder: MAX_U32,
      };
      expect(validateBookmarkFolder(validMaxSortFolder)).toEqual({
        ok: true,
        errors: [],
      });

      const overU32Folder: BookmarkFolder = {
        ...M11_GOLDEN.bookmarkStore.folders[0],
        sortOrder: OVER_MAX_U32,
      };
      expect(validateBookmarkFolder(overU32Folder).ok).toBe(false);

      const overU32Bookmark: BookmarkEntry = {
        ...M11_GOLDEN.bookmarkStore.bookmarks[0],
        sortOrder: OVER_MAX_U32,
      };
      expect(validateBookmarkEntry(overU32Bookmark).ok).toBe(false);

      const overSafeAddedAtBookmark: BookmarkEntry = {
        ...M11_GOLDEN.bookmarkStore.bookmarks[0],
        addedAtMs: OVER_MAX_JS_SAFE_INT,
      };
      expect(validateBookmarkEntry(overSafeAddedAtBookmark).ok).toBe(false);

      expect(
        validateBookmarkStoreSnapshot({
          ...M11_GOLDEN.bookmarkStore,
          folders: [overU32Folder],
        }).ok,
      ).toBe(false);
      expect(
        validateBookmarkStoreSnapshot({
          ...M11_GOLDEN.bookmarkStore,
          bookmarks: [overU32Bookmark],
        }).ok,
      ).toBe(false);

      // 4. P1-08：publish: true + authMode: 'nonInteractive' 必须拒绝
      const invalidPublishPush: PushRequest = {
        ...M11_GOLDEN.pushRequest,
        publish: true,
        authMode: 'nonInteractive',
      };
      expect(validatePushRequest(invalidPublishPush).ok).toBe(false);
      await expectInvalidInputError(() =>
        repoPush(invalidPublishPush, syncChannel),
      );
      expect(
        validatePushRequest({
          ...M11_GOLDEN.pushRequest,
          publish: true,
          authMode: 'foregroundInteractive',
        }),
      ).toEqual({ ok: true, errors: [] });
      expect(
        validatePushRequest({
          ...M11_GOLDEN.pushRequest,
          publish: false,
          authMode: 'nonInteractive',
        }),
      ).toEqual({ ok: true, errors: [] });

      // 5. P2-10：BrowseHistory 传入 validateCheckoutRefRequest 与 repoCheckoutRef 必须拒绝
      const invalidBrowseCheckout: CheckoutRefRequest = {
        ...M11_GOLDEN.checkoutRefRequest,
        intent: 'BrowseHistory',
      };
      expect(validateCheckoutRefRequest(invalidBrowseCheckout).ok).toBe(false);
      await expectInvalidInputError(() =>
        repoCheckoutRef(invalidBrowseCheckout),
      );
      expect(validateCheckoutRefRequest(M11_GOLDEN.checkoutRefRequest)).toEqual(
        { ok: true, errors: [] },
      );

      // 6. validateCloneRequest 合法与非法边界
      expect(validateCloneRequest(M11_GOLDEN.cloneRequest)).toEqual({
        ok: true,
        errors: [],
      });
      expect(
        validateCloneRequest({
          ...M11_GOLDEN.cloneRequest,
          remoteUrl: '--upload-pack=evil',
        }).ok,
      ).toBe(false);

      expect(invokeCount).toBe(0);
    } finally {
      syncChannel.close();
    }
  });

  it('validates Commit DiffRequest for Parent 1, Parent 2, root empty-tree (parentOid: null/undefined), and rejects missing/invalid commitOid', () => {
    const [p1Req, p2Req, rootReq] = M11_GOLDEN.commitDiffRequests;
    expect(M11_GOLDEN.commitDiffRequests).toHaveLength(3);
    expect(M11_GOLDEN.commitDiffResponses).toHaveLength(3);

    // 正例：Parent 1、Parent 2、根提交 parentOid: null、根提交省略 parentOid 及非 Commit 基准
    expect(validateCommitDiffRequest(p1Req)).toEqual({ ok: true, errors: [] });
    expect(validateCommitDiffRequest(p2Req)).toEqual({ ok: true, errors: [] });
    expect(p1Req.commitOid).toBe(p2Req.commitOid);
    expect(p1Req.parentOid).not.toBe(p2Req.parentOid);

    expect(rootReq.parentOid).toBeNull();
    expect(validateCommitDiffRequest(rootReq)).toEqual({
      ok: true,
      errors: [],
    });

    const rootOmittedParent: DiffRequest = {
      repoId: rootReq.repoId,
      repoPath: rootReq.repoPath,
      basis: 'Commit',
      ignoreWhitespace: false,
      stateVersion: rootReq.stateVersion,
      indexVersion: rootReq.indexVersion,
      commitOid: rootReq.commitOid,
    };
    expect(validateCommitDiffRequest(rootOmittedParent)).toEqual({
      ok: true,
      errors: [],
    });

    const unstagedReq: DiffRequest = {
      repoId: 'repo-1',
      repoPath: 'README.md',
      basis: 'Unstaged',
      ignoreWhitespace: false,
      stateVersion: 11,
      indexVersion: 4,
    };
    expect(validateCommitDiffRequest(unstagedReq)).toEqual({
      ok: true,
      errors: [],
    });

    // 负例：basis === 'Commit' 缺失 commitOid、null/空白 commitOid、空 parentOid、选项注入与整数越界
    const missingCommitOid: DiffRequest = {
      repoId: 'repo-1',
      repoPath: 'src/lib/ipc.ts',
      basis: 'Commit',
      ignoreWhitespace: false,
      stateVersion: 11,
      indexVersion: 4,
      parentOid: p1Req.parentOid,
    };
    expect(validateCommitDiffRequest(missingCommitOid).ok).toBe(false);

    expect(
      validateCommitDiffRequest({ ...p1Req, commitOid: null }).ok,
    ).toBe(false);
    expect(
      validateCommitDiffRequest({ ...p1Req, commitOid: '' }).ok,
    ).toBe(false);
    expect(
      validateCommitDiffRequest({ ...p1Req, commitOid: '   ' }).ok,
    ).toBe(false);
    expect(
      validateCommitDiffRequest({ ...p1Req, commitOid: '--bad-oid' }).ok,
    ).toBe(false);
    expect(
      validateCommitDiffRequest({ ...p1Req, parentOid: '' }).ok,
    ).toBe(false);
    expect(
      validateCommitDiffRequest({ ...p1Req, parentOid: '   ' }).ok,
    ).toBe(false);
    expect(
      validateCommitDiffRequest({ ...p1Req, hunkIndex: OVER_MAX_U32 }).ok,
    ).toBe(false);
    expect(
      validateCommitDiffRequest({ ...p1Req, stateVersion: OVER_MAX_JS_SAFE_INT })
        .ok,
    ).toBe(false);
  });
});

describe('11P All 22 IPC Command Helper Wiring', () => {
  it('invokes all 22 M1.1 command helpers with exact command names, wire argKeys, and valid OperationIpcChannel rawChannel', async () => {
    const baselineActiveCount = getActiveIpcChannelCount();
    const calls: Array<{
      command: string;
      args: Record<string, unknown> | undefined;
    }> = [];

    const mockResponses: Record<string, unknown> = {
      [IPC_COMMANDS.REPO_CLOSE]: true,
      [IPC_COMMANDS.BOOKMARKS_LIST]: M11_GOLDEN.bookmarkStore,
      [IPC_COMMANDS.BOOKMARKS_MUTATE]: M11_GOLDEN.bookmarkStore,
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]:
        M11_GOLDEN.windowFocusResponses[0],
      [IPC_COMMANDS.REPO_LIST_REFS]: M11_GOLDEN.refTreeSnapshot,
      [IPC_COMMANDS.REPO_LIST_HISTORY]: M11_GOLDEN.commitHistoryPage,
      [IPC_COMMANDS.REPO_GET_COMMIT_DETAIL]: M11_GOLDEN.commitDetailResponse,
      [IPC_COMMANDS.REPO_GET_AMEND_BASELINE]: M11_GOLDEN.amendBaselineResponse,
      [IPC_COMMANDS.REPO_INIT]: M11_GOLDEN.initRepoResponse,
      [IPC_COMMANDS.REPO_CLONE]: M11_GOLDEN.cloneResponse,
      [IPC_COMMANDS.REPO_CLONE_CANCEL]: M11_GOLDEN.cloneCancelResponse,
      [IPC_COMMANDS.REPO_FETCH]: M11_GOLDEN.syncOperationResponse,
      [IPC_COMMANDS.REPO_PULL]: M11_GOLDEN.syncOperationResponse,
      [IPC_COMMANDS.REPO_PUSH]: M11_GOLDEN.syncOperationResponse,
      [IPC_COMMANDS.REPO_BRANCH_CREATE]: M11_GOLDEN.branchOperationResponse,
      [IPC_COMMANDS.REPO_BRANCH_RENAME]: M11_GOLDEN.branchOperationResponse,
      [IPC_COMMANDS.REPO_BRANCH_DELETE]: M11_GOLDEN.branchOperationResponse,
      [IPC_COMMANDS.REPO_CHECKOUT_REF]: M11_GOLDEN.branchOperationResponse,
      [IPC_COMMANDS.REPO_MERGE_BRANCH]: M11_GOLDEN.branchOperationResponse,
      [IPC_COMMANDS.REPO_REBASE_BRANCH]: M11_GOLDEN.branchOperationResponse,
      [IPC_COMMANDS.REPO_GET_IDENTITY]: M11_GOLDEN.repoIdentitySnapshot,
      [IPC_COMMANDS.REPO_SET_IDENTITY]: M11_GOLDEN.repoIdentityUpdateResponse,
    };

    setIpcTransportAdapter({
      async invoke<T>(
        command: string,
        args?: Record<string, unknown>,
      ): Promise<T> {
        calls.push({ command, args });
        return JSON.parse(JSON.stringify(mockResponses[command])) as T;
      },
    });

    const cloneChannel = await createOperationIpcChannel<CloneStreamFrame>(
      M11_GOLDEN.cloneRequest.operationId,
      () => {},
    );
    const fetchChannel = await createOperationIpcChannel<SyncStreamFrame>(
      M11_GOLDEN.fetchRequest.operationId,
      () => {},
    );
    const pullChannel = await createOperationIpcChannel<SyncStreamFrame>(
      M11_GOLDEN.pullRequest.operationId,
      () => {},
    );
    const pushChannel = await createOperationIpcChannel<SyncStreamFrame>(
      M11_GOLDEN.pushRequest.operationId,
      () => {},
    );

    try {
      expect(await repoClose('repo-1')).toBe(true);
      expect(await bookmarksList()).toEqual(M11_GOLDEN.bookmarkStore);
      expect(await bookmarksMutate(M11_GOLDEN.bookmarkMutations[0])).toEqual(
        M11_GOLDEN.bookmarkStore,
      );
      expect(
        await windowFocusOrOpenRepo(M11_GOLDEN.windowFocusRequest),
      ).toEqual(M11_GOLDEN.windowFocusResponses[0]);
      expect(await repoListRefs(M11_GOLDEN.listRefsRequest)).toEqual(
        M11_GOLDEN.refTreeSnapshot,
      );
      expect(await repoListHistory(M11_GOLDEN.commitHistoryRequest)).toEqual(
        M11_GOLDEN.commitHistoryPage,
      );
      expect(
        await repoGetCommitDetail(M11_GOLDEN.commitDetailRequest),
      ).toEqual(M11_GOLDEN.commitDetailResponse);
      expect(
        await repoGetAmendBaseline(M11_GOLDEN.amendBaselineRequest),
      ).toEqual(M11_GOLDEN.amendBaselineResponse);
      expect(await repoInit(M11_GOLDEN.initRepoRequest)).toEqual(
        M11_GOLDEN.initRepoResponse,
      );
      expect(await repoClone(M11_GOLDEN.cloneRequest, cloneChannel)).toEqual(
        M11_GOLDEN.cloneResponse,
      );
      expect(await repoCloneCancel(M11_GOLDEN.cloneCancelRequest)).toEqual(
        M11_GOLDEN.cloneCancelResponse,
      );
      expect(await repoFetch(M11_GOLDEN.fetchRequest, fetchChannel)).toEqual(
        M11_GOLDEN.syncOperationResponse,
      );
      expect(await repoPull(M11_GOLDEN.pullRequest, pullChannel)).toEqual(
        M11_GOLDEN.syncOperationResponse,
      );
      expect(await repoPush(M11_GOLDEN.pushRequest, pushChannel)).toEqual(
        M11_GOLDEN.syncOperationResponse,
      );
      expect(await repoBranchCreate(M11_GOLDEN.branchCreateRequest)).toEqual(
        M11_GOLDEN.branchOperationResponse,
      );
      expect(await repoBranchRename(M11_GOLDEN.branchRenameRequest)).toEqual(
        M11_GOLDEN.branchOperationResponse,
      );
      expect(await repoBranchDelete(M11_GOLDEN.branchDeleteRequest)).toEqual(
        M11_GOLDEN.branchOperationResponse,
      );
      expect(await repoCheckoutRef(M11_GOLDEN.checkoutRefRequest)).toEqual(
        M11_GOLDEN.branchOperationResponse,
      );
      expect(await repoMergeBranch(M11_GOLDEN.mergeBranchRequest)).toEqual(
        M11_GOLDEN.branchOperationResponse,
      );
      expect(await repoRebaseBranch(M11_GOLDEN.rebaseBranchRequest)).toEqual(
        M11_GOLDEN.branchOperationResponse,
      );
      expect(await repoGetIdentity(M11_GOLDEN.repoIdentityRequest)).toEqual(
        M11_GOLDEN.repoIdentitySnapshot,
      );
      expect(
        await repoSetIdentity(M11_GOLDEN.repoIdentityUpdateRequest),
      ).toEqual(M11_GOLDEN.repoIdentityUpdateResponse);
    } finally {
      cloneChannel.close();
      fetchChannel.close();
      pullChannel.close();
      pushChannel.close();
    }

    expect(getActiveIpcChannelCount()).toBe(baselineActiveCount);

    const expectedWireCalls: ReadonlyArray<{
      command: string;
      argKeys: readonly string[];
    }> = [
      { command: 'repo_close', argKeys: ['repoId'] },
      { command: 'bookmarks_list', argKeys: [] },
      { command: 'bookmarks_mutate', argKeys: ['request'] },
      { command: 'window_focus_or_open_repo', argKeys: ['request'] },
      { command: 'repo_list_refs', argKeys: ['request'] },
      { command: 'repo_list_history', argKeys: ['request'] },
      { command: 'repo_get_commit_detail', argKeys: ['request'] },
      { command: 'repo_get_amend_baseline', argKeys: ['request'] },
      { command: 'repo_init', argKeys: ['request'] },
      { command: 'repo_clone', argKeys: ['request', 'onEvent'] },
      { command: 'repo_clone_cancel', argKeys: ['request'] },
      { command: 'repo_fetch', argKeys: ['request', 'onEvent'] },
      { command: 'repo_pull', argKeys: ['request', 'onEvent'] },
      { command: 'repo_push', argKeys: ['request', 'onEvent'] },
      { command: 'repo_branch_create', argKeys: ['request'] },
      { command: 'repo_branch_rename', argKeys: ['request'] },
      { command: 'repo_branch_delete', argKeys: ['request'] },
      { command: 'repo_checkout_ref', argKeys: ['request'] },
      { command: 'repo_merge_branch', argKeys: ['request'] },
      { command: 'repo_rebase_branch', argKeys: ['request'] },
      { command: 'repo_get_identity', argKeys: ['request'] },
      { command: 'repo_set_identity', argKeys: ['request'] },
    ];

    expect(calls).toHaveLength(22);
    for (let i = 0; i < expectedWireCalls.length; i += 1) {
      const call = calls[i];
      const expected = expectedWireCalls[i];
      expect(call.command).toBe(expected.command);
      const args = call.args;
      const actualKeys = args === undefined ? [] : Object.keys(args);
      expect(actualKeys, `argKeys mismatch for ${call.command}`).toEqual([
        ...expected.argKeys,
      ]);
      if (expected.argKeys.includes('onEvent')) {
        const onEventArg = args?.onEvent as Record<string, unknown> | undefined;
        expect(typeof onEventArg?.onmessage).toBe('function');
      }
    }

    // 额外校验 repoClose 对象参数重载形态同样发出精确 repoId 键
    calls.length = 0;
    await repoClose({ repoId: 'repo-object-overload' });
    expect(calls).toEqual([
      { command: 'repo_close', args: { repoId: 'repo-object-overload' } },
    ]);
  });
});

describe('11P Multi-Repo Window Focus Semantics, History Cursor & Amend Baseline', () => {
  /** 内存多仓窗口聚焦去重桩（验证 OpenedNew / FocusedExisting / ReservedConcurrent 与关窗回收语义） */
  function createWindowFocusStub() {
    interface WindowSlot {
      windowLabel: string;
      repoId: string;
      canonicalWorktreePath: string;
      canonicalGitDirPath: string;
      status: 'opening' | 'open';
      snapshot: RepoSnapshot | null;
    }

    const byCanonicalKey = new Map<string, WindowSlot>();
    let nextWindowIndex = 1;

    function canonicalize(rawPath: string): {
      worktreePath: string;
      gitDirPath: string;
    } {
      const normalized = rawPath.replace(/\/+$/, '');
      const worktreePath = normalized.endsWith('/.git')
        ? normalized.slice(0, -'/.git'.length)
        : normalized;
      return {
        worktreePath,
        gitDirPath: `${worktreePath}/.git`,
      };
    }

    function beginOpen(request: WindowFocusRequest): WindowFocusResponse {
      const { worktreePath, gitDirPath } = canonicalize(request.path);
      const existing = byCanonicalKey.get(gitDirPath);
      if (existing) {
        return {
          outcome:
            existing.status === 'opening'
              ? 'ReservedConcurrent'
              : 'FocusedExisting',
          windowLabel: existing.windowLabel,
          repoId: existing.repoId,
          canonicalWorktreePath: existing.canonicalWorktreePath,
          canonicalGitDirPath: existing.canonicalGitDirPath,
          snapshot: existing.snapshot,
        };
      }

      const index = nextWindowIndex;
      nextWindowIndex += 1;
      const slot: WindowSlot = {
        windowLabel: request.preferredWindowLabel ?? `repo-window-${index}`,
        repoId: `repo-${index}`,
        canonicalWorktreePath: worktreePath,
        canonicalGitDirPath: gitDirPath,
        status: 'opening',
        snapshot: null,
      };
      byCanonicalKey.set(gitDirPath, slot);
      return {
        outcome: 'OpenedNew',
        windowLabel: slot.windowLabel,
        repoId: slot.repoId,
        canonicalWorktreePath: slot.canonicalWorktreePath,
        canonicalGitDirPath: slot.canonicalGitDirPath,
        snapshot: null,
      };
    }

    function completeOpen(gitDirPath: string, snapshot: RepoSnapshot): void {
      const slot = byCanonicalKey.get(gitDirPath);
      if (slot) {
        slot.status = 'open';
        slot.snapshot = snapshot;
      }
    }

    function closeByGitDir(gitDirPath: string): boolean {
      return byCanonicalKey.delete(gitDirPath);
    }

    return { beginOpen, completeOpen, closeByGitDir };
  }

  it('deduplicates alias paths, reserves concurrent opens, focuses existing windows, and reclaims slots on close', () => {
    const stub = createWindowFocusStub();
    const sampleSnapshot = M11_GOLDEN.windowFocusResponses[0].snapshot;
    expect(sampleSnapshot).not.toBeNull();

    const first = stub.beginOpen({
      path: '/Users/dev/turret/',
      preferredWindowLabel: 'repo-window-main',
      requestId: 'req-1',
    });
    expect(first.outcome).toBe('OpenedNew');
    expect(first.windowLabel).toBe('repo-window-main');

    // 打开进行中遇到同一仓库的 .git 别名路径，应命中 ReservedConcurrent 而不重复开窗
    const concurrent = stub.beginOpen({
      path: '/Users/dev/turret/.git',
      preferredWindowLabel: 'repo-window-dup',
      requestId: 'req-2',
    });
    expect(concurrent.outcome).toBe('ReservedConcurrent');
    expect(concurrent.windowLabel).toBe(first.windowLabel);
    expect(concurrent.repoId).toBe(first.repoId);
    expect(concurrent.snapshot).toBeNull();

    // 完成打开后再次聚焦同仓，返回 FocusedExisting 并复用快照
    if (sampleSnapshot !== null) {
      stub.completeOpen(first.canonicalGitDirPath, sampleSnapshot);
    }
    const focused = stub.beginOpen({
      path: '/Users/dev/turret',
      preferredWindowLabel: null,
      requestId: 'req-3',
    });
    expect(focused.outcome).toBe('FocusedExisting');
    expect(focused.windowLabel).toBe(first.windowLabel);
    expect(focused.snapshot).toEqual(sampleSnapshot);

    // 关闭窗口后槽位回收，再次打开回到 OpenedNew
    expect(stub.closeByGitDir(first.canonicalGitDirPath)).toBe(true);
    const reopened = stub.beginOpen({
      path: '/Users/dev/turret',
      preferredWindowLabel: null,
      requestId: 'req-4',
    });
    expect(reopened.outcome).toBe('OpenedNew');
    expect(reopened.windowLabel).not.toBe(first.windowLabel);
  });

  it('asserts CommitHistoryCursor continuous pagination invariants and AmendBaselineResponse commit-graph consistency', () => {
    const req = M11_GOLDEN.commitHistoryRequest;
    const page = M11_GOLDEN.commitHistoryPage;
    expect(req.limit).toBe(3);
    expect(req.cursor).toBeNull();
    expect(page.requestId).toBe(req.requestId);
    expect(page.entries).toHaveLength(3);

    const seenOids = new Set<string>();
    for (const entry of page.entries) {
      expect(seenOids.has(entry.oid)).toBe(false);
      seenOids.add(entry.oid);
      expect(entry.isMerge).toBe(entry.parentOids.length > 1);
      expect(entry.isRoot).toBe(entry.parentOids.length === 0);
      expect(entry.oid.startsWith(entry.shortOid)).toBe(true);
    }

    expect(page.hasMore).toBe(page.nextCursor !== null);
    expect(page.hasMore).toBe(true);
    expect(page.nextCursor).not.toBeNull();
    if (page.nextCursor !== null) {
      const lastEntry = page.entries[page.entries.length - 1];
      expect(page.nextCursor.lastOid).toBe(lastEntry.oid);
      expect(page.nextCursor.lastCommitterTimestampSec).toBe(
        lastEntry.committerTimestampSec,
      );
      expect(page.nextCursor.offset).toBe(page.entries.length);
    }

    const amend = M11_GOLDEN.amendBaselineResponse;
    expect(amend.isRootCommit).toBe(amend.parentOids.length === 0);
    expect(amend.isMergeCommit).toBe(amend.parentOids.length > 1);
    expect(amend.isPushedToUpstream).toBe(false);
    expect(amend.upstreamRef).toBe('refs/remotes/origin/main');
    expect(typeof amend.canAmendMessageOnly).toBe('boolean');
  });
});
