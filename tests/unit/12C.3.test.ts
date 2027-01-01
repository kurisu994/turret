// M1.2 Wave 3B（12C.3）安全 Force-Push with Lease 入口、高危确认弹窗、stale-lease 拒绝、在途取消不确定状态与恢复锁单测
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type CommandError,
  type ForcePushWithLeaseRequest,
  type IpcTransportAdapter,
  type RefTreeSnapshot,
  type RepoSnapshot,
  type SyncOperationResponse,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import {
  createForcePushOperations,
  formatForcePushFailureNotice,
  type ForcePushLeaseExecutionInput,
  type ForcePushLeaseExecutionResult,
} from '../../src/app/force-push-operations';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import type { ShellNoticeInput } from '../../src/app/branch-operation-feedback';
import { createActivityController } from '../../src/components/toolbar/Activity.controller';
import {
  buildRemoteHeadRefFromTrustedShortBranch,
  deriveForcePushContextSummary,
  evaluateForcePushEntryCapability,
  toCanonicalRemoteHeadRef,
  validateForcePushDialogDraft,
} from '../../src/components/toolbar/force-push-model';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  mount,
  unmount,
} from '../ui/a-shared';

const OID_LOCAL = '1'.repeat(40);
const OID_REMOTE = '2'.repeat(40);
const OID_REMOTE_NEW = '3'.repeat(40);

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: 'repo-fp-1',
    worktreePath: '/tmp/repo-fp-1',
    gitDirPath: '/tmp/repo-fp-1/.git',
    stateVersion: 8,
    indexVersion: 3,
    headKind: 'Normal',
    headBranch: 'feature/rewrite',
    headOid: OID_LOCAL,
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
    ...overrides,
  };
}

function makeRefs(): RefTreeSnapshot {
  return {
    repoId: 'repo-fp-1',
    stateVersion: 8,
    headRef: 'refs/heads/feature/rewrite',
    headOid: OID_LOCAL,
    dirty: false,
    lastFetchTimestampMs: 1_710_000_000_000,
    localBranches: [
      {
        fullName: 'refs/heads/feature/rewrite',
        shortName: 'feature/rewrite',
        kind: 'LocalBranch',
        targetOid: OID_LOCAL,
        isHead: true,
        upstreamFullName: 'refs/remotes/origin/feature/rewrite',
        aheadBehind: { ahead: 2, behind: 1, diverged: true },
        remoteName: 'origin',
      },
    ],
    remoteBranches: [
      {
        fullName: 'refs/remotes/origin/feature/rewrite',
        shortName: 'origin/feature/rewrite',
        kind: 'RemoteBranch',
        targetOid: OID_REMOTE,
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: 'origin',
        trackableBranchName: 'feature/rewrite',
      },
    ],
    tags: [],
  };
}

function makeStubActivity() {
  return createActivityController();
}

afterEach(() => {
  setIpcTransportAdapter(null);
  repoStore.reset();
  vi.restoreAllMocks();
});

describe('12C.3 安全 Force-Push with Lease 模型与凭据拦截', () => {
  it('正确推导远端候选与 expectedRemoteOid，并在推送地址嵌入明文凭据时拦截且不回显密钥', () => {
    const snap = makeSnapshot();
    const refs = makeRefs();

    const summary = deriveForcePushContextSummary(snap, refs);
    expect(summary.localBranch).toBe('feature/rewrite');
    expect(summary.defaultCandidate).toMatchObject({
      remoteName: 'origin',
      remoteRef: 'refs/heads/feature/rewrite',
      expectedRemoteOid: OID_REMOTE,
      isUpstream: true,
    });

    const badUrl = 'https://alice:super-secret-pat-999@github.com/org/repo.git';
    const invalidDraft = validateForcePushDialogDraft({
      repoId: snap.repoId,
      remoteName: 'origin',
      expectedPushUrl: badUrl,
      localBranch: 'feature/rewrite',
      expectedLocalOid: OID_LOCAL,
      remoteRef: 'refs/heads/feature/rewrite',
      expectedRemoteOid: OID_REMOTE,
      expectedStateVersion: snap.stateVersion,
    });
    expect(invalidDraft.ok).toBe(false);
    expect(invalidDraft.hasEmbeddedCredentials).toBe(true);
    expect(invalidDraft.errors.join(' ')).not.toContain('super-secret-pat-999');

    const validDraft = validateForcePushDialogDraft({
      repoId: snap.repoId,
      remoteName: 'origin',
      expectedPushUrl: 'https://github.com/org/repo.git',
      localBranch: 'feature/rewrite',
      expectedLocalOid: OID_LOCAL,
      remoteRef: 'refs/heads/feature/rewrite',
      expectedRemoteOid: OID_REMOTE,
      expectedStateVersion: snap.stateVersion,
    });
    expect(validDraft.ok).toBe(true);

    // 分离头态与恢复锁态正确禁用入口
    expect(
      evaluateForcePushEntryCapability({
        snapshot: makeSnapshot({ headKind: 'Detached', headBranch: null }),
      }).enabled,
    ).toBe(false);
    expect(
      evaluateForcePushEntryCapability({
        snapshot: snap,
        needsRecovery: true,
      }).enabled,
    ).toBe(false);
  });

  it('formatForcePushFailureNotice 对凭据拦截、认证失败、网络失败输出脱敏友好中文提示', () => {
    const credErr = formatForcePushFailureNotice({
      code: 'InvalidInput',
      message: 'https://u:my-secret-password@example.com/repo.git 被拦截',
      retryable: false,
      details: { reason: 'push_url_embedded_credentials_not_allowed' },
    });
    expect(credErr.title).toContain('凭据');
    expect(credErr.message).not.toContain('my-secret-password');

    const authErr = formatForcePushFailureNotice({
      code: 'AuthFailed',
      message: 'Bearer ghp_1234567890abcdef1234567890abcdef123456 认证失败',
      retryable: true,
      details: null,
    });
    expect(authErr.title).toContain('认证失败');
    expect(authErr.message).not.toContain('ghp_1234567890abcdef1234567890abcdef123456');
  });
});

