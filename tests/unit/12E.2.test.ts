// M1.2 Wave 4B（12E.2）Tags 模型、非 UTF-8 不可写防护、创建/检出/本地删除、推送与两阶段远端删除单元测试
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type CommandError,
  type IpcTransportAdapter,
  type PrepareTagDeleteRemoteRequest,
  type PrepareTagDeleteRemoteResponse,
  type RemoteEntry,
  type RepoSnapshot,
  type SyncStreamFrame,
  type TagCreateRequest,
  type TagCreateResponse,
  type TagDeleteLocalRequest,
  type TagDeleteLocalResponse,
  type TagDeleteRemoteRequest,
  type TagDeleteRemoteResponse,
  type TagEntry,
  type TagPushRequest,
  type TagPushResponse,
} from '$lib/ipc';
import type { CommitSummaryEntry, RefTreeSnapshot } from '$lib/ipc_m11';
import { actionsStore } from '$stores/actions.svelte';
import { draftStore } from '$stores/draft.svelte';
import { createFocusStore } from '$stores/focus.svelte';
import { repoStore } from '$stores/repo.svelte';
import { settingsStore } from '$stores/settings.svelte';
import { createAppAiConfigController } from '../../src/app/ai-config';
import type { ShellNoticeInput } from '../../src/app/branch-operation-feedback';
import { createRemotesTagsLoader } from '../../src/app/remotes-tags-loader';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import { createRepoSnapshotController } from '../../src/app/repo-snapshot-controller';
import { createShellDerivedState } from '../../src/app/shell-derived.svelte';
import { createShellViewState } from '../../src/app/shell-view-state.svelte';
import { createSnapshotSyncController } from '../../src/app/snapshot-sync-controller';
import { createSyncOperationChannel } from '../../src/app/sync-stream-channel';
import {
  createTagOperations,
  isTagEntryReadOnly,
  isUnwritableNonUtf8TagName,
} from '../../src/app/tag-operations';
import { createActivityController } from '../../src/components/toolbar/Activity.controller';
import {
  captureTagCreateTarget,
  captureTagPushBaseline,
  evaluateRemoteDeletePrepareValidity,
  evaluateTagCreateTargetDrift,
  evaluateTagPushDrift,
  retargetTagPushBaselineRemote,
} from '../../src/components/sidebar/tag-dialog-guards';
import {
  buildTagContextMenuItems,
  buildTagCreateTargetOptions,
  buildTagPresetFromCommit,
  formatTagKindLabel,
  formatTagPushRefStatus,
  formatTagSignatureBadge,
  resolveRemoteSinglePushUrl,
  validateTagCreateDraft,
} from '../../src/components/sidebar/tags-model';

// 为 HEAD、历史提交、分支目标、标签对象、标签解引用目标、远端标签对象分别分配互不相同的 OID（杜绝同值掩盖回退缺陷）
const OID_HEAD = '1'.repeat(40);
const OID_COMMIT = '2'.repeat(40);
const OID_TAG_TARGET = '3'.repeat(40);
const OID_TAG_OBJ = '4'.repeat(40);
const OID_TAG_OBJ_2 = '5'.repeat(40);
const OID_TAG_OBJ_MOVED = '6'.repeat(40);
const OID_RELEASE_OLD = '7'.repeat(40);
const OID_RELEASE_NEW = '8'.repeat(40);
const OID_REMOTE_TAG = '9'.repeat(40);
const FP_ORIGIN = 'e'.repeat(64);
const FP_ORIGIN_CHANGED = 'f'.repeat(64);
const FP_FORK = 'a'.repeat(64);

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

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: 'repo-tag-1',
    worktreePath: '/tmp/repo-tag-1',
    gitDirPath: '/tmp/repo-tag-1/.git',
    stateVersion: 30,
    indexVersion: 8,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: OID_HEAD,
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

function makeRefs(repoId = 'repo-tag-1', stateVersion = 31): RefTreeSnapshot {
  return {
    repoId,
    stateVersion,
    headRef: 'refs/heads/main',
    headOid: OID_HEAD,
    dirty: false,
    lastFetchTimestampMs: 1_710_000_000_000,
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: OID_HEAD,
        isHead: true,
        upstreamFullName: 'refs/remotes/origin/main',
        aheadBehind: { ahead: 0, behind: 0, diverged: false },
        remoteName: 'origin',
      },
      {
        fullName: 'refs/heads/release',
        shortName: 'release',
        kind: 'LocalBranch',
        targetOid: OID_RELEASE_OLD,
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
    ],
    remoteBranches: [],
    tags: [],
  };
}

function makeTagEntry(overrides: Partial<TagEntry> = {}): TagEntry {
  const name = overrides.name ?? 'v1.0.0';
  return {
    name,
    fullName: overrides.fullName ?? `refs/tags/${name}`,
    kind: 'Annotated',
    objectOid: OID_TAG_OBJ,
    targetOid: OID_TAG_TARGET,
    targetType: 'commit',
    taggerName: 'Hyacine',
    taggerEmail: 'hyacine@example.com',
    taggerTimestampMs: 1_710_000_000_000,
    subject: '发布 v1.0.0',
    message: '发布 v1.0.0\n\n稳定版本',
    signatureStatus: 'Unsigned',
    signatureDetail: null,
    ...overrides,
  };
}

function makeNonUtf8TagEntry(): TagEntry {
  return makeTagEntry({
    name: '[non-utf8:v-\\xe9]',
    fullName: 'refs/tags/[non-utf8:v-\\xe9]',
    kind: 'Lightweight',
    objectOid: OID_COMMIT,
    targetOid: OID_COMMIT,
    taggerName: null,
    taggerEmail: null,
    taggerTimestampMs: null,
    subject: null,
    message: null,
  });
}

function makeRemote(overrides: Partial<RemoteEntry> = {}): RemoteEntry {
  return {
    name: 'origin',
    fetchUrls: ['https://example.com/org/repo.git'],
    pushUrls: ['https://example.com/org/repo.git'],
    pushUrlInherited: true,
    trackingBranches: ['origin/main'],
    upstreamLocalBranches: ['main'],
    configFingerprint: FP_ORIGIN,
    ...overrides,
  };
}

function createHarness(
  initialSnapshot = makeSnapshot(),
  extra?: {
    getCurrentRemotes?: () => readonly RemoteEntry[] | null;
    getCurrentRemotesRevision?: () => number;
    getCurrentTags?: () => readonly TagEntry[] | null;
    createSyncChannel?: typeof createSyncOperationChannel;
  },
) {
  const initialGen = repoStore.selectRepo(initialSnapshot.repoId);
  repoStore.applySnapshot(initialSnapshot, {
    generation: initialGen,
  });
  const activityController = createActivityController();
  const repoOperationState = createRepoOperationState();
  const notices: ShellNoticeInput[] = [];
  const tagReloads: Array<{ repoId: string; gen: number }> = [];
  const refReloads: Array<{ repoId: string; gen: number }> = [];
  const cancelBackendCalls: Array<{
    operationId: string;
    repoId: string | null;
  }> = [];
  const checkoutCalls: Array<{
    targetRef: string;
    expectedTargetOid?: string | null;
  }> = [];
  let opSeq = 0;

  const ops = createTagOperations({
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
      refReloads.push({ repoId: targetRepoId, gen: capturedGen });
    },
    loadTagsForActiveRepo: async (targetRepoId, capturedGen) => {
      tagReloads.push({ repoId: targetRepoId, gen: capturedGen });
    },
    syncStoresAfterSnapshotApplied: () => {},
    applyTransactionalRepoAndRefs: (payload) => {
      const snapshotApplied = repoStore.applySnapshot(payload.snapshot, {
        generation: payload.capturedGen,
      });
      return { snapshotApplied, refsApplied: snapshotApplied };
    },
    getCurrentRemotes: extra?.getCurrentRemotes,
    getCurrentRemotesRevision: extra?.getCurrentRemotesRevision,
    getCurrentTags: extra?.getCurrentTags,
    ...(extra?.createSyncChannel !== undefined
      ? { createSyncChannel: extra.createSyncChannel }
      : {}),
    executeCheckoutRef: async (targetRef, options) => {
      checkoutCalls.push({
        targetRef,
        expectedTargetOid: options?.expectedTargetOid,
      });
      return null;
    },
    bumpHistoryRefreshSeq: () => {},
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
    tagReloads,
    refReloads,
    checkoutCalls,
    cancelBackendCalls,
  };
}

afterEach(() => {
  setIpcTransportAdapter(null);
  repoStore.reset();
  vi.restoreAllMocks();
});

