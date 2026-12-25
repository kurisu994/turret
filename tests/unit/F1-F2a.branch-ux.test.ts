import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type * as SvelteStoreNamespace from 'svelte/store';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type CommandError,
  type IpcTransportAdapter,
  type RepoSnapshot,
} from '$lib/ipc';
import type {
  BranchCreateRequest,
  BranchOperationResponse,
  BranchRenameRequest,
  RefEntry,
  RefTreeSnapshot,
} from '$lib/ipc_m11';
import {
  REMOTE_BRANCH_CHECKOUT_DETACHED_LABEL,
  buildBranchContextMenuItems,
  isRemoteSymbolicHeadEntry,
  suggestLocalBranchNameFromRemote,
} from '../../src/components/sidebar/branches-model';
import {
  CUSTOM_START_POINT_SENTINEL,
  type BranchCreateTriggerPayload,
  type BranchDropdownItem,
} from '../../src/components/toolbar/Branch.types';
import {
  resolveInitialStartPointDraft,
  validateBranchStartPoint,
  validateUnbornCheckoutConflict,
} from '../../src/components/toolbar/Branch.validation';
import {
  resolveRefLeafNodeId,
  resolveRemoteBranchParts,
} from '../../src/components/sidebar/ref-tree-build';
import { resolveFullRefNameForEntry } from '../../src/app/ref-tree';
import { evaluateBranchActionCapability } from '../../src/components/toolbar/Branch.helpers';
import { buildStatusBannerModel } from '../../src/components/working-copy/statusBannerModel';
import { createActivityController } from '../../src/components/toolbar/Activity.controller';
import { parseBranchWritePartialOutcome } from '../../src/app/branch-input';
import {
  createBranchOperationSupport,
  type BranchOperationDeps,
} from '../../src/app/branch-operation-support';
import { createBranchWriteOperations } from '../../src/app/branch-write-operations';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import { computeSyncAndBranchCapabilities } from '../../src/app/shell-capabilities';
import { createRepoStore, repoStore } from '../../src/stores/repo.svelte';
import { BRANCH_ACTION_IDS } from '../../src/components/toolbar/Branch.types';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  makeSnapshot,
  mount,
  unmount,
} from '../ui/a-shared';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');
const svelteStoreClientUrl = pathToFileURL(
  fs.realpathSync(
    path.resolve(REPO_ROOT, 'node_modules/svelte/src/store/index-client.js'),
  ),
).href;
const { fromStore, writable }: typeof SvelteStoreNamespace = await import(
  svelteStoreClientUrl
);

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, '0');
}

function makeRemoteEntry(overrides: Partial<RefEntry> = {}): RefEntry {
  return {
    fullName: 'refs/remotes/origin/feature/login',
    shortName: 'origin/feature/login',
    kind: 'RemoteBranch',
    targetOid: makeOid(11),
    isHead: false,
    upstreamFullName: null,
    aheadBehind: null,
    remoteName: 'origin',
    ...overrides,
  };
}

function makeSampleRefs(repoId = 'repo-f1-unit'): RefTreeSnapshot {
  return {
    repoId,
    stateVersion: 5,
    headRef: 'refs/heads/main',
    headOid: makeOid(1),
    dirty: false,
    lastFetchTimestampMs: 1_730_000_000_000,
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: makeOid(1),
        isHead: true,
        upstreamFullName: 'refs/remotes/origin/main',
        aheadBehind: { ahead: 0, behind: 0, diverged: false },
        remoteName: null,
      },
      {
        fullName: 'refs/heads/existing-branch',
        shortName: 'existing-branch',
        kind: 'LocalBranch',
        targetOid: makeOid(2),
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
    ],
    remoteBranches: [
      makeRemoteEntry(),
      makeRemoteEntry({
        fullName: 'refs/remotes/origin/existing-branch',
        shortName: 'origin/existing-branch',
        targetOid: makeOid(12),
      }),
      makeRemoteEntry({
        fullName: 'refs/remotes/origin/HEAD',
        shortName: 'origin/HEAD',
        targetOid: makeOid(1),
      }),
    ],
    tags: [
      {
        fullName: 'refs/tags/v1.0.0',
        shortName: 'v1.0.0',
        kind: 'Tag',
        targetOid: makeOid(20),
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
    ],
  };
}