describe('12C.3 Push 显式入口与 ForcePushLeaseDialog 高危确认弹窗交互', () => {
  it('Push 下拉菜单暴露独立 Force-Push with Lease 入口且绝不误触普通 Push', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const ClientPush = await compileClientSvelteComponent(
      'src/components/toolbar/Push.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    let normalPushCount = 0;
    let openForcePushCount = 0;

    const mounted = mount(ClientPush, {
      target: root,
      renderer: host.renderer,
      props: {
        snapshot: makeSnapshot(),
        refs: makeRefs(),
        upstreamStatus: 'configured',
        onPush: () => {
          normalPushCount += 1;
        },
        onOpenForcePushDialog: () => {
          openForcePushCount += 1;
        },
      },
    });

    try {
      await flushMicrotasks(4);
      flushSync();

      const toggle = host.findByTestId(root, 'push-options-toggle');
      expect(toggle).not.toBeNull();
      host.dispatchEvent(toggle!, 'click');
      await flushMicrotasks(4);
      flushSync();

      const menuItem = host.findByTestId(root, 'push-force-with-lease-menu-item');
      expect(menuItem).not.toBeNull();
      expect(host.getTextContent(menuItem!)).toContain('Force-Push with Lease');
      expect(host.getTextContent(menuItem!)).toContain('绝不降级为裸 --force');

      host.dispatchEvent(menuItem!, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(openForcePushCount).toBe(1);
      expect(normalPushCount).toBe(0);
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });

  it('ForcePushLeaseDialog 展示 expectedRemoteOid、强制勾选确认，并清晰呈现 stale-lease 与在途取消不确定状态', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const ClientDialog = await compileClientSvelteComponent(
      'src/components/toolbar/ForcePushLeaseDialog.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const executedInputs: ForcePushLeaseExecutionInput[] = [];
    let nextOutcome: ForcePushLeaseExecutionResult = {
      outcome: 'stale_lease',
      operationId: 'op-fp-1',
      message: '远端目标已前进，与预期 OID 不一致，远端未被改写。',
      nextStep: '请先执行 Fetch / Pull 核对远端最新提交后再试。',
      needsRecovery: false,
    };

    const mounted = mount(ClientDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        snapshot: makeSnapshot(),
        refs: makeRefs(),
        initialExpectedPushUrl: 'https://github.com/org/repo.git',
        onExecute: async (input: ForcePushLeaseExecutionInput) => {
          executedInputs.push(input);
          return nextOutcome;
        },
        onClose: () => {},
      },
    });

    try {
      await flushMicrotasks(4);
      flushSync();

      // 1. 清晰展示预期远端 OID（短 + 全哈希）且未勾选前提交按钮禁用
      const expectedOidBox = host.findByTestId(root, 'force-push-expected-remote-oid')!;
      expect(host.getTextContent(expectedOidBox)).toContain(OID_REMOTE.slice(0, 7));
      expect(host.getTextContent(expectedOidBox)).toContain(OID_REMOTE);
      expect(
        host.findByTestId(root, 'force-push-submit-btn')!.getAttribute('disabled'),
      ).not.toBeNull();

      // 2. 勾选确认并提交 -> stale-lease 拒绝横幅展示并复位勾选
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushMicrotasks(4);
      flushSync();
      expect(
        host.findByTestId(root, 'force-push-submit-btn')!.getAttribute('disabled'),
      ).toBeNull();

      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushMicrotasks(8);
      flushSync();

      expect(executedInputs).toHaveLength(1);
      expect(executedInputs[0]).toMatchObject({
        remoteName: 'origin',
        remoteRef: 'refs/heads/feature/rewrite',
        expectedRemoteOid: OID_REMOTE,
        expectedPushUrl: 'https://github.com/org/repo.git',
        confirmed: true,
      });
      expect(host.findByTestId(root, 'force-push-stale-lease-banner')).not.toBeNull();
      // 租约过期后必须复位确认勾选，防止盲点重复强推
      expect(
        host.findByTestId(root, 'force-push-submit-btn')!.getAttribute('disabled'),
      ).not.toBeNull();

      // 3. 重新勾选并模拟在途取消不确定状态
      nextOutcome = {
        outcome: 'cancelled_uncertain',
        operationId: 'op-fp-2',
        message: '在途取消后远端状态不确定，请以远端实际状态为准。',
        nextStep: '请先执行 Fetch / 手动刷新核对远端提交。',
        needsRecovery: true,
      };
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushMicrotasks(4);
      flushSync();

      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushMicrotasks(8);
      flushSync();
      expect(host.findByTestId(root, 'force-push-uncertain-banner')).not.toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'force-push-uncertain-banner')!),
      ).toContain('以远端实际状态为准');
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });
});

