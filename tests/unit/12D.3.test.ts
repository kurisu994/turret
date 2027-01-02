// M1.2 Wave 4B（12D.3）Remotes 管理模型、6 条远端 IPC 操作、多步失败回滚与切仓隔离单元测试
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type CommandError,
  type IpcTransportAdapter,
  type RemoteAddRequest,
  type RemoteDeleteRequest,
  type RemoteEntry,
  type RemoteMutationResponse,
  type RemotePruneRequest,
  type RemotePruneResponse,
  type RemoteRenameRequest,
  type RemoteSetUrlRequest,
  type RepoSnapshot,
  type SyncStreamFrame,
} from '$lib/ipc';
import type { RefTreeSnapshot } from '$lib/ipc_m11';
import { actionsStore } from '$stores/actions.svelte';
import { createFocusStore } from '$stores/focus.svelte';
import { repoStore } from '$stores/repo.svelte';
import { settingsStore } from '$stores/settings.svelte';
import { createAppAiConfigController } from '../../src/app/ai-config';
import { createAiActivityCoordinator } from '../../src/app/ai-activity-coordinator';
import type { ShellNoticeInput } from '../../src/app/branch-operation-feedback';
import { createRemoteOperations } from '../../src/app/remote-operations';
import {
  isRemotePruneProcessSpawnFailure,
  isRemotePruneTimeoutOrUncertainFailure,
} from '../../src/app/remote-operation-types';
import { createRemotesTagsLoader } from '../../src/app/remotes-tags-loader';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import { createShellDerivedState } from '../../src/app/shell-derived.svelte';
import { createShellRepoPipeline } from '../../src/app/shell-repo-pipeline';
import { runRepoSwitchCleanupEffect } from '../../src/app/shell-runtime-effects';
import { createShellViewState } from '../../src/app/shell-view-state.svelte';
import { createActivityController } from '../../src/components/toolbar/Activity.controller';
import { draftStore } from '$stores/draft.svelte';
import {
  buildRemoteContextMenuItems,
  formatRemoteSourceScopeLabel,
  validateRemoteAddDraft,
  validateRemoteEditDraft,
  validateRemoteRenameDraft,
} from '../../src/components/sidebar/remotes-model';

const OID_MAIN = '1'.repeat(40);
const OID_REMOTE = '2'.repeat(40);
const FP_ORIGIN = 'f'.repeat(64);
const ENTRY_ID_FETCH_A = 'a'.repeat(64);
const ENTRY_ID_FETCH_B = 'b'.repeat(64);
const ENTRY_ID_PUSH_C = 'c'.repeat(64);
const ENTRY_ID_PUSH_D = 'd'.repeat(64);

function createDeferred<T = void>(): {
  readonly promise: Promise<T>;
  readonly resolve: (value: T | PromiseLike<T>) => void;
  readonly reject: (reason?: unknown) => void;
} {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function asIpcResult<T>(value: unknown): T {
  return value as T;
}

function readNoticeField(
  notice: ShellNoticeInput | undefined,
  field: 'title' | 'message',
): string {
  if (!notice) {
    return '';
  }
  if (typeof notice === 'string') {
    return notice;
  }
  return notice[field] ?? '';
}

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: 'repo-rem-1',
    worktreePath: '/tmp/repo-rem-1',
    gitDirPath: '/tmp/repo-rem-1/.git',
    stateVersion: 12,
    indexVersion: 4,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: OID_MAIN,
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

function makeRefs(repoId = 'repo-rem-1', stateVersion = 13): RefTreeSnapshot {
  return {
    repoId,
    stateVersion,
    headRef: 'refs/heads/main',
    headOid: OID_MAIN,
    dirty: false,
    lastFetchTimestampMs: 1_710_000_000_000,
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: OID_MAIN,
        isHead: true,
        upstreamFullName: 'refs/remotes/origin/main',
        aheadBehind: { ahead: 0, behind: 0, diverged: false },
        remoteName: 'origin',
      },
    ],
    remoteBranches: [
      {
        fullName: 'refs/remotes/origin/main',
        shortName: 'origin/main',
        kind: 'RemoteBranch',
        targetOid: OID_REMOTE,
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: 'origin',
        trackableBranchName: 'main',
      },
    ],
    tags: [],
  };
}

function makeRemoteEntry(overrides: Partial<RemoteEntry> = {}): RemoteEntry {
  return {
    name: 'origin',
    fetchUrls: ['https://example.com/org/repo.git'],
    pushUrls: ['https://example.com/org/repo.git'],
    pushUrlInherited: true,
    fetchUrlEntries: [
      {
        entryId: ENTRY_ID_FETCH_A,
        displayUrl: 'https://example.com/org/repo.git',
        hasRedactedCredentials: false,
        sourceScope: 'local',
        editable: true,
      },
    ],
    pushUrlEntries: [],
    trackingBranches: ['origin/main', 'origin/stale'],
    upstreamLocalBranches: ['main'],
    configFingerprint: FP_ORIGIN,
    ...overrides,
  };
}

function createHarness(initialSnapshot = makeSnapshot()) {
  const initialGen = repoStore.selectRepo(initialSnapshot.repoId);
  repoStore.applySnapshot(initialSnapshot, {
    generation: initialGen,
  });
  const activityController = createActivityController();
  const repoOperationState = createRepoOperationState();
  const notices: ShellNoticeInput[] = [];
  const appliedTransactions: Array<{
    targetRepoId: string;
    stateVersion: number;
    refreshFailed?: boolean;
  }> = [];
  const remoteReloadCalls: Array<{ repoId: string; gen: number }> = [];
  const refReloadCalls: Array<{ repoId: string; gen: number }> = [];
  const appliedRemoteLists: Array<{
    repoId: string;
    remotes: readonly RemoteEntry[];
    stateVersion: number;
  }> = [];
  let historyRefName: string | null = 'refs/remotes/origin/main';
  let historyRefreshBumps = 0;
  const cancelBackendCalls: Array<{ operationId: string; repoId: string | null }> = [];
  let opSeq = 0;

  const ops = createRemoteOperations({
    activityController,
    repoOperationState,
    invokeCancelBackendOperation: async (operationId, repoId) => {
      cancelBackendCalls.push({ operationId, repoId });
    },
    isSameActiveRepoSession: (targetRepoId, capturedGen) =>
      repoStore.snapshot?.repoId === targetRepoId &&
      repoStore.selectionGeneration === capturedGen,
    isAnyOperationBusy: () => false,
    rescanRepoSnapshot: async () => repoStore.snapshot ?? initialSnapshot,
    loadRefsForActiveRepo: async (targetRepoId, capturedGen) => {
      refReloadCalls.push({ repoId: targetRepoId, gen: capturedGen });
    },
    loadRemotesForActiveRepo: async (targetRepoId, capturedGen) => {
      remoteReloadCalls.push({ repoId: targetRepoId, gen: capturedGen });
    },
    acceptTransactionalRemotes: (
      targetRepoId,
      _capturedGen,
      remotes,
      stateVersion,
    ) => {
      appliedRemoteLists.push({ repoId: targetRepoId, remotes, stateVersion });
      return true;
    },
    syncStoresAfterSnapshotApplied: () => {},
    applyTransactionalRepoAndRefs: (payload) => {
      appliedTransactions.push({
        targetRepoId: payload.targetRepoId,
        stateVersion: payload.snapshot.stateVersion,
        refreshFailed: payload.refreshFailed,
      });
      const snapshotApplied = repoStore.applySnapshot(payload.snapshot, {
        generation: payload.capturedGen,
      });
      return { snapshotApplied, refsApplied: snapshotApplied };
    },
    getHistoryRefName: () => historyRefName,
    setHistoryRefName: (refName) => {
      historyRefName = refName;
    },
    bumpHistoryRefreshSeq: () => {
      historyRefreshBumps += 1;
    },
    setNotice: (notice) => {
      notices.push(notice);
    },
    nextOperationId: (prefix) => `${prefix}-${++opSeq}`,
  });

  return {
    ops,
    activityController,
    repoOperationState,
    notices,
    appliedTransactions,
    remoteReloadCalls,
    refReloadCalls,
    appliedRemoteLists,
    getHistoryRefName: () => historyRefName,
    getHistoryRefreshBumps: () => historyRefreshBumps,
    getCancelBackendCalls: () => cancelBackendCalls,
  };
}

afterEach(() => {
  setIpcTransportAdapter(null);
  repoStore.reset();
  vi.restoreAllMocks();
});

