// M1.2 Wave 4B（12D.3 Remotes + 12E.2 Tags + 12I 主壳集成与生命周期防串仓）UI 与端到端验收测试
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import type * as SvelteStoreNamespace from 'svelte/store';
import { afterEach, describe, expect, it } from 'vitest';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type AppBootstrapResponse,
  type BranchOperationResponse,
  type CheckoutRefRequest,
  type CommandError,
  type NativeWindowBridge,
  type PrepareTagDeleteRemoteResponse,
  type RemoteAddRequest,
  type RemoteEntry,
  type RemoteMutationResponse,
  type RepoSnapshot,
  type SyncOperationResponse,
  type TagCreateRequest,
  type TagCreateResponse,
  type TagDeleteRemoteRequest,
  type TagDeleteRemoteResponse,
  type TagEntry,
  type TagListRequest,
  type WindowKind,
} from '$lib/ipc';
import type {
  BookmarkStoreSnapshot,
  CommitHistoryPage,
  CommitHistoryRequest,
  CommitSummaryEntry,
  RefTreeSnapshot,
  WindowFocusRequest,
  WindowFocusResponse,
} from '$lib/ipc_m11';
import { draftStore } from '$stores/draft.svelte';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import { settingsStore } from '$stores/settings.svelte';
import { createAppAiConfigController } from '../../src/app/ai-config';
import {
  createRemoteOperations,
  type PruneRemoteInput,
} from '../../src/app/remote-operations';
import { createRemotesTagsLoader } from '../../src/app/remotes-tags-loader';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import { createShellDerivedState } from '../../src/app/shell-derived.svelte';
import { createShellViewState } from '../../src/app/shell-view-state.svelte';
import { createSyncOperationChannel } from '../../src/app/sync-stream-channel';
import {
  createTagOperations,
  type DeleteTagRemoteInput,
  type PrepareDeleteTagRemoteInput,
} from '../../src/app/tag-operations';
import { createActivityController } from '../../src/components/toolbar/Activity.controller';
import {
  REPO_ROOT,
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  mount,
  unmount,
  type TestElementNode,
} from './a-shared';

const svelteStoreClientUrl = pathToFileURL(
  fs.realpathSync(
    path.resolve(REPO_ROOT, 'node_modules/svelte/src/store/index-client.js'),
  ),
).href;
const { fromStore, writable }: typeof SvelteStoreNamespace = await import(
  svelteStoreClientUrl
);

interface AppMountProps extends Record<string, unknown> {
  windowLabel?: string;
  windowBridge?: NativeWindowBridge | null;
}

const FP_ORIGIN = 'a'.repeat(64);
const FP_ORIGIN_CHANGED = 'c'.repeat(64);
const FP_UPSTREAM = 'b'.repeat(64);
const FP_FORK = 'd'.repeat(64);
const ENTRY_FETCH_1 = '1'.repeat(64);
const ENTRY_FETCH_2 = '2'.repeat(64);
const ENTRY_PUSH_1 = '3'.repeat(64);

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

function readArgString(
  args: Record<string, unknown> | undefined,
  key: string,
): string | null {
  const val = args?.[key];
  return typeof val === 'string' ? val : null;
}

function readRequestArg<T>(args: Record<string, unknown> | undefined): T {
  return args?.request as T;
}

async function flushAsyncTicks(rounds = 14): Promise<void> {
  await flushMicrotasks(rounds);
  flushSync();
}

function sleepMs(ms: number): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, ms);
  });
}

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, 'a');
}

function makeMockBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-test',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-w4b-ui-app-data',
    defaultLayout: { ...DEFAULT_MAIN_LAYOUT },
    gitAvailable: true,
    gitVersion: 'git version 2.54.0',
    diffThresholds: {
      maxDiffLines: 10_000,
      maxDiffBytes: 2_000_000,
      maxDiffLineChars: 2_000,
      diffChunkMaxLines: 500,
      diffChunkMaxBytes: 262_144,
    },
  };
}

function makeEmptyBookmarks(): BookmarkStoreSnapshot {
  return {
    schemaVersion: 1,
    folders: [],
    bookmarks: [],
    recents: [],
  };
}

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: 'repo-w4b-a',
    worktreePath: '/tmp/repo-w4b-a',
    gitDirPath: '/tmp/repo-w4b-a/.git',
    stateVersion: 10,
    indexVersion: 3,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: makeOid(100),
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

function makeRefs(
  repoId: string,
  headOid: string,
  stateVersion: number,
  remoteName = 'origin',
): RefTreeSnapshot {
  return {
    repoId,
    stateVersion,
    headRef: 'refs/heads/main',
    headOid,
    dirty: false,
    lastFetchTimestampMs: 1_710_000_000_000,
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: headOid,
        isHead: true,
        upstreamFullName: `refs/remotes/${remoteName}/main`,
        aheadBehind: { ahead: 0, behind: 0, diverged: false },
        remoteName,
      },
    ],
    remoteBranches: [
      {
        fullName: `refs/remotes/${remoteName}/main`,
        shortName: `${remoteName}/main`,
        kind: 'RemoteBranch',
        targetOid: headOid,
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName,
        trackableBranchName: 'main',
      },
    ],
    tags: [],
  };
}

function makeRemote(overrides: Partial<RemoteEntry> = {}): RemoteEntry {
  return {
    name: 'origin',
    fetchUrls: ['https://example.com/org/repo.git'],
    pushUrls: ['https://example.com/org/repo.git'],
    pushUrlInherited: true,
    fetchUrlEntries: [
      {
        entryId: ENTRY_FETCH_1,
        displayUrl: 'https://example.com/org/repo.git',
        hasRedactedCredentials: false,
        sourceScope: 'local',
        editable: true,
      },
    ],
    pushUrlEntries: [],
    trackingBranches: ['origin/main', 'origin/release'],
    upstreamLocalBranches: ['main'],
    configFingerprint: FP_ORIGIN,
    ...overrides,
  };
}

function makeTag(overrides: Partial<TagEntry> = {}): TagEntry {
  const name = overrides.name ?? 'v1.0.0';
  return {
    name,
    fullName: overrides.fullName ?? `refs/tags/${name}`,
    kind: 'Annotated',
    objectOid: makeOid(501),
    targetOid: makeOid(100),
    targetType: 'commit',
    taggerName: 'Hyacine',
    taggerEmail: 'hyacine@example.com',
    taggerTimestampMs: 1_710_000_000_000,
    subject: '发布 v1.0.0',
    message: '发布 v1.0.0',
    signatureStatus: 'SignedValid',
    signatureDetail: 'Good signature',
    ...overrides,
  };
}

async function openRepoThroughToolbar(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  root: TestElementNode,
  repoPath: string,
): Promise<void> {
  await sleepMs(95);
  host.dispatchEvent(host.findByTestId(root, 'toolbar-btn-open-repo')!, 'click');
  await flushAsyncTicks(6);
  const input = host.findByTestId(root, 'toolbar-open-repo-input')!;
  input.value = repoPath;
  host.dispatchEvent(input, 'input');
  await sleepMs(95);
  host.dispatchEvent(host.findByTestId(root, 'toolbar-open-repo-prompt')!, 'submit');
  await flushAsyncTicks(16);
}

async function ensureSidebarSectionOpen(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  root: TestElementNode,
  sectionId: 'remotes' | 'tags',
  expectedPanelTestId: string,
): Promise<void> {
  if (host.findByTestId(root, expectedPanelTestId) !== null) {
    return;
  }
  const toggle = host.findByTestId(root, `sidebar-section-toggle-${sectionId}`);
  if (toggle !== null) {
    host.dispatchEvent(toggle, 'click');
    await flushAsyncTicks(8);
  }
}

afterEach(() => {
  if (typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window) {
    Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
  }
  if (typeof document !== 'undefined' && document.documentElement?.dataset) {
    delete document.documentElement.dataset.theme;
  }
  setIpcTransportAdapter(null);
  repoStore.reset();
  draftStore.reset();
  layoutStore.reset();
});

describe('12D.3 Remotes 与 RemoteDialog 组件 UI 交互', () => {
  it('Remotes 展示多值 Fetch URL、区分继承/独立 Push URL、追踪分支数，并支持上下文菜单与空状态', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    const ClientRemotes = await compileClientSvelteComponent(
      'src/components/sidebar/Remotes.svelte',
      host.renderer,
    );

    const actions: Array<{ kind: string; name?: string }> = [];
    const originRemote = makeRemote({
      name: 'origin',
      fetchUrls: [
        'https://mirror-1.example.com/repo.git',
        'https://mirror-2.example.com/repo.git',
      ],
      pushUrls: ['https://mirror-1.example.com/repo.git'],
      pushUrlInherited: true,
      fetchUrlEntries: [
        {
          entryId: ENTRY_FETCH_1,
          displayUrl: 'https://mirror-1.example.com/repo.git',
          sourceScope: 'local',
          editable: true,
        },
        {
          entryId: ENTRY_FETCH_2,
          displayUrl: 'https://mirror-2.example.com/repo.git',
          sourceScope: 'local',
          editable: true,
        },
      ],
    });
    const upstreamRemote = makeRemote({
      name: 'upstream',
      fetchUrls: ['https://upstream.example.com/repo.git'],
      pushUrls: ['git@push.example.com:repo.git'],
      pushUrlInherited: false,
      pushUrlEntries: [
        {
          entryId: ENTRY_PUSH_1,
          displayUrl: 'git@push.example.com:repo.git',
          sourceScope: 'local',
          editable: true,
        },
      ],
      configFingerprint: FP_UPSTREAM,
    });

    const mounted = mount(ClientRemotes, {
      target: root,
      renderer: host.renderer,
      props: {
        remoteEntries: [originRemote, upstreamRemote],
        onAddRemote: () => actions.push({ kind: 'add' }),
        onEditRemote: (r: RemoteEntry) => actions.push({ kind: 'edit', name: r.name }),
        onRenameRemote: (r: RemoteEntry) =>
          actions.push({ kind: 'rename', name: r.name }),
        onDeleteRemote: (r: RemoteEntry) =>
          actions.push({ kind: 'delete', name: r.name }),
        onPruneRemote: (r: RemoteEntry) =>
          actions.push({ kind: 'prune', name: r.name }),
      },
    });

    try {
      await flushAsyncTicks(6);

      // 多值 Fetch URL 与继承/独立 Push URL 徽标
      expect(host.findByTestId(root, 'remote-fetch-url-origin-0')).not.toBeNull();
      expect(host.findByTestId(root, 'remote-fetch-url-origin-1')).not.toBeNull();
      expect(
        host.findByTestId(root, 'remote-push-inherited-badge-origin'),
      ).not.toBeNull();
      expect(
        host.findByTestId(root, 'remote-push-explicit-badge-upstream'),
      ).not.toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'remote-tracking-count-origin')!),
      ).toContain('2 分支');

      // 点击添加远端
      host.dispatchEvent(host.findByTestId(root, 'remotes-add-btn')!, 'click');
      await flushAsyncTicks(4);
      expect(actions[0]).toEqual({ kind: 'add' });

      // 打开右键菜单并触发删除
      host.dispatchEvent(host.findByTestId(root, 'remote-menu-btn-upstream')!, 'click');
      await flushAsyncTicks(4);
      expect(host.findByTestId(root, 'remote-context-menu')).not.toBeNull();
      host.dispatchEvent(
        host.findByTestId(root, 'remote-context-action-delete')!,
        'click',
      );
      await flushAsyncTicks(4);
      expect(actions[1]).toEqual({ kind: 'delete', name: 'upstream' });
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });

  it('RemoteDialog 校验重名/恢复继承、展示 rollbackError 并保障删除取消零写操作', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    const ClientRemoteDialog = await compileClientSvelteComponent(
      'src/components/sidebar/RemoteDialog.svelte',
      host.renderer,
    );

    // 1. Edit 模式提交失败带 rollbackError -> 清晰回显回滚异常详情
    const explicitRemote = makeRemote({
      name: 'origin',
      pushUrls: ['git@push.example.com:repo.git'],
      pushUrlInherited: false,
      pushUrlEntries: [
        {
          entryId: ENTRY_PUSH_1,
          displayUrl: 'git@push.example.com:repo.git',
          sourceScope: 'local',
          editable: true,
        },
      ],
    });
    let setUrlPayload: unknown = null;
    const mountedEdit = mount(ClientRemoteDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        request: { mode: 'edit', remote: explicitRemote },
        existingRemotes: [explicitRemote],
        repoId: 'repo-ui-1',
        onSetRemoteUrl: async (payload: unknown) => {
          setUrlPayload = payload;
          const err: CommandError = {
            code: 'Internal',
            message: '写入 Push URL 失败',
            retryable: false,
            details: {
              rollbackAttempted: true,
              rollbackSucceeded: false,
              rollbackError: '无法回滚 remote.origin.url',
              partialWrite: true,
            },
          };
          throw err;
        },
        onClose: () => {},
      },
    });

    try {
      await flushAsyncTicks(6);
      // 勾选「清除显式 Push URL，恢复默认继承」
      host.dispatchEvent(
        host.findByTestId(root, 'remote-edit-reset-push-checkbox')!,
        'change',
        { currentTarget: { checked: true }, target: { checked: true } },
      );
      await flushAsyncTicks(4);

      const submitBtn = host.findByTestId(root, 'remote-dialog-submit-btn')!;
      expect(submitBtn.disabled).toBe(false);
      host.dispatchEvent(host.findByTestId(root, 'remote-dialog')!, 'submit');
      await flushAsyncTicks(8);

      expect(setUrlPayload).toMatchObject({
        name: 'origin',
        resetPushUrlToInherited: true,
      });
      const rollbackErrNode = host.findByTestId(
        root,
        'remote-dialog-rollback-error',
      );
      expect(rollbackErrNode).not.toBeNull();
      expect(host.getTextContent(rollbackErrNode!)).toContain(
        '无法回滚 remote.origin.url',
      );
    } finally {
      await unmount(mountedEdit);
    }

    // 2. Delete 模式取消保证零写操作
    let deleteCallCount = 0;
    let closedCount = 0;
    const mountedDelete = mount(ClientRemoteDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        request: { mode: 'delete', remote: explicitRemote },
        existingRemotes: [explicitRemote],
        repoId: 'repo-ui-1',
        onDeleteRemote: async () => {
          deleteCallCount += 1;
          throw new Error('should not delete on cancel');
        },
        onClose: () => {
          closedCount += 1;
        },
      },
    });

    try {
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'remote-delete-impact')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'remote-dialog-cancel-btn')!, 'click');
      await flushAsyncTicks(4);
      expect(deleteCallCount).toBe(0);
      expect(closedCount).toBe(1);
    } finally {
      await unmount(mountedDelete);
      restoreGlobals();
    }
  });
});