describe('12C.3 Force-Push with Lease 编排：Channel 流式执行、stale-lease、在途取消触发恢复锁与原子解锁', () => {
  it('覆盖未确认拦截、stale-lease 拒绝、在途取消不确定状态触发恢复锁与合法手动刷新解锁', async () => {
    const snap = makeSnapshot();
    const refs = makeRefs();
    const gen = repoStore.selectRepo(snap.repoId);
    expect(repoStore.applySnapshot(snap, { generation: gen })).toBe(true);

    const repoOpState = createRepoOperationState();
    const notices: ShellNoticeInput[] = [];
    const sentRequests: ForcePushWithLeaseRequest[] = [];
    let backendMode: 'stale_lease' | 'cancelled_uncertain' | 'success' = 'stale_lease';

    const adapter: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE) {
          const req = args?.request as ForcePushWithLeaseRequest;
          sentRequests.push(req);
          if (backendMode === 'stale_lease') {
            const resp: SyncOperationResponse = {
              operationId: req.operationId,
              snapshot: makeSnapshot({ stateVersion: 9 }),
              refs,
              hasConflicts: false,
              rejectedNonFastForward: true,
              diagnosticOutput: '! [rejected] (stale info)',
            };
            return resp as T;
          }
          if (backendMode === 'cancelled_uncertain') {
            const cancelErr: CommandError = {
              code: 'Cancelled',
              message: '推送进程已在传输阶段被终止，无法确认远端是否已落盘。',
              retryable: false,
              details: {
                remoteWritePossible: true,
                clientProcessState: 'terminated_after_spawn',
                observedRemoteOid: OID_REMOTE_NEW,
              },
            };
            throw cancelErr;
          }
          const resp: SyncOperationResponse = {
            operationId: req.operationId,
            snapshot: makeSnapshot({ stateVersion: 11 }),
            refs,
            hasConflicts: false,
            rejectedNonFastForward: false,
            diagnosticOutput: '',
          };
          return resp as T;
        }
        throw new Error(`Unexpected command: ${command}`);
      },
    };
    setIpcTransportAdapter(adapter);

    const fpOps = createForcePushOperations({
      activityController: makeStubActivity(),
      repoOperationState: repoOpState,
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      setNotice: (n) => {
        notices.push(n);
      },
      loadRefsForActiveRepo: async () => refs,
      rescanRepoSnapshot: async () => makeSnapshot({ stateVersion: 10 }),
      applyTransactionalRepoAndRefs: ({ snapshot }) => {
        const applied = repoStore.applySnapshot(snapshot, { generation: gen });
        return { snapshotApplied: applied, refsApplied: true };
      },
      cancelActiveSyncOperation: async () => true,
    });

    const baseInput: ForcePushLeaseExecutionInput = {
      repoId: snap.repoId,
      remoteName: 'origin',
      expectedPushUrl: 'https://github.com/org/repo.git',
      localBranch: 'feature/rewrite',
      expectedLocalOid: OID_LOCAL,
      remoteRef: 'refs/heads/feature/rewrite',
      expectedRemoteOid: OID_REMOTE,
      confirmed: true,
    };

    // 1. 未经确认被前端阻止（零 IPC）
    await expect(
      fpOps.executeForcePushWithLease({ ...baseInput, confirmed: false }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    expect(sentRequests).toHaveLength(0);

    // 2. stale-lease 拒绝：明确返回 stale_lease 且不自动重试或降级
    const staleRes = await fpOps.executeForcePushWithLease(baseInput);
    expect(staleRes.outcome).toBe('stale_lease');
    expect(staleRes.message).toContain('stale-lease');
    expect(staleRes.nextStep).toContain('Fetch / Pull');
    expect(sentRequests).toHaveLength(1);
    expect(sentRequests[0]?.expectedRemoteOid).toBe(OID_REMOTE);

    // 3. 在途取消不确定状态 -> 返回 cancelled_uncertain 并触发 Wave 2B 恢复锁
    backendMode = 'cancelled_uncertain';
    const cancelRes = await fpOps.executeForcePushWithLease(baseInput);
    expect(cancelRes.outcome).toBe('cancelled_uncertain');
    expect(cancelRes.needsRecovery).toBe(true);
    expect(cancelRes.observedRemoteOid).toBe(OID_REMOTE_NEW);
    expect(cancelRes.message).toContain('以远端实际状态为准');
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);
    const lockSeq = repoOpState.getWorkingCopyRecoveryLockSeq(snap.repoId, gen);

    // 4. 恢复锁生效期间禁止再次发起安全强推
    backendMode = 'success';
    await expect(fpOps.executeForcePushWithLease(baseInput)).rejects.toMatchObject({
      code: 'StaleState',
    });

    // 5. 过期刷新不可提前解锁；强推不确定态需本地快照与引用树双阶段同批次确认后才解锁
    repoOpState.recordRepoRefreshAccepted(snap.repoId, gen, {
      minLockSeq: lockSeq - 1,
      minRefreshAttemptSeq: 0,
    });
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);

    const attemptSeq = repoOpState.beginRepoRefreshAttempt(snap.repoId, gen);
    repoOpState.recordRepoRefreshAccepted(snap.repoId, gen, {
      minLockSeq: lockSeq,
      minRefreshAttemptSeq: attemptSeq,
    });
    // W3B-R1-P1-05：引用树尚未恢复确认前，强推恢复锁仍必须生效
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);

    // 同批次引用树核验也完成后原子解锁
    expect(
      repoOpState.recordRepoRefsRecoveryAccepted(snap.repoId, gen, {
        minLockSeq: lockSeq,
        confirmedRefreshAttemptSeq: attemptSeq,
      }),
    ).toBe(true);
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(false);

    // 6. 解锁后再次发起安全强推成功
    const okRes = await fpOps.executeForcePushWithLease(baseInput);
    expect(okRes.outcome).toBe('succeeded');
    expect(okRes.needsRecovery).toBe(false);
    expect(notices.length).toBeGreaterThanOrEqual(3);
  });
});