describe('12E.2 Tags 模型、非 UTF-8 只读判定与校验规则', () => {
  it('精准区分非 UTF-8 不可写标签与合法 UTF-8（含字面量 U+FFFD）标签，并禁用只读标签写操作菜单', () => {
    const nonUtf8 = makeNonUtf8TagEntry();
    expect(isUnwritableNonUtf8TagName(nonUtf8.name)).toBe(true);
    expect(isTagEntryReadOnly(nonUtf8)).toBe(true);

    // 合法 UTF-8 标签即使包含 U+FFFD 也仍可写（与后端 reader/tags.rs 契约一致）
    const literalReplacementChar = makeTagEntry({ name: 'v1-\uFFFD-utf8' });
    expect(isUnwritableNonUtf8TagName(literalReplacementChar.name)).toBe(false);
    expect(isTagEntryReadOnly(literalReplacementChar)).toBe(false);

    const roMenu = buildTagContextMenuItems(nonUtf8, { hasRemotes: true });
    expect(roMenu.every((item) => item.disabled)).toBe(true);
    expect(roMenu.every((item) => item.disabledReason?.includes('非 UTF-8'))).toBe(
      true,
    );

    const normalMenuNoRemote = buildTagContextMenuItems(makeTagEntry(), {
      hasRemotes: false,
    });
    expect(
      normalMenuNoRemote.find((item) => item.id === 'checkout')?.disabled,
    ).toBe(false);
    expect(
      normalMenuNoRemote.find((item) => item.id === 'delete_local')?.disabled,
    ).toBe(false);
    expect(
      normalMenuNoRemote.find((item) => item.id === 'push_single')?.disabled,
    ).toBe(true);
    expect(
      normalMenuNoRemote.find((item) => item.id === 'delete_remote')?.disabled,
    ).toBe(true);
  });

  it('validateTagCreateDraft 正确校验轻量/附注标签、重名、签名与锁定提交预设', () => {
    // 附注标签缺附注说明 -> 报错
    const missingMsg = validateTagCreateDraft({
      name: 'v2.0.0',
      kind: 'Annotated',
      targetRef: 'HEAD',
      expectedTargetOid: OID_COMMIT,
      message: '   ',
      sign: false,
      signingKey: '',
      existingTagNames: ['v1.0.0'],
    });
    expect(missingMsg.ok).toBe(false);
    expect(missingMsg.messageError).toContain('附注说明');

    // 轻量标签无需附注说明
    const lwOk = validateTagCreateDraft({
      name: 'v2.0.0-lw',
      kind: 'Lightweight',
      targetRef: 'HEAD',
      expectedTargetOid: OID_COMMIT,
      message: '',
      sign: false,
      signingKey: '',
      existingTagNames: ['v1.0.0'],
    });
    expect(lwOk.ok).toBe(true);

    // 重名拦截
    const dup = validateTagCreateDraft({
      name: 'v1.0.0',
      kind: 'Lightweight',
      targetRef: 'HEAD',
      expectedTargetOid: OID_COMMIT,
      message: '',
      sign: false,
      signingKey: '',
      existingTagNames: ['v1.0.0'],
    });
    expect(dup.ok).toBe(false);
    expect(dup.nameError).toContain('已存在');

    // 历史提交菜单预设锁定 OID
    const commit: CommitSummaryEntry = {
      oid: OID_COMMIT,
      shortOid: OID_COMMIT.slice(0, 7),
      parentOids: [],
      subject: 'feat: release prep',
      authorName: 'Hyacine',
      authorEmail: 'hyacine@example.com',
      authorTimestampSec: 1_710_000_000,
      committerTimestampSec: 1_710_000_000,
      isHead: true,
      isMerge: false,
      isRoot: true,
      refBadges: ['main'],
    };
    const preset = buildTagPresetFromCommit(commit);
    expect(preset.lockedToCommit).toBe(true);
    expect(preset.expectedTargetOid).toBe(OID_COMMIT);
    expect(preset.targetRef).toBe(OID_COMMIT);

    const options = buildTagCreateTargetOptions(makeSnapshot(), makeRefs());
    expect(options[0].targetRef).toBe('refs/heads/main');
    expect(options[0].expectedTargetOid).toBe(OID_HEAD);
    expect(options[1].targetRef).toBe('refs/heads/release');
    expect(options[1].expectedTargetOid).toBe(OID_RELEASE_OLD);

    const detachedOptions = buildTagCreateTargetOptions(
      makeSnapshot({ headKind: 'Detached', headBranch: null }),
      makeRefs(),
    );
    expect(detachedOptions[0].targetRef).toBe('HEAD');
    expect(detachedOptions[0].expectedTargetOid).toBe(OID_HEAD);
  });

  it('resolveRemoteSinglePushUrl 与格式化函数覆盖多 PushUrl、脱敏 URL、签名和推送状态', () => {
    expect(resolveRemoteSinglePushUrl(makeRemote())).toEqual({
      ok: true,
      pushUrl: 'https://example.com/org/repo.git',
      reason: null,
    });
    expect(
      resolveRemoteSinglePushUrl(
        makeRemote({
          pushUrls: ['https://a.example.com/r.git', 'https://b.example.com/r.git'],
          pushUrlInherited: false,
        }),
      ).ok,
    ).toBe(false);
    expect(
      resolveRemoteSinglePushUrl(
        makeRemote({
          pushUrls: ['https://[REDACTED]@example.com/r.git'],
          pushUrlEntries: [
            {
              entryId: 'p0',
              displayUrl: 'https://[REDACTED]@example.com/r.git',
              hasRedactedCredentials: true,
              sourceScope: 'local',
              editable: true,
            },
          ],
          pushUrlInherited: false,
        }),
      ).ok,
    ).toBe(false);

    expect(formatTagKindLabel('Lightweight')).toBe('轻量');
    expect(formatTagKindLabel('Annotated')).toBe('附注');
    expect(formatTagSignatureBadge('SignedValid').tone).toBe('success');
    expect(formatTagSignatureBadge('SignedInvalid').tone).toBe('error');
    expect(formatTagSignatureBadge('Unsigned').showBadge).toBe(false);
    expect(formatTagSignatureBadge('Unverified').showBadge).toBe(true);
    expect(formatTagPushRefStatus('Created').tone).toBe('success');
    expect(formatTagPushRefStatus('Rejected').tone).toBe('error');
    expect(formatTagPushRefStatus('Unknown').tone).toBe('warning');
  });
});