describe('12E.2 Tags 与 TagDialog（含非 UTF-8 防护与两阶段删远端标签）组件 UI 交互', () => {
  it('Tags 渲染轻量/附注/签名/非 UTF-8 只读标识，禁用只读标签写菜单与检出', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    const ClientTags = await compileClientSvelteComponent(
      'src/components/sidebar/Tags.svelte',
      host.renderer,
    );

    const checkedOutTags: string[] = [];
    const annotatedTag = makeTag({
      name: 'v1.2.0',
      kind: 'Annotated',
      signatureStatus: 'SignedValid',
      subject: '正式发布说明',
    });
    const nonUtf8Tag = makeTag({
      name: '[non-utf8:bad-\\xe9]',
      fullName: 'refs/tags/[non-utf8:bad-\\xe9]',
      kind: 'Lightweight',
      signatureStatus: 'Unsigned',
      taggerName: null,
      subject: null,
    });

    const mounted = mount(ClientTags, {
      target: root,
      renderer: host.renderer,
      props: {
        tagEntries: [annotatedTag, nonUtf8Tag],
        hasRemotes: true,
        onCreateTag: () => {},
        onPushTagsAll: () => {},
        onCheckoutTag: (tag: TagEntry) => {
          checkedOutTags.push(tag.name);
        },
      },
    });

    try {
      await flushAsyncTicks(6);

      // 合法附注标签显示类型、签名徽标与附注
      expect(
        host.getTextContent(host.findByTestId(root, 'tag-kind-badge-v1.2.0')!),
      ).toContain('附注');
      expect(
        host.getTextContent(host.findByTestId(root, 'tag-sig-badge-v1.2.0')!),
      ).toContain('签名有效');
      expect(
        host.getTextContent(host.findByTestId(root, 'tag-subject-v1.2.0')!),
      ).toContain('正式发布说明');

      // 非 UTF-8 标签显示「仅只读/不可写」并禁止全量推送按钮
      expect(
        host.findByTestId(root, 'tag-readonly-badge-[non-utf8:bad-\\xe9]'),
      ).not.toBeNull();
      expect(host.findByTestId(root, 'tags-push-all-btn')!.disabled).toBe(true);

      // 双击非 UTF-8 标签不触发检出，双击合法标签触发检出
      host.dispatchEvent(
        host.findByTestId(root, 'tags-tree-tag-[non-utf8:bad-\\xe9]')!,
        'dblclick',
      );
      host.dispatchEvent(
        host.findByTestId(root, 'tags-tree-tag-v1.2.0')!,
        'dblclick',
      );
      await flushAsyncTicks(4);
      expect(checkedOutTags).toEqual(['v1.2.0']);

      // 打开非 UTF-8 标签菜单，所有动作项均禁用
      host.dispatchEvent(
        host.findByTestId(root, 'tag-menu-btn-[non-utf8:bad-\\xe9]')!,
        'click',
      );
      await flushAsyncTicks(4);
      expect(
        host.findByTestId(root, 'tag-context-action-delete_local')!.disabled,
      ).toBe(true);
      expect(
        host.findByTestId(root, 'tag-context-action-push_single')!.disabled,
      ).toBe(true);
      expect(
        host.findByTestId(root, 'tag-context-action-delete_remote')!.disabled,
      ).toBe(true);
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });

  it('TagDialog 严格两阶段删远端标签：未查询禁确认 -> 查询展示远端 OID 预览 -> 二次确认后才执行删除', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    const ClientTagDialog = await compileClientSvelteComponent(
      'src/components/sidebar/TagDialog.svelte',
      host.renderer,
    );

    const tag = makeTag({ name: 'v2.0.0' });
    const remote = makeRemote({ name: 'origin' });
    const remoteOid = makeOid(888);
    let prepareCalls = 0;
    let deleteCalls = 0;
    let deletedPayload: unknown = null;

    const mounted = mount(ClientTagDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        request: { mode: 'delete_remote', tag },
        snapshot: makeSnapshot(),
        remotes: [remote],
        onPrepareDeleteTagRemote: async (): Promise<PrepareTagDeleteRemoteResponse> => {
          prepareCalls += 1;
          return {
            repoId: 'repo-w4b-a',
            operationId: 'prep-1',
            remoteName: 'origin',
            tagName: 'v2.0.0',
            remoteRef: 'refs/tags/v2.0.0',
            pushUrl: 'https://example.com/org/repo.git',
            displayPushUrl: 'https://example.com/org/repo.git',
            existsOnRemote: true,
            remoteObjectOid: remoteOid,
            peeledTargetOid: makeOid(100),
            targetType: 'commit',
            configFingerprint: FP_ORIGIN,
            stateVersion: 10,
          };
        },
        onDeleteTagRemote: async (input: unknown) => {
          deleteCalls += 1;
          deletedPayload = input;
          return {
            outcome: 'deleted',
            operationId: 'del-remote-1',
            remoteName: 'origin',
            tagName: 'v2.0.0',
            message: '已从远端 origin 删除标签 v2.0.0（本地标签未受影响）。',
            nextStep: null,
            refResult: {
              tagName: 'v2.0.0',
              remoteRef: 'refs/tags/v2.0.0',
              status: 'Deleted',
              reason: null,
            },
            refreshFailed: false,
            refreshError: null,
            needsRecovery: false,
          };
        },
        onClose: () => {},
      },
    });

    try {
      await flushAsyncTicks(6);

      // 一阶段探针前，最终「确认删除远端标签」按钮必须严格禁用
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(true);
      expect(host.findByTestId(root, 'tag-delete-remote-preview')).toBeNull();

      // 点击「查询远端标签」触发一阶段只读查询
      host.dispatchEvent(
        host.findByTestId(root, 'tag-delete-remote-prepare-btn')!,
        'click',
      );
      await flushAsyncTicks(10);

      expect(prepareCalls).toBe(1);
      expect(deleteCalls).toBe(0);
      expect(host.findByTestId(root, 'tag-delete-remote-stage2-confirm')).not.toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'tag-delete-remote-preview-oid')!),
      ).toContain(remoteOid.slice(0, 12));
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(false);

      // 二次确认提交 -> 调用阶段二远端删除，且提交瞬间一次性消费准备结果
      host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
      await flushAsyncTicks(10);

      expect(deleteCalls).toBe(1);
      expect(deletedPayload).toMatchObject({
        confirmDelete: true,
        prepared: { remoteObjectOid: remoteOid, remoteName: 'origin' },
      });
      expect(
        host.findByTestId(root, 'tag-delete-remote-result')?.getAttribute('data-outcome'),
      ).toBe('deleted');

      // W4B-R1-P1-03：执行后原预览已消费清空，确认按钮禁用且二次提交零调用
      expect(host.findByTestId(root, 'tag-delete-remote-preview')).toBeNull();
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
      await flushAsyncTicks(6);
      expect(deleteCalls).toBe(1);
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });
});