function createDeferred<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe('12C.3 Round 2 回归：P1-02 本地提交冻结、P1-03 短名规范化、P1-04 部分写入恢复锁、P1-05 先建锁再补扫与双阶段锁、P1-08 跨仓弹窗隔离', () => {
  it('W3B-R1-P1-03：远端分支短名为 refs/heads/main 时只拼接一次前缀并被校验拦截，空 trackableBranchName 禁止猜测候选', () => {
    expect(buildRemoteHeadRefFromTrustedShortBranch('refs/heads/main')).toBe(
      'refs/heads/refs/heads/main',
    );

    const snap = makeSnapshot({ headBranch: 'main' });
    const specialRefs: RefTreeSnapshot = {
      repoId: snap.repoId,
      stateVersion: snap.stateVersion,
      headRef: 'refs/heads/main',
      headOid: OID_LOCAL,
      dirty: false,
      lastFetchTimestampMs: 1_710_000_000_000,
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: OID_LOCAL,
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/refs/heads/main',
          aheadBehind: null,
          remoteName: 'origin',
        },
      ],
      remoteBranches: [
        {
          fullName: 'refs/remotes/origin/refs/heads/main',
          shortName: 'origin/refs/heads/main',
          kind: 'RemoteBranch',
          targetOid: OID_REMOTE,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
          trackableBranchName: 'refs/heads/main',
        },
        {
          fullName: 'refs/remotes/custom/mapped-only',
          shortName: 'custom/mapped-only',
          kind: 'RemoteBranch',
          targetOid: OID_REMOTE_NEW,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'custom',
          trackableBranchName: null,
        },
      ],
      tags: [],
    };

    const summary = deriveForcePushContextSummary(snap, specialRefs);
    // 1. trackableBranchName=null 的自定义 refspec 引用不得被猜成可执行候选
    expect(summary.candidates).toHaveLength(1);
    expect(summary.unmappedRemoteRefs).toContain('custom/mapped-only');
    // 2. 特殊短名 refs/heads/main 拼接为 refs/heads/refs/heads/main（绝不误归一成 refs/heads/main）
    const candidate = summary.candidates[0]!;
    expect(candidate.remoteRef).toBe('refs/heads/refs/heads/main');
    expect(candidate.remoteRef).not.toBe('refs/heads/main');

    // 3. 交给既有校验器必须明确拒绝，阻断强推
    const draftCheck = validateForcePushDialogDraft({
      repoId: snap.repoId,
      remoteName: candidate.remoteName,
      expectedPushUrl: 'https://github.com/org/repo.git',
      localBranch: 'main',
      expectedLocalOid: OID_LOCAL,
      remoteRef: candidate.remoteRef,
      expectedRemoteOid: candidate.expectedRemoteOid,
      expectedStateVersion: snap.stateVersion,
    });
    expect(draftCheck.ok).toBe(false);
  });

  it('W3B-R1-P1-02：勾选确认后本地提交 Amend 漂移立即失效且编排层拦下零 IPC，普通失败也消耗原有确认', async () => {
    const snapX = makeSnapshot({ headOid: OID_LOCAL, stateVersion: 10 });
    const gen = repoStore.selectRepo(snapX.repoId);
    repoStore.applySnapshot(snapX, { generation: gen });

    const sentReqs: ForcePushWithLeaseRequest[] = [];
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE) {
          sentReqs.push(args?.request as ForcePushWithLeaseRequest);
        }
        throw new Error(`Unexpected IPC: ${command}`);
      },
    });

    const fpOps = createForcePushOperations({
      activityController: makeStubActivity(),
      repoOperationState: createRepoOperationState(),
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      setNotice: () => {},
      loadRefsForActiveRepo: async () => makeRefs(),
      rescanRepoSnapshot: async () => snapX,
      applyTransactionalRepoAndRefs: () => ({
        snapshotApplied: true,
        refsApplied: true,
      }),
      cancelActiveSyncOperation: async () => true,
    });

    // 外部 Amend 将同分支本地 HEAD 从 OID_LOCAL 推进为 OID_REMOTE_NEW（远端租约不变）
    const snapY = makeSnapshot({ headOid: OID_REMOTE_NEW, stateVersion: 11 });
    repoStore.applySnapshot(snapY, { generation: gen });

    // 1. 编排层拒绝携带旧本地 OID X 的请求（零 IPC）
    await expect(
      fpOps.executeForcePushWithLease({
        repoId: snapX.repoId,
        remoteName: 'origin',
        expectedPushUrl: 'https://github.com/org/repo.git',
        localBranch: 'feature/rewrite',
        expectedLocalOid: OID_LOCAL,
        remoteRef: 'refs/heads/feature/rewrite',
        expectedRemoteOid: OID_REMOTE,
        confirmed: true,
        expectedSelectionGeneration: gen,
        expectedStateVersion: 10,
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });
    expect(sentReqs).toHaveLength(0);

    // 2. 弹窗在普通 failed 结果后消耗本次确认，用户未重新勾选无法二次提交
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const ClientDialog = await compileClientSvelteComponent(
      'src/components/toolbar/ForcePushLeaseDialog.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    let execCount = 0;

    const mounted = mount(ClientDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        snapshot: snapY,
        selectionGeneration: gen,
        dialogOpenToken: 1,
        refs: makeRefs(),
        initialExpectedPushUrl: 'https://github.com/org/repo.git',
        onExecute: async (): Promise<ForcePushLeaseExecutionResult> => {
          execCount += 1;
          return {
            outcome: 'failed',
            operationId: `op-fail-${execCount}`,
            message: '远端分支受保护，推送被拒绝',
            nextStep: null,
            needsRecovery: false,
          };
        },
        onClose: () => {},
      },
    });
    try {
      await flushMicrotasks(4);
      flushSync();

      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushMicrotasks(4);
      flushSync();
      expect(host.findByTestId(root, 'force-push-submit-btn')!.getAttribute('disabled')).toBeNull();

      // 首次提交返回普通 failed -> 必须消耗确认并重新禁用按钮
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushMicrotasks(8);
      flushSync();
      expect(execCount).toBe(1);
      expect(host.findByTestId(root, 'force-push-submit-btn')!.getAttribute('disabled')).not.toBeNull();

      // 未重新勾选时再次 submit -> 零派发
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushMicrotasks(6);
      expect(execCount).toBe(1);
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });

  it('W3B-R1-P1-04 & P1-05：partialWrite / porcelainIncomplete / unexpected_force_push_porcelain 立即先建双阶段恢复锁再补扫，自动补偿重扫不可解锁', async () => {
    const snap = makeSnapshot({ stateVersion: 15 });
    const refs = makeRefs();
    const gen = repoStore.selectRepo(snap.repoId);
    repoStore.applySnapshot(snap, { generation: gen });

    const errorCases: Array<{ label: string; details: Record<string, unknown> }> = [
      {
        label: 'partial_force_push_outcome',
        details: {
          reason: 'partial_force_push_outcome',
          partialWrite: true,
          autoRetryAllowed: false,
        },
      },
      {
        label: 'porcelain_stream_incomplete',
        details: {
          reason: 'porcelain_stream_incomplete',
          porcelainIncomplete: true,
          stdoutStreamIncomplete: true,
          autoRetryAllowed: false,
        },
      },
      {
        label: 'unexpected_force_push_porcelain',
        details: {
          reason: 'unexpected_force_push_porcelain',
          malformedTabLineCount: 2,
          autoRetryAllowed: false,
        },
      },
    ];

    for (const tc of errorCases) {
      const repoOpState = createRepoOperationState();
      const rescanBarrier = createDeferred<RepoSnapshot>();
      let rescanSawLockAlreadySet = false;
      let rescanAutoCompensatingFlag: boolean | undefined;

      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command === IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE) {
            const err: CommandError = {
              code: 'GitCliFailed',
              message: `强推返回异常结果 (${tc.label})`,
              retryable: false,
              details: tc.details,
            };
            throw err;
          }
          throw new Error(`Unexpected command: ${command}`);
        },
      });

      const fpOps = createForcePushOperations({
        activityController: makeStubActivity(),
        repoOperationState: repoOpState,
        isSameActiveRepoSession: (id, g) =>
          repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
        isAnyOperationBusy: () => false,
        setNotice: () => {},
        loadRefsForActiveRepo: async () => refs,
        rescanRepoSnapshot: async (_id, opts) => {
          // 关键断言：进入补偿重扫的瞬间恢复锁必须已经同步建立！
          rescanSawLockAlreadySet = repoOpState.isRepoNeedsRecovery(snap.repoId, gen);
          rescanAutoCompensatingFlag = opts?.autoCompensating;
          const rescanned = await rescanBarrier.promise;
          // 模拟补偿重扫将结果汇报给 repoOperationState（带 autoCompensating: true 绝不可解锁）
          repoOpState.recordRepoRefreshAccepted(snap.repoId, gen, {
            minLockSeq: repoOpState.getWorkingCopyRecoveryLockSeq(snap.repoId, gen),
            minRefreshAttemptSeq: repoOpState.getRepoRefreshAttemptSeq(snap.repoId, gen),
            autoCompensating: opts?.autoCompensating,
          });
          return rescanned;
        },
        applyTransactionalRepoAndRefs: () => ({
          snapshotApplied: true,
          refsApplied: true,
        }),
        cancelActiveSyncOperation: async () => true,
      });

      const runPromise = fpOps.executeForcePushWithLease({
        repoId: snap.repoId,
        remoteName: 'origin',
        expectedPushUrl: 'https://github.com/org/repo.git',
        localBranch: 'feature/rewrite',
        expectedLocalOid: OID_LOCAL,
        remoteRef: 'refs/heads/feature/rewrite',
        expectedRemoteOid: OID_REMOTE,
        confirmed: true,
      });

      await flushMicrotasks(10);
      expect(rescanSawLockAlreadySet).toBe(true);
      expect(rescanAutoCompensatingFlag).toBe(true);
      expect(repoOpState.isWorkingCopyRefsConfirmationRequired(snap.repoId, gen)).toBe(true);
      expect(repoOpState.canVerifyRemoteWithFetchDuringRecovery(snap.repoId, gen)).toBe(true);

      // 放行补偿重扫后，恢复锁仍必须完整保留
      rescanBarrier.resolve(makeSnapshot({ stateVersion: 16 }));
      const outcome = await runPromise;
      expect(outcome.outcome).toBe('uncertain_outcome');
      expect(outcome.needsRecovery).toBe(true);
      expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);
    }
  });

  it('W3B-R1-P1-08：A 仓强推迟到成功回包绝不误关 B 仓新打开的安全强推弹窗', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const ClientDialog = await compileClientSvelteComponent(
      'src/components/toolbar/ForcePushLeaseDialog.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const execDeferredA = createDeferred<ForcePushLeaseExecutionResult>();
    let closeCalls = 0;

    // 1. 先在 A 仓挂载弹窗并发起挂起中的强推
    const mountedA = mount(ClientDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        snapshot: makeSnapshot({ repoId: 'repo-fp-a' }),
        selectionGeneration: 1,
        dialogOpenToken: 1,
        refs: { ...makeRefs(), repoId: 'repo-fp-a' },
        initialExpectedPushUrl: 'https://github.com/org/repo-a.git',
        onExecute: () => execDeferredA.promise,
        onClose: () => {
          closeCalls += 1;
        },
      },
    });
    try {
      await flushMicrotasks(4);
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushMicrotasks(4);
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushMicrotasks(4);
      flushSync();

      // 模拟切仓到 B（卸载 A 弹窗并打开 B 弹窗）
      await unmount(mountedA);

      const rootB = host.createHostRoot();
      let closeCallsB = 0;
      const mountedB = mount(ClientDialog, {
        target: rootB,
        renderer: host.renderer,
        props: {
          snapshot: makeSnapshot({ repoId: 'repo-fp-b' }),
          selectionGeneration: 2,
          dialogOpenToken: 2,
          refs: { ...makeRefs(), repoId: 'repo-fp-b' },
          initialExpectedPushUrl: 'https://github.com/org/repo-b.git',
          onExecute: async (): Promise<ForcePushLeaseExecutionResult> => ({
            outcome: 'succeeded',
            operationId: 'op-b',
            message: 'ok',
            nextStep: null,
            needsRecovery: false,
          }),
          onClose: () => {
            closeCallsB += 1;
          },
        },
      });
      try {
        await flushMicrotasks(4);
        flushSync();

        // A 仓迟到的成功回包到达 -> 绝不调用 onClose（既不关 A 回调也不关 B 弹窗）
        execDeferredA.resolve({
          outcome: 'succeeded',
          operationId: 'op-a',
          message: 'A 仓强推成功',
          nextStep: null,
          needsRecovery: false,
        });
        await flushMicrotasks(8);
        flushSync();

        expect(closeCalls).toBe(0);
        expect(closeCallsB).toBe(0);
        expect(host.findByTestId(rootB, 'force-push-lease-dialog')).not.toBeNull();
      } finally {
        await unmount(mountedB);
      }
    } finally {
      restoreGlobals();
    }
  });
});