describe('12D.3 Remotes 纯模型与表单校验', () => {
  it('validateRemoteAddDraft 拦截空名、重名、非法名称与明文凭据 URL，放行合法配置', () => {
    const dup = validateRemoteAddDraft({
      name: 'origin',
      fetchUrl: 'https://example.com/a.git',
      pushUrl: '',
      existingNames: ['origin'],
    });
    expect(dup.ok).toBe(false);
    expect(dup.nameError).toContain('已存在');

    const badName = validateRemoteAddDraft({
      name: 'bad..name',
      fetchUrl: 'https://example.com/a.git',
      pushUrl: '',
      existingNames: [],
    });
    expect(badName.ok).toBe(false);
    expect(badName.nameError).toBeTruthy();

    const leadingDash = validateRemoteAddDraft({
      name: '-origin',
      fetchUrl: 'https://example.com/a.git',
      pushUrl: '',
      existingNames: [],
    });
    expect(leadingDash.ok).toBe(false);

    const secretUrl = 'https://alice:my-top-secret-token@example.com/repo.git';
    const credFail = validateRemoteAddDraft({
      name: 'upstream',
      fetchUrl: secretUrl,
      pushUrl: '',
      existingNames: ['origin'],
    });
    expect(credFail.ok).toBe(false);
    expect(credFail.fetchUrlError).toContain('凭据');
    expect(credFail.fetchUrlError).not.toContain('my-top-secret-token');

    const valid = validateRemoteAddDraft({
      name: 'upstream',
      fetchUrl: 'https://example.com/upstream/repo.git',
      pushUrl: 'git@example.com:upstream/repo.git',
      existingNames: ['origin'],
    });
    expect(valid.ok).toBe(true);
    expect(valid.nameError).toBeNull();
    expect(valid.fetchUrlError).toBeNull();
    expect(valid.pushUrlError).toBeNull();
  });

  it('validateRemoteEditDraft 精确绑定多值槽位、支持恢复继承、拦截只读来源与零变更', () => {
    const multiRemote = makeRemoteEntry({
      fetchUrls: [
        'https://mirror-1.example.com/repo.git',
        'https://mirror-2.example.com/repo.git',
      ],
      pushUrls: [
        'git@push-1.example.com:repo.git',
        'git@push-2.example.com:repo.git',
      ],
      pushUrlInherited: false,
      fetchUrlEntries: [
        {
          entryId: ENTRY_ID_FETCH_A,
          displayUrl: 'https://mirror-1.example.com/repo.git',
          sourceScope: 'global',
          editable: false,
        },
        {
          entryId: ENTRY_ID_FETCH_B,
          displayUrl: 'https://mirror-2.example.com/repo.git',
          sourceScope: 'local',
          editable: true,
        },
      ],
      pushUrlEntries: [
        {
          entryId: ENTRY_ID_PUSH_C,
          displayUrl: 'git@push-1.example.com:repo.git',
          sourceScope: 'local',
          editable: true,
        },
        {
          entryId: ENTRY_ID_PUSH_D,
          displayUrl: 'git@push-2.example.com:repo.git',
          sourceScope: 'local',
          editable: true,
        },
      ],
    });

    // 不可编辑全局槽位拒绝修改
    const readonlyAttempt = validateRemoteEditDraft({
      remote: multiRemote,
      selectedFetchEntryId: ENTRY_ID_FETCH_A,
      fetchUrlInput: 'https://new.example.com/repo.git',
      selectedPushEntryId: ENTRY_ID_PUSH_C,
      pushUrlInput: 'git@push-1.example.com:repo.git',
      resetPushUrlToInherited: false,
    });
    expect(readonlyAttempt.ok).toBe(false);
    expect(readonlyAttempt.fetchUrlError).toContain('全局配置');

    // 修改第 2 个本地 Fetch 槽位 + 修改第 2 个 Push 槽位（精确绑定 SHA-256 entryId）
    const slotEdit = validateRemoteEditDraft({
      remote: multiRemote,
      selectedFetchEntryId: ENTRY_ID_FETCH_B,
      fetchUrlInput: 'https://mirror-2-new.example.com/repo.git',
      selectedPushEntryId: ENTRY_ID_PUSH_D,
      pushUrlInput: 'git@push-2-new.example.com:repo.git',
      resetPushUrlToInherited: false,
    });
    expect(slotEdit.ok).toBe(true);
    expect(slotEdit.payload).toMatchObject({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
      fetchUrl: 'https://mirror-2-new.example.com/repo.git',
      targetFetchUrlEntryId: ENTRY_ID_FETCH_B,
      expectedFetchUrl: 'https://mirror-2.example.com/repo.git',
      pushUrl: 'git@push-2-new.example.com:repo.git',
      targetPushUrlEntryId: ENTRY_ID_PUSH_D,
      expectedPushUrl: 'git@push-2.example.com:repo.git',
    });

    // 清除显式 Push URL 恢复继承 Fetch URL（与 pushUrl 互斥）
    const resetPush = validateRemoteEditDraft({
      remote: multiRemote,
      selectedFetchEntryId: ENTRY_ID_FETCH_B,
      fetchUrlInput: 'https://mirror-2.example.com/repo.git',
      selectedPushEntryId: ENTRY_ID_PUSH_C,
      pushUrlInput: 'git@push-1.example.com:repo.git',
      resetPushUrlToInherited: true,
    });
    expect(resetPush.ok).toBe(true);
    expect(resetPush.payload).toMatchObject({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
      resetPushUrlToInherited: true,
    });
    expect(resetPush.payload?.pushUrl).toBeUndefined();

    // 无任何变更拒绝提交
    const noChange = validateRemoteEditDraft({
      remote: multiRemote,
      selectedFetchEntryId: ENTRY_ID_FETCH_B,
      fetchUrlInput: 'https://mirror-2.example.com/repo.git',
      selectedPushEntryId: ENTRY_ID_PUSH_C,
      pushUrlInput: 'git@push-1.example.com:repo.git',
      resetPushUrlToInherited: false,
    });
    expect(noChange.ok).toBe(false);
    expect(noChange.hasChanges).toBe(false);
  });

  it('validateRemoteRenameDraft、buildRemoteContextMenuItems 与来源标签语义准确', () => {
    expect(
      validateRemoteRenameDraft({
        oldName: 'origin',
        newName: 'origin',
        existingNames: ['origin'],
      }).ok,
    ).toBe(false);
    expect(
      validateRemoteRenameDraft({
        oldName: 'origin',
        newName: 'upstream',
        existingNames: ['origin', 'upstream'],
      }).ok,
    ).toBe(false);
    expect(
      validateRemoteRenameDraft({
        oldName: 'origin',
        newName: 'backup',
        existingNames: ['origin'],
      }).ok,
    ).toBe(true);

    const items = buildRemoteContextMenuItems(makeRemoteEntry(), {
      isBusy: true,
      disabledReason: '仓库正在刷新',
    });
    expect(items.map((item) => item.id)).toEqual([
      'edit',
      'rename',
      'prune',
      'delete',
    ]);
    expect(items.every((item) => item.disabled)).toBe(true);
    expect(items[3].destructive).toBe(true);
    expect(formatRemoteSourceScopeLabel('included')).toBe('外部引入（只读）');
    expect(formatRemoteSourceScopeLabel('local')).toBe('本地配置');
  });
});