describe('Wave 4B 第 2 轮定向清零 UI 交互回归（W4B-R1-P1-01 / 02 / 03 / 06）', () => {
  it('W4B-R1-P1-01：推送标签确认期间远端消失绝不回退 origin、同数量标签 OID 重指禁用提交，须显式重确认', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    const ClientTagDialog = await compileClientSvelteComponent(
      'src/components/sidebar/TagDialog.svelte',
      host.renderer,
    );

    const originRemote = makeRemote({
      name: 'origin',
      fetchUrls: ['https://origin.example.com/org/repo.git'],
      pushUrls: ['https://origin.example.com/org/repo.git'],
      configFingerprint: FP_ORIGIN,
    });
    const forkRemote = makeRemote({
      name: 'fork',
      fetchUrls: ['https://fork.example.com/org/repo.git'],
      pushUrls: ['https://fork.example.com/org/repo.git'],
      configFingerprint: FP_FORK,
    });
    const tagObjOld = makeOid(901);
    const tagObjMoved = makeOid(902);
    const tagObjTwo = makeOid(903);
    const tagTarget = makeOid(904);

    const remotesStore = writable<readonly RemoteEntry[]>([originRemote, forkRemote]);
    const tagsStore = writable<readonly TagEntry[]>([
      makeTag({ name: 'v1.0.0', objectOid: tagObjOld, targetOid: tagTarget }),
      makeTag({ name: 'v1.1.0', objectOid: tagObjTwo, targetOid: tagTarget }),
    ]);
    const snapStore = writable<RepoSnapshot>(makeSnapshot({ stateVersion: 10 }));
    const remotesSignal = fromStore(remotesStore);
    const tagsSignal = fromStore(tagsStore);
    const snapSignal = fromStore(snapStore);

    const pushedPayloads: Array<{
      remoteName: string;
      expectedPushUrl: string;
      tags: readonly TagEntry[];
      expectedStateVersion?: number;
    }> = [];

    const mounted = mount(ClientTagDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        request: { mode: 'push', pushScope: 'all' },
        get snapshot() {
          return snapSignal.current;
        },
        get remotes() {
          return remotesSignal.current;
        },
        get existingTags() {
          return tagsSignal.current;
        },
        onPushTags: async (input: {
          remoteName: string;
          expectedPushUrl: string;
          tags: readonly TagEntry[];
          expectedStateVersion?: number;
        }) => {
          pushedPayloads.push(input);
          return {
            outcome: 'all_succeeded',
            operationId: 'push-ui-1',
            remoteName: input.remoteName,
            message: '推送成功',
            nextStep: null,
            refResults: [],
            summary: {
              total: input.tags.length,
              createdCount: input.tags.length,
              updatedCount: 0,
              deletedCount: 0,
              upToDateCount: 0,
              rejectedCount: 0,
              failedCount: 0,
              unknownCount: 0,
              succeededCount: input.tags.length,
              isPartialSuccess: false,
            },
            reconciledTargets: [],
            refreshFailed: false,
            refreshError: null,
            needsRecovery: false,
          };
        },
        onClose: () => {},
      },
    });

    try {
      await flushAsyncTicks(6);
      // 1. 选定 fork
      host.dispatchEvent(
        host.findByTestId(root, 'tag-push-remote-select')!,
        'change',
        { currentTarget: { value: 'fork' }, target: { value: 'fork' } },
      );
      await flushAsyncTicks(6);
      expect(
        host.getTextContent(host.findByTestId(root, 'tag-push-frozen-remote')!),
      ).toContain('fork');
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(false);

      // 2. 后台刷新删除 fork，仅剩 origin -> 绝不自动改选 origin，禁用提交且强行提交零调用
      remotesStore.set([originRemote]);
      await flushAsyncTicks(6);
      expect(
        host.findByTestId(root, 'tag-push-drift-warning')?.getAttribute('data-drift-kind'),
      ).toBe('remote_removed');
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
      await flushAsyncTicks(6);
      expect(pushedPayloads).toHaveLength(0);

      // 3. 显式改选 origin 后可提交；随后后台把 v1.0.0 重指到 tagObjMoved（标签总数仍为 2）
      host.dispatchEvent(
        host.findByTestId(root, 'tag-push-remote-select')!,
        'change',
        { currentTarget: { value: 'origin' }, target: { value: 'origin' } },
      );
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(false);

      tagsStore.set([
        makeTag({ name: 'v1.0.0', objectOid: tagObjMoved, targetOid: tagTarget }),
        makeTag({ name: 'v1.1.0', objectOid: tagObjTwo, targetOid: tagTarget }),
      ]);
      await flushAsyncTicks(6);
      expect(
        host.findByTestId(root, 'tag-push-drift-warning')?.getAttribute('data-drift-kind'),
      ).toBe('tags_changed');
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
      await flushAsyncTicks(6);
      expect(pushedPayloads).toHaveLength(0);

      // 4. 点击「重新确认最新推送目标」后允许提交，并携带新冻结 OID
      host.dispatchEvent(host.findByTestId(root, 'tag-push-reconfirm-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'tag-push-drift-warning')).toBeNull();
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(false);

      host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
      await flushAsyncTicks(8);
      expect(pushedPayloads).toHaveLength(1);
      expect(pushedPayloads[0].remoteName).toBe('origin');
      expect(pushedPayloads[0].expectedStateVersion).toBe(10);
      expect(pushedPayloads[0].tags.map((t) => [t.name, t.objectOid])).toEqual([
        ['v1.0.0', tagObjMoved],
        ['v1.1.0', tagObjTwo],
      ]);
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });

  it('W4B-R1-P1-01（同时漂移）：删除 fork 且同名标签改指 B 同时升版 v11 后，仅改选 origin 不得静默接受新标签，须显式重新确认', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    const ClientTagDialog = await compileClientSvelteComponent(
      'src/components/sidebar/TagDialog.svelte',
      host.renderer,
    );

    const originRemote = makeRemote({
      name: 'origin',
      fetchUrls: ['https://origin.example.com/org/repo.git'],
      pushUrls: ['https://origin.example.com/org/repo.git'],
      configFingerprint: FP_ORIGIN,
    });
    const forkRemote = makeRemote({
      name: 'fork',
      fetchUrls: ['https://fork.example.com/org/repo.git'],
      pushUrls: ['https://fork.example.com/org/repo.git'],
      configFingerprint: FP_FORK,
    });
    const tagObjA = makeOid(951);
    const tagObjB = makeOid(952);
    const tagObjTwo = makeOid(953);
    const tagTarget = makeOid(954);

    const remotesStore = writable<readonly RemoteEntry[]>([originRemote, forkRemote]);
    const tagsStore = writable<readonly TagEntry[]>([
      makeTag({ name: 'v1.0.0', objectOid: tagObjA, targetOid: tagTarget }),
      makeTag({ name: 'v1.1.0', objectOid: tagObjTwo, targetOid: tagTarget }),
    ]);
    const snapStore = writable<RepoSnapshot>(makeSnapshot({ stateVersion: 10 }));
    const remotesSignal = fromStore(remotesStore);
    const tagsSignal = fromStore(tagsStore);
    const snapSignal = fromStore(snapStore);

    const pushedPayloads: Array<{
      remoteName: string;
      expectedStateVersion?: number;
      tags: readonly TagEntry[];
    }> = [];

    const mounted = mount(ClientTagDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        request: { mode: 'push', pushScope: 'all' },
        get snapshot() {
          return snapSignal.current;
        },
        get remotes() {
          return remotesSignal.current;
        },
        get existingTags() {
          return tagsSignal.current;
        },
        onPushTags: async (input: {
          remoteName: string;
          expectedStateVersion?: number;
          tags: readonly TagEntry[];
        }) => {
          pushedPayloads.push(input);
          return {
            outcome: 'all_succeeded',
            operationId: 'push-ui-dual-drift',
            remoteName: input.remoteName,
            message: '推送成功',
            nextStep: null,
            refResults: [],
            summary: {
              total: input.tags.length,
              createdCount: input.tags.length,
              updatedCount: 0,
              deletedCount: 0,
              upToDateCount: 0,
              rejectedCount: 0,
              failedCount: 0,
              unknownCount: 0,
              succeededCount: input.tags.length,
              isPartialSuccess: false,
            },
            reconciledTargets: [],
            refreshFailed: false,
            refreshError: null,
            needsRecovery: false,
          };
        },
        onClose: () => {},
      },
    });

    try {
      await flushAsyncTicks(6);
      // 1. v10 选择 fork，冻结标签对象 A（共 2 项），此时可提交
      host.dispatchEvent(
        host.findByTestId(root, 'tag-push-remote-select')!,
        'change',
        { currentTarget: { value: 'fork' }, target: { value: 'fork' } },
      );
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(false);

      // 2. v11 同时删除 fork 并将 v1.0.0 改指 B（标签总数保持 2 项）
      snapStore.set(makeSnapshot({ stateVersion: 11 }));
      remotesStore.set([originRemote]);
      tagsStore.set([
        makeTag({ name: 'v1.0.0', objectOid: tagObjB, targetOid: tagTarget }),
        makeTag({ name: 'v1.1.0', objectOid: tagObjTwo, targetOid: tagTarget }),
      ]);
      await flushAsyncTicks(6);
      const warningBefore = host.findByTestId(root, 'tag-push-drift-warning');
      expect(warningBefore).not.toBeNull();
      expect(warningBefore?.getAttribute('data-drift-kind')).toBe('remote_removed');
      expect(host.getTextContent(warningBefore!)).toContain('标签');
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(true);

      // 3. 仅改选 origin -> 漂移警告绝不可消失，必须暴露 tags_changed 并继续禁用提交，强行提交零调用
      host.dispatchEvent(
        host.findByTestId(root, 'tag-push-remote-select')!,
        'change',
        { currentTarget: { value: 'origin' }, target: { value: 'origin' } },
      );
      await flushAsyncTicks(6);
      const warningAfterSelect = host.findByTestId(root, 'tag-push-drift-warning');
      expect(warningAfterSelect).not.toBeNull();
      expect(warningAfterSelect?.getAttribute('data-drift-kind')).toBe('tags_changed');
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
      await flushAsyncTicks(6);
      expect(pushedPayloads).toHaveLength(0);

      // 4. 只有显式点击「重新确认最新推送目标」后才更新冻结 OID 与版本 v11 并开放提交
      host.dispatchEvent(host.findByTestId(root, 'tag-push-reconfirm-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'tag-push-drift-warning')).toBeNull();
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(false);

      host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
      await flushAsyncTicks(8);
      expect(pushedPayloads).toHaveLength(1);
      expect(pushedPayloads[0].remoteName).toBe('origin');
      expect(pushedPayloads[0].expectedStateVersion).toBe(11);
      expect(pushedPayloads[0].tags.map((t) => [t.name, t.objectOid])).toEqual([
        ['v1.0.0', tagObjB],
        ['v1.1.0', tagObjTwo],
      ]);
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });

  it('W4B-R1-P1-02：侧栏创建标签锁定 targetRef + expectedTargetOid 防推进与删分支回退 HEAD；Tags 右键菜单 OID 变化自动关闭', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    const ClientTagDialog = await compileClientSvelteComponent(
      'src/components/sidebar/TagDialog.svelte',
      host.renderer,
    );

    const oidHead = makeOid(1001);
    const oidReleaseOld = makeOid(1002);
    const oidReleaseNew = makeOid(1003);

    const makeRefsWithRelease = (
      stateVersion: number,
      releaseOid: string | null,
    ): RefTreeSnapshot => ({
      ...makeRefs('repo-w4b-a', oidHead, stateVersion),
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: oidHead,
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: { ahead: 0, behind: 0, diverged: false },
          remoteName: 'origin',
        },
        ...(releaseOid !== null
          ? [
              {
                fullName: 'refs/heads/release',
                shortName: 'release',
                kind: 'LocalBranch' as const,
                targetOid: releaseOid,
                isHead: false,
                upstreamFullName: null,
                aheadBehind: null,
                remoteName: null,
              },
            ]
          : []),
      ],
    });

    const snapStore = writable<RepoSnapshot>(
      makeSnapshot({ stateVersion: 10, headOid: oidHead }),
    );
    const refsStore = writable<RefTreeSnapshot>(
      makeRefsWithRelease(10, oidReleaseOld),
    );
    const snapSignal = fromStore(snapStore);
    const refsSignal = fromStore(refsStore);
    const createdPayloads: Array<{
      name: string;
      targetRef: string;
      expectedTargetOid: string;
    }> = [];

    const mountedDialog = mount(ClientTagDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        request: { mode: 'create' },
        get snapshot() {
          return snapSignal.current;
        },
        get refs() {
          return refsSignal.current;
        },
        onCreateTag: async (input: {
          name: string;
          targetRef: string;
          expectedTargetOid: string;
        }) => {
          createdPayloads.push(input);
          return {
            response: {
              operationId: 'tag-create-ui-1',
              snapshot: makeSnapshot({ stateVersion: 11, headOid: oidHead }),
              createdTagName: input.name,
              createdTag: null,
              refreshFailed: false,
              refreshError: null,
            },
            snapshotApplied: true,
            refreshFailed: false,
            refreshError: null,
          };
        },
        onClose: () => {},
      },
    });

    try {
      await flushAsyncTicks(6);
      // 选定 release 分支（锁定 oidReleaseOld）并填写轻量标签名
      host.dispatchEvent(
        host.findByTestId(root, 'tag-create-target-select')!,
        'change',
        {
          currentTarget: { value: 'refs/heads/release' },
          target: { value: 'refs/heads/release' },
        },
      );
      host.dispatchEvent(host.findByTestId(root, 'tag-kind-lightweight-radio')!, 'change');
      host.dispatchEvent(host.findByTestId(root, 'tag-create-name-input')!, 'input', {
        currentTarget: { value: 'v-release-1' },
        target: { value: 'v-release-1' },
      });
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(false);

      // 1. 后台推进 release 分支到 oidReleaseNew -> 必须出现漂移警告且禁止提交
      snapStore.set(makeSnapshot({ stateVersion: 11, headOid: oidHead }));
      refsStore.set(makeRefsWithRelease(11, oidReleaseNew));
      await flushAsyncTicks(6);
      expect(
        host.findByTestId(root, 'tag-create-target-drift')?.getAttribute('data-drift-kind'),
      ).toBe('target_moved');
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
      await flushAsyncTicks(6);
      expect(createdPayloads).toHaveLength(0);

      // 2. 后台删除 release 分支 -> 绝不回退 HEAD，继续禁用提交
      snapStore.set(makeSnapshot({ stateVersion: 12, headOid: oidHead }));
      refsStore.set(makeRefsWithRelease(12, null));
      await flushAsyncTicks(6);
      expect(
        host.findByTestId(root, 'tag-create-target-drift')?.getAttribute('data-drift-kind'),
      ).toBe('target_removed');
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
      await flushAsyncTicks(6);
      expect(createdPayloads).toHaveLength(0);

      // 3. 恢复 release(oidReleaseNew)，重新显式选择后再提交，确认目标严格为 oidReleaseNew 而非 HEAD
      snapStore.set(makeSnapshot({ stateVersion: 13, headOid: oidHead }));
      refsStore.set(makeRefsWithRelease(13, oidReleaseNew));
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'tag-create-reconfirm-target-btn')!,
        'click',
      );
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(false);
      host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
      await flushAsyncTicks(8);
      expect(createdPayloads).toEqual([
        expect.objectContaining({
          name: 'v-release-1',
          targetRef: 'refs/heads/release',
          expectedTargetOid: oidReleaseNew,
        }),
      ]);
      expect(createdPayloads[0].expectedTargetOid).not.toBe(oidHead);
    } finally {
      await unmount(mountedDialog);
    }

    // 验证 Tags.svelte 已打开右键菜单在标签 objectOid / targetOid 改变时直接关闭
    const ClientTags = await compileClientSvelteComponent(
      'src/components/sidebar/Tags.svelte',
      host.renderer,
    );
    const objA = makeOid(1101);
    const tgtA = makeOid(1102);
    const objB = makeOid(1103);
    const tgtB = makeOid(1104);
    const tagEntriesStore = writable<readonly TagEntry[]>([
      makeTag({ name: 'v1.2.0', objectOid: objA, targetOid: tgtA }),
    ]);
    const tagEntriesSignal = fromStore(tagEntriesStore);
    const checkedOutTargets: string[] = [];

    const mountedTags = mount(ClientTags, {
      target: root,
      renderer: host.renderer,
      props: {
        get tagEntries() {
          return tagEntriesSignal.current;
        },
        onCheckoutTag: (tag: TagEntry) => {
          checkedOutTargets.push(tag.targetOid);
        },
      },
    });

    try {
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'tag-menu-btn-v1.2.0')!, 'click');
      await flushAsyncTicks(4);
      expect(host.findByTestId(root, 'tag-context-menu')).not.toBeNull();

      // 同名标签被后台重指到新目标 OID -> 菜单立即自动关闭，不静默替换 OID
      tagEntriesStore.set([
        makeTag({ name: 'v1.2.0', objectOid: objB, targetOid: tgtB }),
      ]);
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'tag-context-menu')).toBeNull();
      expect(checkedOutTargets).toEqual([]);
    } finally {
      await unmount(mountedTags);
      restoreGlobals();
    }
  });

  it('W4B-R1-P1-03：远端删除预览绑定准备阶段版本与远端指纹，漂移或被拒绝后立即失效并禁止二次消费', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    const ClientTagDialog = await compileClientSvelteComponent(
      'src/components/sidebar/TagDialog.svelte',
      host.renderer,
    );

    const tag = makeTag({
      name: 'v2.0.0',
      objectOid: makeOid(1201),
      targetOid: makeOid(1202),
    });
    const remoteOid = makeOid(1203);
    const snapStore = writable<RepoSnapshot>(makeSnapshot({ stateVersion: 10 }));
    const remotesStore = writable<readonly RemoteEntry[]>([
      makeRemote({ name: 'origin', configFingerprint: FP_ORIGIN }),
    ]);
    const snapSignal = fromStore(snapStore);
    const remotesSignal = fromStore(remotesStore);
    let prepareSeq = 0;
    let deleteCalls = 0;

    const mounted = mount(ClientTagDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        request: { mode: 'delete_remote', tag },
        get snapshot() {
          return snapSignal.current;
        },
        get remotes() {
          return remotesSignal.current;
        },
        onPrepareDeleteTagRemote: async (): Promise<PrepareTagDeleteRemoteResponse> => ({
          repoId: 'repo-w4b-a',
          operationId: `prep-${++prepareSeq}`,
          remoteName: 'origin',
          tagName: 'v2.0.0',
          remoteRef: 'refs/tags/v2.0.0',
          pushUrl: 'https://example.com/org/repo.git',
          displayPushUrl: 'https://example.com/org/repo.git',
          existsOnRemote: true,
          remoteObjectOid: remoteOid,
          peeledTargetOid: makeOid(1202),
          targetType: 'commit',
          configFingerprint: remotesSignal.current[0].configFingerprint,
          stateVersion: snapSignal.current.stateVersion,
        }),
        onDeleteTagRemote: async () => {
          deleteCalls += 1;
          return {
            outcome: 'rejected',
            operationId: `del-${deleteCalls}`,
            remoteName: 'origin',
            tagName: 'v2.0.0',
            message: '远端租约保护已拒绝删除',
            nextStep: '请重新查询远端',
            refResult: {
              tagName: 'v2.0.0',
              remoteRef: 'refs/tags/v2.0.0',
              status: 'Rejected',
              reason: 'stale info',
            },
            refreshFailed: false,
            refreshError: null,
            needsRecovery: false,
          };
        },
        onClose: () => {},
      },
    });

    try {
      await flushAsyncTicks(6);
      // 1. 查询成功（v10, FP_ORIGIN）
      host.dispatchEvent(
        host.findByTestId(root, 'tag-delete-remote-prepare-btn')!,
        'click',
      );
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(false);

      // 2. 仓库版本推进到 v11 -> 旧预览自动失效并禁提交
      snapStore.set(makeSnapshot({ stateVersion: 11 }));
      await flushAsyncTicks(6);
      expect(
        host.findByTestId(root, 'tag-delete-remote-prepare-invalidated'),
      ).not.toBeNull();
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(true);

      // 3. 重新查询（v11），随后远端配置指纹从 A 漂移到 B -> 失效禁提交；即使同版本下再改回 A 也必须永久作废不得复活
      host.dispatchEvent(
        host.findByTestId(root, 'tag-delete-remote-prepare-btn')!,
        'click',
      );
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(false);
      remotesStore.set([
        makeRemote({ name: 'origin', configFingerprint: FP_ORIGIN_CHANGED }),
      ]);
      await flushAsyncTicks(6);
      expect(
        host.findByTestId(root, 'tag-delete-remote-prepare-invalidated'),
      ).not.toBeNull();
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(true);

      // 同版本 v11 将指纹由 B 改回 A（不重新查询）-> 原预览保持永久作废，强行提交零调用
      remotesStore.set([
        makeRemote({ name: 'origin', configFingerprint: FP_ORIGIN }),
      ]);
      await flushAsyncTicks(6);
      expect(
        host.findByTestId(root, 'tag-delete-remote-prepare-invalidated'),
      ).not.toBeNull();
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
      await flushAsyncTicks(6);
      expect(deleteCalls).toBe(0);

      // 4. 再次查询后确认删除（返回 rejected）-> 一次性消费预览，按钮立即禁用，再提交零调用
      host.dispatchEvent(
        host.findByTestId(root, 'tag-delete-remote-prepare-btn')!,
        'click',
      );
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(false);
      host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
      await flushAsyncTicks(8);
      expect(deleteCalls).toBe(1);
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
      await flushAsyncTicks(6);
      expect(deleteCalls).toBe(1);
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });

  it('W4B-R1-P1-06：RemoteDialog 与 TagDialog 识别写成功重扫失败，展示警告态“已完成，刷新失败”并禁用重复提交', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    const ClientRemoteDialog = await compileClientSvelteComponent(
      'src/components/sidebar/RemoteDialog.svelte',
      host.renderer,
    );
    const ClientTagDialog = await compileClientSvelteComponent(
      'src/components/sidebar/TagDialog.svelte',
      host.renderer,
    );

    // 1. RemoteDialog：添加远端已成功但重扫失败
    let remoteAddCalls = 0;
    const mountedRemote = mount(ClientRemoteDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        request: { mode: 'add' },
        existingRemotes: [],
        repoId: 'repo-p1-06-ui',
        onAddRemote: async () => {
          remoteAddCalls += 1;
          const err: CommandError = {
            code: 'IoError',
            message: '写后重扫超时',
            retryable: false,
            details: {
              writeOutcomeStatus: 'succeeded',
              writeSucceeded: true,
              refreshFailed: true,
              needsRecovery: true,
              autoRetryAllowed: false,
              reason: 'post_write_rescan_failed',
              completedAction: 'remote_add',
              knownOutcome: {
                affectedRemoteName: 'mirror',
                previousRemoteName: null,
                removedTrackingBranches: [],
                affectedUpstreamBranches: [],
                metadataRefreshFailed: true,
              },
            },
          };
          throw err;
        },
        onClose: () => {},
      },
    });

    try {
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'remote-add-name-input')!, 'input', {
        currentTarget: { value: 'mirror' },
        target: { value: 'mirror' },
      });
      host.dispatchEvent(
        host.findByTestId(root, 'remote-add-fetch-url-input')!,
        'input',
        {
          currentTarget: { value: 'https://mirror.example.com/repo.git' },
          target: { value: 'https://mirror.example.com/repo.git' },
        },
      );
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'remote-dialog')!, 'submit');
      await flushAsyncTicks(8);

      expect(remoteAddCalls).toBe(1);
      expect(host.findByTestId(root, 'remote-dialog-error')).toBeNull();
      const remotePartial = host.findByTestId(root, 'remote-dialog-partial-notice');
      expect(remotePartial).not.toBeNull();
      expect(host.getTextContent(remotePartial!)).toContain('已完成，刷新失败');
      expect(host.getTextContent(remotePartial!)).toContain('mirror');
      expect(host.findByTestId(root, 'remote-dialog-submit-btn')!.disabled).toBe(true);
    } finally {
      await unmount(mountedRemote);
    }

    // 2. TagDialog：创建标签已成功但重扫失败
    let tagCreateCalls = 0;
    const mountedTag = mount(ClientTagDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        request: { mode: 'create' },
        snapshot: makeSnapshot({ headOid: makeOid(1301) }),
        refs: makeRefs('repo-w4b-a', makeOid(1301), 10),
        onCreateTag: async () => {
          tagCreateCalls += 1;
          const err: CommandError = {
            code: 'IoError',
            message: '写后重扫超时',
            retryable: false,
            details: {
              writeOutcomeStatus: 'succeeded',
              writeSucceeded: true,
              refreshFailed: true,
              needsRecovery: true,
              autoRetryAllowed: false,
              reason: 'post_write_rescan_failed',
              completedAction: 'tag_create',
              knownOutcome: {
                tagName: 'v4.0.0',
                objectOid: makeOid(1302),
                targetOid: makeOid(1301),
                kind: 'Lightweight',
                metadataRefreshFailed: false,
              },
            },
          };
          throw err;
        },
        onClose: () => {},
      },
    });

    try {
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'tag-kind-lightweight-radio')!, 'change');
      host.dispatchEvent(host.findByTestId(root, 'tag-create-name-input')!, 'input', {
        currentTarget: { value: 'v4.0.0' },
        target: { value: 'v4.0.0' },
      });
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
      await flushAsyncTicks(8);

      expect(tagCreateCalls).toBe(1);
      expect(host.findByTestId(root, 'tag-dialog-error')).toBeNull();
      const tagPartial = host.findByTestId(root, 'tag-dialog-partial-notice');
      expect(tagPartial).not.toBeNull();
      expect(host.getTextContent(tagPartial!)).toContain('已完成，刷新失败');
      expect(host.getTextContent(tagPartial!)).toContain('v4.0.0');
      expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(true);
    } finally {
      await unmount(mountedTag);
      restoreGlobals();
    }
  });

  it('W4B-R1-P1-03（真实 TagDialog + 生产控制器）：异步建通道期间完整 A->B->A 翻转及权威列表变为 null 均零删除 IPC', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    const ClientTagDialog = await compileClientSvelteComponent(
      'src/components/sidebar/TagDialog.svelte',
      host.renderer,
    );

    const repoId = 'repo-w4b-r4-p1-03';
    const remoteA = makeRemote({ name: 'origin', configFingerprint: FP_ORIGIN });
    const remoteB = makeRemote({
      name: 'origin',
      configFingerprint: FP_ORIGIN_CHANGED,
    });
    const tag = makeTag({
      name: 'v2.4.0',
      objectOid: makeOid(1401),
      targetOid: makeOid(1402),
    });
    const remoteOid = makeOid(1403);

    const runScenario = async (scenario: {
      readonly kind: 'aba_without_rev_prop' | 'aba_with_rev_prop' | 'null_remotes' | 'clean_ok';
    }): Promise<{
      readonly deleteIpcCount: number;
      readonly errorText: string | null;
      readonly submitDisabledAfter: boolean;
    }> => {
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

      const gen = repoStore.selectRepo(repoId);
      const snapV30 = makeSnapshot({
        repoId,
        worktreePath: `/tmp/${repoId}`,
        gitDirPath: `/tmp/${repoId}/.git`,
        stateVersion: 30,
      });
      repoStore.applySnapshot(snapV30, { generation: gen });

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

      const channelEntered = createDeferred<void>();
      const channelRelease = createDeferred<void>();
      const tagOps = createTagOperations({
        activityController,
        repoOperationState,
        invokeCancelBackendOperation: async () => {},
        executeCheckoutRef: async () => null,
        isSameActiveRepoSession: (r, g) =>
          repoStore.activeRepoId === r && repoStore.selectionGeneration === g,
        isAnyOperationBusy: () => false,
        rescanRepoSnapshot: async () => snapV30,
        loadRefsForActiveRepo: async () => {},
        loadTagsForActiveRepo: async () => {},
        syncStoresAfterSnapshotApplied: () => {},
        applyTransactionalRepoAndRefs: () => ({
          snapshotApplied: true,
          refsApplied: true,
        }),
        getCurrentRemotes: () => derived.activeRepoRemotes,
        ...(scenario.kind === 'aba_with_rev_prop'
          ? { getCurrentRemotesRevision: () => derived.activeRepoRemotesRevision }
          : {}),
        createSyncChannel: async (deps, ctx) => {
          channelEntered.resolve();
          await channelRelease.promise;
          return await createSyncOperationChannel(deps, ctx);
        },
        bumpHistoryRefreshSeq: () => {},
        setNotice: () => {},
      });

      const remoteListQueue: Array<{
        readonly stateVersion: number;
        readonly remotes: readonly RemoteEntry[];
      }> =
        scenario.kind === 'null_remotes'
          ? [
              { stateVersion: 30, remotes: [remoteA] },
              { stateVersion: 29, remotes: [remoteA] },
            ]
          : scenario.kind === 'clean_ok'
            ? [{ stateVersion: 30, remotes: [remoteA] }]
            : [
                { stateVersion: 30, remotes: [remoteA] },
                { stateVersion: 30, remotes: [remoteB] },
                { stateVersion: 30, remotes: [remoteA] },
              ];

      let deleteIpcCount = 0;
      setIpcTransportAdapter({
        invoke: async <T>(cmd: string, args?: Record<string, unknown>) => {
          if (cmd === IPC_COMMANDS.REPO_LIST_REMOTES) {
            const next = remoteListQueue.shift()!;
            return asIpcResult<T>({
              repoId,
              stateVersion: next.stateVersion,
              remotes: next.remotes,
            });
          }
          if (cmd === IPC_COMMANDS.REPO_PREPARE_TAG_DELETE_REMOTE) {
            const req = readRequestArg<{ operationId: string }>(args);
            return asIpcResult<T>({
              repoId,
              operationId: req.operationId,
              remoteName: 'origin',
              tagName: tag.name,
              remoteRef: `refs/tags/${tag.name}`,
              pushUrl: 'https://example.com/org/repo.git',
              displayPushUrl: 'https://example.com/org/repo.git',
              existsOnRemote: true,
              remoteObjectOid: remoteOid,
              peeledTargetOid: tag.targetOid,
              targetType: 'commit',
              configFingerprint: FP_ORIGIN,
              stateVersion: 30,
            } satisfies PrepareTagDeleteRemoteResponse);
          }
          if (cmd === IPC_COMMANDS.REPO_TAG_DELETE_REMOTE) {
            deleteIpcCount += 1;
            const req = readRequestArg<TagDeleteRemoteRequest>(args);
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
              snapshot: makeSnapshot({ repoId, stateVersion: 31 }),
              refs: makeRefs(repoId, makeOid(1400), 31),
              refreshFailed: false,
              refreshError: null,
            } satisfies TagDeleteRemoteResponse);
          }
          throw new Error(`unexpected cmd: ${cmd}`);
        },
      });

      await loader.loadRemotesForActiveRepo(repoId, gen);
      const mounted = mount(ClientTagDialog, {
        target: root,
        renderer: host.renderer,
        props: {
          request: { mode: 'delete_remote', tag },
          get snapshot() {
            return repoStore.snapshot;
          },
          get remotes() {
            return derived.activeRepoRemotes ?? [];
          },
          get remotesLoaded() {
            return derived.activeRepoRemotes !== null;
          },
          ...(scenario.kind === 'aba_with_rev_prop'
            ? {
                get remotesRevision() {
                  return derived.activeRepoRemotesRevision;
                },
              }
            : {}),
          onPrepareDeleteTagRemote: (input: PrepareDeleteTagRemoteInput) =>
            tagOps.prepareDeleteTagRemote(input),
          onDeleteTagRemote: (input: DeleteTagRemoteInput) =>
            tagOps.deleteTagRemote(input),
          onClose: () => {},
        },
      });

      try {
        await flushAsyncTicks(6);
        host.dispatchEvent(
          host.findByTestId(root, 'tag-delete-remote-prepare-btn')!,
          'click',
        );
        await flushAsyncTicks(10);
        expect(host.findByTestId(root, 'tag-dialog-submit-btn')!.disabled).toBe(
          false,
        );

        // 点击确认删除 -> 进入异步 createChannel() 挂起
        host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
        await channelEntered.promise;
        await flushAsyncTicks(4);

        if (
          scenario.kind === 'aba_without_rev_prop' ||
          scenario.kind === 'aba_with_rev_prop'
        ) {
          // 严格模拟连续接纳 B 与 A 的紧邻时序（不在两次接纳间插入人为 flush）
          const loadB = await loader.loadRemotesForActiveRepo(repoId, gen);
          expect(loadB.status).toBe('accepted');
          const loadA = await loader.loadRemotesForActiveRepo(repoId, gen);
          expect(loadA.status).toBe('accepted');
        } else if (scenario.kind === 'null_remotes') {
          const staleLoad = await loader.loadRemotesForActiveRepo(repoId, gen);
          expect(staleLoad.status).toBe('superseded');
          expect(derived.activeRepoRemotes).toBeNull();
        }

        channelRelease.resolve();
        await flushAsyncTicks(12);

        const errEl = host.findByTestId(root, 'tag-dialog-error');
        return {
          deleteIpcCount,
          errorText: errEl ? host.getTextContent(errEl) : null,
          submitDisabledAfter: host.findByTestId(root, 'tag-dialog-submit-btn')!
            .disabled,
        };
      } finally {
        await unmount(mounted);
      }
    };

    try {
      const abaWithoutRev = await runScenario({ kind: 'aba_without_rev_prop' });
      expect(abaWithoutRev.deleteIpcCount).toBe(0);
      expect(abaWithoutRev.errorText).not.toBeNull();
      expect(abaWithoutRev.submitDisabledAfter).toBe(true);

      const abaWithRev = await runScenario({ kind: 'aba_with_rev_prop' });
      expect(abaWithRev.deleteIpcCount).toBe(0);
      expect(abaWithRev.errorText).not.toBeNull();
      expect(abaWithRev.submitDisabledAfter).toBe(true);

      const nullRemotes = await runScenario({ kind: 'null_remotes' });
      expect(nullRemotes.deleteIpcCount).toBe(0);
      expect(nullRemotes.errorText).not.toBeNull();
      expect(nullRemotes.submitDisabledAfter).toBe(true);

      const cleanOk = await runScenario({ kind: 'clean_ok' });
      expect(cleanOk.deleteIpcCount).toBe(1);
      expect(cleanOk.errorText).toBeNull();
    } finally {
      restoreGlobals();
    }
  });

  it('W4B-R2-P1-01（真实 RemoteDialog + 生产 Prune 控制器）：信号终止与排流超时均建双确认锁、零二次 Prune IPC 且消除恢复提示文案冲突', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    const ClientRemoteDialog = await compileClientSvelteComponent(
      'src/components/sidebar/RemoteDialog.svelte',
      host.renderer,
    );

    const runPruneErrorScenario = async (injectedError: CommandError) => {
      const repoId = 'repo-w4b-r4-p2-01';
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

      const gen = repoStore.selectRepo(repoId);
      const snap = makeSnapshot({
        repoId,
        worktreePath: `/tmp/${repoId}`,
        gitDirPath: `/tmp/${repoId}/.git`,
        stateVersion: 20,
      });
      repoStore.applySnapshot(snap, { generation: gen });

      const originRemote = makeRemote({
        name: 'origin',
        configFingerprint: FP_ORIGIN,
      });
      let pruneIpcCalls = 0;
      setIpcTransportAdapter({
        invoke: async (cmd: string) => {
          if (cmd === IPC_COMMANDS.REPO_REMOTE_PRUNE) {
            pruneIpcCalls += 1;
            throw injectedError;
          }
          throw new Error(`unexpected cmd: ${cmd}`);
        },
      });

      const remoteOps = createRemoteOperations({
        activityController,
        repoOperationState,
        invokeCancelBackendOperation: async () => {},
        isSameActiveRepoSession: (r, g) =>
          repoStore.activeRepoId === r && repoStore.selectionGeneration === g,
        isAnyOperationBusy: () => false,
        rescanRepoSnapshot: async () => snap,
        loadRefsForActiveRepo: async () => {},
        loadRemotesForActiveRepo: async () => {},
        syncStoresAfterSnapshotApplied: () => {},
        applyTransactionalRepoAndRefs: () => ({
          snapshotApplied: true,
          refsApplied: true,
        }),
        bumpHistoryRefreshSeq: () => {},
        setNotice: () => {},
      });

      const mounted = mount(ClientRemoteDialog, {
        target: root,
        renderer: host.renderer,
        props: {
          request: { mode: 'prune', remote: originRemote },
          existingRemotes: [originRemote],
          repoId,
          selectionGeneration: gen,
          get needsRecovery() {
            return derived.activeRepoNeedsRecovery;
          },
          get recoveryReason() {
            return derived.activeRepoRecoveryReason;
          },
          onPruneRemote: (input: PruneRemoteInput) => remoteOps.pruneRemote(input),
          onClose: () => {},
        },
      });

      try {
        await flushAsyncTicks(6);
        host.dispatchEvent(host.findByTestId(root, 'remote-dialog')!, 'submit');
        await flushAsyncTicks(12);

        expect(pruneIpcCalls).toBe(1);
        expect(repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(true);
        expect(
          repoOperationState.isWorkingCopyRefsConfirmationRequired(repoId, gen),
        ).toBe(true);
        expect(
          repoOperationState.isWorkingCopyRemotesConfirmationRequired(
            repoId,
            gen,
          ),
        ).toBe(true);
        expect(derived.canManageRemotesNow).toBe(false);

        // 弹窗统一展示控制器裁定的恢复提示，绝不同时出现“核对输入参数与错误详情后重试”
        const dialogText = host.getTextContent(
          host.findByTestId(root, 'remote-dialog')!,
        );
        expect(dialogText).toContain('禁止盲目重试');
        expect(dialogText).toContain('刷新恢复');
        expect(dialogText).not.toContain('核对输入参数与错误详情后重试');
        expect(host.findByTestId(root, 'remote-dialog-error')).toBeNull();
        expect(host.findByTestId(root, 'remote-prune-result')).not.toBeNull();
        expect(host.findByTestId(root, 'remote-dialog-submit-btn')!.disabled).toBe(
          true,
        );

        // 强行再次提交表单与直接发起 addRemote 均被拦截，零新增 IPC
        host.dispatchEvent(host.findByTestId(root, 'remote-dialog')!, 'submit');
        await flushAsyncTicks(8);
        expect(pruneIpcCalls).toBe(1);
        await expect(
          remoteOps.addRemote({
            name: 'blocked-remote',
            fetchUrl: 'https://blocked.example.com/repo.git',
          }),
        ).rejects.toMatchObject({ code: 'StaleState' });
      } finally {
        await unmount(mounted);
      }
    };

    try {
      await runPruneErrorScenario({
        code: 'GitCliFailed',
        message: 'git remote prune: terminated by signal',
        retryable: false,
        details: null,
      });
      await runPruneErrorScenario({
        code: 'GitCliFailed',
        message: 'git remote prune: command stream drain timed out',
        retryable: false,
        details: { exitCode: 0, stderr: null },
      });
      await runPruneErrorScenario({
        code: 'IoError',
        message: 'I/O error while reading git remote prune output stream',
        retryable: false,
        details: null,
      });
    } finally {
      restoreGlobals();
    }
  });

  it('W4B-R2-P1-01（真实 RemoteDialog 切口 2）：后端 IoError 启动失败（Failed to spawn process）不误建双确认锁，允许直接重试', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    const ClientRemoteDialog = await compileClientSvelteComponent(
      'src/components/sidebar/RemoteDialog.svelte',
      host.renderer,
    );

    const repoId = 'repo-w4b-r5-spawn-fail';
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

    const gen = repoStore.selectRepo(repoId);
    const snap = makeSnapshot({
      repoId,
      worktreePath: `/tmp/${repoId}`,
      gitDirPath: `/tmp/${repoId}/.git`,
      stateVersion: 20,
    });
    repoStore.applySnapshot(snap, { generation: gen });

    const originRemote = makeRemote({
      name: 'origin',
      configFingerprint: FP_ORIGIN,
    });
    const rustSpawnErr: CommandError = {
      code: 'IoError',
      message:
        "Failed to spawn process 'git': No such file or directory (os error 2)",
      retryable: false,
      details: null,
    };
    let pruneIpcCalls = 0;
    setIpcTransportAdapter({
      invoke: async (cmd: string) => {
        if (cmd === IPC_COMMANDS.REPO_REMOTE_PRUNE) {
          pruneIpcCalls += 1;
          throw rustSpawnErr;
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      },
    });

    const remoteOps = createRemoteOperations({
      activityController,
      repoOperationState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (r, g) =>
        repoStore.activeRepoId === r && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      rescanRepoSnapshot: async () => snap,
      loadRefsForActiveRepo: async () => {},
      loadRemotesForActiveRepo: async () => {},
      syncStoresAfterSnapshotApplied: () => {},
      applyTransactionalRepoAndRefs: () => ({
        snapshotApplied: true,
        refsApplied: true,
      }),
      bumpHistoryRefreshSeq: () => {},
      setNotice: () => {},
    });

    const mounted = mount(ClientRemoteDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        request: { mode: 'prune', remote: originRemote },
        existingRemotes: [originRemote],
        repoId,
        selectionGeneration: gen,
        get needsRecovery() {
          return derived.activeRepoNeedsRecovery;
        },
        get recoveryReason() {
          return derived.activeRepoRecoveryReason;
        },
        onPruneRemote: (input: PruneRemoteInput) => remoteOps.pruneRemote(input),
        onClose: () => {},
      },
    });

    try {
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'remote-dialog')!, 'submit');
      await flushAsyncTicks(12);

      expect(pruneIpcCalls).toBe(1);
      expect(repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(false);
      expect(
        repoOperationState.isWorkingCopyRefsConfirmationRequired(repoId, gen),
      ).toBe(false);
      expect(
        repoOperationState.isWorkingCopyRemotesConfirmationRequired(
          repoId,
          gen,
        ),
      ).toBe(false);
      expect(derived.activeRepoNeedsRecovery).toBe(false);
      expect(derived.canManageRemotesNow).toBe(true);

      const dialogText = host.getTextContent(
        host.findByTestId(root, 'remote-dialog')!,
      );
      expect(dialogText).not.toContain('清理范围未知');
      expect(dialogText).not.toContain('禁止盲目重试');
      expect(host.findByTestId(root, 'remote-dialog-submit-btn')!.disabled).toBe(
        false,
      );

      // 允许直接再次点击提交重试
      host.dispatchEvent(host.findByTestId(root, 'remote-dialog')!, 'submit');
      await flushAsyncTicks(12);
      expect(pruneIpcCalls).toBe(2);
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });
});