describe('12C.3 Round 3 最终收口回归：P1-03 尾部空白短名绝不改写、P1-05 错误远端核验不可解锁', () => {
  it('W3B-R1-P1-03：后端可信短名含尾部全角空格 U+3000 时保留原文、经单次前缀拼接后被协议校验器拦截，弹窗禁提零 IPC', async () => {
    const branchWithIdeographicSpace = 'main\u3000';
    expect(
      buildRemoteHeadRefFromTrustedShortBranch(branchWithIdeographicSpace),
    ).toBe(`refs/heads/${branchWithIdeographicSpace}`);
    expect(
      buildRemoteHeadRefFromTrustedShortBranch(branchWithIdeographicSpace),
    ).not.toBe('refs/heads/main');
    expect(toCanonicalRemoteHeadRef(`refs/heads/${branchWithIdeographicSpace}`)).toBe(
      `refs/heads/${branchWithIdeographicSpace}`,
    );
    expect(toCanonicalRemoteHeadRef(branchWithIdeographicSpace)).toBe(
      `refs/heads/${branchWithIdeographicSpace}`,
    );

    const snap = makeSnapshot({ headBranch: 'main' });
    const refsWithFullWidthSpace: RefTreeSnapshot = {
      repoId: snap.repoId,
      stateVersion: snap.stateVersion,
      headRef: 'refs/heads/main',
      headOid: OID_LOCAL,
      dirty: false,
      lastFetchTimestampMs: 1_710_000_000_000,
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: OID_LOCAL,
          isHead: true,
          upstreamFullName: `refs/remotes/origin/${branchWithIdeographicSpace}`,
          aheadBehind: null,
          remoteName: 'origin',
        },
      ],
      remoteBranches: [
        {
          fullName: `refs/remotes/origin/${branchWithIdeographicSpace}`,
          shortName: `origin/${branchWithIdeographicSpace}`,
          kind: 'RemoteBranch',
          targetOid: OID_REMOTE,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
          trackableBranchName: branchWithIdeographicSpace,
        },
      ],
      tags: [],
    };

    const summary = deriveForcePushContextSummary(snap, refsWithFullWidthSpace);
    expect(summary.defaultCandidate?.remoteBranch).toBe(branchWithIdeographicSpace);
    expect(summary.defaultCandidate?.remoteRef).toBe(
      `refs/heads/${branchWithIdeographicSpace}`,
    );

    // 校验器必须明确拒绝含全角空白的原始引用，绝不得因 trim() 改写为 refs/heads/main 而放行
    const draftCheck = validateForcePushDialogDraft({
      repoId: snap.repoId,
      remoteName: 'origin',
      expectedPushUrl: 'https://github.com/org/repo.git',
      localBranch: 'main',
      expectedLocalOid: OID_LOCAL,
      remoteRef: summary.defaultCandidate!.remoteRef,
      expectedRemoteOid: OID_REMOTE,
      expectedStateVersion: snap.stateVersion,
    });
    expect(draftCheck.ok).toBe(false);

    // 真实挂载 ForcePushLeaseDialog：默认载入含 U+3000 候选时确认框与提交按钮均禁用且零执行
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const ClientDialog = await compileClientSvelteComponent(
      'src/components/toolbar/ForcePushLeaseDialog.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    let executed = 0;

    const mounted = mount(ClientDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        snapshot: snap,
        refs: refsWithFullWidthSpace,
        initialExpectedPushUrl: 'https://github.com/org/repo.git',
        onExecute: async (): Promise<ForcePushLeaseExecutionResult> => {
          executed += 1;
          return {
            outcome: 'succeeded',
            operationId: 'should-not-run',
            message: 'should not execute',
            nextStep: null,
            needsRecovery: false,
          };
        },
        onClose: () => {},
      },
    });
    try {
      await flushMicrotasks(4);
      flushSync();

      const validationBox = host.findByTestId(root, 'force-push-validation-error');
      expect(validationBox).not.toBeNull();
      expect(
        host.findByTestId(root, 'force-push-confirm-checkbox')!.getAttribute('disabled'),
      ).not.toBeNull();
      expect(
        host.findByTestId(root, 'force-push-submit-btn')!.getAttribute('disabled'),
      ).not.toBeNull();

      // 即使强行触发 submit 也绝不发出任何执行
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushMicrotasks(6);
      expect(executed).toBe(0);
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });

  it('W3B-R1-P1-05：绑定目标远端 fork 的强推恢复锁拒绝 origin 核验解锁，仅接受 fork 同批次原子解锁', () => {
    const snap = makeSnapshot({ stateVersion: 30 });
    const gen = repoStore.selectRepo(snap.repoId);
    repoStore.applySnapshot(snap, { generation: gen });

    const repoOpState = createRepoOperationState();
    const lockSeq = repoOpState.markRepoNeedsRecovery(
      snap.repoId,
      '强推 fork 部分写入，状态不确定',
      {
        scope: 'working_copy',
        generation: gen,
        requiresRefsConfirmation: true,
        allowRemoteFetchVerification: true,
        verificationRemoteName: 'fork',
      },
    );
    expect(lockSeq).toBeGreaterThan(0);
    expect(repoOpState.getRecoveryVerificationRemoteName(snap.repoId, gen)).toBe(
      'fork',
    );

    const attempt1 = repoOpState.beginRepoRefreshAttempt(snap.repoId, gen);
    // 错误远端 origin 尝试确认快照与引用树 -> 必须全部被拒绝，恢复锁保持
    repoOpState.recordRepoRefreshAccepted(snap.repoId, gen, {
      minLockSeq: lockSeq,
      minRefreshAttemptSeq: attempt1,
      verifiedRemoteName: 'origin',
    });
    expect(
      repoOpState.recordRepoRefsRecoveryAccepted(snap.repoId, gen, {
        minLockSeq: lockSeq,
        confirmedRefreshAttemptSeq: attempt1,
        verifiedRemoteName: 'origin',
      }),
    ).toBe(false);
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);

    // 正确原强推目标远端 fork 同批次完成快照 + 引用树核验 -> 原子解锁
    const attempt2 = repoOpState.beginRepoRefreshAttempt(snap.repoId, gen);
    repoOpState.recordRepoRefreshAccepted(snap.repoId, gen, {
      minLockSeq: lockSeq,
      minRefreshAttemptSeq: attempt2,
      verifiedRemoteName: 'fork',
    });
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);
    expect(
      repoOpState.recordRepoRefsRecoveryAccepted(snap.repoId, gen, {
        minLockSeq: lockSeq,
        confirmedRefreshAttemptSeq: attempt2,
        verifiedRemoteName: 'fork',
      }),
    ).toBe(true);
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(false);
  });

  it('W3B-R1-P1-05 (Round 4)：恢复锁双阶段配对严格绑定 (stateVersion, headOid)，拒绝跨版本或跨 HEAD 拼接解锁', () => {
    const snap = makeSnapshot({ stateVersion: 61, headOid: OID_LOCAL });
    const gen = repoStore.selectRepo(snap.repoId);
    repoStore.applySnapshot(snap, { generation: gen });

    const repoOpState = createRepoOperationState();
    const lockSeq = repoOpState.markRepoNeedsRecovery(
      snap.repoId,
      '强推部分写入，需同批次核验快照与引用树',
      {
        scope: 'working_copy',
        generation: gen,
        requiresRefsConfirmation: true,
        allowRemoteFetchVerification: true,
        verificationRemoteName: 'origin',
      },
    );

    // 1. 快照已接纳 (v62, OID_LOCAL)
    const attempt1 = repoOpState.beginRepoRefreshAttempt(snap.repoId, gen);
    repoOpState.recordRepoRefreshAccepted(snap.repoId, gen, {
      minLockSeq: lockSeq,
      minRefreshAttemptSeq: attempt1,
      acceptedStateVersion: 62,
      acceptedHeadOid: OID_LOCAL,
    });
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);

    // 2. 跨版本 v63 引用树（即使尝试序号相同）绝不可解锁
    expect(
      repoOpState.recordRepoRefsRecoveryAccepted(snap.repoId, gen, {
        minLockSeq: lockSeq,
        confirmedRefreshAttemptSeq: attempt1,
        expectedStateVersion: 63,
        expectedHeadOid: OID_LOCAL,
      }),
    ).toBe(false);
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);

    // 3. 同版本但跨 HEAD 引用树绝不可解锁
    expect(
      repoOpState.recordRepoRefsRecoveryAccepted(snap.repoId, gen, {
        minLockSeq: lockSeq,
        confirmedRefreshAttemptSeq: attempt1,
        expectedStateVersion: 62,
        expectedHeadOid: OID_REMOTE,
      }),
    ).toBe(false);
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);

    // 4. 缺失快照身份的引用树确认绝不可绕过已绑定身份的快照确认
    expect(
      repoOpState.recordRepoRefsRecoveryAccepted(snap.repoId, gen, {
        minLockSeq: lockSeq,
        confirmedRefreshAttemptSeq: attempt1,
      }),
    ).toBe(false);
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);

    // 5. 精确匹配同批次 (v62, OID_LOCAL) 的引用树确认 -> 原子解锁
    expect(
      repoOpState.recordRepoRefsRecoveryAccepted(snap.repoId, gen, {
        minLockSeq: lockSeq,
        confirmedRefreshAttemptSeq: attempt1,
        expectedStateVersion: 62,
        expectedHeadOid: OID_LOCAL,
      }),
    ).toBe(true);
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(false);

    // 6. 反向顺序：引用树先到达 (v64, OID_LOCAL)，随后快照却接纳了 (v65, OID_LOCAL) -> 不得跨批次解锁且旧引用树戳作废
    const lockSeq2 = repoOpState.markRepoNeedsRecovery(
      snap.repoId,
      '第二次强推部分写入',
      {
        scope: 'working_copy',
        generation: gen,
        requiresRefsConfirmation: true,
        allowRemoteFetchVerification: true,
        verificationRemoteName: 'origin',
      },
    );
    const attempt2 = repoOpState.beginRepoRefreshAttempt(snap.repoId, gen);
    expect(
      repoOpState.recordRepoRefsRecoveryAccepted(snap.repoId, gen, {
        minLockSeq: lockSeq2,
        confirmedRefreshAttemptSeq: attempt2,
        expectedStateVersion: 64,
        expectedHeadOid: OID_LOCAL,
      }),
    ).toBe(false);
    repoOpState.recordRepoRefreshAccepted(snap.repoId, gen, {
      minLockSeq: lockSeq2,
      minRefreshAttemptSeq: attempt2,
      acceptedStateVersion: 65,
      acceptedHeadOid: OID_LOCAL,
    });
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);

    // 仅当 (v65, OID_LOCAL) 引用树到达时才原子解锁
    expect(
      repoOpState.recordRepoRefsRecoveryAccepted(snap.repoId, gen, {
        minLockSeq: lockSeq2,
        confirmedRefreshAttemptSeq: attempt2,
        expectedStateVersion: 65,
        expectedHeadOid: OID_LOCAL,
      }),
    ).toBe(true);
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(false);
  });
});