describe('12D.3 Remotes 6 条 IPC 操作、回滚异常、防重入与流式 Prune', () => {
  it('Add / SetUrl / Rename / Delete 精确构造参数、联动刷新并迁移历史视图引用', async () => {
    const h = createHarness();
    const capturedCalls: Array<{ cmd: string; req: unknown }> = [];

    const adapter: IpcTransportAdapter = {
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        capturedCalls.push({ cmd, req: args?.request });
        if (cmd === IPC_COMMANDS.REPO_REMOTE_ADD) {
          const req = args?.request as RemoteAddRequest;
          const res: RemoteMutationResponse = {
            operationId: req.operationId,
            affectedRemoteName: req.name,
            previousRemoteName: null,
            removedTrackingBranches: [],
            affectedUpstreamBranches: [],
            remotes: [
              makeRemoteEntry(),
              makeRemoteEntry({
                name: req.name,
                fetchUrls: [req.fetchUrl],
                pushUrls: [req.pushUrl ?? req.fetchUrl],
                pushUrlInherited: !req.pushUrl,
              }),
            ],
            snapshot: makeSnapshot({ stateVersion: 13 }),
          };
          return asIpcResult<T>(res);
        }
        if (cmd === IPC_COMMANDS.REPO_REMOTE_SET_URL) {
          const req = args?.request as RemoteSetUrlRequest;
          const res: RemoteMutationResponse = {
            operationId: req.operationId,
            affectedRemoteName: req.name,
            previousRemoteName: null,
            removedTrackingBranches: [],
            affectedUpstreamBranches: [],
            remotes: [makeRemoteEntry({ name: req.name, pushUrlInherited: true })],
            snapshot: makeSnapshot({ stateVersion: 14 }),
          };
          return asIpcResult<T>(res);
        }
        if (cmd === IPC_COMMANDS.REPO_REMOTE_RENAME) {
          const req = args?.request as RemoteRenameRequest;
          const res: RemoteMutationResponse = {
            operationId: req.operationId,
            affectedRemoteName: req.newName,
            previousRemoteName: req.oldName,
            removedTrackingBranches: [],
            affectedUpstreamBranches: ['main'],
            remotes: [makeRemoteEntry({ name: req.newName })],
            snapshot: makeSnapshot({ stateVersion: 15 }),
          };
          return asIpcResult<T>(res);
        }
        if (cmd === IPC_COMMANDS.REPO_REMOTE_DELETE) {
          const req = args?.request as RemoteDeleteRequest;
          const res: RemoteMutationResponse = {
            operationId: req.operationId,
            affectedRemoteName: req.name,
            previousRemoteName: null,
            removedTrackingBranches: ['primary/main'],
            affectedUpstreamBranches: ['main'],
            remotes: [],
            snapshot: makeSnapshot({ stateVersion: 16 }),
          };
          return asIpcResult<T>(res);
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    };
    setIpcTransportAdapter(adapter);

    // 1. Add
    const addRes = await h.ops.addRemote({
      name: 'upstream',
      fetchUrl: 'https://example.com/upstream.git',
      pushUrl: 'git@example.com:upstream.git',
    });
    expect(addRes.kind).toBe('add');
    expect(addRes.snapshotApplied).toBe(true);
    expect(h.appliedRemoteLists).toHaveLength(1);
    expect(h.appliedRemoteLists[0].remotes.map((r) => r.name)).toEqual([
      'origin',
      'upstream',
    ]);

    // 2. SetUrl（重置显式 Push URL）
    const setRes = await h.ops.setRemoteUrl({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
      resetPushUrlToInherited: true,
    });
    expect(setRes.kind).toBe('set_url');
    expect(capturedCalls[1].req).toMatchObject({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
      resetPushUrlToInherited: true,
    });

    // 3. Rename：正在浏览 refs/remotes/origin/main 自动迁移为 refs/remotes/primary/main
    const renameRes = await h.ops.renameRemote({
      oldName: 'origin',
      newName: 'primary',
      expectedConfigFingerprint: FP_ORIGIN,
    });
    expect(renameRes.kind).toBe('rename');
    expect(h.getHistoryRefName()).toBe('refs/remotes/primary/main');
    expect(h.refReloadCalls.length).toBeGreaterThanOrEqual(1);

    // 4. Delete 未确认必须零写入拦截
    const beforeDeleteCalls = capturedCalls.length;
    await expect(
      h.ops.deleteRemote({
        name: 'primary',
        expectedConfigFingerprint: FP_ORIGIN,
        confirmDelete: false,
      }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    expect(capturedCalls.length).toBe(beforeDeleteCalls);

    // 5. Delete 确认后执行并清理历史视图
    const delRes = await h.ops.deleteRemote({
      name: 'primary',
      expectedConfigFingerprint: FP_ORIGIN,
      confirmDelete: true,
    });
    expect(delRes.kind).toBe('delete');
    expect(h.getHistoryRefName()).toBeNull();
    expect(h.getHistoryRefreshBumps()).toBeGreaterThanOrEqual(1);
  });

  it('多步修改失败后精准区分回滚成功、回滚失败（rollbackError）与 exitUnconfirmed，并自动回写权威状态与恢复锁', async () => {
    const h = createHarness();
    const actualFallbackRemote = makeRemoteEntry({
      fetchUrls: ['https://partially-written.example.com/repo.git'],
    });

    // 场景 A：rollbackSucceeded = true（不触发恢复锁）
    setIpcTransportAdapter({
      invoke: async () => {
        const err: CommandError = {
          code: 'Internal',
          message: '写入 Push URL 失败，已回滚 Fetch URL',
          retryable: true,
          details: {
            rollbackAttempted: true,
            rollbackSucceeded: true,
            actualRemoteState: [makeRemoteEntry()],
          },
        };
        throw err;
      },
    });

    await expect(
      h.ops.setRemoteUrl({
        name: 'origin',
        fetchUrl: 'https://new.example.com/repo.git',
        pushUrl: 'git@bad.example.com:repo.git',
        expectedConfigFingerprint: FP_ORIGIN,
      }),
    ).rejects.toMatchObject({ code: 'Internal' });
    expect(h.repoOperationState.isRepoNeedsRecovery('repo-rem-1')).toBe(false);
    expect(readNoticeField(h.notices.at(-1), 'title')).toContain('已自动回滚');

    // 场景 B：rollbackSucceeded = false + rollbackError + partialWrite -> 触发恢复锁并回写 actualRemoteState
    setIpcTransportAdapter({
      invoke: async () => {
        const err: CommandError = {
          code: 'Internal',
          message: '更新远端 Push URL 失败',
          retryable: false,
          details: {
            rollbackAttempted: true,
            rollbackSucceeded: false,
            rollbackError: '无法还原 .git/config.lock',
            partialWrite: true,
            actualRemoteState: [actualFallbackRemote],
          },
        };
        throw err;
      },
    });

    await expect(
      h.ops.setRemoteUrl({
        name: 'origin',
        fetchUrl: 'https://partially-written.example.com/repo.git',
        pushUrl: 'git@bad.example.com:repo.git',
        expectedConfigFingerprint: FP_ORIGIN,
      }),
    ).rejects.toMatchObject({ code: 'Internal' });
    expect(h.repoOperationState.isRepoNeedsRecovery('repo-rem-1')).toBe(true);
    expect(
      h.repoOperationState.isWorkingCopyRefsConfirmationRequired('repo-rem-1'),
    ).toBe(true);
    expect(
      h.repoOperationState.isWorkingCopyRemotesConfirmationRequired('repo-rem-1'),
    ).toBe(true);
    // W4B-R1-P1-05：未经同批次引用树与远端配置核验，直接调用 clearRepoNeedsRecovery 绝不可提前解除恢复锁
    expect(h.repoOperationState.clearRepoNeedsRecovery('repo-rem-1')).toBe(false);
    expect(h.repoOperationState.isRepoNeedsRecovery('repo-rem-1')).toBe(true);
    expect(h.appliedRemoteLists.at(-1)?.remotes[0].fetchUrls[0]).toBe(
      'https://partially-written.example.com/repo.git',
    );
    expect(readNoticeField(h.notices.at(-1), 'message')).toContain(
      '无法还原 .git/config.lock',
    );

    // 独立 harness 测试场景 C：exitUnconfirmed 阻断补偿并要求双确认恢复锁
    const hExit = createHarness();
    setIpcTransportAdapter({
      invoke: async () => {
        const err: CommandError = {
          code: 'Internal',
          message: '子进程退出确认超时',
          retryable: false,
          details: {
            exitUnconfirmed: true,
            rollbackSkippedReason: 'exit_unconfirmed',
            writeOutcomeUncertain: true,
          },
        };
        throw err;
      },
    });

    await expect(
      hExit.ops.renameRemote({
        oldName: 'origin',
        newName: 'upstream',
        expectedConfigFingerprint: FP_ORIGIN,
      }),
    ).rejects.toMatchObject({ code: 'Internal' });
    expect(hExit.repoOperationState.isRepoNeedsRecovery('repo-rem-1')).toBe(true);
    expect(
      hExit.repoOperationState.isWorkingCopyRemotesConfirmationRequired(
        'repo-rem-1',
      ),
    ).toBe(true);
    expect(readNoticeField(hExit.notices.at(-1), 'title')).toContain(
      '进程退出未确认',
    );
  });

  it('Prune 接入流式通道与可控屏障取消、回显已清理分支与未知清理态恢复锁，并防并发重入', async () => {
    const h = createHarness();
    const invokeEntered = createDeferred<void>();
    const pruneRelease = createDeferred<RemotePruneResponse>();
    let capturedOpId = '';

    setIpcTransportAdapter({
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd === IPC_COMMANDS.REPO_REMOTE_PRUNE) {
          const req = args?.request as RemotePruneRequest;
          capturedOpId = req.operationId;
          const ch = args?.onEvent as { onmessage?: (f: SyncStreamFrame) => void };
          expect(typeof ch?.onmessage).toBe('function');
          ch.onmessage!({
            kind: 'progress',
            operationId: capturedOpId,
            seq: 1,
            phase: 'Fetching',
            message: 'Pruning origin...',
            percent: 50,
          });
          invokeEntered.resolve();
          return asIpcResult<T>(await pruneRelease.promise);
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });

    const prunePromise = h.ops.pruneRemote({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
    });

    // 通过可控 Promise 屏障确认已真实进入后端调用并处理流式进度帧（禁止固定 sleep）
    await invokeEntered.promise;
    const inflightActivity = h.repoOperationState.getSyncActivity('repo-rem-1');
    expect(inflightActivity.active).toBe(true);
    expect(inflightActivity.operationId).toBe(capturedOpId);
    expect(inflightActivity.message).toContain('Pruning origin...');
    expect(inflightActivity.percent).toBe(50);

    // 在途并发防重入：发起第二个写操作必须被立即拒绝
    await expect(
      h.ops.addRemote({
        name: 'mirror',
        fetchUrl: 'https://mirror.example.com/repo.git',
      }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });

    // 完成 Prune（返回 prunedTrackingBranches）
    pruneRelease.resolve({
      operationId: capturedOpId,
      remoteName: 'origin',
      remotes: [makeRemoteEntry({ trackingBranches: ['origin/main'] })],
      prunedTrackingBranches: ['origin/stale'],
      prunedTrackingBranchesUnknown: false,
      diagnosticOutput: ' * [pruned] origin/stale',
      snapshot: makeSnapshot({ stateVersion: 20 }),
      refs: makeRefs('repo-rem-1', 20),
      refreshFailed: false,
      refreshError: null,
    });

    const res = await prunePromise;
    expect(res.outcome).toBe('succeeded');
    expect(res.prunedTrackingBranches).toEqual(['origin/stale']);
    expect(res.needsRecovery).toBe(false);

    // 验证真实触发在途取消回调：断言取消送达对应 operationId 与 repoId，并建立双确认恢复锁
    const cancelInvokeEntered = createDeferred<void>();
    const cancelRejectBarrier = createDeferred<never>();
    let cancelOpId = '';
    setIpcTransportAdapter({
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd === IPC_COMMANDS.REPO_REMOTE_PRUNE) {
          const req = args?.request as RemotePruneRequest;
          cancelOpId = req.operationId;
          cancelInvokeEntered.resolve();
          return asIpcResult<T>(await cancelRejectBarrier.promise);
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });

    const cancellingPrune = h.ops.pruneRemote({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
    });
    await cancelInvokeEntered.promise;

    const activeTask = h.activityController
      .getState()
      .tasks.find((task) => task.operationId === cancelOpId);
    expect(activeTask).toBeDefined();
    await h.activityController.requestCancel(activeTask!.taskId);
    expect(h.getCancelBackendCalls()).toContainEqual({
      operationId: cancelOpId,
      repoId: 'repo-rem-1',
    });

    const cancelErr: CommandError = {
      code: 'Cancelled',
      message: '用户取消 Prune',
      retryable: false,
      details: {
        clientProcessState: 'terminated_after_start',
        processSpawned: true,
        remoteWritePossible: false,
        localWritePossible: true,
      },
    };
    cancelRejectBarrier.reject(cancelErr);

    const cancelRes = await cancellingPrune;
    expect(cancelRes.outcome).toBe('cancelled_uncertain');
    expect(cancelRes.needsRecovery).toBe(true);
    expect(h.repoOperationState.isRepoNeedsRecovery('repo-rem-1')).toBe(true);
    expect(
      h.repoOperationState.isWorkingCopyRefsConfirmationRequired('repo-rem-1'),
    ).toBe(true);
    expect(
      h.repoOperationState.isWorkingCopyRemotesConfirmationRequired('repo-rem-1'),
    ).toBe(true);
  });

  it('remotes-tags-loader 切仓时严格丢弃旧仓库迟到响应，绝不串仓污染', async () => {
    let activeRepoId: string | null = 'repo-A';
    let selectionGeneration = 1;
    const loaderState: {
      remotes: readonly RemoteEntry[] | null;
      repoId: string | null;
      stateVersion: number | null;
    } = {
      remotes: null,
      repoId: null,
      stateVersion: null,
    };

    let resolveRepoA!: (val: unknown) => void;
    setIpcTransportAdapter({
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd === IPC_COMMANDS.REPO_LIST_REMOTES) {
          const req = args?.request as { repoId: string };
          if (req.repoId === 'repo-A') {
            return await new Promise<T>((resolve) => {
              resolveRepoA = (v) => resolve(asIpcResult<T>(v));
            });
          }
          return asIpcResult<T>({
            repoId: 'repo-B',
            stateVersion: 2,
            remotes: [makeRemoteEntry({ name: 'remote-B' })],
          });
        }
        return asIpcResult<T>({
          repoId: (args?.request as { repoId?: string } | undefined)?.repoId ?? '',
          stateVersion: 1,
          tags: [],
        });
      },
    });

    const loader = createRemotesTagsLoader({
      isSameActiveRepoSession: (repoId, gen) =>
        activeRepoId === repoId && selectionGeneration === gen,
      setRemotesState: (next) => {
        loaderState.remotes = next.remotes;
        loaderState.repoId = next.repoId;
        loaderState.stateVersion = next.stateVersion;
      },
      getRemotesRepoId: () => loaderState.repoId,
      getRemotesStateVersion: () => loaderState.stateVersion,
      setTagsState: () => {},
      getTagsRepoId: () => null,
      getTagsStateVersion: () => null,
    });

    // 启动 Repo A 加载（未完成）
    const loadA = loader.loadRemotesForActiveRepo('repo-A', 1);

    // 切到 Repo B
    activeRepoId = 'repo-B';
    selectionGeneration = 2;
    loader.resetForRepoSwitch();
    await loader.loadRemotesForActiveRepo('repo-B', 2);
    expect(loaderState.repoId).toBe('repo-B');
    expect(loaderState.remotes?.map((r) => r.name)).toEqual(['remote-B']);

    // Repo A 迟到响应返回，必须被静默丢弃
    resolveRepoA({
      repoId: 'repo-A',
      stateVersion: 1,
      remotes: [makeRemoteEntry({ name: 'remote-A-stale' })],
    });
    const resA = await loadA;
    expect(resA.status).toBe('stale_session');

    expect(loaderState.repoId).toBe('repo-B');
    expect(loaderState.remotes?.map((r) => r.name)).toEqual(['remote-B']);
  });

  it('W4B-R1-P1-05：回滚失败与 Prune 不确定态恢复锁绝不因快照落盘提前解除，须同批次引用树与远端列表双核实后解锁', async () => {
    const repoId = 'repo-p1-05';
    const initialSnap = makeSnapshot({ repoId, stateVersion: 30, indexVersion: 5 });
    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(initialSnap, { generation: gen });

    const ui = createShellViewState();
    ui.isShellMounted = true;
    const focusStore = createFocusStore({ actions: actionsStore });
    const repoOperationState = createRepoOperationState({
      setFocusBusy: (busy) => focusStore.setBusy(busy),
    });
    const activityController = createActivityController();
    const fakeAiConfig = createAppAiConfigController({
      settings: settingsStore,
      draft: draftStore,
      canDispatchIpc: () => false,
    });
    const aiActivityCoordinator = createAiActivityCoordinator({
      draft: draftStore,
      activity: activityController,
    });
    const derived = createShellDerivedState({
      ui,
      repoOperationState,
      aiConfigController: fakeAiConfig,
      getActivityState: () => activityController.getState(),
      getWindowLabelProp: () => 'main',
      getResolvePreviewProp: () => undefined,
      getReleasePreviewProp: () => undefined,
      defaultResolvePreview: async () => null,
      defaultReleasePreview: () => {},
      deriveDefaultBookmarkName: (p) => p,
    });

    let currentSnapVersion = 31;
    let refsMode: 'barrier' | 'fail' | 'ok' = 'barrier';
    let remotesMode: 'barrier' | 'fail' | 'stale_version' | 'ok' = 'barrier';
    let refsEntered = createDeferred<void>();
    let refsBarrier = createDeferred<RefTreeSnapshot>();
    let remotesEntered = createDeferred<void>();
    let remotesBarrier = createDeferred<{
      repoId: string;
      stateVersion: number;
      remotes: RemoteEntry[];
    }>();

    setIpcTransportAdapter({
      invoke: async <T>(cmd: string) => {
        if (cmd === IPC_COMMANDS.REPO_LIST_REFS) {
          if (refsMode === 'fail') {
            throw {
              code: 'IoError',
              message: '模拟引用树读取失败',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
          if (refsMode === 'barrier') {
            refsEntered.resolve();
            return asIpcResult<T>(await refsBarrier.promise);
          }
          return asIpcResult<T>(makeRefs(repoId, currentSnapVersion));
        }
        if (cmd === IPC_COMMANDS.REPO_LIST_REMOTES) {
          if (remotesMode === 'fail') {
            throw {
              code: 'IoError',
              message: '模拟远端配置读取失败',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
          if (remotesMode === 'stale_version') {
            return asIpcResult<T>({
              repoId,
              stateVersion: currentSnapVersion - 1,
              remotes: [makeRemoteEntry()],
            });
          }
          if (remotesMode === 'barrier') {
            remotesEntered.resolve();
            return asIpcResult<T>(await remotesBarrier.promise);
          }
          return asIpcResult<T>({
            repoId,
            stateVersion: currentSnapVersion,
            remotes: [makeRemoteEntry({ name: 'origin-verified' })],
          });
        }
        if (cmd === IPC_COMMANDS.REPO_LIST_TAGS) {
          return asIpcResult<T>({
            repoId,
            stateVersion: currentSnapVersion,
            tags: [],
          });
        }
        if (cmd === IPC_COMMANDS.REPO_REMOTE_SET_URL) {
          throw {
            code: 'Internal',
            message: '更新 Push URL 失败',
            retryable: false,
            details: {
              rollbackAttempted: true,
              rollbackSucceeded: false,
              rollbackError: '回滚 .git/config 失败',
              partialWrite: true,
            },
          } satisfies CommandError;
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });

    const pipeline = createShellRepoPipeline({
      ui,
      derived,
      focusStore,
      repoOperationState,
      activityController,
      aiConfigController: fakeAiConfig,
      aiActivityCoordinator,
      cancelVerticalDrag: () => {},
      loadAndRestoreRepoLayout: async () => {},
      invokeRefreshRepoSnapshot: async () =>
        makeSnapshot({
          repoId,
          stateVersion: currentSnapVersion,
          indexVersion: 5,
        }),
      sanitizeToolbarError: (e) => e,
      invokeCancelBackendOperation: async () => {},
    });

    const remoteOps = createRemoteOperations({
      activityController,
      repoOperationState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: pipeline.isSameActiveRepoSession,
      isAnyOperationBusy: () => derived.isAnyOperationBusy,
      rescanRepoSnapshot: pipeline.rescanRepoSnapshot,
      loadRefsForActiveRepo: pipeline.loadRefsForActiveRepo,
      loadRemotesForActiveRepo: pipeline.loadRemotesForActiveRepo,
      acceptTransactionalRemotes: pipeline.acceptTransactionalRemotes,
      syncStoresAfterSnapshotApplied: pipeline.syncStoresAfterSnapshotApplied,
      applyTransactionalRepoAndRefs: pipeline.applyTransactionalRepoAndRefs,
      bumpHistoryRefreshSeq: () => {
        ui.historyRefreshSeq += 1;
      },
      setNotice: (notice) => {
        ui.setShellNotice(notice);
      },
    });

    // 1. 回滚失败建立双确认恢复锁
    await expect(
      remoteOps.setRemoteUrl({
        name: 'origin',
        fetchUrl: 'https://new.example.com/repo.git',
        pushUrl: 'git@bad.example.com:repo.git',
        expectedConfigFingerprint: FP_ORIGIN,
      }),
    ).rejects.toMatchObject({ code: 'Internal' });
    expect(repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(true);

    // 2. 启动恢复刷新：快照落盘后、refs 与 remotes 仍在屏障挂起期间，恢复锁绝不可提前解除
    const recoverAttempt1 = pipeline.recoverRepoAfterBranchRefreshFailure(repoId);
    await Promise.all([refsEntered.promise, remotesEntered.promise]);
    expect(repoStore.stateVersion).toBe(31);
    expect(repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(true);
    // 挂起期间仍禁止任何远端写操作
    await expect(
      remoteOps.addRemote({
        name: 'blocked-while-recovering',
        fetchUrl: 'https://blocked.example.com/repo.git',
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });

    // 3. 仅放行 refs 成功、remotes 失败 -> 仍须保留锁与警告通知，返回 false
    refsBarrier.resolve(makeRefs(repoId, 31));
    remotesBarrier.reject({
      code: 'IoError',
      message: '读取远端配置失败',
      retryable: true,
      details: null,
    } satisfies CommandError);
    expect(await recoverAttempt1).toBe(false);
    expect(repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(true);
    expect(ui.activeShellNoticeMeta?.title).toContain('远端配置核验未完成');

    // 4. 第二次恢复刷新：refs 成功但 remotes 返回旧版本（v31 而快照已 v32） -> 仍须保留锁
    currentSnapVersion = 32;
    refsMode = 'ok';
    remotesMode = 'stale_version';
    expect(await pipeline.recoverRepoAfterBranchRefreshFailure(repoId)).toBe(
      false,
    );
    expect(repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(true);

    // 5. 第三次恢复刷新：refs 失败而 remotes 成功 -> 仍须保留锁
    currentSnapVersion = 33;
    refsMode = 'fail';
    remotesMode = 'ok';
    expect(await pipeline.recoverRepoAfterBranchRefreshFailure(repoId)).toBe(
      false,
    );
    expect(repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(true);
    expect(ui.activeShellNoticeMeta?.title).toContain('引用树核验未完成');

    // 6. 第四次恢复刷新：同批次 snapshot(v34) + refs(v34) + remotes(v34) 全部核实 -> 原子解锁并提示已恢复
    currentSnapVersion = 34;
    refsMode = 'ok';
    remotesMode = 'ok';
    expect(await pipeline.recoverRepoAfterBranchRefreshFailure(repoId)).toBe(
      true,
    );
    expect(repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(false);
    expect(ui.activeShellNoticeMeta?.title).toBe('仓库状态已恢复');
    expect(ui.repoRemotes?.[0]?.name).toBe('origin-verified');

    aiActivityCoordinator.dispose();
  });

  it('W4B-R1-P1-06：远端写操作已确认成功但写后重扫失败时展示“已完成，刷新失败”、Activity 不标失败并保留双确认恢复锁', async () => {
    const h = createHarness();
    setIpcTransportAdapter({
      invoke: async () => {
        const err: CommandError = {
          code: 'IoError',
          message: '写后重扫 git status 超时',
          retryable: false,
          details: {
            writeOutcomeStatus: 'succeeded',
            writeSucceeded: true,
            partialWrite: false,
            writeOutcomeUncertain: false,
            refreshFailed: true,
            needsRecovery: true,
            autoRetryAllowed: false,
            reason: 'post_write_rescan_failed',
            completedAction: 'remote_rename',
            knownOutcome: {
              affectedRemoteName: 'primary',
              previousRemoteName: 'origin',
              removedTrackingBranches: [],
              affectedUpstreamBranches: ['main'],
              metadataRefreshFailed: true,
            },
            postProbeError: '无法重读远端元数据',
          },
        };
        throw err;
      },
    });

    await expect(
      h.ops.renameRemote({
        oldName: 'origin',
        newName: 'primary',
        expectedConfigFingerprint: FP_ORIGIN,
      }),
    ).rejects.toMatchObject({ code: 'IoError' });

    // 1. Activity 必须完成而非失败，输出包含已完成与已知重命名结果
    const tasks = h.activityController.getState().tasks;
    expect(tasks).toHaveLength(1);
    expect(tasks[0].status).toBe('completed');
    const taskOutput = tasks[0].lines.map((line) => line.text).join('\n');
    expect(taskOutput).toContain('已完成');
    expect(taskOutput).toContain('origin');
    expect(taskOutput).toContain('primary');

    // 2. 通知必须为 warning/partial，明确告知操作已完成、刷新失败且请勿重复执行
    const lastNotice = h.notices.at(-1);
    expect(typeof lastNotice).toBe('object');
    if (lastNotice && typeof lastNotice === 'object') {
      expect(lastNotice.level).toBe('warning');
      expect(lastNotice.category).toBe('partial');
      expect(lastNotice.title).toContain('已完成，刷新失败');
      expect(lastNotice.message).toContain('origin');
      expect(lastNotice.message).toContain('primary');
      expect(lastNotice.nextStep).toContain('请勿重复执行');
    }

    // 3. 历史引用按 knownOutcome 迁移，同时保留双确认恢复锁阻止重复操作
    expect(h.getHistoryRefName()).toBe('refs/remotes/primary/main');
    expect(h.repoOperationState.isRepoNeedsRecovery('repo-rem-1')).toBe(true);
    expect(
      h.repoOperationState.isWorkingCopyRefsConfirmationRequired('repo-rem-1'),
    ).toBe(true);
    expect(
      h.repoOperationState.isWorkingCopyRemotesConfirmationRequired('repo-rem-1'),
    ).toBe(true);

    // 4. 在未刷新核实前尝试再次执行必须被恢复锁拦截
    await expect(
      h.ops.renameRemote({
        oldName: 'origin',
        newName: 'primary',
        expectedConfigFingerprint: FP_ORIGIN,
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });
  });

  it('W4B-R1-P1-05（跨切仓）：A 仓回滚失败或 Prune 不确定态建锁后，经 A → B → A 切仓绝不可绕过恢复锁，须新会话同版本双确认解锁', async () => {
    const repoA = 'repo-p1-05-a';
    const repoB = 'repo-p1-05-b';
    const genA1 = repoStore.selectRepo(repoA);
    repoStore.applySnapshot(
      makeSnapshot({
        repoId: repoA,
        worktreePath: '/tmp/repo-p1-05-a',
        gitDirPath: '/tmp/repo-p1-05-a/.git',
        stateVersion: 30,
        indexVersion: 5,
      }),
      { generation: genA1 },
    );

    const ui = createShellViewState();
    ui.isShellMounted = true;
    ui.lastObservedBusyRepoId = repoA;
    ui.lastObservedSelectionGeneration = genA1;
    const focusStore = createFocusStore({ actions: actionsStore });
    const repoOperationState = createRepoOperationState({
      setFocusBusy: (busy) => focusStore.setBusy(busy),
    });
    const activityController = createActivityController();
    const fakeAiConfig = createAppAiConfigController({
      settings: settingsStore,
      draft: draftStore,
      canDispatchIpc: () => false,
    });
    const aiActivityCoordinator = createAiActivityCoordinator({
      draft: draftStore,
      activity: activityController,
    });
    const derived = createShellDerivedState({
      ui,
      repoOperationState,
      aiConfigController: fakeAiConfig,
      getActivityState: () => activityController.getState(),
      getWindowLabelProp: () => 'main',
      getResolvePreviewProp: () => undefined,
      getReleasePreviewProp: () => undefined,
      defaultResolvePreview: async () => null,
      defaultReleasePreview: () => {},
      deriveDefaultBookmarkName: (p) => p,
    });

    let repoASnapVersion = 31;
    let failRepoAMetadata = true;
    let remoteAddCalls = 0;

    setIpcTransportAdapter({
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd === IPC_COMMANDS.REPO_REMOTE_SET_URL) {
          throw {
            code: 'Internal',
            message: '更新 Push URL 失败',
            retryable: false,
            details: {
              rollbackAttempted: true,
              rollbackSucceeded: false,
              rollbackError: '回滚 .git/config 失败',
              partialWrite: true,
            },
          } satisfies CommandError;
        }
        if (cmd === IPC_COMMANDS.REPO_REMOTE_PRUNE) {
          throw {
            code: 'GitCliFailed',
            message: 'git remote prune: command stream drain timed out',
            retryable: true,
            details: { exitCode: 0, stderr: '' },
          } satisfies CommandError;
        }
        if (cmd === IPC_COMMANDS.REPO_REMOTE_ADD) {
          remoteAddCalls += 1;
          const req = args?.request as RemoteAddRequest;
          const nextSnap = makeSnapshot({
            repoId: req.repoId,
            worktreePath: `/tmp/${req.repoId}`,
            gitDirPath: `/tmp/${req.repoId}/.git`,
            stateVersion: (repoStore.snapshot?.stateVersion ?? 30) + 1,
            indexVersion: 5,
          });
          return asIpcResult<T>({
            operationId: req.operationId,
            snapshot: nextSnap,
            remotes: [makeRemoteEntry({ name: req.name })],
            affectedRemoteName: req.name,
            previousRemoteName: null,
            removedTrackingBranches: [],
            affectedUpstreamBranches: [],
          } satisfies RemoteMutationResponse);
        }
        if (cmd === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = args?.request as { repoId: string };
          if (req.repoId === repoA && failRepoAMetadata) {
            throw {
              code: 'IoError',
              message: '模拟 A 仓引用树读取失败',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
          return asIpcResult<T>(
            makeRefs(
              req.repoId,
              req.repoId === repoA ? repoASnapVersion : 10,
            ),
          );
        }
        if (cmd === IPC_COMMANDS.REPO_LIST_REMOTES) {
          const req = args?.request as { repoId: string };
          if (req.repoId === repoA && failRepoAMetadata) {
            throw {
              code: 'IoError',
              message: '模拟 A 仓远端列表读取失败',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
          return asIpcResult<T>({
            repoId: req.repoId,
            stateVersion: req.repoId === repoA ? repoASnapVersion : 10,
            remotes: [makeRemoteEntry({ name: 'origin-after-switch' })],
          });
        }
        if (cmd === IPC_COMMANDS.REPO_LIST_TAGS) {
          const req = args?.request as { repoId: string };
          return asIpcResult<T>({
            repoId: req.repoId,
            stateVersion: req.repoId === repoA ? repoASnapVersion : 10,
            tags: [],
          });
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });

    const pipeline = createShellRepoPipeline({
      ui,
      derived,
      focusStore,
      repoOperationState,
      activityController,
      aiConfigController: fakeAiConfig,
      aiActivityCoordinator,
      cancelVerticalDrag: () => {},
      loadAndRestoreRepoLayout: async () => {},
      invokeRefreshRepoSnapshot: async (targetId) =>
        makeSnapshot({
          repoId: targetId,
          worktreePath: `/tmp/${targetId}`,
          gitDirPath: `/tmp/${targetId}/.git`,
          stateVersion: targetId === repoA ? repoASnapVersion : 10,
          indexVersion: 5,
        }),
      sanitizeToolbarError: (e) => e,
      invokeCancelBackendOperation: async () => {},
    });

    const remoteOps = createRemoteOperations({
      activityController,
      repoOperationState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: pipeline.isSameActiveRepoSession,
      isAnyOperationBusy: () => derived.isAnyOperationBusy,
      rescanRepoSnapshot: pipeline.rescanRepoSnapshot,
      loadRefsForActiveRepo: pipeline.loadRefsForActiveRepo,
      loadRemotesForActiveRepo: pipeline.loadRemotesForActiveRepo,
      acceptTransactionalRemotes: pipeline.acceptTransactionalRemotes,
      syncStoresAfterSnapshotApplied: pipeline.syncStoresAfterSnapshotApplied,
      applyTransactionalRepoAndRefs: pipeline.applyTransactionalRepoAndRefs,
      bumpHistoryRefreshSeq: () => {
        ui.historyRefreshSeq += 1;
      },
      setNotice: (notice) => {
        ui.setShellNotice(notice);
      },
    });

    // 1. A 仓远端配置回滚失败，建立双确认恢复锁
    await expect(
      remoteOps.setRemoteUrl({
        name: 'origin',
        fetchUrl: 'https://new.example.com/repo.git',
        pushUrl: 'git@bad.example.com:repo.git',
        expectedConfigFingerprint: FP_ORIGIN,
      }),
    ).rejects.toMatchObject({ code: 'Internal' });
    expect(repoOperationState.isRepoNeedsRecovery(repoA, genA1)).toBe(true);
    expect(derived.activeRepoNeedsRecovery).toBe(true);
    expect(derived.canManageRemotesNow).toBe(false);

    // 2. 切换到 B 仓，执行真实切仓清理（sessionCleanup: true），验证 B 仓不受 A 仓锁阻塞
    const genB = repoStore.selectRepo(repoB);
    const snapB = makeSnapshot({
      repoId: repoB,
      worktreePath: '/tmp/repo-p1-05-b',
      gitDirPath: '/tmp/repo-p1-05-b/.git',
      stateVersion: 10,
      indexVersion: 1,
    });
    repoStore.applySnapshot(snapB, { generation: genB });
    runRepoSwitchCleanupEffect(ui, repoOperationState, () => {});
    pipeline.syncStoresAfterSnapshotApplied(snapB, true);
    expect(repoOperationState.isRepoNeedsRecovery(repoB, genB)).toBe(false);
    expect(derived.activeRepoNeedsRecovery).toBe(false);
    expect(derived.canManageRemotesNow).toBe(true);

    // 3. 切回 A 仓并接纳推进版本的新快照 v31，同时令 A 仓引用树与远端列表读取失败
    const genA2 = repoStore.selectRepo(repoA);
    expect(genA2).not.toBe(genA1);
    const snapAv31 = makeSnapshot({
      repoId: repoA,
      worktreePath: '/tmp/repo-p1-05-a',
      gitDirPath: '/tmp/repo-p1-05-a/.git',
      stateVersion: 31,
      indexVersion: 5,
    });
    repoStore.applySnapshot(snapAv31, { generation: genA2 });
    runRepoSwitchCleanupEffect(ui, repoOperationState, () => {});
    pipeline.syncStoresAfterSnapshotApplied(snapAv31, true);
    await Promise.resolve();
    await Promise.resolve();

    // 4. 新会话必须继续锁定且禁止写入，新增远端零 IPC
    expect(repoOperationState.isRepoNeedsRecovery(repoA, genA2)).toBe(true);
    expect(
      repoOperationState.isWorkingCopyRefsConfirmationRequired(repoA, genA2),
    ).toBe(true);
    expect(
      repoOperationState.isWorkingCopyRemotesConfirmationRequired(repoA, genA2),
    ).toBe(true);
    expect(derived.activeRepoNeedsRecovery).toBe(true);
    expect(derived.canManageRemotesNow).toBe(false);
    await expect(
      remoteOps.addRemote({
        name: 'bypass-attempt',
        fetchUrl: 'https://bypass.example.com/repo.git',
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });
    expect(remoteAddCalls).toBe(0);

    // 5. 旧会话 genA1 的迟到确认绝不可解除新会话 genA2 的恢复锁
    expect(
      repoOperationState.recordRepoRefsRecoveryAccepted(repoA, genA1, {
        confirmedRefreshAttemptSeq: 1,
        expectedStateVersion: 31,
        expectedHeadOid: OID_MAIN,
      }),
    ).toBe(false);
    expect(
      repoOperationState.recordRepoRemotesRecoveryAccepted(repoA, genA1, {
        confirmedRefreshAttemptSeq: 1,
        expectedStateVersion: 31,
        expectedHeadOid: OID_MAIN,
      }),
    ).toBe(false);
    expect(repoOperationState.isRepoNeedsRecovery(repoA, genA2)).toBe(true);

    // 6. 新会话刷新恢复时若 refs/remotes 仍失败，恢复锁保持；双确认均成功后解锁并放行写入
    repoASnapVersion = 32;
    expect(await pipeline.recoverRepoAfterBranchRefreshFailure(repoA)).toBe(
      false,
    );
    expect(repoOperationState.isRepoNeedsRecovery(repoA, genA2)).toBe(true);

    failRepoAMetadata = false;
    repoASnapVersion = 33;
    expect(await pipeline.recoverRepoAfterBranchRefreshFailure(repoA)).toBe(
      true,
    );
    expect(repoOperationState.isRepoNeedsRecovery(repoA, genA2)).toBe(false);
    expect(derived.activeRepoNeedsRecovery).toBe(false);
    expect(derived.canManageRemotesNow).toBe(true);

    await remoteOps.addRemote({
      name: 'after-recovery',
      fetchUrl: 'https://after.example.com/repo.git',
    });
    expect(remoteAddCalls).toBe(1);

    // 7. 同理验证 Prune 超时建锁后经 A → B → A 切仓同样不可绕过
    const pruneRes = await remoteOps.pruneRemote({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
    });
    expect(pruneRes.needsRecovery).toBe(true);
    expect(pruneRes.prunedTrackingBranchesUnknown).toBe(true);
    expect(repoOperationState.isRepoNeedsRecovery(repoA, genA2)).toBe(true);

    const genB2 = repoStore.selectRepo(repoB);
    repoStore.applySnapshot(snapB, { generation: genB2 });
    runRepoSwitchCleanupEffect(ui, repoOperationState, () => {});
    expect(repoOperationState.isRepoNeedsRecovery(repoB, genB2)).toBe(false);

    failRepoAMetadata = true;
    const genA3 = repoStore.selectRepo(repoA);
    const snapAv35 = makeSnapshot({
      repoId: repoA,
      worktreePath: '/tmp/repo-p1-05-a',
      gitDirPath: '/tmp/repo-p1-05-a/.git',
      stateVersion: 35,
      indexVersion: 5,
    });
    repoStore.applySnapshot(snapAv35, { generation: genA3 });
    runRepoSwitchCleanupEffect(ui, repoOperationState, () => {});
    expect(repoOperationState.isRepoNeedsRecovery(repoA, genA3)).toBe(true);
    await expect(
      remoteOps.addRemote({
        name: 'bypass-after-prune',
        fetchUrl: 'https://bypass-prune.example.com/repo.git',
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });
    expect(remoteAddCalls).toBe(1);

    aiActivityCoordinator.dispose();
  });

  it('W4B-R2-P1-01：Prune 进入执行阶段后排流超时（exitCode=0）、命令超时与进程退出未确认均保守建双确认锁并标记清理范围未知', async () => {
    // 场景 1：真实 Rust env_fix/cancel.rs 排流超时结构（GitCliFailed，仅 exitCode=0 与 stderr）
    const hDrain = createHarness();
    const drainTimeoutErr: CommandError = {
      code: 'GitCliFailed',
      message: 'git remote prune: command stream drain timed out',
      retryable: true,
      details: {
        exitCode: 0,
        stderr: '',
      },
    };
    expect(isRemotePruneTimeoutOrUncertainFailure(drainTimeoutErr)).toBe(true);
    setIpcTransportAdapter({
      invoke: async () => {
        throw drainTimeoutErr;
      },
    });
    const drainRes = await hDrain.ops.pruneRemote({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
    });
    expect(drainRes.outcome).toBe('failed');
    expect(drainRes.prunedTrackingBranchesUnknown).toBe(true);
    expect(drainRes.needsRecovery).toBe(true);
    expect(drainRes.nextStep).toContain('刷新恢复');
    expect(drainRes.nextStep).not.toContain('核对输入参数与错误详情后重试');
    expect(hDrain.repoOperationState.isRepoNeedsRecovery('repo-rem-1')).toBe(
      true,
    );
    expect(
      hDrain.repoOperationState.isWorkingCopyRefsConfirmationRequired(
        'repo-rem-1',
      ),
    ).toBe(true);
    expect(
      hDrain.repoOperationState.isWorkingCopyRemotesConfirmationRequired(
        'repo-rem-1',
      ),
    ).toBe(true);
    await expect(
      hDrain.ops.addRemote({
        name: 'blocked-after-prune-drain-timeout',
        fetchUrl: 'https://blocked.example.com/repo.git',
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });

    // 场景 2：真实 Rust 命令超时结构（GitCliFailed，command timed out，exitCode=null）
    const hCmdTimeout = createHarness();
    setIpcTransportAdapter({
      invoke: async () => {
        throw {
          code: 'GitCliFailed',
          message: 'git remote prune: command timed out',
          retryable: true,
          details: {
            exitCode: null,
            stderr: '',
          },
        } satisfies CommandError;
      },
    });
    const cmdTimeoutRes = await hCmdTimeout.ops.pruneRemote({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
    });
    expect(cmdTimeoutRes.outcome).toBe('failed');
    expect(cmdTimeoutRes.prunedTrackingBranchesUnknown).toBe(true);
    expect(cmdTimeoutRes.needsRecovery).toBe(true);
    expect(
      hCmdTimeout.repoOperationState.isRepoNeedsRecovery('repo-rem-1'),
    ).toBe(true);
    expect(
      hCmdTimeout.repoOperationState.isWorkingCopyRemotesConfirmationRequired(
        'repo-rem-1',
      ),
    ).toBe(true);

    // 场景 3：真实 Rust 进程退出未确认结构（IoError，reason='process_exit_unconfirmed'）-> 同样标记清理范围未知并建双确认锁
    const hUnconfirmed = createHarness();
    setIpcTransportAdapter({
      invoke: async () => {
        throw {
          code: 'IoError',
          message:
            'git remote prune: 超时后进程树退出未确认（exit_unconfirmed），已保留后台监管并拒绝提前结算',
          retryable: false,
          details: {
            reason: 'process_exit_unconfirmed',
            terminationState: 'exit_unconfirmed',
            detail: 'timeout waiting for child',
            cancelled: false,
            timedOut: true,
            rootSucceeded: false,
          },
        } satisfies CommandError;
      },
    });
    const unconfirmedRes = await hUnconfirmed.ops.pruneRemote({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
    });
    expect(unconfirmedRes.outcome).toBe('failed');
    expect(unconfirmedRes.prunedTrackingBranchesUnknown).toBe(true);
    expect(unconfirmedRes.needsRecovery).toBe(true);
    expect(
      hUnconfirmed.repoOperationState.isRepoNeedsRecovery('repo-rem-1'),
    ).toBe(true);
    expect(
      hUnconfirmed.repoOperationState.isWorkingCopyRemotesConfirmationRequired(
        'repo-rem-1',
      ),
    ).toBe(true);

    // 场景 4（对照）：普通认证失败或明确未进入清理的远端不可达失败不误建恢复锁
    const hAuthFail = createHarness();
    setIpcTransportAdapter({
      invoke: async () => {
        throw {
          code: 'AuthFailed',
          message: 'git remote prune: Authentication failed',
          retryable: false,
          details: { exitCode: 128, stderr: 'Authentication failed' },
        } satisfies CommandError;
      },
    });
    const authRes = await hAuthFail.ops.pruneRemote({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
    });
    expect(authRes.outcome).toBe('failed');
    expect(authRes.prunedTrackingBranchesUnknown).toBe(false);
    expect(authRes.needsRecovery).toBe(false);
    expect(
      hAuthFail.repoOperationState.isRepoNeedsRecovery('repo-rem-1'),
    ).toBe(false);
  });

  it('W4B-R2-P1-01（第 4 轮收口）：Prune 执行期遇信号终止（GitCliFailed / terminated by signal, details: null）等不确定异常必须建双确认锁并阻止二次 Prune', async () => {
    // 1. Rust env_fix/cancel.rs + ipc.rs 精确信号终止错误结构（details: null）
    const hSignal = createHarness();
    let pruneIpcCount = 0;
    let addIpcCount = 0;
    const signalTerminatedErr: CommandError = {
      code: 'GitCliFailed',
      message: 'git remote prune: terminated by signal',
      retryable: false,
      details: null,
    };
    expect(isRemotePruneTimeoutOrUncertainFailure(signalTerminatedErr)).toBe(
      true,
    );
    setIpcTransportAdapter({
      invoke: async (cmd: string) => {
        if (cmd === IPC_COMMANDS.REPO_REMOTE_PRUNE) {
          pruneIpcCount += 1;
          throw signalTerminatedErr;
        }
        if (cmd === IPC_COMMANDS.REPO_REMOTE_ADD) {
          addIpcCount += 1;
          throw new Error('blocked write must not reach IPC');
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });

    const sigRes = await hSignal.ops.pruneRemote({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
    });
    expect(pruneIpcCount).toBe(1);
    expect(sigRes.outcome).toBe('failed');
    expect(sigRes.prunedTrackingBranchesUnknown).toBe(true);
    expect(sigRes.needsRecovery).toBe(true);
    expect(sigRes.nextStep).toContain('禁止盲目重试');
    expect(sigRes.nextStep).toContain('刷新恢复');
    expect(sigRes.nextStep).not.toContain('核对输入参数与错误详情后重试');
    expect(hSignal.repoOperationState.isRepoNeedsRecovery('repo-rem-1')).toBe(
      true,
    );
    expect(
      hSignal.repoOperationState.isWorkingCopyRefsConfirmationRequired(
        'repo-rem-1',
      ),
    ).toBe(true);
    expect(
      hSignal.repoOperationState.isWorkingCopyRemotesConfirmationRequired(
        'repo-rem-1',
      ),
    ).toBe(true);

    // 二次 Prune 与新增远端均被双确认恢复锁拦截，零新增 IPC
    await expect(
      hSignal.ops.pruneRemote({
        name: 'origin',
        expectedConfigFingerprint: FP_ORIGIN,
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });
    await expect(
      hSignal.ops.addRemote({
        name: 'blocked-after-signal',
        fetchUrl: 'https://blocked.example.com/repo.git',
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });
    expect(pruneIpcCount).toBe(1);
    expect(addIpcCount).toBe(0);

    // 2. 带部分 stderr 的信号终止（exitCode: null）与 POSIX 信号退出码（137）同样保守建锁
    const signalWithStderr: CommandError = {
      code: 'GitCliFailed',
      message: 'git remote prune: Pruning origin',
      retryable: false,
      details: {
        exitCode: null,
        stderr: 'Pruning origin\n',
      },
    };
    const sigkillExitCode: CommandError = {
      code: 'GitCliFailed',
      message: 'git remote prune (exit code Some(137))',
      retryable: false,
      details: {
        exitCode: 137,
        stderr: null,
      },
    };
    expect(isRemotePruneTimeoutOrUncertainFailure(signalWithStderr)).toBe(true);
    expect(isRemotePruneTimeoutOrUncertainFailure(sigkillExitCode)).toBe(true);

    // 3. 对照：明确未进入清理的远端连接失败（exitCode: 128）不误建恢复锁
    const hUnreachable = createHarness();
    const unreachableErr: CommandError = {
      code: 'GitCliFailed',
      message:
        'git remote prune: fatal: Could not read from remote repository.',
      retryable: false,
      details: {
        exitCode: 128,
        stderr: 'fatal: Could not read from remote repository.',
      },
    };
    expect(isRemotePruneTimeoutOrUncertainFailure(unreachableErr)).toBe(false);
    setIpcTransportAdapter({
      invoke: async () => {
        throw unreachableErr;
      },
    });
    const unreachableRes = await hUnreachable.ops.pruneRemote({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
    });
    expect(unreachableRes.outcome).toBe('failed');
    expect(unreachableRes.prunedTrackingBranchesUnknown).toBe(false);
    expect(unreachableRes.needsRecovery).toBe(false);
    expect(
      hUnreachable.repoOperationState.isRepoNeedsRecovery('repo-rem-1'),
    ).toBe(false);
  });

  it('W4B-R2-P1-01（第 5 轮切口 1）：A 仓 Prune 在途切到 B 仓后迟到返回信号终止/退出未确认仍按 A 仓持久化未核实状态，不影响 B 仓且回切 A 仓零新增 IPC 拦截二次 Prune', async () => {
    const repoA = 'repo-w4b-r5-late-a';
    const repoB = 'repo-w4b-r5-late-b';
    const genA1 = repoStore.selectRepo(repoA);
    repoStore.applySnapshot(
      makeSnapshot({
        repoId: repoA,
        worktreePath: `/tmp/${repoA}`,
        gitDirPath: `/tmp/${repoA}/.git`,
        stateVersion: 10,
        indexVersion: 2,
      }),
      { generation: genA1 },
    );

    const ui = createShellViewState();
    ui.isShellMounted = true;
    ui.lastObservedBusyRepoId = repoA;
    ui.lastObservedSelectionGeneration = genA1;
    const focusStore = createFocusStore({ actions: actionsStore });
    const repoOperationState = createRepoOperationState({
      setFocusBusy: (busy) => focusStore.setBusy(busy),
    });
    const activityController = createActivityController();
    const fakeAiConfig = createAppAiConfigController({
      settings: settingsStore,
      draft: draftStore,
      canDispatchIpc: () => false,
    });
    const aiActivityCoordinator = createAiActivityCoordinator({
      draft: draftStore,
      activity: activityController,
    });
    const derived = createShellDerivedState({
      ui,
      repoOperationState,
      aiConfigController: fakeAiConfig,
      getActivityState: () => activityController.getState(),
      getWindowLabelProp: () => 'main',
      getResolvePreviewProp: () => undefined,
      getReleasePreviewProp: () => undefined,
      defaultResolvePreview: async () => null,
      defaultReleasePreview: () => {},
      deriveDefaultBookmarkName: (p) => p,
    });

    let repoASnapVersion = 11;
    let failRepoARefs = true;
    let pruneIpcCount = 0;
    let pruneEntered = createDeferred<void>();
    let pruneRelease = createDeferred<RemotePruneResponse>();
    const noticesRecorded: ShellNoticeInput[] = [];

    setIpcTransportAdapter({
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd === IPC_COMMANDS.REPO_REMOTE_PRUNE) {
          pruneIpcCount += 1;
          pruneEntered.resolve();
          return asIpcResult<T>(await pruneRelease.promise);
        }
        if (cmd === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = args?.request as { repoId: string };
          if (req.repoId === repoA && failRepoARefs) {
            throw {
              code: 'IoError',
              message: '模拟 A 仓回切后 Refs 读取失败',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
          return asIpcResult<T>(
            makeRefs(req.repoId, req.repoId === repoA ? repoASnapVersion : 10),
          );
        }
        if (cmd === IPC_COMMANDS.REPO_LIST_REMOTES) {
          const req = args?.request as { repoId: string };
          return asIpcResult<T>({
            repoId: req.repoId,
            stateVersion: req.repoId === repoA ? repoASnapVersion : 10,
            remotes: [makeRemoteEntry({ name: 'origin' })],
          });
        }
        if (cmd === IPC_COMMANDS.REPO_LIST_TAGS) {
          const req = args?.request as { repoId: string };
          return asIpcResult<T>({
            repoId: req.repoId,
            stateVersion: req.repoId === repoA ? repoASnapVersion : 10,
            tags: [],
          });
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });

    const pipeline = createShellRepoPipeline({
      ui,
      derived,
      focusStore,
      repoOperationState,
      activityController,
      aiConfigController: fakeAiConfig,
      aiActivityCoordinator,
      cancelVerticalDrag: () => {},
      loadAndRestoreRepoLayout: async () => {},
      invokeRefreshRepoSnapshot: async (targetId) =>
        makeSnapshot({
          repoId: targetId,
          worktreePath: `/tmp/${targetId}`,
          gitDirPath: `/tmp/${targetId}/.git`,
          stateVersion: targetId === repoA ? repoASnapVersion : 10,
          indexVersion: 2,
        }),
      sanitizeToolbarError: (e) => e,
      invokeCancelBackendOperation: async () => {},
    });

    const remoteOps = createRemoteOperations({
      activityController,
      repoOperationState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: pipeline.isSameActiveRepoSession,
      isAnyOperationBusy: () => derived.isAnyOperationBusy,
      rescanRepoSnapshot: pipeline.rescanRepoSnapshot,
      loadRefsForActiveRepo: pipeline.loadRefsForActiveRepo,
      loadRemotesForActiveRepo: pipeline.loadRemotesForActiveRepo,
      acceptTransactionalRemotes: pipeline.acceptTransactionalRemotes,
      syncStoresAfterSnapshotApplied: pipeline.syncStoresAfterSnapshotApplied,
      applyTransactionalRepoAndRefs: pipeline.applyTransactionalRepoAndRefs,
      bumpHistoryRefreshSeq: () => {
        ui.historyRefreshSeq += 1;
      },
      setNotice: (notice) => {
        noticesRecorded.push(notice);
        ui.setShellNotice(notice);
      },
    });

    try {
      // 1. A 仓发起 Prune，确认 IPC 已真实派发并挂起
      const firstPrunePromise = remoteOps.pruneRemote({
        name: 'origin',
        expectedConfigFingerprint: FP_ORIGIN,
      });
      await pruneEntered.promise;
      expect(pruneIpcCount).toBe(1);

      // 2. 在途切到 B 仓
      const genB = repoStore.selectRepo(repoB);
      const snapB = makeSnapshot({
        repoId: repoB,
        worktreePath: `/tmp/${repoB}`,
        gitDirPath: `/tmp/${repoB}/.git`,
        stateVersion: 10,
        indexVersion: 1,
      });
      repoStore.applySnapshot(snapB, { generation: genB });
      runRepoSwitchCleanupEffect(ui, repoOperationState, () => {});
      pipeline.syncStoresAfterSnapshotApplied(snapB, true);
      expect(repoOperationState.isRepoNeedsRecovery(repoB, genB)).toBe(false);

      // 3. A 仓迟到返回信号终止（GitCliFailed / terminated by signal / details: null）
      const noticesBeforeLateErr = noticesRecorded.length;
      pruneRelease.reject({
        code: 'GitCliFailed',
        message: 'git remote prune: terminated by signal',
        retryable: false,
        details: null,
      } satisfies CommandError);
      const lateRes = await firstPrunePromise;
      expect(lateRes.outcome).toBe('failed');
      expect(lateRes.prunedTrackingBranchesUnknown).toBe(true);
      expect(lateRes.needsRecovery).toBe(true);

      // 切仓后迟到登记不得污染 B 仓，也不向 B 仓回写 UI Notice
      expect(noticesRecorded.length).toBe(noticesBeforeLateErr);
      expect(repoOperationState.isRepoNeedsRecovery(repoB, genB)).toBe(false);
      expect(derived.activeRepoNeedsRecovery).toBe(false);
      expect(derived.canManageRemotesNow).toBe(true);
      // 已离开的旧会话 genA1 不伪装持有活跃锁
      expect(repoOperationState.isRepoNeedsRecovery(repoA, genA1)).toBe(false);

      // 4. 切回 A 仓并接纳 v11 快照，令 Refs 加载失败（Remotes 可正常返回）
      const genA2 = repoStore.selectRepo(repoA);
      expect(genA2).not.toBe(genA1);
      const snapAv11 = makeSnapshot({
        repoId: repoA,
        worktreePath: `/tmp/${repoA}`,
        gitDirPath: `/tmp/${repoA}/.git`,
        stateVersion: 11,
        indexVersion: 2,
      });
      repoStore.applySnapshot(snapAv11, { generation: genA2 });
      runRepoSwitchCleanupEffect(ui, repoOperationState, () => {});
      pipeline.syncStoresAfterSnapshotApplied(snapAv11, true);
      await Promise.resolve();
      await Promise.resolve();

      // 回切 A 仓后必须重建双确认恢复锁（Refs + Remotes），拦截二次 Prune 且零新增 IPC
      expect(repoOperationState.isRepoNeedsRecovery(repoA, genA2)).toBe(true);
      expect(
        repoOperationState.getWorkingCopyRecoveryLockSeq(repoA, genA2),
      ).toBeGreaterThan(0);
      expect(
        repoOperationState.isWorkingCopyRefsConfirmationRequired(repoA, genA2),
      ).toBe(true);
      expect(
        repoOperationState.isWorkingCopyRemotesConfirmationRequired(
          repoA,
          genA2,
        ),
      ).toBe(true);
      expect(derived.activeRepoNeedsRecovery).toBe(true);
      expect(derived.canManageRemotesNow).toBe(false);

      await expect(
        remoteOps.pruneRemote({
          name: 'origin',
          expectedConfigFingerprint: FP_ORIGIN,
        }),
      ).rejects.toMatchObject({ code: 'StaleState' });
      expect(pruneIpcCount).toBe(1);

      // Refs 持续失败时点击刷新恢复仍保持双确认锁，二次 Prune 依旧零新增 IPC
      repoASnapVersion = 12;
      expect(await pipeline.recoverRepoAfterBranchRefreshFailure(repoA)).toBe(
        false,
      );
      expect(repoOperationState.isRepoNeedsRecovery(repoA, genA2)).toBe(true);
      await expect(
        remoteOps.pruneRemote({
          name: 'origin',
          expectedConfigFingerprint: FP_ORIGIN,
        }),
      ).rejects.toMatchObject({ code: 'StaleState' });
      expect(pruneIpcCount).toBe(1);

      // Refs 与 Remotes 均恢复后完成双确认解锁，方可放行新 Prune
      failRepoARefs = false;
      repoASnapVersion = 13;
      expect(await pipeline.recoverRepoAfterBranchRefreshFailure(repoA)).toBe(
        true,
      );
      expect(repoOperationState.isRepoNeedsRecovery(repoA, genA2)).toBe(false);
      expect(derived.canManageRemotesNow).toBe(true);

      // 5. 保留新会话代次保护：A(genA2) 发起 Prune 挂起 -> 切 B -> 回 A(genA3) 并已有新会话工作副本锁 -> 旧代次迟到返回退出未确认不覆盖 genA3 的 lockSeq
      pruneEntered = createDeferred<void>();
      pruneRelease = createDeferred<RemotePruneResponse>();
      const secondPrunePromise = remoteOps.pruneRemote({
        name: 'origin',
        expectedConfigFingerprint: FP_ORIGIN,
      });
      await pruneEntered.promise;
      expect(pruneIpcCount).toBe(2);

      const genB2 = repoStore.selectRepo(repoB);
      repoStore.applySnapshot(snapB, { generation: genB2 });
      runRepoSwitchCleanupEffect(ui, repoOperationState, () => {});
      const genA3 = repoStore.selectRepo(repoA);
      const snapAv14 = makeSnapshot({
        repoId: repoA,
        worktreePath: `/tmp/${repoA}`,
        gitDirPath: `/tmp/${repoA}/.git`,
        stateVersion: 14,
        indexVersion: 2,
      });
      repoStore.applySnapshot(snapAv14, { generation: genA3 });
      runRepoSwitchCleanupEffect(ui, repoOperationState, () => {});

      const newSessionLockSeq = repoOperationState.markRepoNeedsRecovery(
        repoA,
        '新会话已有工作副本恢复锁',
        { scope: 'working_copy', generation: genA3 },
      );
      expect(newSessionLockSeq).toBeGreaterThan(0);

      pruneRelease.reject({
        code: 'IoError',
        message: 'git remote prune: 超时后进程树退出未确认（exit_unconfirmed）',
        retryable: false,
        details: { reason: 'process_exit_unconfirmed', timedOut: true },
      } satisfies CommandError);
      const secondLateRes = await secondPrunePromise;
      expect(secondLateRes.needsRecovery).toBe(true);
      // 不覆盖 genA3 已有锁的 lockSeq，同时持久登记生效且要求 Refs + Remotes 确认
      expect(
        repoOperationState.getWorkingCopyRecoveryLockSeq(repoA, genA3),
      ).toBe(newSessionLockSeq);
      expect(
        repoOperationState.isWorkingCopyRefsConfirmationRequired(repoA, genA3),
      ).toBe(true);
      expect(
        repoOperationState.isWorkingCopyRemotesConfirmationRequired(
          repoA,
          genA3,
        ),
      ).toBe(true);
      // 普通单确认清除旧普通锁绝不可误清刚持久登记的未核实远端状态
      expect(
        repoOperationState.clearRepoNeedsRecovery(repoA, {
          scope: 'working_copy',
          generation: genA3,
          lockSeq: newSessionLockSeq,
        }),
      ).toBe(true);
      expect(repoOperationState.isRepoNeedsRecovery(repoA, genA3)).toBe(true);
      expect(
        repoOperationState.isWorkingCopyRefsConfirmationRequired(repoA, genA3),
      ).toBe(true);
      expect(
        repoOperationState.isWorkingCopyRemotesConfirmationRequired(
          repoA,
          genA3,
        ),
      ).toBe(true);
    } finally {
      aiActivityCoordinator.dispose();
    }
  });

  it('W4B-R2-P1-01（第 5 轮切口 2）：精准排除后端 IoError 进程启动失败误锁，继续保留未知 IO 异常保守恢复锁保护', async () => {
    // 1. 真实 Rust sync_exec.rs + ipc.rs 启动进程失败结构（details: null）
    const rustSpawnFailedErr: CommandError = {
      code: 'IoError',
      message:
        "Failed to spawn process 'git': No such file or directory (os error 2)",
      retryable: false,
      details: null,
    };
    expect(isRemotePruneProcessSpawnFailure(rustSpawnFailedErr)).toBe(true);
    expect(isRemotePruneTimeoutOrUncertainFailure(rustSpawnFailedErr)).toBe(
      false,
    );

    const hSpawn = createHarness();
    let spawnPruneCalls = 0;
    setIpcTransportAdapter({
      invoke: async (cmd: string) => {
        if (cmd === IPC_COMMANDS.REPO_REMOTE_PRUNE) {
          spawnPruneCalls += 1;
          throw rustSpawnFailedErr;
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });
    const spawnRes = await hSpawn.ops.pruneRemote({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
    });
    expect(spawnPruneCalls).toBe(1);
    expect(spawnRes.outcome).toBe('failed');
    expect(spawnRes.prunedTrackingBranchesUnknown).toBe(false);
    expect(spawnRes.needsRecovery).toBe(false);
    expect(hSpawn.repoOperationState.isRepoNeedsRecovery('repo-rem-1')).toBe(
      false,
    );
    expect(
      hSpawn.repoOperationState.isWorkingCopyRefsConfirmationRequired(
        'repo-rem-1',
      ),
    ).toBe(false);
    expect(
      hSpawn.repoOperationState.isWorkingCopyRemotesConfirmationRequired(
        'repo-rem-1',
      ),
    ).toBe(false);

    // 未误锁时允许用户立即重试（二次调用可真实到达 IPC）
    const retryRes = await hSpawn.ops.pruneRemote({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
    });
    expect(spawnPruneCalls).toBe(2);
    expect(retryRes.needsRecovery).toBe(false);
    expect(retryRes.prunedTrackingBranchesUnknown).toBe(false);

    // 2. 跨平台完整路径形式同样识别为启动前失败
    expect(
      isRemotePruneTimeoutOrUncertainFailure({
        code: 'IoError',
        message:
          "Failed to spawn process '/usr/bin/git': Permission denied (os error 13)",
        retryable: false,
        details: null,
      }),
    ).toBe(false);
    expect(
      isRemotePruneTimeoutOrUncertainFailure({
        code: 'IoError',
        message:
          "Failed to spawn process 'C:\\Program Files\\Git\\cmd\\git.exe': The system cannot find the file specified. (os error 2)",
        retryable: false,
        details: null,
      }),
    ).toBe(false);

    // 3. 保留未知 IO 异常与已启动后子线程失败的保守恢复锁保护
    const unknownIoErr: CommandError = {
      code: 'IoError',
      message: 'I/O error while reading git remote prune output stream',
      retryable: false,
      details: null,
    };
    const windowsPostSpawnWaitThreadErr: CommandError = {
      code: 'IoError',
      message:
        'Failed to spawn dedicated Windows wait thread: Resource temporarily unavailable',
      retryable: false,
      details: null,
    };
    expect(isRemotePruneProcessSpawnFailure(unknownIoErr)).toBe(false);
    expect(isRemotePruneTimeoutOrUncertainFailure(unknownIoErr)).toBe(true);
    expect(
      isRemotePruneProcessSpawnFailure(windowsPostSpawnWaitThreadErr),
    ).toBe(false);
    expect(
      isRemotePruneTimeoutOrUncertainFailure(windowsPostSpawnWaitThreadErr),
    ).toBe(true);

    const hUnknownIo = createHarness();
    let unknownIoPruneCalls = 0;
    setIpcTransportAdapter({
      invoke: async (cmd: string) => {
        if (cmd === IPC_COMMANDS.REPO_REMOTE_PRUNE) {
          unknownIoPruneCalls += 1;
          throw unknownIoErr;
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });
    const unknownIoRes = await hUnknownIo.ops.pruneRemote({
      name: 'origin',
      expectedConfigFingerprint: FP_ORIGIN,
    });
    expect(unknownIoPruneCalls).toBe(1);
    expect(unknownIoRes.outcome).toBe('failed');
    expect(unknownIoRes.prunedTrackingBranchesUnknown).toBe(true);
    expect(unknownIoRes.needsRecovery).toBe(true);
    expect(
      hUnknownIo.repoOperationState.isRepoNeedsRecovery('repo-rem-1'),
    ).toBe(true);
    expect(
      hUnknownIo.repoOperationState.isWorkingCopyRefsConfirmationRequired(
        'repo-rem-1',
      ),
    ).toBe(true);
    expect(
      hUnknownIo.repoOperationState.isWorkingCopyRemotesConfirmationRequired(
        'repo-rem-1',
      ),
    ).toBe(true);
    await expect(
      hUnknownIo.ops.pruneRemote({
        name: 'origin',
        expectedConfigFingerprint: FP_ORIGIN,
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });
    expect(unknownIoPruneCalls).toBe(1);

    // 4. 若结构化 details 标明进程已启动或退出未确认，即便消息含启动失败字样也绝不跳过保守保护
    expect(
      isRemotePruneTimeoutOrUncertainFailure({
        code: 'IoError',
        message: "Failed to spawn process 'git': synthetic conflict",
        retryable: false,
        details: { processSpawned: true },
      }),
    ).toBe(true);
    expect(
      isRemotePruneTimeoutOrUncertainFailure({
        code: 'IoError',
        message: "Failed to spawn process 'git': synthetic unconfirmed",
        retryable: false,
        details: { reason: 'process_exit_unconfirmed' },
      }),
    ).toBe(true);
  });
});