describe('12I 真实 App.svelte 集成：历史菜单创建标签、检出锁定 OID 与切仓防串仓', () => {
  it('真实 App.svelte：历史右键菜单零 Cherry-pick 且复用 TagDialog 锁定独立提交 OID、检出标签透传独立目标 OID、Fetch/手动刷新同步新标签、切仓关闭脏弹窗并丢弃真实挂起迟到响应', async () => {
    const repoAId = 'repo-w4b-a';
    const repoAPath = `/tmp/${repoAId}`;
    const repoBId = 'repo-w4b-b';
    const repoBPath = `/tmp/${repoBId}`;
    // 严格区分 HEAD、历史选中提交、标签对象 OID 与标签解引用目标 OID
    const oidHeadA = makeOid(401);
    const oidHistoryCommitA = makeOid(411);
    const oidTagObjectA = makeOid(601);
    const oidTagTargetA = makeOid(701);
    const oidFetchedTagObj = makeOid(611);
    const oidFetchedTagTarget = makeOid(711);
    const oidB = makeOid(402);

    let snapA = makeSnapshot({
      repoId: repoAId,
      worktreePath: repoAPath,
      gitDirPath: `${repoAPath}/.git`,
      stateVersion: 10,
      headOid: oidHeadA,
    });
    const snapB = makeSnapshot({
      repoId: repoBId,
      worktreePath: repoBPath,
      gitDirPath: `${repoBPath}/.git`,
      stateVersion: 10,
      headOid: oidB,
    });

    let remotesA: RemoteEntry[] = [makeRemote({ name: 'origin-a' })];
    let tagsA: TagEntry[] = [
      makeTag({
        name: 'v1.0.0-a',
        objectOid: oidTagObjectA,
        targetOid: oidTagTargetA,
      }),
    ];
    const remotesB: RemoteEntry[] = [makeRemote({ name: 'origin-b' })];
    const tagsB: TagEntry[] = [
      makeTag({
        name: 'v9.0.0-b',
        objectOid: makeOid(602),
        targetOid: makeOid(702),
      }),
    ];

    const commitHistoryA: CommitSummaryEntry = {
      oid: oidHistoryCommitA,
      shortOid: oidHistoryCommitA.slice(0, 7),
      subject: 'feat: prepare wave4b release',
      authorName: 'Hyacine',
      authorEmail: 'hyacine@example.com',
      authorTimestampSec: 1_710_000_000,
      committerTimestampSec: 1_710_000_000,
      parentOids: [],
      refBadges: [],
      isHead: false,
      isMerge: false,
      isRoot: true,
    };

    const listTagReqs: TagListRequest[] = [];
    const listRemoteReqs: string[] = [];
    const remoteAddReqs: RemoteAddRequest[] = [];
    const tagCreateReqs: TagCreateRequest[] = [];
    const checkoutReqs: CheckoutRefRequest[] = [];

    // 使用可控 Promise 屏障，先证明 Repo A 迟到请求已实际发出挂起，再切仓到 Repo B 并释放
    let holdNextRepoAListRemotes = false;
    const staleListRemotesEntered = createDeferred<void>();
    const staleListRemotesRelease = createDeferred<void>();

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const rawKind = readArgString(args, 'windowKind');
          const windowKind: WindowKind =
            rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind,
          });
        }
        if (
          command === IPC_COMMANDS.LAYOUT_SAVE ||
          command === IPC_COMMANDS.ACTION_DISPATCH
        ) {
          if (readArgString(args, 'actionId') === 'ai.secret.status') {
            return asIpcResult<T>({
              configured: false,
              confirmedConfigVersion: 0,
              activeConfigVersion: null,
              hasBoundEndpoint: false,
              boundEndpointFingerprint: null,
              endpointBindingRequired: false,
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const isB = req.path === repoBPath;
          const targetSnap = isB ? snapB : snapA;
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: targetSnap.repoId,
            canonicalWorktreePath: targetSnap.worktreePath,
            canonicalGitDirPath: targetSnap.gitDirPath,
            snapshot: structuredClone(targetSnap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_OPEN) {
          const path = readArgString(args, 'path');
          if (path === repoBPath) {
            return asIpcResult<T>(structuredClone(snapB));
          }
          return asIpcResult<T>(structuredClone(snapA));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          const repoId = readArgString(args, 'repoId');
          return asIpcResult<T>(
            structuredClone(repoId === repoBId ? snapB : snapA),
          );
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = readRequestArg<{ repoId: string }>(args);
          return asIpcResult<T>(
            req.repoId === repoBId
              ? makeRefs(repoBId, oidB, snapB.stateVersion, 'origin-b')
              : makeRefs(repoAId, oidHeadA, snapA.stateVersion, 'origin-a'),
          );
        }
        if (command === IPC_COMMANDS.REPO_LIST_REMOTES) {
          const req = readRequestArg<{ repoId: string }>(args);
          listRemoteReqs.push(req.repoId);
          if (req.repoId === repoAId && holdNextRepoAListRemotes) {
            holdNextRepoAListRemotes = false;
            staleListRemotesEntered.resolve();
            await staleListRemotesRelease.promise;
            return asIpcResult<T>({
              repoId: repoAId,
              stateVersion: snapA.stateVersion + 99,
              remotes: [makeRemote({ name: 'stale-from-repo-a' })],
            });
          }
          return asIpcResult<T>({
            repoId: req.repoId,
            stateVersion:
              req.repoId === repoBId ? snapB.stateVersion : snapA.stateVersion,
            remotes: structuredClone(req.repoId === repoBId ? remotesB : remotesA),
          });
        }
        if (command === IPC_COMMANDS.REPO_FETCH) {
          const req = readRequestArg<{ operationId: string }>(args);
          snapA = { ...snapA, stateVersion: snapA.stateVersion + 1 };
          tagsA = [
            makeTag({
              name: 'v-fetched-1',
              objectOid: oidFetchedTagObj,
              targetOid: oidFetchedTagTarget,
            }),
            ...tagsA,
          ];
          const fetchedRefs = makeRefs(
            repoAId,
            oidHeadA,
            snapA.stateVersion,
            'origin-a',
          );
          fetchedRefs.tags = [
            {
              fullName: 'refs/tags/v-fetched-1',
              shortName: 'v-fetched-1',
              kind: 'Tag',
              targetOid: oidFetchedTagTarget,
              isHead: false,
              upstreamFullName: null,
              aheadBehind: null,
              remoteName: null,
            },
          ];
          return asIpcResult<T>({
            operationId: req.operationId,
            snapshot: structuredClone(snapA),
            refs: fetchedRefs,
            rejectedNonFastForward: false,
            hasConflicts: false,
            diagnosticOutput: '',
            refreshFailed: false,
            refreshError: null,
          } satisfies SyncOperationResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_TAGS) {
          const req = readRequestArg<TagListRequest>(args);
          listTagReqs.push(req);
          return asIpcResult<T>({
            repoId: req.repoId,
            stateVersion:
              req.repoId === repoBId ? snapB.stateVersion : snapA.stateVersion,
            tags: structuredClone(req.repoId === repoBId ? tagsB : tagsA),
          });
        }
        if (command === IPC_COMMANDS.REPO_LIST_STASHES) {
          const req = readRequestArg<{ repoId: string }>(args);
          return asIpcResult<T>({
            repoId: req.repoId,
            stateVersion: snapA.stateVersion,
            entries: [],
          });
        }
        if (command === IPC_COMMANDS.REPO_LIST_HISTORY) {
          const req = readRequestArg<CommitHistoryRequest>(args);
          const page: CommitHistoryPage = {
            repoId: req.repoId,
            refName: req.refName,
            requestId: req.requestId,
            stateVersion: snapA.stateVersion,
            entries: [commitHistoryA],
            nextCursor: null,
            hasMore: false,
          };
          return asIpcResult<T>(page);
        }
        if (command === IPC_COMMANDS.REPO_GET_COMMIT_DETAIL) {
          return asIpcResult<T>({
            repoId: repoAId,
            stateVersion: snapA.stateVersion,
            oid: oidHistoryCommitA,
            shortOid: oidHistoryCommitA.slice(0, 7),
            subject: commitHistoryA.subject,
            body: '',
            authorName: commitHistoryA.authorName,
            authorEmail: commitHistoryA.authorEmail,
            authorTimestampSec: commitHistoryA.authorTimestampSec,
            committerName: commitHistoryA.authorName,
            committerEmail: commitHistoryA.authorEmail,
            committerTimestampSec: commitHistoryA.committerTimestampSec,
            parentOids: [],
            refBadges: [],
            files: [],
            diffTargetParentOid: null,
          });
        }
        if (command === IPC_COMMANDS.REPO_REMOTE_ADD) {
          const req = readRequestArg<RemoteAddRequest>(args);
          remoteAddReqs.push(req);
          snapA = { ...snapA, stateVersion: snapA.stateVersion + 1 };
          remotesA = [
            ...remotesA,
            makeRemote({
              name: req.name,
              fetchUrls: [req.fetchUrl],
              pushUrls: [req.pushUrl ?? req.fetchUrl],
              pushUrlInherited: !req.pushUrl,
              configFingerprint: FP_UPSTREAM,
            }),
          ];
          const resp: RemoteMutationResponse = {
            operationId: req.operationId,
            snapshot: structuredClone(snapA),
            remotes: structuredClone(remotesA),
            affectedRemoteName: req.name,
            previousRemoteName: null,
            removedTrackingBranches: [],
            affectedUpstreamBranches: [],
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_TAG_CREATE) {
          const req = readRequestArg<TagCreateRequest>(args);
          tagCreateReqs.push(req);
          snapA = { ...snapA, stateVersion: snapA.stateVersion + 1 };
          const created = makeTag({
            name: req.name,
            kind: req.kind,
            targetOid: req.expectedTargetOid,
            subject: req.message ?? null,
            message: req.message ?? null,
          });
          tagsA = [created, ...tagsA];
          const resp: TagCreateResponse = {
            operationId: req.operationId,
            snapshot: structuredClone(snapA),
            createdTagName: req.name,
            createdTag: structuredClone(created),
            refreshFailed: false,
            refreshError: null,
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_CHECKOUT_REF) {
          const req = readRequestArg<CheckoutRefRequest>(args);
          checkoutReqs.push(req);
          snapA = {
            ...snapA,
            stateVersion: snapA.stateVersion + 1,
            headKind: 'Detached',
            headBranch: null,
            headOid: req.expectedTargetOid ?? oidHeadA,
          };
          const resp: BranchOperationResponse = {
            operationId: req.operationId,
            snapshot: structuredClone(snapA),
            refs: makeRefs(repoAId, snapA.headOid!, snapA.stateVersion, 'origin-a'),
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_GET_IDENTITY) {
          return asIpcResult<T>({
            repoId: repoAId,
            localName: 'Hyacine',
            localEmail: 'hyacine@example.com',
            effectiveName: 'Hyacine',
            effectiveEmail: 'hyacine@example.com',
            localGpgSign: false,
            effectiveGpgSign: false,
          });
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);
      await openRepoThroughToolbar(host, root, repoAPath);

      // 1. 打开仓库后自动加载离线标签列表（verifySignatures: false）与远端列表
      expect(listTagReqs.length).toBeGreaterThanOrEqual(1);
      expect(listTagReqs[0].verifySignatures).toBe(false);

      await ensureSidebarSectionOpen(host, root, 'remotes', 'remotes-panel');
      await ensureSidebarSectionOpen(host, root, 'tags', 'tags-panel');
      expect(host.findByTestId(root, 'remote-item-origin-a')).not.toBeNull();
      expect(host.findByTestId(root, 'tag-item-v1.0.0-a')).not.toBeNull();

      // 2. 从侧栏 REMOTES 打开 RemoteDialog 添加远端并联动刷新
      host.dispatchEvent(host.findByTestId(root, 'remotes-add-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'remote-dialog')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'remote-add-name-input')!, 'input', {
        currentTarget: { value: 'mirror-a' },
        target: { value: 'mirror-a' },
      });
      host.dispatchEvent(
        host.findByTestId(root, 'remote-add-fetch-url-input')!,
        'input',
        {
          currentTarget: { value: 'https://mirror.example.com/a.git' },
          target: { value: 'https://mirror.example.com/a.git' },
        },
      );
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'remote-dialog')!, 'submit');
      await flushAsyncTicks(14);
      expect(remoteAddReqs).toHaveLength(1);
      expect(remoteAddReqs[0].name).toBe('mirror-a');
      expect(host.findByTestId(root, 'remote-dialog')).toBeNull();
      expect(host.findByTestId(root, 'remote-item-mirror-a')).not.toBeNull();

      // 3. 切到 History 视图，右键提交行 -> 校验零 Cherry-pick 且「创建标签…」复用 TagDialog 锁定提交 OID
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-history')!, 'click');
      await flushAsyncTicks(14);
      const commitRow = host.findByTestId(root, 'commit-list-row')!;
      host.dispatchEvent(commitRow, 'contextmenu', { clientX: 200, clientY: 160 });
      await flushAsyncTicks(6);

      const historyMenu = host.findByTestId(root, 'history-context-menu')!;
      expect(host.getTextContent(historyMenu).toLowerCase()).not.toContain('cherry');
      const newTagMenuItem = host.findByTestId(
        root,
        'history-menu-action-new_tag_from_commit',
      )!;
      expect(newTagMenuItem.disabled).toBe(false);
      host.dispatchEvent(newTagMenuItem, 'click');
      await flushAsyncTicks(8);

      // TagDialog 打开且锁定了所选历史提交 OID（严格区别于 HEAD）
      expect(host.findByTestId(root, 'tag-dialog')).not.toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'tag-create-target-oid')!),
      ).toContain(oidHistoryCommitA);
      expect(oidHistoryCommitA).not.toBe(oidHeadA);

      host.dispatchEvent(host.findByTestId(root, 'tag-create-name-input')!, 'input', {
        currentTarget: { value: 'v2.0.0-from-history' },
        target: { value: 'v2.0.0-from-history' },
      });
      host.dispatchEvent(
        host.findByTestId(root, 'tag-create-message-input')!,
        'input',
        {
          currentTarget: { value: '从历史提交创建的附注标签' },
          target: { value: '从历史提交创建的附注标签' },
        },
      );
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'tag-dialog')!, 'submit');
      await flushAsyncTicks(16);

      expect(tagCreateReqs).toHaveLength(1);
      expect(tagCreateReqs[0]).toMatchObject({
        name: 'v2.0.0-from-history',
        expectedTargetOid: oidHistoryCommitA,
        kind: 'Annotated',
        message: '从历史提交创建的附注标签',
      });
      expect(tagCreateReqs[0].expectedTargetOid).not.toBe(oidHeadA);
      expect(host.findByTestId(root, 'tag-dialog')).toBeNull();
      expect(host.findByTestId(root, 'tag-item-v2.0.0-from-history')).not.toBeNull();

      // 3b. W4B-R1-P1-04：工具栏 Fetch 拉回新标签后，侧栏 Tags 立即刷新展示新标签 v-fetched-1；同版本手动刷新也刷新元数据
      const tagLoadsBeforeFetch = listTagReqs.length;
      const remoteLoadsBeforeFetch = listRemoteReqs.length;
      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(16);
      expect(listTagReqs.length).toBeGreaterThan(tagLoadsBeforeFetch);
      expect(listRemoteReqs.length).toBeGreaterThan(remoteLoadsBeforeFetch);
      expect(host.findByTestId(root, 'tag-item-v-fetched-1')).not.toBeNull();

      const tagLoadsBeforeRefresh = listTagReqs.length;
      const remoteLoadsBeforeRefresh = listRemoteReqs.length;
      host.dispatchEvent(host.findByTestId(root, 'toolbar-btn-refresh')!, 'click');
      await flushAsyncTicks(16);
      expect(listTagReqs.length).toBeGreaterThan(tagLoadsBeforeRefresh);
      expect(listRemoteReqs.length).toBeGreaterThan(remoteLoadsBeforeRefresh);

      // 4. 侧栏双击标签检出，确认透传独立标签解引用目标 OID（绝不等于 HEAD 或标签对象 OID）
      host.dispatchEvent(
        host.findByTestId(root, 'tags-tree-tag-v1.0.0-a')!,
        'dblclick',
      );
      await flushAsyncTicks(14);
      expect(checkoutReqs).toHaveLength(1);
      expect(checkoutReqs[0]).toMatchObject({
        targetRef: 'refs/tags/v1.0.0-a',
        expectedTargetOid: oidTagTargetA,
      });
      expect(checkoutReqs[0].expectedTargetOid).not.toBe(oidHeadA);
      expect(checkoutReqs[0].expectedTargetOid).not.toBe(oidTagObjectA);

      // 5. 切仓隔离与脏弹窗重置：在 Repo A 触发一个挂起的远端刷新（可控屏障证明已真实挂起）并打开 RemoteDialog，然后切换到 Repo B
      holdNextRepoAListRemotes = true;
      host.dispatchEvent(host.findByTestId(root, 'remotes-refresh-btn')!, 'click');
      await staleListRemotesEntered.promise;
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'remotes-add-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'remote-dialog')).not.toBeNull();

      // 切到 Repo B
      await openRepoThroughToolbar(host, root, repoBPath);
      await flushAsyncTicks(16);

      // Repo A 弹窗已被自动关闭，Repo B 正确渲染自身数据
      expect(host.findByTestId(root, 'remote-dialog')).toBeNull();
      expect(host.findByTestId(root, 'remote-item-origin-b')).not.toBeNull();
      expect(host.findByTestId(root, 'tag-item-v9.0.0-b')).not.toBeNull();

      // 释放已确认挂起的 Repo A 迟到响应 -> 绝不可串写覆盖 Repo B
      staleListRemotesRelease.resolve();
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'remote-item-stale-from-repo-a')).toBeNull();
      expect(host.findByTestId(root, 'remote-item-origin-b')).not.toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('W4B-R2-P1-01（真实 App.svelte 切口 1）：A 仓 Prune 挂起切到 B 仓后迟到信号终止仍按 A 仓持久化未核实状态，回切 A 仓接纳 v11 且 Refs 失败时重建双确认锁并拦截二次 Prune（0 新增 IPC）', async () => {
    const repoAId = 'repo-w4b-r5-app-a';
    const repoAPath = `/tmp/${repoAId}`;
    const repoBId = 'repo-w4b-r5-app-b';
    const repoBPath = `/tmp/${repoBId}`;
    const oidA = makeOid(801);
    const oidB = makeOid(802);

    let snapA = makeSnapshot({
      repoId: repoAId,
      worktreePath: repoAPath,
      gitDirPath: `${repoAPath}/.git`,
      stateVersion: 10,
      headOid: oidA,
    });
    const snapB = makeSnapshot({
      repoId: repoBId,
      worktreePath: repoBPath,
      gitDirPath: `${repoBPath}/.git`,
      stateVersion: 10,
      headOid: oidB,
    });

    const remotesA: RemoteEntry[] = [
      makeRemote({ name: 'origin-a', configFingerprint: FP_ORIGIN }),
    ];
    const remotesB: RemoteEntry[] = [
      makeRemote({ name: 'origin-b', configFingerprint: FP_UPSTREAM }),
    ];

    let pruneIpcCount = 0;
    let failRepoARefs = false;
    const pruneEntered = createDeferred<void>();
    const pruneRelease = createDeferred<void>();

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const rawKind = readArgString(args, 'windowKind');
          const windowKind: WindowKind =
            rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind,
          });
        }
        if (
          command === IPC_COMMANDS.LAYOUT_SAVE ||
          command === IPC_COMMANDS.ACTION_DISPATCH
        ) {
          if (readArgString(args, 'actionId') === 'ai.secret.status') {
            return asIpcResult<T>({
              configured: false,
              confirmedConfigVersion: 0,
              activeConfigVersion: null,
              hasBoundEndpoint: false,
              boundEndpointFingerprint: null,
              endpointBindingRequired: false,
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const isB = req.path === repoBPath;
          const targetSnap = isB ? snapB : snapA;
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: targetSnap.repoId,
            canonicalWorktreePath: targetSnap.worktreePath,
            canonicalGitDirPath: targetSnap.gitDirPath,
            snapshot: structuredClone(targetSnap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_OPEN) {
          const pathArg = readArgString(args, 'path');
          return asIpcResult<T>(
            structuredClone(pathArg === repoBPath ? snapB : snapA),
          );
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          const repoId = readArgString(args, 'repoId');
          return asIpcResult<T>(
            structuredClone(repoId === repoBId ? snapB : snapA),
          );
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = readRequestArg<{ repoId: string }>(args);
          if (req.repoId === repoAId && failRepoARefs) {
            throw {
              code: 'IoError',
              message: '模拟回切 A 仓后 Refs 加载失败',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
          return asIpcResult<T>(
            req.repoId === repoBId
              ? makeRefs(repoBId, oidB, snapB.stateVersion, 'origin-b')
              : makeRefs(repoAId, oidA, snapA.stateVersion, 'origin-a'),
          );
        }
        if (command === IPC_COMMANDS.REPO_LIST_REMOTES) {
          const req = readRequestArg<{ repoId: string }>(args);
          return asIpcResult<T>({
            repoId: req.repoId,
            stateVersion:
              req.repoId === repoBId ? snapB.stateVersion : snapA.stateVersion,
            remotes: structuredClone(req.repoId === repoBId ? remotesB : remotesA),
          });
        }
        if (command === IPC_COMMANDS.REPO_LIST_TAGS) {
          const req = readRequestArg<{ repoId: string }>(args);
          return asIpcResult<T>({
            repoId: req.repoId,
            stateVersion:
              req.repoId === repoBId ? snapB.stateVersion : snapA.stateVersion,
            tags: [],
          });
        }
        if (command === IPC_COMMANDS.REPO_LIST_STASHES) {
          const req = readRequestArg<{ repoId: string }>(args);
          return asIpcResult<T>({
            repoId: req.repoId,
            stateVersion:
              req.repoId === repoBId ? snapB.stateVersion : snapA.stateVersion,
            entries: [],
          });
        }
        if (command === IPC_COMMANDS.REPO_GET_IDENTITY) {
          const req = readRequestArg<{ repoId: string }>(args);
          return asIpcResult<T>({
            repoId: req.repoId,
            localName: 'Hyacine',
            localEmail: 'hyacine@example.com',
            effectiveName: 'Hyacine',
            effectiveEmail: 'hyacine@example.com',
            localGpgSign: false,
            effectiveGpgSign: false,
          });
        }
        if (command === IPC_COMMANDS.REPO_REMOTE_PRUNE) {
          pruneIpcCount += 1;
          if (pruneIpcCount === 1) {
            pruneEntered.resolve();
            await pruneRelease.promise;
            throw {
              code: 'GitCliFailed',
              message: 'git remote prune: terminated by signal',
              retryable: false,
              details: null,
            } satisfies CommandError;
          }
          throw new Error('不应在恢复锁解除前派发第二次 Prune IPC');
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);
      await openRepoThroughToolbar(host, root, repoAPath);
      await ensureSidebarSectionOpen(host, root, 'remotes', 'remotes-panel');

      // 1. A 仓点击 Prune 并提交，确认 IPC 已派发并挂起
      host.dispatchEvent(
        host.findByTestId(root, 'remote-prune-btn-origin-a')!,
        'click',
      );
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'remote-dialog')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'remote-dialog')!, 'submit');
      await pruneEntered.promise;
      await flushAsyncTicks(6);
      expect(pruneIpcCount).toBe(1);

      // 2. 切到 B 仓
      await openRepoThroughToolbar(host, root, repoBPath);
      await flushAsyncTicks(14);
      expect(host.findByTestId(root, 'remote-dialog')).toBeNull();
      expect(host.findByTestId(root, 'branch-recovery-banner')).toBeNull();
      await ensureSidebarSectionOpen(host, root, 'remotes', 'remotes-panel');
      expect(
        host.findByTestId(root, 'remote-prune-btn-origin-b')!.disabled,
      ).toBe(false);

      // 3. A 仓迟到返回信号终止（GitCliFailed / terminated by signal / details: null）
      pruneRelease.resolve();
      await flushAsyncTicks(14);

      // B 仓完全不受影响（无恢复横幅，Prune 按钮保持可用）
      expect(host.findByTestId(root, 'branch-recovery-banner')).toBeNull();
      expect(
        host.findByTestId(root, 'remote-prune-btn-origin-b')!.disabled,
      ).toBe(false);

      // 4. 切回 A 仓，接纳 v11 快照并令 Refs 加载失败
      snapA = { ...snapA, stateVersion: 11 };
      failRepoARefs = true;
      await openRepoThroughToolbar(host, root, repoAPath);
      await flushAsyncTicks(16);

      // A 仓必须重建双确认恢复锁并展示恢复横幅，禁用二次 Prune（0 新增 IPC）
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      await ensureSidebarSectionOpen(host, root, 'remotes', 'remotes-panel');
      const pruneBtnAfterReturn = host.findByTestId(
        root,
        'remote-prune-btn-origin-a',
      )!;
      expect(pruneBtnAfterReturn.disabled).toBe(true);
      host.dispatchEvent(pruneBtnAfterReturn, 'click');
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'remote-dialog')).toBeNull();
      expect(pruneIpcCount).toBe(1);

      // Refs 持续失败时点击「刷新恢复」不得解锁，Prune 依旧禁用且 0 新增 IPC
      snapA = { ...snapA, stateVersion: 12 };
      host.dispatchEvent(
        host.findByTestId(root, 'branch-recovery-refresh-btn')!,
        'click',
      );
      await flushAsyncTicks(16);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      expect(
        host.findByTestId(root, 'remote-prune-btn-origin-a')!.disabled,
      ).toBe(true);
      expect(pruneIpcCount).toBe(1);

      // 5. Refs 与 Remotes 恢复正常后，点击「刷新恢复」完成双确认解锁
      failRepoARefs = false;
      snapA = { ...snapA, stateVersion: 13 };
      host.dispatchEvent(
        host.findByTestId(root, 'branch-recovery-refresh-btn')!,
        'click',
      );
      await flushAsyncTicks(16);
      expect(host.findByTestId(root, 'branch-recovery-banner')).toBeNull();
      expect(
        host.findByTestId(root, 'remote-prune-btn-origin-a')!.disabled,
      ).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});