describe('F1 远端分支菜单项、origin/HEAD 过滤与默认本地名推导', () => {
  it('准确识别 origin/HEAD 与含斜杠远端 HEAD，且不误伤合法远端分支名', () => {
    expect(
      isRemoteSymbolicHeadEntry(
        makeRemoteEntry({
          fullName: 'refs/remotes/origin/HEAD',
          shortName: 'origin/HEAD',
          remoteName: 'origin',
        }),
      ),
    ).toBe(true);

    expect(
      isRemoteSymbolicHeadEntry(
        makeRemoteEntry({
          fullName: 'refs/remotes/team/upstream/HEAD',
          shortName: 'team/upstream/HEAD',
          remoteName: 'team/upstream',
        }),
      ),
    ).toBe(true);

    expect(
      isRemoteSymbolicHeadEntry(
        makeRemoteEntry({
          fullName: 'refs/remotes/origin/feature/HEAD-fix',
          shortName: 'origin/feature/HEAD-fix',
          remoteName: 'origin',
        }),
      ),
    ).toBe(false);

    const localBranch: RefEntry = {
      fullName: 'refs/heads/main',
      shortName: 'main',
      kind: 'LocalBranch',
      targetOid: makeOid(1),
      isHead: true,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
    };
    const tagEntry: RefEntry = {
      fullName: 'refs/tags/v1.0.0',
      shortName: 'v1.0.0',
      kind: 'Tag',
      targetOid: makeOid(2),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
    };

    expect(isRemoteSymbolicHeadEntry(localBranch)).toBe(false);
    expect(isRemoteSymbolicHeadEntry(tagEntry)).toBe(false);

    // 建议本地分支名：去掉远端前缀（含多级斜杠与含斜杠远端名）
    expect(suggestLocalBranchNameFromRemote(makeRemoteEntry())).toEqual({
      localBranchName: 'feature/login',
      upstreamDisplayName: 'origin/feature/login',
    });
    expect(
      suggestLocalBranchNameFromRemote(
        makeRemoteEntry({
          fullName: 'refs/remotes/team/upstream/release/v2',
          shortName: 'team/upstream/release/v2',
          remoteName: 'team/upstream',
        }),
      ),
    ).toEqual({
      localBranchName: 'release/v2',
      upstreamDisplayName: 'team/upstream/release/v2',
    });

    // origin/HEAD、本地分支、标签绝不生成跟踪分支建议
    expect(
      suggestLocalBranchNameFromRemote(
        makeRemoteEntry({
          fullName: 'refs/remotes/origin/HEAD',
          shortName: 'origin/HEAD',
        }),
      ),
    ).toBeNull();
    expect(suggestLocalBranchNameFromRemote(localBranch)).toBeNull();
    expect(suggestLocalBranchNameFromRemote(tagEntry)).toBeNull();
  });

  it('仅对普通远端分支展示「创建本地跟踪分支…」，且将远端检出标注为「检出（分离头）」', () => {
    const refs = makeSampleRefs();
    const remoteItems = buildBranchContextMenuItems(refs.remoteBranches[0]);
    expect(remoteItems.map((i) => i.id)).toContain('create_tracking_branch');
    expect(remoteItems[0]?.id).toBe('checkout');
    expect(remoteItems[0]?.label).toBe(REMOTE_BRANCH_CHECKOUT_DETACHED_LABEL);
    expect(remoteItems[1]?.id).toBe('create_tracking_branch');
    expect(remoteItems[1]?.label).toBe('创建本地跟踪分支…');
    expect(remoteItems[1]?.disabled).toBe(false);

    // origin/HEAD、本地分支、标签绝不展示 create_tracking_branch
    for (const nonTrackable of [
      refs.remoteBranches[2],
      refs.localBranches[0],
      refs.localBranches[1],
      refs.tags[0],
    ]) {
      const items = buildBranchContextMenuItems(nonTrackable);
      expect(items.some((i) => i.id === 'create_tracking_branch')).toBe(false);
    }
  });

  it('Branches.svelte 远端右键点击「创建本地跟踪分支…」触发 onCreateTrackingBranch 且不触发 checkout', async () => {
    const refs = makeSampleRefs();
    const onCreateTrackingBranch = vi.fn<(entry: RefEntry) => void>();
    const onCheckoutRef = vi.fn();

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientBranches = await compileClientSvelteComponent<{
        snapshot?: RefTreeSnapshot | null;
        mode?: 'local' | 'remote' | 'tags' | 'all';
        treeTestIdPrefix?: string;
        onCreateTrackingBranch?: (entry: RefEntry) => void;
        onCheckoutRef?: (event: unknown) => void;
      }>('src/components/sidebar/Branches.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientBranches, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: refs,
          mode: 'remote',
          treeTestIdPrefix: 'remotes-tree',
          onCreateTrackingBranch,
          onCheckoutRef,
        },
      });
      flushSync();

      const loginLeaf = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/feature/login',
      )!;
      expect(loginLeaf).not.toBeNull();
      host.dispatchEvent(loginLeaf, 'contextmenu', { clientX: 80, clientY: 120 });
      flushSync();

      const trackBtn = host.findByTestId(
        root,
        'branch-context-action-create_tracking_branch',
      )!;
      expect(trackBtn).not.toBeNull();
      expect(host.getTextContent(trackBtn)).toContain('创建本地跟踪分支');
      expect(
        host.getTextContent(host.findByTestId(root, 'branch-context-action-checkout')!),
      ).toContain('检出（分离头）');

      host.dispatchEvent(trackBtn, 'click');
      flushSync();

      expect(onCreateTrackingBranch).toHaveBeenCalledTimes(1);
      expect(onCreateTrackingBranch.mock.calls[0]?.[0].fullName).toBe(
        'refs/remotes/origin/feature/login',
      );
      expect(onCheckoutRef).not.toHaveBeenCalled();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

describe('F1 Branch.svelte / BranchCreateDialog 远端跟踪分支交互与错误保留', () => {
  it('预填建议本地分支名与上游提示、允许改名、携带 trackUpstream:true 提交，且错误时不吞错', async () => {
    const snap = makeSnapshot({
      repoId: 'repo-f1-dialog',
      stateVersion: 5,
      indexVersion: 3,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: makeOid(1),
    });
    const refs = makeSampleRefs('repo-f1-dialog');

    const createDialogOpenSignal = fromStore(writable<boolean>(false));
    const defaultStartPointSignal = fromStore(writable<string | null>(null));
    const defaultBranchNameSignal = fromStore(writable<string | null>(null));
    const defaultTrackUpstreamSignal = fromStore(writable<boolean>(false));
    const defaultUpstreamLabelSignal = fromStore(writable<string | null>(null));
    let rejectNextError: CommandError | null = null;
    const submittedPayloads: BranchCreateTriggerPayload[] = [];

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientBranch = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
        createDialogOpen?: boolean;
        defaultStartPoint?: string | null;
        defaultBranchName?: string | null;
        defaultTrackUpstream?: boolean;
        defaultUpstreamLabel?: string | null;
        onCreateBranch?: (payload: BranchCreateTriggerPayload) => Promise<void>;
        onCreateDialogOpenChange?: (open: boolean) => void;
      }>('src/components/toolbar/Branch.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientBranch, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: snap,
          refs,
          get createDialogOpen() {
            return createDialogOpenSignal.current;
          },
          get defaultStartPoint() {
            return defaultStartPointSignal.current;
          },
          get defaultBranchName() {
            return defaultBranchNameSignal.current;
          },
          get defaultTrackUpstream() {
            return defaultTrackUpstreamSignal.current;
          },
          get defaultUpstreamLabel() {
            return defaultUpstreamLabelSignal.current;
          },
          onCreateBranch: async (payload) => {
            submittedPayloads.push(payload);
            if (rejectNextError !== null) {
              const err = rejectNextError;
              rejectNextError = null;
              throw err;
            }
          },
          onCreateDialogOpenChange: (open) => {
            createDialogOpenSignal.current = open;
            if (!open) {
              defaultStartPointSignal.current = null;
              defaultBranchNameSignal.current = null;
              defaultTrackUpstreamSignal.current = false;
              defaultUpstreamLabelSignal.current = null;
            }
          },
        },
      });
      flushSync();

      // 1) 以远端跟踪分支模式打开（建议名 feature/login + 明确提示上游 origin/feature/login）
      defaultStartPointSignal.current = 'refs/remotes/origin/feature/login';
      defaultBranchNameSignal.current = 'feature/login';
      defaultTrackUpstreamSignal.current = true;
      defaultUpstreamLabelSignal.current = 'origin/feature/login';
      createDialogOpenSignal.current = true;
      flushSync();

      const dialog = host.findByTestId(root, 'new-branch-dialog')!;
      expect(dialog).not.toBeNull();
      expect(host.getTextContent(dialog)).toContain('创建本地跟踪分支');

      const hint = host.findByTestId(root, 'new-branch-track-upstream-hint')!;
      expect(hint).not.toBeNull();
      expect(host.getTextContent(hint)).toContain('将跟踪上游远端分支：origin/feature/login');

      const nameInput = host.findByTestId(root, 'new-branch-name-input')!;
      expect(nameInput.value).toBe('feature/login');
      // 跟踪模式下起点锁定到该远端分支，不可被误改为非远端引用
      expect(
        host.findByTestId(root, 'new-branch-start-point-select')!.disabled,
      ).toBe(true);
      expect(
        host.findByTestId(root, 'new-branch-start-point-custom-input')!.value,
      ).toBe('refs/remotes/origin/feature/login');

      // 允许用户修改本地分支名，同时验证后端结构化错误保留在对话框内
      nameInput.value = 'local/login-track';
      host.dispatchEvent(nameInput, 'input');
      flushSync();

      rejectNextError = {
        code: 'GitCliFailed',
        message: '模拟后端创建跟踪分支失败',
        retryable: false,
        details: null,
      };
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushMicrotasks(6);
      flushSync();

      expect(submittedPayloads).toHaveLength(1);
      expect(submittedPayloads[0]).toEqual({
        repoId: 'repo-f1-dialog',
        name: 'local/login-track',
        startPoint: 'refs/remotes/origin/feature/login',
        checkoutAfterCreate: true,
        trackUpstream: true,
        expectedStateVersion: 5,
      });
      const errBanner = host.findByTestId(root, 'new-branch-submit-error')!;
      expect(errBanner).not.toBeNull();
      expect(host.getTextContent(errBanner)).toContain('模拟后端创建跟踪分支失败');
      expect(host.findByTestId(root, 'new-branch-dialog')).not.toBeNull();

      // 取消勾选 checkoutAfterCreate 再次提交成功并关闭
      const checkoutBox = host.findByTestId(root, 'new-branch-checkout-checkbox')!;
      checkoutBox.checked = false;
      host.dispatchEvent(checkoutBox, 'change');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushMicrotasks(6);
      flushSync();

      expect(submittedPayloads).toHaveLength(2);
      expect(submittedPayloads[1]).toEqual({
        repoId: 'repo-f1-dialog',
        name: 'local/login-track',
        startPoint: 'refs/remotes/origin/feature/login',
        checkoutAfterCreate: false,
        trackUpstream: true,
        expectedStateVersion: 5,
      });
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

describe('F2a StatusBanner 分离头建分支按钮交互与防御性校验', () => {
  it('Detached HEAD 下按钮可见可用且点击回传完整 headOid；无有效 headOid 时禁用且不触发回调', async () => {
    const detachedOid = makeOid(99);
    const onCreateBranchAtHead = vi.fn<(headOid: string) => void>();

    const snapSignal = fromStore(
      writable<RepoSnapshot>(
        makeSnapshot({
          repoId: 'repo-f2a-banner',
          headKind: 'Detached',
          headBranch: null,
          headOid: detachedOid,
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
        }),
      ),
    );

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientStatusBanner = await compileClientSvelteComponent<{
        snapshot: RepoSnapshot | null;
        onCreateBranchAtHead?: (headOid: string) => void;
      }>('src/components/working-copy/StatusBanner.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientStatusBanner, {
        target: root,
        renderer: host.renderer,
        props: {
          get snapshot() {
            return snapSignal.current;
          },
          onCreateBranchAtHead,
        },
      });
      flushSync();

      const btn = host.findByTestId(root, 'status-banner-create-branch')!;
      expect(btn).not.toBeNull();
      expect(btn.disabled).toBe(false);

      host.dispatchEvent(btn, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(onCreateBranchAtHead).toHaveBeenCalledTimes(1);
      expect(onCreateBranchAtHead).toHaveBeenCalledWith(detachedOid);

      // 切换为无有效 headOid 时按钮立即禁用且点击不触发回调
      snapSignal.current = makeSnapshot({
        repoId: 'repo-f2a-banner',
        stateVersion: 2,
        headKind: 'Detached',
        headBranch: null,
        headOid: null,
        allowedActions: {
          hasStagedChanges: false,
          canCommit: false,
          canStage: false,
          canUnstage: false,
          canContinueOperation: false,
          canSkipOperation: false,
          canAbortOperation: false,
          canCreateBranchAtHead: false,
        },
      });
      flushSync();

      const disabledBtn = host.findByTestId(root, 'status-banner-create-branch')!;
      expect(disabledBtn.disabled).toBe(true);
      host.dispatchEvent(disabledBtn, 'click');
      await flushMicrotasks(4);
      flushSync();
      expect(onCreateBranchAtHead).toHaveBeenCalledTimes(1);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('P2-05：畸形 headOid（如 "main"）时禁用横幅按钮且点击不触发回调；合法 40 位 SHA-1 与 64 位 SHA-256 正常启用', async () => {
    const sha256Oid = 'a'.repeat(64);
    const onCreateBranchAtHead = vi.fn<(headOid: string) => void>();

    const malformedSnap = makeSnapshot({
      repoId: 'repo-p2-05-malformed',
      headKind: 'Detached',
      headBranch: null,
      headOid: 'main',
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
    });
    const malformedModel = buildStatusBannerModel(malformedSnap, null, false, {
      canCreateBranchAtHead: true,
    });
    expect(malformedModel.detached?.canCreateBranch).toBe(false);
    expect(malformedModel.detached?.fullOid).toBeNull();
    expect(malformedModel.detached?.createBranchDisabledReason).toContain('OID 格式无效');

    const sha256Snap = makeSnapshot({
      repoId: 'repo-p2-05-sha256',
      headKind: 'Detached',
      headBranch: null,
      headOid: sha256Oid,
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
    });
    const sha256Model = buildStatusBannerModel(sha256Snap, null, false, {
      canCreateBranchAtHead: true,
    });
    expect(sha256Model.detached?.canCreateBranch).toBe(true);
    expect(sha256Model.detached?.fullOid).toBe(sha256Oid);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientStatusBanner = await compileClientSvelteComponent<{
        snapshot: RepoSnapshot | null;
        onCreateBranchAtHead?: (headOid: string) => void;
      }>('src/components/working-copy/StatusBanner.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientStatusBanner, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: malformedSnap,
          onCreateBranchAtHead,
        },
      });
      flushSync();

      const btn = host.findByTestId(root, 'status-banner-create-branch')!;
      expect(btn.disabled).toBe(true);
      host.dispatchEvent(btn, 'click');
      await flushMicrotasks(4);
      flushSync();
      expect(onCreateBranchAtHead).not.toHaveBeenCalled();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

describe('第二轮定向收口单元测试（P1-01 / P1-03 / P2-03 / P2-04 / P2-06）', () => {
  it('P1-01：F2a commit_oid 起点跳过本地分支短名重映射，SHA-1（40 位）与 SHA-256（64 位）同名本地分支均不劫持提交', () => {
    const sha1Oid = '00000000000000000000000000000000000007ea';
    const sha256Oid = '0123456789abcdef'.repeat(4);
    const localBranches: BranchDropdownItem[] = [
      {
        shortName: sha1Oid,
        fullName: `refs/heads/${sha1Oid}`,
        targetOid: makeOid(999),
        isHead: false,
        upstreamFullName: null,
        ahead: 0,
        behind: 0,
        diverged: false,
        hasAheadBehind: false,
        dirty: false,
      },
      {
        shortName: sha256Oid,
        fullName: `refs/heads/${sha256Oid}`,
        targetOid: makeOid(998),
        isHead: false,
        upstreamFullName: null,
        ahead: 0,
        behind: 0,
        diverged: false,
        hasAheadBehind: false,
        dirty: false,
      },
    ];

    expect(
      resolveInitialStartPointDraft(sha1Oid, localBranches, 'commit_oid'),
    ).toEqual({
      startPointSelect: CUSTOM_START_POINT_SENTINEL,
      customStartPoint: sha1Oid,
    });
    expect(
      resolveInitialStartPointDraft(sha256Oid, localBranches, 'commit_oid'),
    ).toEqual({
      startPointSelect: CUSTOM_START_POINT_SENTINEL,
      customStartPoint: sha256Oid,
    });
    // 普通 auto 模式下传入本地短名仍兼容映射为完整本地引用
    expect(resolveInitialStartPointDraft(sha1Oid, localBranches, 'auto')).toEqual({
      startPointSelect: `refs/heads/${sha1Oid}`,
      customStartPoint: '',
    });
  });

  it('P2-03：远端嵌套分支 origin/feature/HEAD 允许建跟踪分支并建议 feature/HEAD，而顶层 HEAD 仍被过滤', () => {
    const nestedHeadEntry = makeRemoteEntry({
      fullName: 'refs/remotes/origin/feature/HEAD',
      shortName: 'origin/feature/HEAD',
      remoteName: 'origin',
    });
    expect(isRemoteSymbolicHeadEntry(nestedHeadEntry)).toBe(false);
    expect(suggestLocalBranchNameFromRemote(nestedHeadEntry)).toEqual({
      localBranchName: 'feature/HEAD',
      upstreamDisplayName: 'origin/feature/HEAD',
    });
    const menuItems = buildBranchContextMenuItems(nestedHeadEntry);
    expect(menuItems.some((i) => i.id === 'create_tracking_branch' && !i.disabled)).toBe(
      true,
    );
  });

  it('P2-04：Unborn 仓库区分基于 HEAD 建分支（禁用）与基于显式远端起点建分支（启用）', () => {
    const unbornSnap = makeSnapshot({
      repoId: 'repo-unborn-cap',
      headKind: 'Unborn',
      headBranch: 'main',
      headOid: null,
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: false,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: false,
      },
    });
    const caps = computeSyncAndBranchCapabilities({
      snapshot: unbornSnap,
      upstreamStatus: 'none',
      isAnyOperationBusy: false,
      activeRepoNeedsRecovery: false,
    });
    expect(caps.canNewBranchNow).toBe(false);
    expect(caps.canCreateBranchFromExplicitRefNow).toBe(true);

    const baseCtx = {
      focusScope: 'working_copy' as const,
      isTextInputFocused: false,
      hasRepo: true,
      hasSelection: false,
      hasStagedChanges: false,
      hasUnstagedChanges: false,
      hasActiveOperation: false,
      hasUpstream: false,
      isBusy: false,
    };
    expect(
      evaluateBranchActionCapability(BRANCH_ACTION_IDS.NEW, baseCtx, {
        snapshot: unbornSnap,
      }).enabled,
    ).toBe(false);
    expect(
      evaluateBranchActionCapability(BRANCH_ACTION_IDS.NEW, baseCtx, {
        snapshot: unbornSnap,
        allowExplicitStartPoint: true,
      }).enabled,
    ).toBe(true);
  });

  it('P2-06 & P1-03：按仓库与操作来源精准清理错误横幅，并正确解析上游配置失败部分写入语义', () => {
    const store = createRepoStore();
    store.selectRepo('repo-a');
    const branchErr: CommandError = {
      code: 'GitCliFailed',
      message: '首次建分支失败',
      retryable: false,
      details: null,
    };
    store.setError(branchErr, { repoId: 'repo-a', source: 'branch_create' });
    // 不匹配来源或跨仓不清除
    expect(store.clearErrorForSource('repo-b', 'branch_create')).toBe(false);
    expect(store.clearErrorForSource('repo-a', 'sync_fetch')).toBe(false);
    expect(store.lastError).toEqual(branchErr);
    // 同仓同源精准清除
    expect(store.clearErrorForSource('repo-a', 'branch_create')).toBe(true);
    expect(store.lastError).toBeNull();

    // 其他未知来源错误不会被 branch_create 成功误清
    const otherErr: CommandError = {
      code: 'AuthFailed',
      message: '拉取认证失败',
      retryable: true,
      details: null,
    };
    store.setError(otherErr, { repoId: 'repo-a', source: 'sync_pull' });
    expect(store.clearErrorForSource('repo-a', 'branch_create')).toBe(false);
    expect(store.lastError).toEqual(otherErr);

    // P1-03 部分写入语义解析
    expect(
      parseBranchWritePartialOutcome({
        code: 'ExternalLock',
        message: '本地分支已创建并检出，但配置上游失败',
        retryable: true,
        details: {
          writeSucceeded: true,
          partialWrite: true,
          upstreamConfigFailed: true,
          branchCreated: true,
        },
      }),
    ).toMatchObject({
      writeSucceeded: true,
      partialWrite: true,
      upstreamConfigFailed: true,
      branchCreated: true,
      needsRecovery: false,
      hookFailed: false,
    });
  });
});

describe('第三轮收口单元测试（R2-P1-07 / R2-P2-02 / R2-P2-03 / R2-P2-04）', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    repoStore.reset();
  });

  it('R2-P1-07：Unborn main 下取消检出且创建同名 main 时纯校验与对话框均阻断提交，改名或勾选检出后放行', async () => {
    const unbornSnap = makeSnapshot({
      repoId: 'repo-r2-p1-07-unit',
      stateVersion: 1,
      indexVersion: 0,
      headKind: 'Unborn',
      headBranch: 'main',
      headOid: null,
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: false,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: false,
      },
    });

    // 纯校验函数覆盖
    expect(
      validateUnbornCheckoutConflict({
        snapshot: unbornSnap,
        branchName: 'main',
        checkoutAfterCreate: false,
      }).valid,
    ).toBe(false);
    expect(
      validateUnbornCheckoutConflict({
        snapshot: unbornSnap,
        branchName: 'main',
        checkoutAfterCreate: true,
      }).valid,
    ).toBe(true);
    expect(
      validateUnbornCheckoutConflict({
        snapshot: unbornSnap,
        branchName: 'main-copy',
        checkoutAfterCreate: false,
      }).valid,
    ).toBe(true);

    // 真实 Branch.svelte + BranchCreateDialog.svelte 渲染交互
    const refs: RefTreeSnapshot = {
      repoId: 'repo-r2-p1-07-unit',
      stateVersion: 1,
      headRef: null,
      headOid: null,
      dirty: false,
      lastFetchTimestampMs: null,
      localBranches: [],
      remoteBranches: [
        makeRemoteEntry({
          fullName: 'refs/remotes/origin/main',
          shortName: 'origin/main',
          remoteName: 'origin',
        }),
      ],
      tags: [],
    };
    const submitted: BranchCreateTriggerPayload[] = [];
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientBranch = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
        createDialogOpen?: boolean;
        defaultStartPoint?: string | null;
        defaultBranchName?: string | null;
        defaultTrackUpstream?: boolean;
        defaultUpstreamLabel?: string | null;
        onCreateBranch?: (payload: BranchCreateTriggerPayload) => Promise<void>;
      }>('src/components/toolbar/Branch.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientBranch, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: unbornSnap,
          refs,
          createDialogOpen: true,
          defaultStartPoint: 'refs/remotes/origin/main',
          defaultBranchName: 'main',
          defaultTrackUpstream: true,
          defaultUpstreamLabel: 'origin/main',
          onCreateBranch: async (payload) => {
            submitted.push(payload);
          },
        },
      });
      flushSync();

      // 初始勾选 checkoutAfterCreate=true 时允许提交
      const submitBtn = host.findByTestId(root, 'new-branch-submit-btn')!;
      expect(submitBtn.disabled).toBe(false);
      expect(host.findByTestId(root, 'new-branch-unborn-checkout-error')).toBeNull();

      // 取消勾选 checkoutAfterCreate -> 显示冲突提示且禁用提交按钮，点击不提交
      const checkbox = host.findByTestId(root, 'new-branch-checkout-checkbox')!;
      checkbox.checked = false;
      host.dispatchEvent(checkbox, 'change');
      flushSync();

      const conflictAlert = host.findByTestId(root, 'new-branch-unborn-checkout-error')!;
      expect(conflictAlert).not.toBeNull();
      expect(host.getTextContent(conflictAlert)).toContain('未出生（Unborn）');
      expect(host.findByTestId(root, 'new-branch-submit-btn')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushMicrotasks(4);
      expect(submitted).toHaveLength(0);

      // 更换分支名为 main-copy -> 提示消失、提交恢复可用
      const nameInput = host.findByTestId(root, 'new-branch-name-input')!;
      nameInput.value = 'main-copy';
      host.dispatchEvent(nameInput, 'input');
      flushSync();

      expect(host.findByTestId(root, 'new-branch-unborn-checkout-error')).toBeNull();
      expect(host.findByTestId(root, 'new-branch-submit-btn')!.disabled).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('R2-P2-02：重叠远端下合法嵌套 HEAD（归属 origin）保留跟踪菜单，仅真正顶层远端 HEAD 被隐藏', () => {
    // 后端结合有效 fetch refspec 为 refs/remotes/origin/feature/HEAD 推导出 remoteName='origin'
    const validNestedHead = makeRemoteEntry({
      fullName: 'refs/remotes/origin/feature/HEAD',
      shortName: 'origin/feature/HEAD',
      remoteName: 'origin',
    });
    expect(isRemoteSymbolicHeadEntry(validNestedHead)).toBe(false);
    expect(suggestLocalBranchNameFromRemote(validNestedHead)).toEqual({
      localBranchName: 'feature/HEAD',
      upstreamDisplayName: 'origin/feature/HEAD',
    });
    expect(
      buildBranchContextMenuItems(validNestedHead).some(
        (item) => item.id === 'create_tracking_branch' && !item.disabled,
      ),
    ).toBe(true);

    // 真正归属于 origin/feature 顶层的 HEAD（remoteName='origin/feature'）仍被过滤
    const topLevelOverlapHead = makeRemoteEntry({
      fullName: 'refs/remotes/origin/feature/HEAD',
      shortName: 'origin/feature/HEAD',
      remoteName: 'origin/feature',
    });
    expect(isRemoteSymbolicHeadEntry(topLevelOverlapHead)).toBe(true);
    expect(suggestLocalBranchNameFromRemote(topLevelOverlapHead)).toBeNull();
    expect(
      buildBranchContextMenuItems(topLevelOverlapHead).some(
        (item) => item.id === 'create_tracking_branch',
      ),
    ).toBe(false);
  });

  it('R2-P2-03：真实调用链 executeRenameBranch 失败后成功执行 executeCreateBranch 不误清重命名错误', async () => {
    const repoId = 'repo-r2-p2-03-chain';
    const initialSnap = makeSnapshot({
      repoId,
      stateVersion: 10,
      indexVersion: 2,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: makeOid(100),
    });
    const gen = repoStore.selectRepo(repoId);
    expect(repoStore.applySnapshot(initialSnap, { generation: gen })).toBe(true);

    let renameShouldFail = true;
    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.REPO_BRANCH_RENAME) {
          const req = Reflect.get(args ?? {}, 'request') as BranchRenameRequest;
          if (renameShouldFail) {
            const err: CommandError = {
              code: 'GitCliFailed',
              message: '真实重命名失败：目标分支受保护',
              retryable: false,
              details: null,
            };
            throw err;
          }
          const nextSnap = makeSnapshot({
            ...initialSnap,
            stateVersion: (repoStore.snapshot?.stateVersion ?? 10) + 1,
          });
          const resp: BranchOperationResponse = {
            operationId: req.operationId,
            snapshot: nextSnap,
            refs: {
              ...makeSampleRefs(repoId),
              stateVersion: nextSnap.stateVersion,
            },
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_BRANCH_CREATE) {
          const req = Reflect.get(args ?? {}, 'request') as BranchCreateRequest;
          const nextSnap = makeSnapshot({
            ...initialSnap,
            stateVersion: (repoStore.snapshot?.stateVersion ?? 10) + 1,
            headBranch: req.name,
          });
          const resp: BranchOperationResponse = {
            operationId: req.operationId,
            snapshot: nextSnap,
            refs: {
              ...makeSampleRefs(repoId),
              stateVersion: nextSnap.stateVersion,
            },
          };
          return resp as T;
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    };
    setIpcTransportAdapter(transport);

    const activityController = createActivityController();
    const repoOperationState = createRepoOperationState();
    const notices: (string | null)[] = [];
    const deps: BranchOperationDeps = {
      activityController,
      sanitizeToolbarError: (e) => e,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      repoOperationState,
      setNotice: (n) => {
        notices.push(n);
      },
      getHistoryRefName: () => null,
      setHistoryRefName: () => {},
      clearSelectedCommitOid: () => {},
      applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => ({
        snapshotApplied: repoStore.applySnapshot(snapshot, {
          generation: capturedGen,
        }),
        refsApplied: true,
      }),
      loadRefsForActiveRepo: async () => null,
      rescanRepoSnapshot: async () => repoStore.snapshot!,
      switchToWorkingCopyView: () => {},
      closeAllBranchDialogs: () => {},
      clearBranchDefaultStartPoint: () => {},
    };

    const writeOps = createBranchWriteOperations(deps);

    // 1) 重命名失败 -> 写入 branch_rename 来源错误
    await expect(writeOps.executeRenameBranch('old-name', 'new-name')).rejects.toMatchObject({
      message: '真实重命名失败：目标分支受保护',
    });
    expect(repoStore.lastError?.message).toBe('真实重命名失败：目标分支受保护');

    // 2) 创建另一分支成功 -> 仅清除 branch_create，绝不误清 branch_rename 错误
    const created = await writeOps.executeCreateBranch({
      repoId,
      name: 'feat/unrelated-new',
      startPoint: null,
      checkoutAfterCreate: true,
    });
    expect(created).not.toBeNull();
    expect(repoStore.lastError?.message).toBe('真实重命名失败：目标分支受保护');

    // 3) 重命名自身重试成功 -> 精准清除 branch_rename 错误
    renameShouldFail = false;
    const renamed = await writeOps.executeRenameBranch('old-name', 'new-name-ok');
    expect(renamed).not.toBeNull();
    expect(repoStore.lastError).toBeNull();
  });

  it('R2-P2-04：部分写入后刷新失败时不提示已刷新，并登记恢复阻断', async () => {
    const repoId = 'repo-r2-p2-04-unit';
    const snap = makeSnapshot({ repoId, stateVersion: 3 });
    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(snap, { generation: gen });

    const activityController = createActivityController();
    const repoOperationState = createRepoOperationState();
    const notices: (string | null)[] = [];
    const task = activityController.startTask({
      operationId: 'op-r2-p2-04',
      repoId,
      title: 'Create Branch feat/partial',
      operationType: 'branch_create',
      cancellable: false,
      select: false,
    });

    const support = createBranchOperationSupport({
      activityController,
      sanitizeToolbarError: (e) => e,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      repoOperationState,
      setNotice: (n) => {
        notices.push(n);
      },
      getHistoryRefName: () => null,
      setHistoryRefName: () => {},
      clearSelectedCommitOid: () => {},
      applyTransactionalRepoAndRefs: () => ({
        snapshotApplied: true,
        refsApplied: true,
      }),
      loadRefsForActiveRepo: async () => null,
      rescanRepoSnapshot: async () => {
        throw new Error('simulated rescan snapshot failure');
      },
      switchToWorkingCopyView: () => {},
      closeAllBranchDialogs: () => {},
      clearBranchDefaultStartPoint: () => {},
    });

    const handled = await support.handleBranchWritePartialOutcomeError({
      targetRepoId: repoId,
      capturedGen: gen,
      taskId: task.taskId,
      actionLabel: '创建分支 feat/partial：',
      error: {
        code: 'ExternalLock',
        message: '本地分支已创建，但配置上游失败',
        retryable: true,
        details: {
          writeSucceeded: true,
          partialWrite: true,
          upstreamConfigFailed: true,
          branchCreated: true,
        },
      },
    });

    expect(handled).toBe(true);
    const lastNotice = notices.at(-1) ?? '';
    expect(lastNotice).not.toContain('已刷新最新仓库状态');
    expect(lastNotice).toContain('后续状态刷新失败');
    expect(lastNotice).toContain('手动刷新');
    expect(repoOperationState.isRepoNeedsRecovery(repoId)).toBe(true);
  });
});

describe('第四轮收口单元测试（R3-P1-06 / R3-P2-01 / R3-P2-02）', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    repoStore.reset();
  });

  it('R3-P1-06：保留引用尾部 Unicode 空白（\\u00A0/\\u3000/\\uFEFF）不裁剪，且校验拒绝禁止提交', async () => {
    const cleanRef = makeRemoteEntry({
      fullName: 'refs/remotes/origin/feature/login',
      shortName: 'origin/feature/login',
      remoteName: 'origin',
    });
    const nbspRef = makeRemoteEntry({
      fullName: 'refs/remotes/origin/feature/login\u00A0',
      shortName: 'origin/feature/login\u00A0',
      remoteName: 'origin',
    });
    const ideographicRef = makeRemoteEntry({
      fullName: 'refs/remotes/origin/feature/login\u3000',
      shortName: 'origin/feature/login\u3000',
      remoteName: 'origin',
    });
    const bomRef = makeRemoteEntry({
      fullName: 'refs/remotes/origin/feature/login\uFEFF',
      shortName: 'origin/feature/login\uFEFF',
      remoteName: 'origin',
    });

    // 1) 身份解析、叶子 ID 与远端路径拆解均保留原始尾空白，不与合法引用碰撞
    expect(resolveFullRefNameForEntry(nbspRef)).toBe(
      'refs/remotes/origin/feature/login\u00A0',
    );
    expect(resolveRefLeafNodeId(nbspRef)).toBe(
      'refs/remotes/origin/feature/login\u00A0',
    );
    expect(resolveRefLeafNodeId(nbspRef)).not.toBe(
      resolveRefLeafNodeId(cleanRef),
    );
    expect(resolveRemoteBranchParts(nbspRef)?.relativePath).toBe(
      'feature/login\u00A0',
    );
    expect(resolveFullRefNameForEntry(ideographicRef)).toBe(
      'refs/remotes/origin/feature/login\u3000',
    );
    expect(resolveFullRefNameForEntry(bomRef)).toBe(
      'refs/remotes/origin/feature/login\uFEFF',
    );

    // 2) 草稿初始化绝不裁剪尾空白，起点校验在原值上直接拒绝
    for (const badStart of [
      'refs/remotes/origin/feature/login\u00A0',
      'refs/remotes/origin/feature/login\u3000',
      'refs/remotes/origin/feature/login\uFEFF',
      '\uFEFFrefs/remotes/origin/feature/login',
      '\u00A0',
      '\uFEFF',
    ]) {
      const draft = resolveInitialStartPointDraft(badStart, [], 'remote_tracking');
      expect(draft.customStartPoint).toBe(badStart);
      const check = validateBranchStartPoint(badStart);
      expect(check.valid, `startPoint ${JSON.stringify(badStart)} must be rejected`).toBe(
        false,
      );
      expect(check.normalized).toBeNull();
    }

    // 3) 真实 Branch.svelte + BranchCreateDialog 交互：即使手动把本地名改为合法名，非法尾空白起点仍禁提交且绝不裁剪发往后端
    const snap = makeSnapshot({
      repoId: 'repo-r3-p1-06-unit',
      stateVersion: 4,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: makeOid(1),
    });
    const submitted: BranchCreateTriggerPayload[] = [];
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientBranch = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
        createDialogOpen?: boolean;
        defaultStartPoint?: string | null;
        defaultStartPointKind?: 'auto' | 'commit_oid' | 'remote_tracking';
        defaultBranchName?: string | null;
        defaultTrackUpstream?: boolean;
        defaultUpstreamLabel?: string | null;
        onCreateBranch?: (payload: BranchCreateTriggerPayload) => Promise<void>;
      }>('src/components/toolbar/Branch.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientBranch, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: snap,
          refs: makeSampleRefs('repo-r3-p1-06-unit'),
          createDialogOpen: true,
          defaultStartPoint: 'refs/remotes/origin/feature/login\u00A0',
          defaultStartPointKind: 'remote_tracking',
          defaultBranchName: 'feature/login-safe',
          defaultTrackUpstream: true,
          defaultUpstreamLabel: 'origin/feature/login\u00A0',
          onCreateBranch: async (payload) => {
            submitted.push(payload);
          },
        },
      });
      flushSync();

      const customInput = host.findByTestId(
        root,
        'new-branch-start-point-custom-input',
      )!;
      expect(customInput.value).toBe('refs/remotes/origin/feature/login\u00A0');
      expect(host.findByTestId(root, 'new-branch-start-point-error')).not.toBeNull();
      const submitBtn = host.findByTestId(root, 'new-branch-submit-btn')!;
      expect(submitBtn.disabled).toBe(true);

      host.dispatchEvent(submitBtn, 'click');
      await flushMicrotasks(4);
      expect(submitted).toHaveLength(0);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('R3-P2-01：自定义 refspec 下合法直接 HEAD 引用显示跟踪菜单并建议 release/HEAD，真实符号引用 origin/HEAD 仍被隐藏', () => {
    // 远端 origin/feature 经 +refs/heads/release/*:refs/remotes/origin/feature/* 映射的合法直接引用
    const customDirectHead = makeRemoteEntry({
      fullName: 'refs/remotes/origin/feature/HEAD',
      shortName: 'origin/feature/HEAD',
      remoteName: 'origin/feature',
      trackableBranchName: 'release/HEAD',
    });
    expect(isRemoteSymbolicHeadEntry(customDirectHead)).toBe(false);
    expect(suggestLocalBranchNameFromRemote(customDirectHead)).toEqual({
      localBranchName: 'release/HEAD',
      upstreamDisplayName: 'origin/feature/HEAD',
    });
    const customItems = buildBranchContextMenuItems(customDirectHead);
    expect(
      customItems.some(
        (item) => item.id === 'create_tracking_branch' && !item.disabled,
      ),
    ).toBe(true);

    // 标准真实符号引用 origin/HEAD（无合法 trackableBranchName）仍被隐藏
    const symbolicOriginHead = makeRemoteEntry({
      fullName: 'refs/remotes/origin/HEAD',
      shortName: 'origin/HEAD',
      remoteName: 'origin',
    });
    expect(isRemoteSymbolicHeadEntry(symbolicOriginHead)).toBe(true);
    expect(suggestLocalBranchNameFromRemote(symbolicOriginHead)).toBeNull();
    expect(
      buildBranchContextMenuItems(symbolicOriginHead).some(
        (item) => item.id === 'create_tracking_branch',
      ),
    ).toBe(false);
  });

  it('R3-P2-02：部分写入后快照（v3, HEAD A）与引用树（v4, HEAD B）不一致时不提示已刷新并建立恢复阻断', async () => {
    const repoId = 'repo-r3-p2-02-unit';
    const oidA = makeOid(10);
    const oidB = makeOid(20);
    const snapV3 = makeSnapshot({
      repoId,
      stateVersion: 3,
      headKind: 'Normal',
      headBranch: 'branch-a',
      headOid: oidA,
    });
    const refsV4: RefTreeSnapshot = {
      repoId,
      stateVersion: 4,
      headRef: 'refs/heads/branch-b',
      headOid: oidB,
      dirty: false,
      lastFetchTimestampMs: null,
      localBranches: [
        {
          fullName: 'refs/heads/branch-b',
          shortName: 'branch-b',
          kind: 'LocalBranch',
          targetOid: oidB,
          isHead: true,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
      ],
      remoteBranches: [],
      tags: [],
    };

    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(snapV3, { generation: gen });

    const activityController = createActivityController();
    const repoOperationState = createRepoOperationState();
    const notices: (string | null)[] = [];
    const task = activityController.startTask({
      operationId: 'op-r3-p2-02-unit',
      repoId,
      title: 'Create Branch feat/inconsistent',
      operationType: 'branch_create',
      cancellable: false,
      select: false,
    });

    const support = createBranchOperationSupport({
      activityController,
      sanitizeToolbarError: (e) => e,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      repoOperationState,
      setNotice: (n) => {
        notices.push(n);
      },
      getHistoryRefName: () => null,
      setHistoryRefName: () => {},
      clearSelectedCommitOid: () => {},
      applyTransactionalRepoAndRefs: () => ({
        snapshotApplied: true,
        refsApplied: true,
      }),
      loadRefsForActiveRepo: async () => refsV4,
      rescanRepoSnapshot: async () => snapV3,
      switchToWorkingCopyView: () => {},
      closeAllBranchDialogs: () => {},
      clearBranchDefaultStartPoint: () => {},
    });

    const handled = await support.handleBranchWritePartialOutcomeError({
      targetRepoId: repoId,
      capturedGen: gen,
      taskId: task.taskId,
      actionLabel: '创建分支 feat/inconsistent：',
      error: {
        code: 'ExternalLock',
        message: '本地分支已创建，但配置上游失败',
        retryable: true,
        details: {
          writeSucceeded: true,
          partialWrite: true,
          upstreamConfigFailed: true,
          branchCreated: true,
        },
      },
    });

    expect(handled).toBe(true);
    const lastNotice = notices.at(-1) ?? '';
    expect(lastNotice).not.toContain('已刷新最新仓库状态');
    expect(lastNotice).toContain('尚未同步');
    expect(lastNotice).toContain('手动刷新恢复');
    expect(repoOperationState.isRepoNeedsRecovery(repoId)).toBe(true);
  });
});