describe('12E.2 Tags 创建、检出 expectedTargetOid 与本地删除', () => {
  it('createTag 支持轻量/附注标签，checkoutTag 严格透传 expectedTargetOid，并拦截非 UTF-8 不可写标签', async () => {
    const h = createHarness();
    const createRequests: TagCreateRequest[] = [];
    const deleteRequests: TagDeleteLocalRequest[] = [];

    setIpcTransportAdapter({
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd === IPC_COMMANDS.REPO_TAG_CREATE) {
          const req = args?.request as TagCreateRequest;
          createRequests.push(req);
          const res: TagCreateResponse = {
            operationId: req.operationId,
            createdTagName: req.name,
            createdTag: makeTagEntry({
              name: req.name,
              kind: req.kind,
              targetOid: req.expectedTargetOid,
            }),
            snapshot: makeSnapshot({ stateVersion: 31 }),
            refreshFailed: false,
            refreshError: null,
          };
          return asIpcResult<T>(res);
        }
        if (cmd === IPC_COMMANDS.REPO_TAG_DELETE_LOCAL) {
          const req = args?.request as TagDeleteLocalRequest;
          deleteRequests.push(req);
          const res: TagDeleteLocalResponse = {
            operationId: req.operationId,
            deletedTagName: req.name,
            deletedObjectOid: req.expectedObjectOid,
            snapshot: makeSnapshot({ stateVersion: 32 }),
          };
          return asIpcResult<T>(res);
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });

    // 1. 创建轻量标签：绝不携带 message/sign/signingKey
    const lwRes = await h.ops.createTag({
      name: 'v1.0.0-lw',
      targetRef: 'HEAD',
      expectedTargetOid: OID_COMMIT,
      kind: 'Lightweight',
    });
    expect(lwRes.response.createdTagName).toBe('v1.0.0-lw');
    expect(createRequests[0]).toMatchObject({
      name: 'v1.0.0-lw',
      kind: 'Lightweight',
      expectedTargetOid: OID_COMMIT,
    });
    expect(createRequests[0].message).toBeUndefined();
    expect(createRequests[0].sign).not.toBe(true);
    expect(createRequests[0].signingKey).toBeUndefined();

    // 2. 创建附注标签（含签名与 signingKey）
    await h.ops.createTag({
      name: 'v1.0.0-ann',
      targetRef: OID_COMMIT,
      expectedTargetOid: OID_COMMIT,
      kind: 'Annotated',
      message: '正式版附注',
      sign: true,
      signingKey: 'KEYID1234',
    });
    expect(createRequests[1]).toMatchObject({
      name: 'v1.0.0-ann',
      kind: 'Annotated',
      message: '正式版附注',
      sign: true,
      signingKey: 'KEYID1234',
      expectedTargetOid: OID_COMMIT,
    });

    // 3. 检出合法标签必须传递解引用目标 OID（OID_TAG_TARGET），且严格区别于 HEAD 与标签对象 OID
    const normalTag = makeTagEntry({
      name: 'release',
      objectOid: OID_TAG_OBJ,
      targetOid: OID_TAG_TARGET,
    });
    await h.ops.checkoutTag(normalTag);
    expect(h.checkoutCalls).toEqual([
      {
        targetRef: 'refs/tags/release',
        expectedTargetOid: OID_TAG_TARGET,
      },
    ]);
    expect(h.checkoutCalls[0].expectedTargetOid).not.toBe(OID_HEAD);
    expect(h.checkoutCalls[0].expectedTargetOid).not.toBe(OID_TAG_OBJ);

    // 4. 非 UTF-8 只读标签检出和本地删除均被拒绝且零调用
    const roTag = makeNonUtf8TagEntry();
    await expect(h.ops.checkoutTag(roTag)).rejects.toMatchObject({
      code: 'InvalidInput',
    });
    expect(h.checkoutCalls).toHaveLength(1);

    await expect(
      h.ops.deleteTagLocal({ tag: roTag, confirmDelete: true }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    expect(deleteRequests).toHaveLength(0);

    // 5. 本地删除未确认 -> 零 IPC 调用
    await expect(
      h.ops.deleteTagLocal({ tag: normalTag, confirmDelete: false }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    expect(deleteRequests).toHaveLength(0);

    // 6. 本地删除确认 -> 传 name + expectedObjectOid
    const delRes = await h.ops.deleteTagLocal({
      tag: normalTag,
      confirmDelete: true,
    });
    expect(delRes.response.deletedObjectOid).toBe(normalTag.objectOid);
    expect(deleteRequests[0]).toMatchObject({
      name: 'release',
      expectedObjectOid: normalTag.objectOid,
    });
  });
});

describe('12E.2 Tags 单/全量推送与两阶段远端删除', () => {
  it('pushTags 支持单推、全量部分成功逐项反馈、非 UTF-8 全推拦截与分批中断对账', async () => {
    const h = createHarness();
    const tagA = makeTagEntry({ name: 'v1.0.0', objectOid: OID_TAG_OBJ });
    const tagB = makeTagEntry({ name: 'v1.1.0', objectOid: OID_TAG_OBJ_2 });
    const roTag = makeNonUtf8TagEntry();

    // 1. 仓库含非 UTF-8 标签时禁止全量推送，零 IPC 调用
    let ipcCount = 0;
    setIpcTransportAdapter({
      invoke: async () => {
        ipcCount += 1;
        throw new Error('should not be called');
      },
    });
    await expect(
      h.ops.pushTags({
        remoteName: 'origin',
        expectedPushUrl: 'https://example.com/org/repo.git',
        mode: { kind: 'all' },
        tags: [tagA, roTag],
      }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    expect(ipcCount).toBe(0);

    // 2. 全量推送部分成功（v1.0.0 Created + v1.1.0 Rejected）
    let lastPushReq: TagPushRequest | null = null;
    setIpcTransportAdapter({
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd === IPC_COMMANDS.REPO_TAG_PUSH) {
          const req = args?.request as TagPushRequest;
          lastPushReq = req;
          const ch = args?.onEvent as { onmessage?: (f: SyncStreamFrame) => void };
          ch?.onmessage?.({
            kind: 'progress',
            operationId: req.operationId,
            seq: 1,
            phase: 'Pushing',
            message: 'Pushing tags...',
            percent: 70,
          });
          const res: TagPushResponse = {
            operationId: req.operationId,
            remoteName: req.remoteName,
            allSucceeded: false,
            hasRejected: true,
            hasUnknown: false,
            refResults: [
              {
                tagName: 'v1.0.0',
                remoteRef: 'refs/tags/v1.0.0',
                status: 'Created',
                reason: null,
              },
              {
                tagName: 'v1.1.0',
                remoteRef: 'refs/tags/v1.1.0',
                status: 'Rejected',
                reason: 'already exists on remote',
              },
            ],
            diagnosticOutput: '',
            snapshot: makeSnapshot({ stateVersion: 35 }),
            refs: makeRefs('repo-tag-1', 35),
            refreshFailed: false,
            refreshError: null,
          };
          return asIpcResult<T>(res);
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });

    const partialRes = await h.ops.pushTags({
      remoteName: 'origin',
      expectedPushUrl: 'https://example.com/org/repo.git',
      mode: { kind: 'all' },
      tags: [tagA, tagB],
    });
    expect(partialRes.outcome).toBe('partial_success');
    expect(partialRes.summary).toMatchObject({
      total: 2,
      createdCount: 1,
      rejectedCount: 1,
      isPartialSuccess: true,
    });
    expect(lastPushReq).toMatchObject({
      mode: { kind: 'all' },
      expectedTags: [
        { tagName: 'v1.0.0', objectOid: OID_TAG_OBJ },
        { tagName: 'v1.1.0', objectOid: OID_TAG_OBJ_2 },
      ],
    });

    // 3. 分批推送中途取消/失败，附带 partialRefResults + reconciledRemoteTargets -> 触发恢复锁
    setIpcTransportAdapter({
      invoke: async () => {
        const err: CommandError = {
          code: 'Cancelled',
          message: '分批推送在途取消',
          retryable: false,
          details: {
            clientProcessState: 'terminated_after_start',
            remoteWritePossible: true,
            partialRefResults: [
              {
                tagName: 'v1.0.0',
                remoteRef: 'refs/tags/v1.0.0',
                status: 'Created',
                reason: null,
              },
            ],
            reconciledRemoteTargets: [
              {
                tagName: 'v1.0.0',
                remoteRef: 'refs/tags/v1.0.0',
                expectedOid: OID_TAG_OBJ,
                porcelainStatus: 'Created',
                observedRemoteOid: OID_TAG_OBJ,
                outcomeStatus: 'confirmed_on_remote',
              },
            ],
          },
        };
        throw err;
      },
    });

    const interruptedRes = await h.ops.pushTags({
      remoteName: 'origin',
      expectedPushUrl: 'https://example.com/org/repo.git',
      mode: { kind: 'single', tagName: 'v1.0.0' },
      tags: [tagA],
    });
    expect(interruptedRes.outcome).toBe('cancelled_uncertain');
    expect(interruptedRes.needsRecovery).toBe(true);
    expect(interruptedRes.refResults).toHaveLength(1);
    expect(interruptedRes.reconciledTargets).toHaveLength(1);
    expect(h.repoOperationState.isRepoNeedsRecovery('repo-tag-1')).toBe(true);
  });

  it('严格两阶段远端删除：阶段一只读探针 -> 未确认/不存在拦截 -> 阶段二携带 expectedRemoteObjectOid 条件删除', async () => {
    const h = createHarness();
    const tag = makeTagEntry({ name: 'v1.0.0' });
    const prepareCalls: PrepareTagDeleteRemoteRequest[] = [];
    const deleteCalls: TagDeleteRemoteRequest[] = [];

    const adapter: IpcTransportAdapter = {
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd === IPC_COMMANDS.REPO_PREPARE_TAG_DELETE_REMOTE) {
          const req = args?.request as PrepareTagDeleteRemoteRequest;
          prepareCalls.push(req);
          const res: PrepareTagDeleteRemoteResponse = {
            repoId: req.repoId,
            operationId: req.operationId,
            remoteName: req.remoteName,
            pushUrl: 'https://raw-push.example.com/org/repo.git',
            displayPushUrl: 'https://raw-push.example.com/org/repo.git',
            tagName: req.tagName,
            remoteRef: `refs/tags/${req.tagName}`,
            existsOnRemote: true,
            remoteObjectOid: OID_REMOTE_TAG,
            peeledTargetOid: OID_COMMIT,
            targetType: 'commit',
            configFingerprint: FP_ORIGIN,
            stateVersion: 30,
          };
          return asIpcResult<T>(res);
        }
        if (cmd === IPC_COMMANDS.REPO_TAG_DELETE_REMOTE) {
          const req = args?.request as TagDeleteRemoteRequest;
          deleteCalls.push(req);
          const res: TagDeleteRemoteResponse = {
            operationId: req.operationId,
            remoteName: req.remoteName,
            tagName: req.tagName,
            remoteRef: `refs/tags/${req.tagName}`,
            deleted: true,
            refResult: {
              tagName: req.tagName,
              remoteRef: `refs/tags/${req.tagName}`,
              status: 'Deleted',
              reason: null,
            },
            diagnosticOutput: '',
            snapshot: makeSnapshot({ stateVersion: 40 }),
            refs: makeRefs('repo-tag-1', 40),
            refreshFailed: false,
            refreshError: null,
          };
          return asIpcResult<T>(res);
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    };
    setIpcTransportAdapter(adapter);

    // 阶段一：只读查询
    const prepared = await h.ops.prepareDeleteTagRemote({
      remoteName: 'origin',
      tag,
    });
    expect(prepareCalls).toHaveLength(1);
    expect(deleteCalls).toHaveLength(0);
    expect(prepared.remoteObjectOid).toBe(OID_REMOTE_TAG);

    // 取消 / 未二次确认 -> 零写操作
    await expect(
      h.ops.deleteTagRemote({
        tag,
        prepared,
        confirmDelete: false,
      }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    expect(deleteCalls).toHaveLength(0);

    // 远端不存在标签 -> 零写操作
    await expect(
      h.ops.deleteTagRemote({
        tag,
        prepared: { ...prepared, existsOnRemote: false, remoteObjectOid: null },
        confirmDelete: true,
      }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    expect(deleteCalls).toHaveLength(0);

    // 二次确认后调用 repoTagDeleteRemote，精确绑定 expectedPushUrl、expectedRemoteObjectOid 与准备阶段 stateVersion
    const delRes = await h.ops.deleteTagRemote({
      tag,
      prepared,
      confirmDelete: true,
    });
    expect(delRes.outcome).toBe('deleted');
    expect(deleteCalls).toHaveLength(1);
    expect(deleteCalls[0]).toMatchObject({
      remoteName: 'origin',
      expectedPushUrl: 'https://raw-push.example.com/org/repo.git',
      tagName: 'v1.0.0',
      expectedRemoteObjectOid: OID_REMOTE_TAG,
      expectedStateVersion: 30,
    });

    // W4B-R1-P1-03：同一 prepared 绝不可二次消费（零 IPC 拦截）
    await expect(
      h.ops.deleteTagRemote({
        tag,
        prepared,
        confirmDelete: true,
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });
    expect(deleteCalls).toHaveLength(1);
  });
});

describe('Wave 4B 第 2 轮定向清零回归（W4B-R1-P1-01 / 02 / 03 / 04 / 06）', () => {
  it('W4B-R1-P1-01：冻结推送远端与标签对象集合，远端消失/改址/标签重指或版本推进时均拦截推送（零 IPC）', async () => {
    const forkRemote = makeRemote({
      name: 'fork',
      fetchUrls: ['https://fork.example.com/org/repo.git'],
      pushUrls: ['https://fork.example.com/org/repo.git'],
      configFingerprint: FP_FORK,
    });
    const originRemote = makeRemote({ name: 'origin', configFingerprint: FP_ORIGIN });
    const tagA = makeTagEntry({ name: 'v1.0.0', objectOid: OID_TAG_OBJ });
    const tagB = makeTagEntry({ name: 'v1.1.0', objectOid: OID_TAG_OBJ_2 });

    // 1. 纯守卫测试：选定 fork 后后台移除 fork，绝不自动回退 origin
    const baseline = captureTagPushBaseline({
      pushScope: 'all',
      remote: forkRemote,
      existingTags: [tagA, tagB],
      stateVersion: 30,
    });
    expect(baseline).not.toBeNull();
    expect(
      evaluateTagPushDrift({
        baseline,
        remotes: [originRemote],
        existingTags: [tagA, tagB],
        currentStateVersion: 30,
      }),
    ).toMatchObject({ drifted: true, kind: 'remote_removed' });

    // 2. 标签总数不变但 v1.0.0 重指到新对象 OID -> 必须检测为标签漂移
    const movedTagA = makeTagEntry({
      name: 'v1.0.0',
      objectOid: OID_TAG_OBJ_MOVED,
    });
    expect(
      evaluateTagPushDrift({
        baseline,
        remotes: [originRemote, forkRemote],
        existingTags: [movedTagA, tagB],
        currentStateVersion: 30,
      }),
    ).toMatchObject({ drifted: true, kind: 'tags_changed' });

    // 3. 业务层 pushTags 二次防线：远端消失、标签重指或版本漂移均零 IPC 抛出 StaleState
    let liveRemotes: readonly RemoteEntry[] = [originRemote, forkRemote];
    let liveTags: readonly TagEntry[] = [tagA, tagB];
    const h = createHarness(makeSnapshot({ stateVersion: 30 }), {
      getCurrentRemotes: () => liveRemotes,
      getCurrentTags: () => liveTags,
    });
    let pushIpcCount = 0;
    setIpcTransportAdapter({
      invoke: async () => {
        pushIpcCount += 1;
        throw new Error('drift should block before IPC');
      },
    });

    // 远端 fork 消失
    liveRemotes = [originRemote];
    await expect(
      h.ops.pushTags({
        remoteName: 'fork',
        expectedPushUrl: 'https://fork.example.com/org/repo.git',
        expectedConfigFingerprint: FP_FORK,
        expectedStateVersion: 30,
        mode: { kind: 'all' },
        tags: [tagA, tagB],
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });

    // 远端恢复，但 v1.0.0 被重指到新 OID（数量不变）
    liveRemotes = [originRemote, forkRemote];
    liveTags = [movedTagA, tagB];
    await expect(
      h.ops.pushTags({
        remoteName: 'fork',
        expectedPushUrl: 'https://fork.example.com/org/repo.git',
        expectedConfigFingerprint: FP_FORK,
        expectedStateVersion: 30,
        mode: { kind: 'all' },
        tags: [tagA, tagB],
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });

    // 仓库状态版本推进（30 -> 31），旧确认冻结版本 30 不得被悄悄替换成 31
    liveTags = [tagA, tagB];
    repoStore.applySnapshot(makeSnapshot({ stateVersion: 31 }), {
      generation: repoStore.selectionGeneration,
    });
    await expect(
      h.ops.pushTags({
        remoteName: 'fork',
        expectedPushUrl: 'https://fork.example.com/org/repo.git',
        expectedConfigFingerprint: FP_FORK,
        expectedStateVersion: 30,
        mode: { kind: 'all' },
        tags: [tagA, tagB],
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });
    expect(pushIpcCount).toBe(0);
  });

  it('W4B-R1-P1-02：创建标签锁定不可变 targetRef + expectedTargetOid，分支推进或删除时不回退 HEAD 且版本漂移零写拦截', async () => {
    const initialOptions = buildTagCreateTargetOptions(
      makeSnapshot({ stateVersion: 30 }),
      makeRefs('repo-tag-1', 30),
    );
    const releaseOpt = initialOptions.find(
      (opt) => opt.targetRef === 'refs/heads/release',
    )!;
    const frozen = captureTagCreateTarget(releaseOpt, 30);
    expect(frozen).toMatchObject({
      targetRef: 'refs/heads/release',
      expectedTargetOid: OID_RELEASE_OLD,
    });

    // 分支推进 OID_RELEASE_OLD -> OID_RELEASE_NEW
    const movedRefs = makeRefs('repo-tag-1', 31);
    movedRefs.localBranches[1] = {
      ...movedRefs.localBranches[1],
      targetOid: OID_RELEASE_NEW,
    };
    const movedDrift = evaluateTagCreateTargetDrift(
      frozen,
      buildTagCreateTargetOptions(makeSnapshot({ stateVersion: 31 }), movedRefs),
    );
    expect(movedDrift.drifted).toBe(true);
    expect(movedDrift.kind).toBe('target_moved');
    expect(movedDrift.latestOption?.expectedTargetOid).toBe(OID_RELEASE_NEW);

    // 分支被删除 -> target_removed，绝不回退 HEAD
    const removedRefs = makeRefs('repo-tag-1', 32);
    removedRefs.localBranches = [removedRefs.localBranches[0]];
    const removedDrift = evaluateTagCreateTargetDrift(
      frozen,
      buildTagCreateTargetOptions(
        makeSnapshot({ stateVersion: 32 }),
        removedRefs,
      ),
    );
    expect(removedDrift.drifted).toBe(true);
    expect(removedDrift.kind).toBe('target_removed');
    expect(removedDrift.latestOption).toBeNull();

    // 业务层 createTag 绑定冻结 expectedStateVersion，版本推进后零 IPC 拒绝
    const h = createHarness(makeSnapshot({ stateVersion: 31 }));
    let createCalls = 0;
    setIpcTransportAdapter({
      invoke: async () => {
        createCalls += 1;
        throw new Error('stale version should block before IPC');
      },
    });
    await expect(
      h.ops.createTag({
        name: 'v-release',
        targetRef: 'refs/heads/release',
        expectedTargetOid: OID_RELEASE_OLD,
        expectedStateVersion: 30,
        kind: 'Lightweight',
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });
    expect(createCalls).toBe(0);
  });

  it('W4B-R1-P1-03：远端删除标签绑定准备版本与远端指纹，被拒绝/取消/异常后均一次性消费失效（含可控屏障取消）', async () => {
    let liveRemotes: readonly RemoteEntry[] = [
      makeRemote({ name: 'origin', configFingerprint: FP_ORIGIN }),
    ];
    const h = createHarness(makeSnapshot({ stateVersion: 30 }), {
      getCurrentRemotes: () => liveRemotes,
    });
    const tag = makeTagEntry({ name: 'v1.0.0' });
    const makePrepared = (
      opId: string,
      overrides: Partial<PrepareTagDeleteRemoteResponse> = {},
    ): PrepareTagDeleteRemoteResponse => ({
      repoId: 'repo-tag-1',
      operationId: opId,
      remoteName: 'origin',
      tagName: 'v1.0.0',
      remoteRef: 'refs/tags/v1.0.0',
      pushUrl: 'https://example.com/org/repo.git',
      displayPushUrl: 'https://example.com/org/repo.git',
      existsOnRemote: true,
      remoteObjectOid: OID_REMOTE_TAG,
      peeledTargetOid: OID_TAG_TARGET,
      targetType: 'commit',
      configFingerprint: FP_ORIGIN,
      stateVersion: 30,
      ...overrides,
    });

    // 1. 远端指纹漂移或仓库版本漂移 -> 校验失效且零 IPC
    const prepFp = makePrepared('prep-fp');
    expect(
      evaluateRemoteDeletePrepareValidity({
        prepared: prepFp,
        repoId: 'repo-tag-1',
        tagName: 'v1.0.0',
        selectedRemoteName: 'origin',
        remotes: [makeRemote({ name: 'origin', configFingerprint: FP_ORIGIN_CHANGED })],
        currentStateVersion: 30,
      }).valid,
    ).toBe(false);

    let deleteCalls = 0;
    setIpcTransportAdapter({
      invoke: async () => {
        deleteCalls += 1;
        throw new Error('stale prepare should block');
      },
    });
    liveRemotes = [makeRemote({ name: 'origin', configFingerprint: FP_ORIGIN_CHANGED })];
    await expect(
      h.ops.deleteTagRemote({ tag, prepared: prepFp, confirmDelete: true }),
    ).rejects.toMatchObject({ code: 'StaleState' });
    expect(deleteCalls).toBe(0);

    // 同版本下指纹由 B 改回 A，已漂移作废的 prepFp 绝不可复活复用，零 IPC
    liveRemotes = [makeRemote({ name: 'origin', configFingerprint: FP_ORIGIN })];
    await expect(
      h.ops.deleteTagRemote({ tag, prepared: prepFp, confirmDelete: true }),
    ).rejects.toMatchObject({
      code: 'StaleState',
      details: { reason: 'prepare_delete_remote_already_consumed' },
    });
    expect(deleteCalls).toBe(0);

    // 恢复远端指纹，但 prepared.stateVersion (29) != 当前 snapshot.stateVersion (30) -> 零 IPC 拦截
    await expect(
      h.ops.deleteTagRemote({
        tag,
        prepared: makePrepared('prep-old-ver', { stateVersion: 29 }),
        confirmDelete: true,
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });
    expect(deleteCalls).toBe(0);

    // 2. 被远端拒绝（deleted: false）后同一 prepared 立即一次性失效，二次提交零 IPC
    const prepRejected = makePrepared('prep-rejected');
    setIpcTransportAdapter({
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd === IPC_COMMANDS.REPO_TAG_DELETE_REMOTE) {
          deleteCalls += 1;
          const req = args?.request as TagDeleteRemoteRequest;
          expect(req.expectedStateVersion).toBe(30);
          return asIpcResult<T>({
            operationId: req.operationId,
            remoteName: req.remoteName,
            tagName: req.tagName,
            remoteRef: `refs/tags/${req.tagName}`,
            deleted: false,
            refResult: {
              tagName: req.tagName,
              remoteRef: `refs/tags/${req.tagName}`,
              status: 'Rejected',
              reason: 'stale info',
            },
            diagnosticOutput: '',
            snapshot: makeSnapshot({ stateVersion: 30 }),
            refs: makeRefs('repo-tag-1', 30),
            refreshFailed: false,
            refreshError: null,
          } satisfies TagDeleteRemoteResponse);
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });
    const rejRes = await h.ops.deleteTagRemote({
      tag,
      prepared: prepRejected,
      confirmDelete: true,
    });
    expect(rejRes.outcome).toBe('rejected');
    expect(deleteCalls).toBe(1);

    await expect(
      h.ops.deleteTagRemote({
        tag,
        prepared: prepRejected,
        confirmDelete: true,
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });
    expect(deleteCalls).toBe(1);

    // 3. 可控 Promise 屏障测试删除期间真实取消 -> 取消送达、恢复锁要求引用树确认、且 prepared 永久失效
    const deleteEntered = createDeferred<void>();
    const deleteRejectBarrier = createDeferred<never>();
    let capturedDelOpId = '';
    setIpcTransportAdapter({
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd === IPC_COMMANDS.REPO_TAG_DELETE_REMOTE) {
          const req = args?.request as TagDeleteRemoteRequest;
          capturedDelOpId = req.operationId;
          deleteEntered.resolve();
          return asIpcResult<T>(await deleteRejectBarrier.promise);
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });
    const prepCancel = makePrepared('prep-cancel');
    const delPromise = h.ops.deleteTagRemote({
      tag,
      prepared: prepCancel,
      confirmDelete: true,
    });
    await deleteEntered.promise;
    const task = h.activityController
      .getState()
      .tasks.find((item) => item.operationId === capturedDelOpId);
    expect(task).toBeDefined();
    await h.activityController.requestCancel(task!.taskId);
    expect(h.cancelBackendCalls).toContainEqual({
      operationId: capturedDelOpId,
      repoId: 'repo-tag-1',
    });

    deleteRejectBarrier.reject({
      code: 'Cancelled',
      message: '远端删除在途取消',
      retryable: false,
      details: {
        clientProcessState: 'terminated_after_start',
        remoteWritePossible: true,
      },
    } satisfies CommandError);

    const cancelOutcome = await delPromise;
    expect(cancelOutcome.outcome).toBe('cancelled_uncertain');
    expect(h.repoOperationState.isRepoNeedsRecovery('repo-tag-1')).toBe(true);
    expect(
      h.repoOperationState.isWorkingCopyRefsConfirmationRequired('repo-tag-1'),
    ).toBe(true);

    // 在同一个 h 控制器上解除恢复锁后，重放原 prepCancel 必须被一次性消费拦截且零新增删除 IPC
    const hGen = repoStore.selectionGeneration;
    const hAttempt = h.repoOperationState.beginRepoRefreshAttempt('repo-tag-1', hGen);
    const hLockSeq = h.repoOperationState.getWorkingCopyRecoveryLockSeq(
      'repo-tag-1',
      hGen,
    );
    h.repoOperationState.recordRepoRefreshAccepted('repo-tag-1', hGen, {
      minLockSeq: hLockSeq,
      minRefreshAttemptSeq: hAttempt,
      acceptedStateVersion: 30,
      acceptedHeadOid: OID_HEAD,
    });
    expect(
      h.repoOperationState.recordRepoRefsRecoveryAccepted('repo-tag-1', hGen, {
        minLockSeq: hLockSeq,
        confirmedRefreshAttemptSeq: hAttempt,
        expectedStateVersion: 30,
        expectedHeadOid: OID_HEAD,
      }),
    ).toBe(true);
    expect(h.repoOperationState.isRepoNeedsRecovery('repo-tag-1', hGen)).toBe(false);

    let replayCancelCalls = 0;
    setIpcTransportAdapter({
      invoke: async () => {
        replayCancelCalls += 1;
        throw new Error('consumed prepCancel must never reach IPC');
      },
    });
    await expect(
      h.ops.deleteTagRemote({
        tag,
        prepared: prepCancel,
        confirmDelete: true,
      }),
    ).rejects.toMatchObject({
      code: 'StaleState',
      details: { reason: 'prepare_delete_remote_already_consumed' },
    });
    expect(replayCancelCalls).toBe(0);

    // 异常失败后的 prepErr 同样一次性作废不可复用
    const hReplay = createHarness(makeSnapshot({ stateVersion: 30 }), {
      getCurrentRemotes: () => liveRemotes,
    });
    setIpcTransportAdapter({
      invoke: async () => {
        throw {
          code: 'IoError',
          message: '连接中断',
          retryable: true,
          details: null,
        } satisfies CommandError;
      },
    });
    const prepErr = makePrepared('prep-err');
    const errRes = await hReplay.ops.deleteTagRemote({
      tag,
      prepared: prepErr,
      confirmDelete: true,
    });
    expect(errRes.outcome).toBe('failed');
    await expect(
      hReplay.ops.deleteTagRemote({
        tag,
        prepared: prepErr,
        confirmDelete: true,
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });
  });

  it('W4B-R1-P1-04：元数据刷新与引用树复用解耦（覆盖 v1->v2 skipRefsReload、v1->v1 手动刷新、事务接纳与广播交接）', async () => {
    const repoId = 'repo-p1-04';
    const gen = repoStore.selectRepo(repoId);
    const snapV1 = makeSnapshot({ repoId, stateVersion: 1, indexVersion: 1 });
    repoStore.applySnapshot(snapV1, { generation: gen });

    const focusStore = createFocusStore({ actions: actionsStore });
    const repoOperationState = createRepoOperationState();
    const activityController = createActivityController();
    let lastAppliedRepoMeta = {
      repoId,
      headKind: snapV1.headKind,
      headBranch: snapV1.headBranch,
      headOid: snapV1.headOid,
      stateVersion: 1,
    };
    let currentRefs: RefTreeSnapshot | null = makeRefs(repoId, 1);
    const dispatched: Array<'refs' | 'remotes' | 'tags'> = [];

    const snapshotSync = createSnapshotSyncController({
      focusStore,
      repoOperationState,
      getHasUpstream: () => true,
      getIsAnyOperationBusy: () => false,
      getSelectedFilePath: () => null,
      setSelectedFilePath: () => {},
      getDiffBasis: () => 'Unstaged',
      setDiffBasis: () => {},
      getLastAppliedRepoMeta: () => lastAppliedRepoMeta,
      setLastAppliedRepoMeta: (meta) => {
        if (meta !== null) {
          lastAppliedRepoMeta = meta;
        }
      },
      cancelVerticalDrag: () => {},
      resetRefsForRepoSwitch: () => {},
      loadRefsForActiveRepo: async () => {
        dispatched.push('refs');
        return currentRefs;
      },
      loadRemotesForActiveRepo: async () => {
        dispatched.push('remotes');
      },
      loadTagsForActiveRepo: async () => {
        dispatched.push('tags');
      },
      bumpHistoryRefreshSeq: () => {},
      setHistoryRefName: () => {},
      setSelectedCommitOid: () => {},
      resetBranchCreateDialogState: () => {},
      setBranchOpDialog: () => {},
      getActiveView: () => 'working_copy',
      setBookmarksSnapshot: () => {},
      setExternalBookmarksSnapshot: () => {},
      getExternalOpenWindowRegistry: () => ({
        windowsByRepoId: {},
        pathsByRepoId: {},
      }),
      setExternalOpenWindowRegistry: () => {},
      loadAndRestoreRepoLayout: async () => {},
    });

    // 矩阵 1：v1 -> v2 且 skipRefsReload: true（如 Fetch/Pull 事务携带有效 refs）-> 必须调度 Remotes 与 Tags，不重复调 Refs
    dispatched.length = 0;
    const snapV2 = makeSnapshot({ repoId, stateVersion: 2, indexVersion: 1 });
    snapshotSync.syncStoresAfterSnapshotApplied(snapV2, false, {
      skipRefsReload: true,
    });
    expect(dispatched).toEqual(['remotes', 'tags']);

    // 矩阵 2：v2 -> v2 同版本且 skipRefsReload: false（同版本手动刷新）-> 必须调度 Remotes 与 Tags
    dispatched.length = 0;
    snapshotSync.syncStoresAfterSnapshotApplied(snapV2, false, {
      skipRefsReload: false,
    });
    expect(dispatched).toEqual(['remotes', 'tags']);

    // 矩阵 3：v2 -> v3 且 skipRefsReload: false -> 必须调度 Refs、Remotes、Tags
    dispatched.length = 0;
    const snapV3 = makeSnapshot({ repoId, stateVersion: 3, indexVersion: 1 });
    snapshotSync.syncStoresAfterSnapshotApplied(snapV3, false, {
      skipRefsReload: false,
    });
    expect(dispatched).toEqual(['refs', 'remotes', 'tags']);

    // 矩阵 4：真实 RepoSnapshotController 事务接纳（Fetch 返回有效 refs 含新标签）与手动刷新（同版本 + 广播交接）
    let pendingManual: import('../../src/app/repo-snapshot-controller').PendingManualRefresh | null =
      null;
    const controllerEvents: string[] = [];
    const snapRefreshV4 = makeSnapshot({
      repoId,
      stateVersion: 4,
      indexVersion: 1,
    });
    const refreshEntered = createDeferred<void>();
    const refreshRelease = createDeferred<RepoSnapshot>();

    const snapController = createRepoSnapshotController({
      activityController,
      repoOperationState,
      isSameActiveRepoSession: (r, g) =>
        repoStore.activeRepoId === r && repoStore.selectionGeneration === g,
      getRepoRefs: () => currentRefs,
      acceptTransactionalRefs: (refs) => {
        currentRefs = refs;
      },
      syncStoresAfterSnapshotApplied: snapshotSync.syncStoresAfterSnapshotApplied,
      loadRemotesForActiveRepo: async (_r, _g) => {
        controllerEvents.push('ctrl:remotes');
        return { status: 'accepted', stateVersion: repoStore.stateVersion };
      },
      loadTagsForActiveRepo: async () => {
        controllerEvents.push('ctrl:tags');
      },
      bumpHistoryRefreshSeq: () => {},
      getExternalOpenWindowRegistry: () => ({
        windowsByRepoId: {},
        pathsByRepoId: {},
      }),
      getWindowLabel: () => 'main',
      setNotice: () => {},
      getPendingManualRefresh: () => pendingManual,
      setPendingManualRefresh: (next) => {
        pendingManual = next;
      },
      loadRefsForActiveRepo: async () => {
        controllerEvents.push('ctrl:refs');
        return makeRefs(repoId, repoStore.stateVersion);
      },
      nextOperationId: (prefix) => `${prefix}-1`,
      invokeRefreshRepoSnapshot: async () => {
        refreshEntered.resolve();
        return await refreshRelease.promise;
      },
    });

    // 4a. 事务接纳（模拟 Fetch 成功 v3 -> v4 并带回新标签引用树）：触发 Remotes 与 Tags 刷新且不重发 Refs
    dispatched.length = 0;
    const fetchRefs = makeRefs(repoId, 4);
    fetchRefs.tags = [
      {
        fullName: 'refs/tags/v-fetched',
        shortName: 'v-fetched',
        kind: 'Tag',
        targetOid: OID_TAG_TARGET,
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
    ];
    const txRes = snapController.applyTransactionalRepoAndRefs({
      targetRepoId: repoId,
      capturedGen: gen,
      snapshot: snapRefreshV4,
      refs: fetchRefs,
      refreshFailed: false,
    });
    expect(txRes).toEqual({ snapshotApplied: true, refsApplied: true });
    expect(dispatched).toEqual(['remotes', 'tags']);

    // 4b. 工具栏手动刷新 + 广播交接（v4 -> v5 先广播后返回）：必须调度一次 Refs、Remotes、Tags
    dispatched.length = 0;
    controllerEvents.length = 0;
    const snapV5 = makeSnapshot({ repoId, stateVersion: 5, indexVersion: 1 });
    const manualPromise = snapController.handleRefreshRepo(repoId);
    await refreshEntered.promise;
    expect(snapController.handleBroadcastSnapshot(snapV5)).toBe(true);
    refreshRelease.resolve(snapV5);
    const returnedSnap = await manualPromise;
    expect(returnedSnap).toBeDefined();
    snapController.handleIncomingSnapshot(returnedSnap!);
    await Promise.resolve();
    expect(controllerEvents).toEqual(['ctrl:refs', 'ctrl:remotes', 'ctrl:tags']);
    expect(dispatched).toEqual([]);
    draftStore.reset();
  });

  it('W4B-R1-P1-06：创建/删除本地标签已确认写入成功但写后重扫失败时展示“已完成，刷新失败”、Activity 不标失败并保留恢复锁', async () => {
    // 场景 A：createTag 写成功 + 重扫失败
    const hCreate = createHarness();
    setIpcTransportAdapter({
      invoke: async () => {
        const err: CommandError = {
          code: 'IoError',
          message: '写后重扫 git status 失败',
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
            completedAction: 'tag_create',
            knownOutcome: {
              tagName: 'v3.0.0',
              objectOid: OID_TAG_OBJ,
              targetOid: OID_COMMIT,
              kind: 'Annotated',
              metadataRefreshFailed: false,
            },
          },
        };
        throw err;
      },
    });

    await expect(
      hCreate.ops.createTag({
        name: 'v3.0.0',
        targetRef: OID_COMMIT,
        expectedTargetOid: OID_COMMIT,
        kind: 'Annotated',
        message: '发布 v3.0.0',
      }),
    ).rejects.toMatchObject({ code: 'IoError' });

    const createTask = hCreate.activityController.getState().tasks[0];
    expect(createTask.status).toBe('completed');
    const createTaskOutput = createTask.lines.map((l) => l.text).join('\n');
    expect(createTaskOutput).toContain('已完成');
    expect(createTaskOutput).toContain('v3.0.0');
    const createNotice = hCreate.notices.at(-1);
    expect(typeof createNotice).toBe('object');
    if (createNotice && typeof createNotice === 'object') {
      expect(createNotice.level).toBe('warning');
      expect(createNotice.category).toBe('partial');
      expect(createNotice.title).toContain('已完成，刷新失败');
      expect(createNotice.nextStep).toContain('请勿重复执行');
    }
    expect(hCreate.repoOperationState.isRepoNeedsRecovery('repo-tag-1')).toBe(
      true,
    );
    expect(
      hCreate.repoOperationState.isWorkingCopyRefsConfirmationRequired(
        'repo-tag-1',
      ),
    ).toBe(true);

    // 场景 B：deleteTagLocal 写成功 + 重扫失败
    const hDelete = createHarness();
    setIpcTransportAdapter({
      invoke: async () => {
        const err: CommandError = {
          code: 'IoError',
          message: '写后重扫失败',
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
            completedAction: 'tag_delete_local',
            knownOutcome: {
              deletedTagName: 'v1.0.0',
              deletedObjectOid: OID_TAG_OBJ,
            },
          },
        };
        throw err;
      },
    });

    await expect(
      hDelete.ops.deleteTagLocal({
        tag: makeTagEntry({ name: 'v1.0.0', objectOid: OID_TAG_OBJ }),
        confirmDelete: true,
      }),
    ).rejects.toMatchObject({ code: 'IoError' });

    const deleteTask = hDelete.activityController.getState().tasks[0];
    expect(deleteTask.status).toBe('completed');
    const deleteTaskOutput = deleteTask.lines.map((l) => l.text).join('\n');
    expect(deleteTaskOutput).toContain('已完成');
    expect(deleteTaskOutput).toContain('v1.0.0');
    const deleteNotice = hDelete.notices.at(-1);
    expect(typeof deleteNotice).toBe('object');
    if (deleteNotice && typeof deleteNotice === 'object') {
      expect(deleteNotice.level).toBe('warning');
      expect(deleteNotice.category).toBe('partial');
      expect(deleteNotice.title).toContain('已完成，刷新失败');
    }
    expect(hDelete.repoOperationState.isRepoNeedsRecovery('repo-tag-1')).toBe(
      true,
    );
  });

  it('W4B-R1-P1-01（双漂移）：改选远端保留原冻结标签集合与版本，远端失效与标签漂移同时发生时不遮蔽也不静默接受新标签', () => {
    const forkRemote = makeRemote({ name: 'fork', configFingerprint: FP_FORK });
    const originRemote = makeRemote({ name: 'origin', configFingerprint: FP_ORIGIN });
    const tagsA = [
      makeTagEntry({ name: 'v1.0.0', objectOid: OID_TAG_OBJ }),
      makeTagEntry({ name: 'v1.1.0', objectOid: OID_TAG_OBJ_2 }),
    ];
    const tagsB = [
      makeTagEntry({ name: 'v1.0.0', objectOid: OID_TAG_OBJ_MOVED }),
      makeTagEntry({ name: 'v1.1.0', objectOid: OID_TAG_OBJ_2 }),
    ];

    const baseline = captureTagPushBaseline({
      pushScope: 'all',
      remote: forkRemote,
      existingTags: tagsA,
      stateVersion: 10,
    })!;

    // v11 同时删除 fork 且将 v1.0.0 重指到 B -> 同时报告远端漂移与标签漂移（不遮蔽）
    const dualDrift = evaluateTagPushDrift({
      baseline,
      remotes: [originRemote],
      existingTags: tagsB,
      currentStateVersion: 11,
    });
    expect(dualDrift.drifted).toBe(true);
    expect(dualDrift.kind).toBe('remote_removed');
    expect(dualDrift.remoteDrifted).toBe(true);
    expect(dualDrift.tagsDrifted).toBe(true);
    expect(dualDrift.stateVersionDrifted).toBe(true);
    expect(dualDrift.reason).toContain('标签');

    // 仅改选 origin -> 保留原冻结 OID(A) 与原冻结版本(10)，立刻暴露 tags_changed 而非放行
    const retargeted = retargetTagPushBaselineRemote(baseline, originRemote);
    expect(retargeted.remoteName).toBe('origin');
    expect(retargeted.frozenStateVersion).toBe(10);
    expect(retargeted.expectedTags).toEqual([
      { tagName: 'v1.0.0', objectOid: OID_TAG_OBJ },
      { tagName: 'v1.1.0', objectOid: OID_TAG_OBJ_2 },
    ]);

    const afterRetargetDrift = evaluateTagPushDrift({
      baseline: retargeted,
      remotes: [originRemote],
      existingTags: tagsB,
      currentStateVersion: 11,
    });
    expect(afterRetargetDrift.drifted).toBe(true);
    expect(afterRetargetDrift.kind).toBe('tags_changed');
    expect(afterRetargetDrift.tagsDrifted).toBe(true);
    expect(afterRetargetDrift.remoteDrifted).toBe(false);
  });

  it('W4B-R1-P1-03（异步通道指纹漂移）：createChannel 挂起期间权威远端指纹由 A 变 B（Push URL 与版本不变）须在 beforeInvoke 前拦截且永久作废预览', async () => {
    const remoteA = makeRemote({ name: 'origin', configFingerprint: FP_ORIGIN });
    const remoteB = makeRemote({
      name: 'origin',
      configFingerprint: FP_ORIGIN_CHANGED,
    });
    let liveRemotes: readonly RemoteEntry[] = [remoteA];

    const channelEntered = createDeferred<void>();
    const channelRelease = createDeferred<void>();
    const h = createHarness(makeSnapshot({ stateVersion: 30 }), {
      getCurrentRemotes: () => liveRemotes,
      createSyncChannel: async (deps, ctx) => {
        channelEntered.resolve();
        await channelRelease.promise;
        return await createSyncOperationChannel(deps, ctx);
      },
    });

    const tag = makeTagEntry({ name: 'v1.0.0' });
    const prepared: PrepareTagDeleteRemoteResponse = {
      repoId: 'repo-tag-1',
      operationId: 'prep-async-fp',
      remoteName: 'origin',
      tagName: 'v1.0.0',
      remoteRef: 'refs/tags/v1.0.0',
      pushUrl: 'https://example.com/org/repo.git',
      displayPushUrl: 'https://example.com/org/repo.git',
      existsOnRemote: true,
      remoteObjectOid: OID_REMOTE_TAG,
      peeledTargetOid: OID_TAG_TARGET,
      targetType: 'commit',
      configFingerprint: FP_ORIGIN,
      stateVersion: 30,
    };

    let deleteIpcCalls = 0;
    setIpcTransportAdapter({
      invoke: async () => {
        deleteIpcCalls += 1;
        throw new Error('async fingerprint drift must block before IPC');
      },
    });

    // 显式传入旧的静态 currentRemote(remoteA)，证明控制器不会因静态参数跳过实时权威列表核验
    const deletePromise = h.ops.deleteTagRemote({
      tag,
      prepared,
      currentRemote: remoteA,
      confirmDelete: true,
    });

    await channelEntered.promise;
    // 在异步通道建立期间将权威远端指纹改为 B，保持 Push URL 与仓库版本 v30 不变
    liveRemotes = [remoteB];
    channelRelease.resolve();

    await expect(deletePromise).rejects.toMatchObject({
      code: 'StaleState',
      details: { reason: 'prepare_delete_remote_fingerprint_drifted' },
    });
    expect(deleteIpcCalls).toBe(0);

    // 同版本下指纹从 B 恢复回 A 后重放原 prepared，仍须永久作废拦截且零 IPC
    liveRemotes = [remoteA];
    await expect(
      h.ops.deleteTagRemote({
        tag,
        prepared,
        currentRemote: remoteA,
        confirmDelete: true,
      }),
    ).rejects.toMatchObject({
      code: 'StaleState',
      details: { reason: 'prepare_delete_remote_already_consumed' },
    });
    expect(deleteIpcCalls).toBe(0);
  });

  it('W4B-R2-P1-02：远端标签推送/删除正常响应写成功但 refreshFailed=true 时，Activity 记为 completed 并附刷新失败警告且保留恢复锁', async () => {
    // 1. repo_tag_push: allSucceeded=true + refreshFailed=true -> Activity completed + 警告 + 恢复锁
    const hPush = createHarness(makeSnapshot({ stateVersion: 30 }));
    setIpcTransportAdapter({
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd === IPC_COMMANDS.REPO_TAG_PUSH) {
          const req = args?.request as TagPushRequest;
          return asIpcResult<T>({
            operationId: req.operationId,
            remoteName: req.remoteName,
            snapshot: makeSnapshot({ stateVersion: 30 }),
            refs: makeRefs('repo-tag-1', 30),
            refResults: [
              {
                tagName: 'v1.0.0',
                remoteRef: 'refs/tags/v1.0.0',
                status: 'Created',
                reason: null,
              },
            ],
            allSucceeded: true,
            hasRejected: false,
            hasUnknown: false,
            diagnosticOutput: '',
            refreshFailed: true,
            refreshError: '写后引用树刷新超时',
          } satisfies TagPushResponse);
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });

    const pushRes = await hPush.ops.pushTags({
      remoteName: 'origin',
      expectedPushUrl: 'https://example.com/org/repo.git',
      mode: { kind: 'single', tagName: 'v1.0.0' },
      tags: [makeTagEntry({ name: 'v1.0.0' })],
    });
    expect(pushRes.outcome).toBe('all_succeeded');
    expect(pushRes.refreshFailed).toBe(true);
    expect(pushRes.needsRecovery).toBe(true);
    expect(hPush.repoOperationState.isRepoNeedsRecovery('repo-tag-1')).toBe(
      true,
    );
    const pushTask = hPush.activityController.getState().tasks[0];
    expect(pushTask.status).toBe('completed');
    expect(pushTask.errorCode).toBeNull();
    expect(pushTask.lines.map((l) => l.text).join('\n')).toContain(
      '写后引用树刷新超时',
    );
    const pushNotice = hPush.notices.at(-1);
    expect(typeof pushNotice === 'object' && pushNotice?.level).toBe('warning');

    // 对照：存在 Unknown 项时 Activity 仍独立记为 failed
    const hPushUnknown = createHarness(makeSnapshot({ stateVersion: 30 }));
    setIpcTransportAdapter({
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd === IPC_COMMANDS.REPO_TAG_PUSH) {
          const req = args?.request as TagPushRequest;
          return asIpcResult<T>({
            operationId: req.operationId,
            remoteName: req.remoteName,
            snapshot: makeSnapshot({ stateVersion: 30 }),
            refs: makeRefs('repo-tag-1', 30),
            refResults: [
              {
                tagName: 'v1.0.0',
                remoteRef: 'refs/tags/v1.0.0',
                status: 'Unknown',
                reason: 'porcelain truncated',
              },
            ],
            allSucceeded: false,
            hasRejected: false,
            hasUnknown: true,
            diagnosticOutput: '',
            refreshFailed: true,
            refreshError: '重扫失败',
          } satisfies TagPushResponse);
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });
    await hPushUnknown.ops.pushTags({
      remoteName: 'origin',
      expectedPushUrl: 'https://example.com/org/repo.git',
      mode: { kind: 'single', tagName: 'v1.0.0' },
      tags: [makeTagEntry({ name: 'v1.0.0' })],
    });
    expect(hPushUnknown.activityController.getState().tasks[0].status).toBe(
      'failed',
    );

    // 2. repo_tag_delete_remote: deleted=true + refreshFailed=true -> Activity completed + 警告 + 恢复锁
    const hDel = createHarness(makeSnapshot({ stateVersion: 30 }));
    setIpcTransportAdapter({
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd === IPC_COMMANDS.REPO_TAG_DELETE_REMOTE) {
          const req = args?.request as TagDeleteRemoteRequest;
          return asIpcResult<T>({
            operationId: req.operationId,
            remoteName: req.remoteName,
            tagName: req.tagName,
            remoteRef: `refs/tags/${req.tagName}`,
            deleted: true,
            refResult: {
              tagName: req.tagName,
              remoteRef: `refs/tags/${req.tagName}`,
              status: 'Deleted',
              reason: null,
            },
            diagnosticOutput: '',
            snapshot: makeSnapshot({ stateVersion: 30 }),
            refs: makeRefs('repo-tag-1', 30),
            refreshFailed: true,
            refreshError: '写后快照重扫失败',
          } satisfies TagDeleteRemoteResponse);
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });

    const delRes = await hDel.ops.deleteTagRemote({
      tag: makeTagEntry({ name: 'v1.0.0' }),
      prepared: {
        repoId: 'repo-tag-1',
        operationId: 'prep-del-refresh-fail',
        remoteName: 'origin',
        tagName: 'v1.0.0',
        remoteRef: 'refs/tags/v1.0.0',
        pushUrl: 'https://example.com/org/repo.git',
        displayPushUrl: 'https://example.com/org/repo.git',
        existsOnRemote: true,
        remoteObjectOid: OID_REMOTE_TAG,
        peeledTargetOid: OID_TAG_TARGET,
        targetType: 'commit',
        configFingerprint: FP_ORIGIN,
        stateVersion: 30,
      },
      confirmDelete: true,
    });
    expect(delRes.outcome).toBe('deleted');
    expect(delRes.refreshFailed).toBe(true);
    expect(delRes.needsRecovery).toBe(true);
    expect(hDel.repoOperationState.isRepoNeedsRecovery('repo-tag-1')).toBe(
      true,
    );
    const delTask = hDel.activityController.getState().tasks[0];
    expect(delTask.status).toBe('completed');
    expect(delTask.errorCode).toBeNull();
    expect(delTask.lines.map((l) => l.text).join('\n')).toContain(
      '写后快照重扫失败',
    );
    const delNotice = hDel.notices.at(-1);
    expect(typeof delNotice === 'object' && delNotice?.level).toBe('warning');

    // 对照：deleted=false（被拒绝）时 Activity 仍独立记为 failed
    const hDelRej = createHarness(makeSnapshot({ stateVersion: 30 }));
    setIpcTransportAdapter({
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd === IPC_COMMANDS.REPO_TAG_DELETE_REMOTE) {
          const req = args?.request as TagDeleteRemoteRequest;
          return asIpcResult<T>({
            operationId: req.operationId,
            remoteName: req.remoteName,
            tagName: req.tagName,
            remoteRef: `refs/tags/${req.tagName}`,
            deleted: false,
            refResult: {
              tagName: req.tagName,
              remoteRef: `refs/tags/${req.tagName}`,
              status: 'Rejected',
              reason: 'stale info',
            },
            diagnosticOutput: '',
            snapshot: makeSnapshot({ stateVersion: 30 }),
            refs: makeRefs('repo-tag-1', 30),
            refreshFailed: false,
            refreshError: null,
          } satisfies TagDeleteRemoteResponse);
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });
    await hDelRej.ops.deleteTagRemote({
      tag: makeTagEntry({ name: 'v1.0.0' }),
      prepared: {
        repoId: 'repo-tag-1',
        operationId: 'prep-del-rejected-activity',
        remoteName: 'origin',
        tagName: 'v1.0.0',
        remoteRef: 'refs/tags/v1.0.0',
        pushUrl: 'https://example.com/org/repo.git',
        displayPushUrl: 'https://example.com/org/repo.git',
        existsOnRemote: true,
        remoteObjectOid: OID_REMOTE_TAG,
        peeledTargetOid: OID_TAG_TARGET,
        targetType: 'commit',
        configFingerprint: FP_ORIGIN,
        stateVersion: 30,
      },
      confirmDelete: true,
    });
    expect(hDelRej.activityController.getState().tasks[0].status).toBe('failed');
  });

  it('W4B-R1-P1-03（第 4 轮收口）：异步建通道期间 A->B->A 翻转与权威远端列表变为 null 均 fail-closed 拦截且零删除 IPC', async () => {
    const remoteA = makeRemote({ name: 'origin', configFingerprint: FP_ORIGIN });
    const remoteB = makeRemote({
      name: 'origin',
      configFingerprint: FP_ORIGIN_CHANGED,
    });
    const tag = makeTagEntry({ name: 'v1.0.0' });
    const makePrepared = (opId: string): PrepareTagDeleteRemoteResponse => ({
      repoId: 'repo-tag-1',
      operationId: opId,
      remoteName: 'origin',
      tagName: 'v1.0.0',
      remoteRef: 'refs/tags/v1.0.0',
      pushUrl: 'https://example.com/org/repo.git',
      displayPushUrl: 'https://example.com/org/repo.git',
      existsOnRemote: true,
      remoteObjectOid: OID_REMOTE_TAG,
      peeledTargetOid: OID_TAG_TARGET,
      targetType: 'commit',
      configFingerprint: FP_ORIGIN,
      stateVersion: 30,
    });

    // 0. 纯守卫：权威列表未就绪/已失效（remotesLoaded: false）必须 fail-closed
    expect(
      evaluateRemoteDeletePrepareValidity({
        prepared: makePrepared('prep-unloaded'),
        repoId: 'repo-tag-1',
        tagName: 'v1.0.0',
        selectedRemoteName: 'origin',
        remotes: [],
        currentStateVersion: 30,
        remotesLoaded: false,
      }),
    ).toMatchObject({ valid: false });

    const setupRealRemotesPipeline = (options: {
      readonly passRevisionGetter: boolean;
      readonly createSyncChannel: typeof createSyncOperationChannel;
    }) => {
      const ui = createShellViewState();
      ui.isShellMounted = true;
      const activityController = createActivityController();
      const repoOperationState = createRepoOperationState();
      const aiConfigController = createAppAiConfigController({
        settings: settingsStore,
        draft: draftStore,
      });
      const derived = createShellDerivedState({
        ui,
        repoOperationState,
        aiConfigController,
        getActivityState: () => activityController.getState(),
        getWindowLabelProp: () => 'main',
        getResolvePreviewProp: () => undefined,
        getReleasePreviewProp: () => undefined,
        defaultResolvePreview: async () => null,
        defaultReleasePreview: () => {},
        deriveDefaultBookmarkName: (p) => p,
      });

      const gen = repoStore.selectRepo('repo-tag-1');
      repoStore.applySnapshot(makeSnapshot({ stateVersion: 30 }), {
        generation: gen,
      });

      const loader = createRemotesTagsLoader({
        isSameActiveRepoSession: (r, g) =>
          repoStore.activeRepoId === r && repoStore.selectionGeneration === g,
        setRemotesState: (next) => {
          ui.repoRemotesRepoId = next.repoId;
          if (
            next.remotes !== null ||
            next.repoId === null ||
            (!next.loading && next.error === null)
          ) {
            ui.repoRemotes = next.remotes;
          }
          ui.repoRemotesStateVersion = next.stateVersion;
          ui.repoRemotesLoading = next.loading;
          ui.repoRemotesError = next.error;
        },
        getRemotesRepoId: () => ui.repoRemotesRepoId,
        getRemotesStateVersion: () => ui.repoRemotesStateVersion,
        setTagsState: () => {},
        getTagsRepoId: () => null,
        getTagsStateVersion: () => null,
      });

      const ops = createTagOperations({
        activityController,
        repoOperationState,
        invokeCancelBackendOperation: async () => {},
        executeCheckoutRef: async () => null,
        isSameActiveRepoSession: (r, g) =>
          repoStore.activeRepoId === r && repoStore.selectionGeneration === g,
        isAnyOperationBusy: () => false,
        rescanRepoSnapshot: async () => makeSnapshot({ stateVersion: 30 }),
        loadRefsForActiveRepo: async () => {},
        loadTagsForActiveRepo: async () => {},
        syncStoresAfterSnapshotApplied: () => {},
        applyTransactionalRepoAndRefs: () => ({
          snapshotApplied: true,
          refsApplied: true,
        }),
        getCurrentRemotes: () => derived.activeRepoRemotes,
        ...(options.passRevisionGetter
          ? { getCurrentRemotesRevision: () => derived.activeRepoRemotesRevision }
          : {}),
        createSyncChannel: options.createSyncChannel,
        bumpHistoryRefreshSeq: () => {},
        setNotice: () => {},
      });

      return { ui, derived, loader, ops, gen };
    };

    // 1. 建通道期间完整 A -> B -> A（覆盖带代次 getter 与仅注 getCurrentRemotes 两条路径），固定 v30 与 Push URL
    for (const passRevisionGetter of [true, false]) {
      const channelEntered = createDeferred<void>();
      const channelRelease = createDeferred<void>();
      const env = setupRealRemotesPipeline({
        passRevisionGetter,
        createSyncChannel: async (deps, ctx) => {
          channelEntered.resolve();
          await channelRelease.promise;
          return await createSyncOperationChannel(deps, ctx);
        },
      });

      const listResponses: Array<{
        readonly stateVersion: number;
        readonly remotes: readonly RemoteEntry[];
      }> = [
        { stateVersion: 30, remotes: [remoteA] },
        { stateVersion: 30, remotes: [remoteB] },
        { stateVersion: 30, remotes: [remoteA] },
      ];
      let deleteIpcCalls = 0;
      setIpcTransportAdapter({
        invoke: async <T>(cmd: string) => {
          if (cmd === IPC_COMMANDS.REPO_LIST_REMOTES) {
            const next = listResponses.shift()!;
            return asIpcResult<T>({
              repoId: 'repo-tag-1',
              stateVersion: next.stateVersion,
              remotes: next.remotes,
            });
          }
          if (cmd === IPC_COMMANDS.REPO_TAG_DELETE_REMOTE) {
            deleteIpcCalls += 1;
            throw new Error('A->B->A during createChannel must never reach delete IPC');
          }
          throw new Error(`unexpected cmd: ${cmd}`);
        },
      });

      const initialLoad = await env.loader.loadRemotesForActiveRepo(
        'repo-tag-1',
        env.gen,
      );
      expect(initialLoad.status).toBe('accepted');
      expect(env.derived.activeRepoRemotes?.[0].configFingerprint).toBe(FP_ORIGIN);

      const prepared = makePrepared(`prep-aba-${passRevisionGetter ? 'rev' : 'obs'}`);
      const delPromise = env.ops.deleteTagRemote({
        tag,
        prepared,
        currentRemote: remoteA,
        confirmDelete: true,
      });
      await channelEntered.promise;

      // 建通道期间连续接纳 B 与 A（完整 A -> B -> A 翻转，版本与 Push URL 全程不变）
      const loadB = await env.loader.loadRemotesForActiveRepo('repo-tag-1', env.gen);
      expect(loadB.status).toBe('accepted');
      expect(env.derived.activeRepoRemotes?.[0].configFingerprint).toBe(
        FP_ORIGIN_CHANGED,
      );
      const loadA = await env.loader.loadRemotesForActiveRepo('repo-tag-1', env.gen);
      expect(loadA.status).toBe('accepted');
      expect(env.derived.activeRepoRemotes?.[0].configFingerprint).toBe(FP_ORIGIN);

      channelRelease.resolve();
      await expect(delPromise).rejects.toMatchObject({ code: 'StaleState' });
      expect(deleteIpcCalls).toBe(0);
    }

    // 2. 建通道期间旧版本远端列表响应（v29 < v30）被丢弃，权威列表变为 null -> beforeInvoke 必须 fail-closed 零 IPC
    const nullChannelEntered = createDeferred<void>();
    const nullChannelRelease = createDeferred<void>();
    const nullEnv = setupRealRemotesPipeline({
      passRevisionGetter: false,
      createSyncChannel: async (deps, ctx) => {
        nullChannelEntered.resolve();
        await nullChannelRelease.promise;
        return await createSyncOperationChannel(deps, ctx);
      },
    });
    const nullListResponses = [
      { stateVersion: 30, remotes: [remoteA] },
      { stateVersion: 29, remotes: [remoteA] },
    ];
    let nullDeleteIpcCalls = 0;
    setIpcTransportAdapter({
      invoke: async <T>(cmd: string) => {
        if (cmd === IPC_COMMANDS.REPO_LIST_REMOTES) {
          const next = nullListResponses.shift()!;
          return asIpcResult<T>({
            repoId: 'repo-tag-1',
            stateVersion: next.stateVersion,
            remotes: next.remotes,
          });
        }
        if (cmd === IPC_COMMANDS.REPO_TAG_DELETE_REMOTE) {
          nullDeleteIpcCalls += 1;
          throw new Error('null authoritative remotes must fail-closed before IPC');
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });

    await nullEnv.loader.loadRemotesForActiveRepo('repo-tag-1', nullEnv.gen);
    expect(nullEnv.derived.activeRepoRemotes).not.toBeNull();

    const nullDelPromise = nullEnv.ops.deleteTagRemote({
      tag,
      prepared: makePrepared('prep-null-remotes'),
      currentRemote: remoteA,
      confirmDelete: true,
    });
    await nullChannelEntered.promise;
    const staleLoad = await nullEnv.loader.loadRemotesForActiveRepo(
      'repo-tag-1',
      nullEnv.gen,
    );
    expect(staleLoad.status).toBe('superseded');
    expect(nullEnv.derived.activeRepoRemotes).toBeNull();

    nullChannelRelease.resolve();
    await expect(nullDelPromise).rejects.toMatchObject({
      code: 'StaleState',
      details: {
        reason: 'prepare_delete_remote_authoritative_remotes_unavailable',
      },
    });
    expect(nullDeleteIpcCalls).toBe(0);

    // 3. 对照：建通道期间刷新返回完全相同的远端 A（A -> A 无配置变更），应正常放行派发 1 次删除 IPC
    const okChannelEntered = createDeferred<void>();
    const okChannelRelease = createDeferred<void>();
    const okEnv = setupRealRemotesPipeline({
      passRevisionGetter: true,
      createSyncChannel: async (deps, ctx) => {
        okChannelEntered.resolve();
        await okChannelRelease.promise;
        return await createSyncOperationChannel(deps, ctx);
      },
    });
    let okDeleteIpcCalls = 0;
    setIpcTransportAdapter({
      invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd === IPC_COMMANDS.REPO_LIST_REMOTES) {
          return asIpcResult<T>({
            repoId: 'repo-tag-1',
            stateVersion: 30,
            remotes: [makeRemote({ name: 'origin', configFingerprint: FP_ORIGIN })],
          });
        }
        if (cmd === IPC_COMMANDS.REPO_TAG_DELETE_REMOTE) {
          okDeleteIpcCalls += 1;
          const req = args?.request as TagDeleteRemoteRequest;
          return asIpcResult<T>({
            operationId: req.operationId,
            remoteName: req.remoteName,
            tagName: req.tagName,
            remoteRef: `refs/tags/${req.tagName}`,
            deleted: true,
            refResult: {
              tagName: req.tagName,
              remoteRef: `refs/tags/${req.tagName}`,
              status: 'Deleted',
              reason: null,
            },
            diagnosticOutput: '',
            snapshot: makeSnapshot({ stateVersion: 31 }),
            refs: makeRefs('repo-tag-1', 31),
            refreshFailed: false,
            refreshError: null,
          } satisfies TagDeleteRemoteResponse);
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });
    await okEnv.loader.loadRemotesForActiveRepo('repo-tag-1', okEnv.gen);
    const okPromise = okEnv.ops.deleteTagRemote({
      tag,
      prepared: makePrepared('prep-unchanged-ok'),
      currentRemote: remoteA,
      confirmDelete: true,
    });
    await okChannelEntered.promise;
    await okEnv.loader.loadRemotesForActiveRepo('repo-tag-1', okEnv.gen);
    okChannelRelease.resolve();
    const okRes = await okPromise;
    expect(okRes.outcome).toBe('deleted');
    expect(okDeleteIpcCalls).toBe(1);
  });
});
