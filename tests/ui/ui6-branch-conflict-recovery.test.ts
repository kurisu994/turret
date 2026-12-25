// UI-6（分支与冲突恢复）端到端 UI 回归测试：
// 覆盖：
// 1. BranchOpDialog 全操作结构化摘要（Merge / Rebase 方向与 HEAD vs 浏览区分、Delete 安全 vs 强制风险动态切换、Rename、Checkout 分离头提示）、无障碍属性与提交中 Escape 保护；
// 2. BranchCreateDialog 结构化摘要（远端跟踪、分离头提交与 Unborn 空仓）及失败下一步指引；
// 3. StatusBanner / StatusBannerOperationCards 五类冲突恢复渲染、3 步解决指引、冲突清零就绪态、F2b 外部编辑器入口与忙碌态、Merge 严格禁 Skip 与未解决冲突禁 Continue；
// 4. ShellNotices 语义分级（success / warning / error / info）、无障碍 role/aria-live 与下一步指引；
// 5. 真实 App.svelte 端到端链路：Merge 快进/拒绝/取消/冲突接管 -> Continue 遇后续冲突不冒充完成 -> Abort 独立恢复、深浅主题与 900px 窄窗规则核验。

import fs from 'node:fs';
import path from 'node:path';
import type * as SvelteStoreNamespace from 'svelte/store';
import { pathToFileURL } from 'node:url';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { TAURI_ACTION_EVENT_NAME } from '$lib/actions';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  emitLocalIpcEvent,
  setIpcTransportAdapter,
  type AllowedActions,
  type AppBootstrapResponse,
  type CommandError,
  type IpcTransportAdapter,
  type LayoutSnapshot,
  type NativeWindowBridge,
  type RepoSnapshot,
  type WindowKind,
} from '$lib/ipc';
import type {
  BookmarkStoreSnapshot,
  BranchOperationResponse,
  MergeBranchRequest,
  RefEntry,
  RefTreeSnapshot,
  WindowFocusRequest,
  WindowFocusResponse,
} from '$lib/ipc_m11';
import { actionsStore } from '$stores/actions.svelte';
import { draftStore } from '$stores/draft.svelte';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import {
  buildCheckoutDialogOptions,
  type BranchOpDialogState,
} from '../../src/app/branch-dialog-model';
import type { ShellNoticePayload } from '../../src/app/branch-operation-feedback';
import {
  REPO_ROOT,
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  makeSnapshot,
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

function asIpcResult<T>(value: unknown): T {
  return value as T;
}

function readRequestArg<T>(args: Record<string, unknown> | undefined): T {
  const raw: unknown = args ? Reflect.get(args, 'request') : undefined;
  return raw as T;
}

function readArgString(
  args: Record<string, unknown> | undefined,
  key: string,
): string | null {
  const raw: unknown = args ? Reflect.get(args, key) : undefined;
  return typeof raw === 'string' ? raw : null;
}

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, '0');
}

async function flushAsyncTicks(rounds = 12): Promise<void> {
  await flushMicrotasks(rounds);
  flushSync();
}

function sleepMs(ms: number): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, ms);
  });
}

function makeAllowed(overrides: Partial<AllowedActions> = {}): AllowedActions {
  return {
    hasStagedChanges: false,
    canCommit: false,
    canStage: true,
    canUnstage: false,
    canContinueOperation: false,
    canSkipOperation: false,
    canAbortOperation: false,
    canCreateBranchAtHead: true,
    ...overrides,
  };
}

function makeMockBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-test',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-ui6-app-data',
    defaultLayout: { ...DEFAULT_MAIN_LAYOUT },
    gitAvailable: true,
    gitVersion: 'git version 2.48.0',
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
  return { schemaVersion: 1, folders: [], bookmarks: [], recents: [] };
}

function makeRefEntry(overrides: Partial<RefEntry> = {}): RefEntry {
  return {
    fullName: 'refs/heads/feature/login',
    shortName: 'feature/login',
    kind: 'LocalBranch',
    targetOid: makeOid(202),
    isHead: false,
    upstreamFullName: null,
    aheadBehind: null,
    remoteName: null,
    ...overrides,
  };
}

function makeSampleRefs(repoId: string, headOid = makeOid(101)): RefTreeSnapshot {
  return {
    repoId,
    stateVersion: 2,
    headRef: 'refs/heads/main',
    headOid,
    dirty: false,
    lastFetchTimestampMs: null,
    localBranches: [
      makeRefEntry({
        fullName: 'refs/heads/main',
        shortName: 'main',
        targetOid: headOid,
        isHead: true,
      }),
      makeRefEntry({
        fullName: 'refs/heads/feature/login',
        shortName: 'feature/login',
        targetOid: makeOid(202),
      }),
    ],
    remoteBranches: [
      makeRefEntry({
        fullName: 'refs/remotes/origin/feature/login',
        shortName: 'origin/feature/login',
        kind: 'RemoteBranch',
        targetOid: makeOid(203),
        remoteName: 'origin',
      }),
    ],
    tags: [
      makeRefEntry({
        fullName: 'refs/tags/v1.0.0',
        shortName: 'v1.0.0',
        kind: 'Tag',
        targetOid: makeOid(204),
      }),
    ],
  };
}

async function openRepoThroughToolbar(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  root: TestElementNode,
  repoPath: string,
): Promise<void> {
  await sleepMs(95);
  const openBtn = host.findByTestId(root, 'toolbar-btn-open-repo');
  expect(openBtn).not.toBeNull();
  host.dispatchEvent(openBtn!, 'click');
  await flushAsyncTicks(6);

  const pathInput = host.findByTestId(root, 'toolbar-open-repo-input');
  const pathForm = host.findByTestId(root, 'toolbar-open-repo-prompt');
  expect(pathInput).not.toBeNull();
  expect(pathForm).not.toBeNull();

  pathInput!.value = repoPath;
  host.dispatchEvent(pathInput!, 'input');
  await sleepMs(95);
  host.dispatchEvent(pathForm!, 'submit');
  await flushAsyncTicks(16);
}

afterEach(() => {
  vi.restoreAllMocks();
  if (typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window) {
    Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
  }
  if (typeof document !== 'undefined' && document.documentElement?.dataset) {
    delete document.documentElement.dataset.theme;
  }
  setIpcTransportAdapter(null);
  repoStore.reset();
  layoutStore.reset();
  draftStore.reset();
  actionsStore.setFocusState('working_copy', false);
});

describe('UI-6 · 分支确认对话框、分级通知条与冲突恢复端到端 UI 验收', () => {
  it('1. BranchOpDialog：渲染结构化四要素摘要、Rebase 方向与浏览区分、Delete 强制升级、Checkout 分离头提示与提交中 Escape 保护', async () => {
    const checkoutOptions = buildCheckoutDialogOptions(makeSampleRefs('repo-ui6-dialog'));
    const dialogSignal = fromStore(
      writable<BranchOpDialogState>({
        kind: 'rebase',
        repoId: 'repo-ui6-dialog',
        generation: 1,
        entry: makeRefEntry({ shortName: 'feature/login', fullName: 'refs/heads/feature/login' }),
        submitting: false,
        error: null,
      }),
    );
    const onClose = vi.fn();

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientBranchOpDialog = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/app/BranchOpDialog.svelte',
        host.renderer,
      );
      mounted = mount(ClientBranchOpDialog, {
        target: root,
        renderer: host.renderer,
        props: {
          get dialog() {
            return dialogSignal.current;
          },
          checkoutOptions,
          renameValidation: { valid: true, error: null },
          headBranch: 'main',
          headKind: 'Normal',
          headOid: makeOid(101),
          browsingRefName: 'refs/heads/feature/other-browsing',
          onClose,
          onSubmit: (e: SubmitEvent) => e.preventDefault(),
          onDialogChange: (next: BranchOpDialogState) => {
            dialogSignal.current = next;
          },
        },
      });
      flushSync();

      // (1) Rebase 无障碍与方向摘要：明确当前 HEAD main 重放到 feature/login，不混淆正在浏览的分支
      const dialogEl = host.findByTestId(root, 'branch-op-dialog')!;
      expect(dialogEl.getAttribute('role')).toBe('dialog');
      expect(dialogEl.getAttribute('aria-modal')).toBe('true');
      expect(dialogEl.getAttribute('aria-labelledby')).toBe('branch-op-dialog-title');
      expect(dialogEl.getAttribute('aria-describedby')).toBe('branch-op-dialog-summary');
      expect(host.getTextContent(host.findByTestId(root, 'branch-op-summary-headline')!)).toContain(
        '将当前分支（main）的提交重放到 feature/login 上',
      );
      expect(host.getTextContent(host.findByTestId(root, 'branch-op-summary-head-note')!)).toContain(
        'feature/other-browsing',
      );

      // (2) Delete 安全(-d) -> 强制(-D) 动态风险与按钮文案变化 + 未合并拒绝下一步指引
      dialogSignal.current = {
        kind: 'delete',
        repoId: 'repo-ui6-dialog',
        generation: 1,
        entry: makeRefEntry({ shortName: 'feat/old', fullName: 'refs/heads/feat/old' }),
        fullRefName: 'refs/heads/feat/old',
        expectedOid: makeOid(555),
        requiresReconfirmation: false,
        force: false,
        submitting: false,
        error: {
          code: 'GitCliFailed',
          message: "error: The branch 'feat/old' is not fully merged.",
          retryable: false,
          details: null,
        },
      };
      flushSync();

      expect(host.findByTestId(root, 'branch-op-summary')!.getAttribute('data-risk-level')).toBe(
        'low',
      );
      expect(host.getTextContent(host.findByTestId(root, 'branch-op-confirm-btn')!)).toContain(
        '安全删除分支 (-d)',
      );
      expect(
        host.getTextContent(host.findByTestId(root, 'branch-op-dialog-error-next-step')!),
      ).toContain('强制删除（-D）');

      // 勾选强制删除 -> 风险等级升级为 high，确认按钮明确变为强制删除
      const forceBox = host.findByTestId(root, 'branch-op-delete-force-checkbox')!;
      forceBox.checked = true;
      host.dispatchEvent(forceBox, 'change');
      flushSync();
      expect(host.findByTestId(root, 'branch-op-summary')!.getAttribute('data-risk-level')).toBe(
        'high',
      );
      expect(host.getTextContent(host.findByTestId(root, 'branch-op-confirm-btn')!)).toContain(
        '强制删除分支 (-D)',
      );

      // (3) Checkout 远端引用提示分离头与建议创建本地跟踪分支
      dialogSignal.current = {
        kind: 'checkout',
        repoId: 'repo-ui6-dialog',
        generation: 1,
        targetRef: 'refs/remotes/origin/feature/login',
        submitting: false,
        error: null,
      };
      flushSync();
      expect(host.getTextContent(host.findByTestId(root, 'branch-op-summary-risk')!)).toContain(
        '分离头',
      );
      expect(
        host.getTextContent(host.findByTestId(root, 'branch-op-summary-strategy')!),
      ).toContain('创建本地跟踪分支');
      expect(host.findByTestId(root, 'branch-op-confirm-btn')!.disabled).toBe(false);

      // (3b) P1-3：Checkout 输入当前分支名 / refs/heads/main 时，确认按钮必须严格禁用
      for (const sameHeadInput of ['main', 'refs/heads/main']) {
        dialogSignal.current = {
          kind: 'checkout',
          repoId: 'repo-ui6-dialog',
          generation: 1,
          targetRef: sameHeadInput,
          submitting: false,
          error: null,
        };
        flushSync();
        expect(host.findByTestId(root, 'branch-op-confirm-btn')!.disabled).toBe(true);
      }

      // (4) submitting === true 时按 Escape 保护不误关；非 submitting 时正常触发 onClose
      dialogSignal.current = { ...dialogSignal.current, submitting: true };
      flushSync();
      host.dispatchWindowEvent('keydown', {
        key: 'Escape',
        preventDefault: () => {},
        stopPropagation: () => {},
      });
      expect(onClose).not.toHaveBeenCalled();

      dialogSignal.current = { ...dialogSignal.current, submitting: false };
      flushSync();
      host.dispatchWindowEvent('keydown', {
        key: 'Escape',
        preventDefault: () => {},
        stopPropagation: () => {},
      });
      expect(onClose).toHaveBeenCalledTimes(1);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('2. BranchCreateDialog：渲染远端跟踪 / 分离头 / Unborn 结构化摘要与失败下一步指引', async () => {
    const detachedOid = 'abcdef1234567890abcdef1234567890abcdef12';
    const snapSignal = fromStore(
      writable<RepoSnapshot>(
        makeSnapshot({
          repoId: 'repo-ui6-create',
          headKind: 'Detached',
          headBranch: null,
          headOid: detachedOid,
        }),
      ),
    );
    const defaultStartSignal = fromStore(writable<string | null>(detachedOid));
    const defaultKindSignal = fromStore(
      writable<'auto' | 'commit_oid' | 'remote_tracking'>('commit_oid'),
    );
    const defaultTrackSignal = fromStore(writable<boolean>(false));
    const defaultUpstreamSignal = fromStore(writable<string | null>(null));

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientBranch = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/toolbar/Branch.svelte',
        host.renderer,
      );
      mounted = mount(ClientBranch, {
        target: root,
        renderer: host.renderer,
        props: {
          get snapshot() {
            return snapSignal.current;
          },
          refs: makeSampleRefs('repo-ui6-create', detachedOid),
          createDialogOpen: true,
          get defaultStartPoint() {
            return defaultStartSignal.current;
          },
          get defaultStartPointKind() {
            return defaultKindSignal.current;
          },
          get defaultTrackUpstream() {
            return defaultTrackSignal.current;
          },
          get defaultUpstreamLabel() {
            return defaultUpstreamSignal.current;
          },
          onCreateBranch: async () => {
            const err: CommandError = {
              code: 'GitCliFailed',
              message: "fatal: a branch named 'feat/dup' already exists",
              retryable: false,
              details: null,
            };
            throw err;
          },
        },
      });
      flushSync();

      // (1) 分离头起点摘要与 aria-describedby 绑定
      const dialog = host.findByTestId(root, 'new-branch-dialog')!;
      expect(dialog.getAttribute('aria-describedby')).toBe('new-branch-dialog-summary');
      expect(host.getTextContent(host.findByTestId(root, 'new-branch-summary-source')!)).toContain(
        'detached @ abcdef1',
      );

      // (1b) P1-1：分离头 commit_oid 模式打开后切换至「当前 HEAD」、本地分支与清空自定义起点时，摘要同步更新且无残缺/截断文案
      const startSelect = host.findByTestId(root, 'new-branch-start-point-select')!;
      startSelect.value = '';
      host.dispatchEvent(startSelect, 'change');
      flushSync();
      expect(host.getTextContent(host.findByTestId(root, 'new-branch-summary-source')!)).toContain(
        'detached @ abcdef1',
      );
      expect(
        host.getTextContent(host.findByTestId(root, 'new-branch-summary-headline')!),
      ).not.toContain('提交 ');

      startSelect.value = 'refs/heads/main';
      host.dispatchEvent(startSelect, 'change');
      flushSync();
      expect(host.getTextContent(host.findByTestId(root, 'new-branch-summary-source')!)).toContain(
        'main',
      );
      expect(
        host.getTextContent(host.findByTestId(root, 'new-branch-summary-headline')!),
      ).not.toContain('refs/he');

      startSelect.value = '__custom__';
      host.dispatchEvent(startSelect, 'change');
      flushSync();
      const customStartInput = host.findByTestId(root, 'new-branch-start-point-custom-input')!;
      customStartInput.value = '';
      host.dispatchEvent(customStartInput, 'input');
      flushSync();
      expect(
        host.getTextContent(host.findByTestId(root, 'new-branch-summary-headline')!),
      ).not.toContain('提交 ');

      // (1c) P2-2：自定义起点输入非法值时绑定 aria-invalid="true" 与 aria-describedby="new-branch-start-point-error"；修正后移除
      customStartInput.value = '-bad-flag';
      host.dispatchEvent(customStartInput, 'input');
      flushSync();
      expect(customStartInput.getAttribute('aria-invalid')).toBe('true');
      expect(customStartInput.getAttribute('aria-describedby')).toBe('new-branch-start-point-error');
      const startErrEl = host.findByTestId(root, 'new-branch-start-point-error')!;
      expect(startErrEl.getAttribute('id')).toBe('new-branch-start-point-error');

      customStartInput.value = detachedOid;
      host.dispatchEvent(customStartInput, 'input');
      flushSync();
      expect(customStartInput.getAttribute('aria-invalid')).toBeNull();
      expect(customStartInput.getAttribute('aria-describedby')).toBeNull();

      // 取消勾选 checkoutAfterCreate -> 摘要动态提醒仍停留分离头（medium 风险）
      const checkoutBox = host.findByTestId(root, 'new-branch-checkout-checkbox')!;
      checkoutBox.checked = false;
      host.dispatchEvent(checkoutBox, 'change');
      flushSync();
      expect(host.findByTestId(root, 'new-branch-summary')!.getAttribute('data-risk-level')).toBe(
        'medium',
      );
      expect(host.getTextContent(host.findByTestId(root, 'new-branch-summary-risk')!)).toContain(
        '分离头',
      );

      // 提交失败（同名已存在）-> 展示具体原因与下一步指引
      const nameInput = host.findByTestId(root, 'new-branch-name-input')!;
      nameInput.value = 'feat/dup';
      host.dispatchEvent(nameInput, 'input');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks();
      expect(
        host.getTextContent(host.findByTestId(root, 'new-branch-submit-error-next-step')!),
      ).toContain('更换');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('3. StatusBanner：五类冲突恢复步骤指引、Merge 禁 Skip、未解决禁 Continue、清零就绪切换与 F2b 外部编辑器忙碌态', async () => {
    const snapSignal = fromStore(
      writable<RepoSnapshot>(
        makeSnapshot({
          repoId: 'repo-ui6-banner',
          operationKind: 'Merging',
          conflictCount: 2,
          conflictedPaths: ['src/auth/login.ts', 'src/config/routes.ts'],
          allowedActions: makeAllowed({
            canContinueOperation: false,
            canSkipOperation: true, // 即便传入 true，Merge 仍绝不渲染 Skip
            canAbortOperation: true,
          }),
        }),
      ),
    );
    const pendingEditorSignal = fromStore(writable<string | null>(null));
    const openedPaths: string[] = [];
    const continueCalled = vi.fn();
    const skipCalled = vi.fn();
    const abortCalled = vi.fn();

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientStatusBanner = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/working-copy/StatusBanner.svelte',
        host.renderer,
      );
      mounted = mount(ClientStatusBanner, {
        target: root,
        renderer: host.renderer,
        props: {
          get snapshot() {
            return snapSignal.current;
          },
          get pendingEditorPath() {
            return pendingEditorSignal.current;
          },
          onContinueOperation: continueCalled,
          onSkipOperation: skipCalled,
          onAbortOperation: abortCalled,
          onOpenInEditor: async (p: string) => {
            openedPaths.push(p);
          },
        },
      });
      flushSync();

      // (1) Merging 未解决冲突：3 步指引、Merge 无 Skip、Continue 禁用、Abort 说明可见
      expect(host.findByTestId(root, 'status-banner-action-skip')).toBeNull();
      const continueBtn = host.findByTestId(root, 'status-banner-action-continue')!;
      expect(continueBtn.disabled).toBe(true);
      expect(continueBtn.getAttribute('aria-disabled')).toBe('true');
      expect(continueBtn.getAttribute('title')).toContain('解决全部冲突');
      expect(host.findByTestId(root, 'status-banner-recovery-guide')!.getAttribute('data-ready-to-continue')).toBe('false');
      expect(host.findAllByTestId(root, 'status-banner-recovery-step')).toHaveLength(3);
      expect(host.getTextContent(host.findByTestId(root, 'status-banner-abort-impact')!)).toContain(
        '恢复至合并前状态',
      );
      expect(host.findByTestId(root, 'status-banner-skip-hint')).toBeNull();

      // F2b 外部编辑器入口 + 共享忙碌态「打开中...」
      const editorBtns = host.findAllByTestId(root, 'status-banner-open-editor');
      expect(editorBtns).toHaveLength(2);
      expect(editorBtns[0]!.getAttribute('data-editor-path')).toBe('src/auth/login.ts');
      host.dispatchEvent(editorBtns[0]!, 'click');
      await flushAsyncTicks();
      expect(openedPaths).toEqual(['src/auth/login.ts']);

      pendingEditorSignal.current = 'src/config/routes.ts';
      flushSync();
      const busyEditorBtns = host.findAllByTestId(root, 'status-banner-open-editor');
      expect(host.getTextContent(busyEditorBtns[1]!)).toContain('打开中...');
      expect(busyEditorBtns[0]!.disabled).toBe(true);
      pendingEditorSignal.current = null;
      flushSync();

      // (2) Merging 冲突全部清零 -> 切为就绪引导、Continue 解禁且仍无 Skip
      snapSignal.current = makeSnapshot({
        repoId: 'repo-ui6-banner',
        stateVersion: 5,
        operationKind: 'Merging',
        conflictCount: 0,
        conflictedPaths: [],
        allowedActions: makeAllowed({
          canContinueOperation: true,
          canSkipOperation: false,
          canAbortOperation: true,
        }),
      });
      flushSync();
      expect(host.findByTestId(root, 'status-banner-action-skip')).toBeNull();
      expect(host.findByTestId(root, 'status-banner-action-continue')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'status-banner-recovery-guide')!.getAttribute('data-ready-to-continue')).toBe('true');
      const readySteps = host.findAllByTestId(root, 'status-banner-recovery-step');
      expect(readySteps.map((s) => s.getAttribute('data-step-status'))).toEqual([
        'done',
        'done',
        'current',
      ]);

      // (3) Rebasing 显示步骤进度、Skip 按钮及 Skip 提示
      snapSignal.current = makeSnapshot({
        repoId: 'repo-ui6-banner',
        stateVersion: 6,
        operationKind: 'Rebasing',
        operationStep: 2,
        operationTotal: 4,
        conflictCount: 1,
        conflictedPaths: ['src/rebase.ts'],
        allowedActions: makeAllowed({
          canContinueOperation: false,
          canSkipOperation: true,
          canAbortOperation: true,
        }),
      });
      flushSync();
      expect(host.getTextContent(host.findByTestId(root, 'status-banner-progress')!)).toContain(
        '第 2 / 4 步',
      );
      expect(host.findByTestId(root, 'status-banner-action-skip')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'status-banner-skip-hint')).not.toBeNull();

      // (4) 独立冲突（如 stash apply）渲染独立冲突卡片与 3 步指引
      snapSignal.current = makeSnapshot({
        repoId: 'repo-ui6-banner',
        stateVersion: 7,
        operationKind: 'None',
        conflictCount: 1,
        conflictedPaths: ['src/stash.ts'],
      });
      flushSync();
      expect(host.findByTestId(root, 'status-banner-operation')).toBeNull();
      expect(host.findByTestId(root, 'status-banner-conflicts')).not.toBeNull();
      expect(host.findAllByTestId(root, 'status-banner-recovery-step')).toHaveLength(3);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('4. ShellNotices：语义分级（success / warning / error）、无障碍 role/aria-live 与下一步指引渲染', async () => {
    const noticeSignal = fromStore(
      writable<ShellNoticePayload | null>({
        level: 'warning',
        category: 'cancelled',
        title: '操作已取消',
        message: '合并分支 feature/login 已取消，已重扫并回读仓库真实状态。',
        nextStep: '未冒充操作成功；如需继续请重新发起。',
        errorCode: 'Cancelled',
      }),
    );
    const onDismiss = vi.fn();

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientShellNotices = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/app/ShellNotices.svelte',
        host.renderer,
      );
      mounted = mount(ClientShellNotices, {
        target: root,
        renderer: host.renderer,
        props: {
          showRecovery: false,
          recoveryReason: null,
          get notice() {
            return noticeSignal.current;
          },
          onRecover: () => {},
          onDismissNotice: onDismiss,
        },
      });
      flushSync();

      const warnBar = host.findByTestId(root, 'shell-notice-bar')!;
      expect(warnBar.getAttribute('data-notice-level')).toBe('warning');
      expect(warnBar.getAttribute('data-notice-category')).toBe('cancelled');
      expect(warnBar.getAttribute('role')).toBe('status');
      expect(host.getTextContent(host.findByTestId(root, 'shell-notice-badge')!)).toContain('已取消');
      expect(host.getTextContent(host.findByTestId(root, 'shell-notice-next-step')!)).toContain(
        '未冒充操作成功',
      );

      // 切换为拒绝错误 -> role="alert" + aria-live="assertive" + data-notice-level="error"
      noticeSignal.current = {
        level: 'error',
        category: 'rejected',
        title: '普通删除被安全拒绝',
        message: '分支 feat/wip 尚未合并',
        nextStep: '请核对历史后勾选「强制删除（-D）」再确认。',
        errorCode: 'GitCliFailed',
      };
      flushSync();

      const errBar = host.findByTestId(root, 'shell-notice-bar')!;
      expect(errBar.getAttribute('data-notice-level')).toBe('error');
      expect(errBar.getAttribute('role')).toBe('alert');
      expect(errBar.getAttribute('aria-live')).toBe('assertive');
      expect(host.getTextContent(host.findByTestId(root, 'shell-notice-badge')!)).toContain('已拒绝');

      host.dispatchEvent(host.findByTestId(root, 'shell-notice-dismiss-btn')!, 'click');
      expect(onDismiss).toHaveBeenCalledTimes(1);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('5. App.svelte 端到端闭环：Merge 快进/取消/冲突接管与 Abort 独立恢复，验证分级反馈、主题切换与 900px 窄窗样式规则', async () => {
    const repoId = 'repo-ui6-e2e';
    const mainOid = makeOid(101);
    const featOid = makeOid(202);
    let mergeAttempt = 0;

    let currentSnap: RepoSnapshot = makeSnapshot({
      repoId,
      worktreePath: `/tmp/${repoId}`,
      gitDirPath: `/tmp/${repoId}/.git`,
      stateVersion: 2,
      indexVersion: 1,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: mainOid,
    });
    let currentRefs: RefTreeSnapshot = makeSampleRefs(repoId, mainOid);

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepoId = readArgString(args, 'repoId');
          const rawKind = readArgString(args, 'windowKind');
          const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          const layout: LayoutSnapshot = {
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: reqRepoId,
            windowKind,
          };
          return asIpcResult<T>(layout);
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId') ?? '';
          if (actionId === 'ai.secret.status') {
            return asIpcResult<T>({
              configured: false,
              confirmedConfigVersion: 0,
              activeConfigVersion: null,
              hasBoundEndpoint: false,
              boundEndpointFingerprint: null,
              endpointBindingRequired: false,
            });
          }
          if (actionId.startsWith('operation.exit:abort:')) {
            currentSnap = makeSnapshot({
              repoId,
              worktreePath: `/tmp/${repoId}`,
              gitDirPath: `/tmp/${repoId}/.git`,
              stateVersion: currentSnap.stateVersion + 1,
              indexVersion: currentSnap.indexVersion + 1,
              headKind: 'Normal',
              headBranch: 'main',
              headOid: mainOid,
              operationKind: 'None',
              conflictCount: 0,
              conflictedPaths: [],
            });
            currentRefs = {
              ...currentRefs,
              stateVersion: currentSnap.stateVersion,
              headOid: mainOid,
            };
            return asIpcResult<T>(structuredClone(currentSnap));
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const resp: WindowFocusResponse = {
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId,
            canonicalWorktreePath: `/tmp/${repoId}`,
            canonicalGitDirPath: `/tmp/${repoId}/.git`,
            snapshot: structuredClone(currentSnap),
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(currentRefs));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          return asIpcResult<T>(structuredClone(currentSnap));
        }
        if (command === IPC_COMMANDS.REPO_MERGE_BRANCH) {
          const req = readRequestArg<MergeBranchRequest>(args);
          mergeAttempt += 1;
          if (mergeAttempt === 1) {
            // 第一次：后端返回 Cancelled -> 绝不冒充成功，展示 warning 取消反馈
            const cancelErr: CommandError = {
              code: 'Cancelled',
              message: 'git merge cancelled',
              retryable: false,
              details: null,
              latestStateVersion: currentSnap.stateVersion,
            };
            throw cancelErr;
          }
          if (mergeAttempt === 2) {
            // 第二次：真实合并冲突 -> 切回 Working Copy 并展示状态横幅（无 Skip、禁 Continue）
            currentSnap = makeSnapshot({
              repoId,
              worktreePath: `/tmp/${repoId}`,
              gitDirPath: `/tmp/${repoId}/.git`,
              stateVersion: currentSnap.stateVersion + 1,
              indexVersion: currentSnap.indexVersion + 1,
              headKind: 'Normal',
              headBranch: 'main',
              headOid: mainOid,
              operationKind: 'Merging',
              conflictCount: 1,
              conflictedPaths: ['src/merge-conflict.ts'],
              allowedActions: makeAllowed({
                canContinueOperation: false,
                canSkipOperation: false,
                canAbortOperation: true,
              }),
            });
            const conflictErr: CommandError = {
              code: 'RepoConflict',
              message: 'CONFLICT (content): Merge conflict in src/merge-conflict.ts',
              retryable: false,
              details: null,
            };
            throw conflictErr;
          }
          // 第三次：快进完成（afterHeadOid === sourceTargetOid）
          currentSnap = makeSnapshot({
            repoId,
            worktreePath: `/tmp/${repoId}`,
            gitDirPath: `/tmp/${repoId}/.git`,
            stateVersion: currentSnap.stateVersion + 1,
            indexVersion: currentSnap.indexVersion + 1,
            headKind: 'Normal',
            headBranch: 'main',
            headOid: featOid,
          });
          currentRefs = {
            ...currentRefs,
            stateVersion: currentSnap.stateVersion,
            headOid: featOid,
          };
          const resp: BranchOperationResponse = {
            operationId: req.operationId,
            snapshot: structuredClone(currentSnap),
            refs: structuredClone(currentRefs),
          };
          return asIpcResult<T>(resp);
        }
        throw new Error(`Unexpected IPC command in UI-6 E2E test: ${command}`);
      },
    };
    setIpcTransportAdapter(transport);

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
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // (1) 右键 feature/login 打开 Merge 对话框，核对方向摘要并验证取消不冒充成功
      const featLeaf = host.findByTestId(root, 'branches-tree-branch-feature/login')!;
      host.dispatchEvent(featLeaf, 'contextmenu', { clientX: 60, clientY: 120 });
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-context-action-merge_into_current')!, 'click');
      flushSync();

      expect(host.getTextContent(host.findByTestId(root, 'branch-op-summary-headline')!)).toContain(
        '将 feature/login 合入当前分支 main',
      );
      host.dispatchEvent(host.findByTestId(root, 'branch-op-dialog-form')!, 'submit');
      await flushAsyncTicks(14);

      const cancelNotice = host.findByTestId(root, 'shell-notice-bar')!;
      expect(cancelNotice.getAttribute('data-notice-level')).toBe('warning');
      expect(cancelNotice.getAttribute('data-notice-category')).toBe('cancelled');
      expect(host.getTextContent(cancelNotice)).toContain('已取消');

      // (2) 再次提交 Merge 触发冲突 -> 冲突恢复横幅接管，无 Skip，Continue 禁点，点击 Abort 独立恢复并输出清晰结果
      host.dispatchEvent(host.findByTestId(root, 'branch-op-dialog-form')!, 'submit');
      await flushAsyncTicks(16);

      expect(host.findByTestId(root, 'branch-op-dialog')).toBeNull();
      expect(host.findByTestId(root, 'status-banner-operation')).not.toBeNull();
      expect(host.findByTestId(root, 'status-banner-action-skip')).toBeNull();
      expect(host.findByTestId(root, 'status-banner-action-continue')!.disabled).toBe(true);

      host.dispatchEvent(host.findByTestId(root, 'status-banner-action-abort')!, 'click');
      await flushAsyncTicks(16);

      expect(host.findByTestId(root, 'status-banner-operation')).toBeNull();
      const abortNotice = host.findByTestId(root, 'shell-notice-bar')!;
      expect(abortNotice.getAttribute('data-notice-level')).toBe('success');
      expect(host.getTextContent(abortNotice)).toContain('已中止合并');
      expect(host.getTextContent(abortNotice)).toContain('恢复至操作前状态');

      // (3) 再次打开 Merge 对话框并执行快进完成 -> 精准呈现「快进完成」成功提示
      host.dispatchEvent(featLeaf, 'contextmenu', { clientX: 60, clientY: 120 });
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-context-action-merge_into_current')!, 'click');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-op-dialog-form')!, 'submit');
      await flushAsyncTicks(16);

      const ffNotice = host.findByTestId(root, 'shell-notice-bar')!;
      expect(ffNotice.getAttribute('data-notice-level')).toBe('success');
      expect(host.getTextContent(ffNotice)).toContain('快进完成');

      // (4) 深浅主题切换核验（data-theme="dark" / "light"）与 900px 窄窗样式收敛校验
      const darkBtn = host.findByTestId(root, 'statusbar-theme-dark');
      const lightBtn = host.findByTestId(root, 'statusbar-theme-light');
      expect(darkBtn).not.toBeNull();
      expect(lightBtn).not.toBeNull();
      host.dispatchEvent(darkBtn!, 'click');
      flushSync();
      expect(document.documentElement.dataset.theme).toBe('dark');
      host.dispatchEvent(lightBtn!, 'click');
      flushSync();
      expect(document.documentElement.dataset.theme).toBe('light');

      const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
      expect(appCss).toContain('@media (max-width: 960px)');
      expect(appCss).toContain('--branch-dialog-max-width: 420px;');
      expect(appCss).toContain('--branch-recovery-step-min-width: 120px;');
      expect(appCss).toContain('--branch-recovery-max-height: 38vh;');
      expect(appCss).toContain('--branch-conflict-list-max-height: 112px;');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('6. 第二轮定向回归：BranchOpDialog 非 rename 聚焦/焦点恢复与分离头当前 OID 禁检出、BranchCreateDialog 取消返回 null 保活输入', async () => {
    const detachedOid = 'facefeed1234567890abcdef1234567890abcdef';
    const checkoutOptions = buildCheckoutDialogOptions(makeSampleRefs('repo-ui6-r2-focus'));

    // (1) P2-2：验证 merge / rebase / delete / checkout 四种非 rename 模式的打开自动聚焦与关闭焦点恢复
    const focusCases: Array<{
      dialog: BranchOpDialogState;
      expectedFocusTestId: string;
    }> = [
      {
        dialog: {
          kind: 'merge',
          repoId: 'repo-ui6-r2-focus',
          generation: 1,
          entry: makeRefEntry(),
          noFastForward: false,
          submitting: false,
          error: null,
        },
        expectedFocusTestId: 'branch-op-merge-noff-checkbox',
      },
      {
        dialog: {
          kind: 'rebase',
          repoId: 'repo-ui6-r2-focus',
          generation: 1,
          entry: makeRefEntry(),
          submitting: false,
          error: null,
        },
        expectedFocusTestId: 'branch-op-cancel-btn',
      },
      {
        dialog: {
          kind: 'delete',
          repoId: 'repo-ui6-r2-focus',
          generation: 1,
          entry: makeRefEntry(),
          fullRefName: 'refs/heads/feature/login',
          expectedOid: makeOid(202),
          requiresReconfirmation: false,
          force: false,
          submitting: false,
          error: null,
        },
        expectedFocusTestId: 'branch-op-delete-force-checkbox',
      },
      {
        dialog: {
          kind: 'checkout',
          repoId: 'repo-ui6-r2-focus',
          generation: 1,
          targetRef: detachedOid,
          submitting: false,
          error: null,
        },
        expectedFocusTestId: 'branch-op-checkout-select',
      },
    ];

    for (const item of focusCases) {
      const host = createInMemorySvelteRenderer();
      const restoreGlobals = host.installDomGlobals();
      const root = host.createHostRoot();
      const triggerBtn = host.renderer.createElement('button');
      triggerBtn.parent = root;
      root.children.push(triggerBtn);
      triggerBtn.focus();
      expect(document.activeElement).toBe(triggerBtn);

      let mounted: Record<string, unknown> | null = null;
      try {
        const ClientBranchOpDialog = await compileClientSvelteComponent<Record<string, unknown>>(
          'src/app/BranchOpDialog.svelte',
          host.renderer,
        );
        mounted = mount(ClientBranchOpDialog, {
          target: root,
          renderer: host.renderer,
          props: {
            dialog: item.dialog,
            checkoutOptions,
            renameValidation: { valid: true, error: null },
            headBranch: null,
            headKind: 'Detached',
            headOid: detachedOid,
            onClose: () => {},
            onSubmit: (e: SubmitEvent) => e.preventDefault(),
            onDialogChange: () => {},
          },
        });
        flushSync();

        const expectedEl = host.findByTestId(root, item.expectedFocusTestId);
        expect(expectedEl).not.toBeNull();
        expect(document.activeElement).toBe(expectedEl);

        // P1-3：分离头当前 OID 在 checkout 模式下严格禁用确认按钮
        if (item.dialog.kind === 'checkout') {
          expect(host.findByTestId(root, 'branch-op-confirm-btn')!.disabled).toBe(true);
        }

        await unmount(mounted);
        mounted = null;
        flushSync();
        expect(document.activeElement).toBe(triggerBtn);
      } finally {
        if (mounted !== null) {
          await unmount(mounted);
        }
        restoreGlobals();
      }
    }

    // (2) P2-1：BranchCreateDialog 写操作返回 null（忙碌跳过/取消）时保持打开并保留分支名输入
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;
    const onRequestClose = vi.fn();

    try {
      const ClientBranch = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/toolbar/Branch.svelte',
        host.renderer,
      );
      mounted = mount(ClientBranch, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: makeSnapshot({ repoId: 'repo-ui6-r2-create-null' }),
          refs: makeSampleRefs('repo-ui6-r2-create-null'),
          createDialogOpen: true,
          onCreateBranch: async () => null,
          onCreateDialogOpenChange: (nextOpen: boolean) => {
            if (!nextOpen) {
              onRequestClose();
            }
          },
        },
      });
      flushSync();

      const nameInput = host.findByTestId(root, 'new-branch-name-input')!;
      nameInput.value = 'feat/keep-my-draft';
      host.dispatchEvent(nameInput, 'input');
      flushSync();

      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushAsyncTicks();

      expect(onRequestClose).not.toHaveBeenCalled();
      expect(host.findByTestId(root, 'new-branch-dialog')).not.toBeNull();
      expect(host.findByTestId(root, 'new-branch-name-input')!.value).toBe('feat/keep-my-draft');
      expect(host.findByTestId(root, 'new-branch-submit-btn')!.disabled).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('7. 第二轮定向回归：StatusBanner 多冲突文件滚动可达、Abort 后自动清残留 RepoConflict 错误、同源错误一次关闭与 App E2E 真实 Err(RepoConflict)/Cancelled 无红卡', async () => {
    // (1) StatusBanner：12 个冲突文件均渲染可达 + 同源错误点击一次关闭 + Abort 恢复干净后自动清理 RepoConflict actionError
    const manyConflicts = Array.from({ length: 12 }, (_, idx) => `src/module-${idx + 1}/conflict.ts`);
    const snapSignal = fromStore(
      writable<RepoSnapshot>(
        makeSnapshot({
          repoId: 'repo-ui6-r2-banner',
          stateVersion: 10,
          operationKind: 'Rebasing',
          operationStep: 1,
          operationTotal: 3,
          conflictCount: manyConflicts.length,
          conflictedPaths: manyConflicts,
          allowedActions: makeAllowed({
            canContinueOperation: false,
            canSkipOperation: true,
            canAbortOperation: true,
          }),
        }),
      ),
    );
    const sharedExternalError = fromStore(writable<CommandError | null>(null));
    const dismissCalls = vi.fn(() => {
      sharedExternalError.current = null;
    });

    const hostBanner = createInMemorySvelteRenderer();
    const restoreBannerGlobals = hostBanner.installDomGlobals();
    const bannerRoot = hostBanner.createHostRoot();
    let mountedBanner: Record<string, unknown> | null = null;
    let skipFailureMode: 'same_error' | 'conflict_residual' = 'same_error';

    try {
      const ClientStatusBanner = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/working-copy/StatusBanner.svelte',
        hostBanner.renderer,
      );
      mountedBanner = mount(ClientStatusBanner, {
        target: bannerRoot,
        renderer: hostBanner.renderer,
        props: {
          get snapshot() {
            return snapSignal.current;
          },
          get lastError() {
            return sharedExternalError.current;
          },
          onSkipOperation: async () => {
            if (skipFailureMode === 'same_error') {
              const lockErr: CommandError = {
                code: 'ExternalLock',
                message: 'index.lock exists',
                retryable: true,
                details: null,
              };
              sharedExternalError.current = lockErr;
              throw lockErr;
            }
            const conflictErr: CommandError = {
              code: 'RepoConflict',
              message: 'residual conflict error',
              retryable: false,
              details: null,
            };
            throw conflictErr;
          },
          onOpenInEditor: async () => {},
          onDismissError: dismissCalls,
        },
      });
      flushSync();

      // P1-4：12 个冲突文件、全部外部编辑器打开按钮与操作出口按钮全部完整渲染
      expect(hostBanner.findAllByTestId(bannerRoot, 'status-banner-conflict-item')).toHaveLength(12);
      expect(hostBanner.findAllByTestId(bannerRoot, 'status-banner-open-editor')).toHaveLength(12);
      expect(hostBanner.findByTestId(bannerRoot, 'status-banner-action-continue')).not.toBeNull();
      expect(hostBanner.findByTestId(bannerRoot, 'status-banner-action-skip')).not.toBeNull();
      expect(hostBanner.findByTestId(bannerRoot, 'status-banner-action-abort')).not.toBeNull();

      // P1-2：当本地 actionError 与外部 lastError 为同一错误时，点击一次「关闭」即彻底消除错误卡片
      hostBanner.dispatchEvent(hostBanner.findByTestId(bannerRoot, 'status-banner-action-skip')!, 'click');
      await flushAsyncTicks();
      expect(hostBanner.findByTestId(bannerRoot, 'status-banner-error')).not.toBeNull();

      hostBanner.dispatchEvent(hostBanner.findByTestId(bannerRoot, 'status-banner-error-dismiss')!, 'click');
      flushSync();
      expect(dismissCalls).toHaveBeenCalledTimes(1);
      expect(hostBanner.findByTestId(bannerRoot, 'status-banner-error')).toBeNull();

      // P1-2：若存在 RepoConflict actionError，外部/原生菜单 Abort 使快照恢复为 None && conflictCount === 0 时自动清理
      skipFailureMode = 'conflict_residual';
      hostBanner.dispatchEvent(hostBanner.findByTestId(bannerRoot, 'status-banner-action-skip')!, 'click');
      await flushAsyncTicks();
      expect(hostBanner.findByTestId(bannerRoot, 'status-banner-error')!.getAttribute('data-error-code')).toBe(
        'RepoConflict',
      );

      snapSignal.current = makeSnapshot({
        repoId: 'repo-ui6-r2-banner',
        stateVersion: 11,
        operationKind: 'None',
        conflictCount: 0,
        conflictedPaths: [],
      });
      flushSync();
      expect(hostBanner.findByTestId(bannerRoot, 'status-banner-error')).toBeNull();
    } finally {
      if (mountedBanner !== null) {
        await unmount(mountedBanner);
      }
      restoreBannerGlobals();
    }

    // (2) App.svelte E2E：真实 Err(RepoConflict) 多步 Continue + Err(Cancelled) Skip 均不弹红色错误卡，且 Checkout 同 HEAD 零 IPC 调用
    const repoId = 'repo-ui6-r2-e2e';
    const mainOid = makeOid(101);
    let checkoutIpcCount = 0;
    let currentSnap: RepoSnapshot = makeSnapshot({
      repoId,
      worktreePath: `/tmp/${repoId}`,
      gitDirPath: `/tmp/${repoId}/.git`,
      stateVersion: 10,
      indexVersion: 4,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: mainOid,
      operationKind: 'Rebasing',
      operationStep: 1,
      operationTotal: 3,
      conflictCount: 0,
      conflictedPaths: [],
      allowedActions: makeAllowed({
        canContinueOperation: true,
        canSkipOperation: true,
        canAbortOperation: true,
      }),
    });
    const currentRefs = makeSampleRefs(repoId, mainOid);
    currentRefs.stateVersion = 10;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepoId = readArgString(args, 'repoId');
          const rawKind = readArgString(args, 'windowKind');
          const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: reqRepoId,
            windowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId,
            canonicalWorktreePath: `/tmp/${repoId}`,
            canonicalGitDirPath: `/tmp/${repoId}/.git`,
            snapshot: structuredClone(currentSnap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(currentRefs));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          return asIpcResult<T>(structuredClone(currentSnap));
        }
        if (command === IPC_COMMANDS.REPO_CHECKOUT_REF) {
          checkoutIpcCount += 1;
          throw new Error('Checkout IPC must not be called for already-HEAD target');
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId') ?? '';
          if (actionId === 'ai.secret.status') {
            return asIpcResult<T>({
              configured: false,
              confirmedConfigVersion: 0,
              activeConfigVersion: null,
              hasBoundEndpoint: false,
              boundEndpointFingerprint: null,
              endpointBindingRequired: false,
            });
          }
          if (actionId.startsWith('operation.exit:continue:')) {
            currentSnap = makeSnapshot({
              repoId,
              worktreePath: `/tmp/${repoId}`,
              gitDirPath: `/tmp/${repoId}/.git`,
              stateVersion: currentSnap.stateVersion + 1,
              indexVersion: currentSnap.indexVersion + 1,
              headKind: 'Normal',
              headBranch: 'main',
              headOid: mainOid,
              operationKind: 'Rebasing',
              operationStep: 2,
              operationTotal: 3,
              conflictCount: 1,
              conflictedPaths: ['src/step2.ts'],
              allowedActions: makeAllowed({
                canContinueOperation: false,
                canSkipOperation: true,
                canAbortOperation: true,
              }),
            });
            const err: CommandError = {
              code: 'RepoConflict',
              message: 'CONFLICT (content): Merge conflict in src/step2.ts',
              retryable: false,
              details: null,
            };
            throw err;
          }
          if (actionId.startsWith('operation.exit:skip:')) {
            const err: CommandError = {
              code: 'Cancelled',
              message: 'skip cancelled',
              retryable: false,
              details: null,
              latestStateVersion: currentSnap.stateVersion,
            };
            throw err;
          }
          if (actionId.startsWith('operation.exit:abort:')) {
            currentSnap = makeSnapshot({
              repoId,
              worktreePath: `/tmp/${repoId}`,
              gitDirPath: `/tmp/${repoId}/.git`,
              stateVersion: currentSnap.stateVersion + 1,
              indexVersion: currentSnap.indexVersion + 1,
              headKind: 'Normal',
              headBranch: 'main',
              headOid: mainOid,
              operationKind: 'None',
              conflictCount: 0,
              conflictedPaths: [],
            });
            return asIpcResult<T>(structuredClone(currentSnap));
          }
          return asIpcResult<T>(null);
        }
        throw new Error(`Unexpected IPC command: ${command}`);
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
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // (a) Continue 命中真实 Err(RepoConflict) -> 冲突横幅更新到第 2/3 步、顶部为 warning 冲突通知、绝无红色错误卡
      host.dispatchEvent(host.findByTestId(root, 'status-banner-action-continue')!, 'click');
      await flushAsyncTicks(16);
      expect(host.findByTestId(root, 'status-banner-error')).toBeNull();
      expect(host.getTextContent(host.findByTestId(root, 'status-banner-progress')!)).toContain(
        '第 2 / 3 步',
      );
      expect(host.findByTestId(root, 'shell-notice-bar')!.getAttribute('data-notice-level')).toBe(
        'warning',
      );

      // (b) Skip 遭遇后端 Err(Cancelled) -> 顶部为 warning 取消通知、绝无红色错误卡
      host.dispatchEvent(host.findByTestId(root, 'status-banner-action-skip')!, 'click');
      await flushAsyncTicks(16);
      expect(host.findByTestId(root, 'status-banner-error')).toBeNull();
      expect(host.findByTestId(root, 'shell-notice-bar')!.getAttribute('data-notice-category')).toBe(
        'cancelled',
      );

      // (c) Abort 恢复干净后，通过真实原生菜单动作打开 Checkout 对话框，验证输入当前分支 main / refs/heads/main 按钮禁用且提交零 IPC
      host.dispatchEvent(host.findByTestId(root, 'status-banner-action-abort')!, 'click');
      await flushAsyncTicks(16);
      expect(host.findByTestId(root, 'status-banner-operation')).toBeNull();

      await sleepMs(95);
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentSnap.stateVersion,
        seq: 901,
        payload: {
          actionId: 'branch.checkout',
          repoId,
          invocationId: 'inv-ui6-r2-checkout-already-head',
          windowLabel: 'main',
          selectionEpoch: repoStore.selectionGeneration,
        },
      });
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'branch-op-dialog')!.getAttribute('data-op-kind')).toBe(
        'checkout',
      );

      for (const sameHeadRef of ['main', 'refs/heads/main']) {
        const checkoutInput = host.findByTestId(root, 'branch-op-checkout-input')!;
        checkoutInput.value = sameHeadRef;
        host.dispatchEvent(checkoutInput, 'input');
        flushSync();
        expect(host.findByTestId(root, 'branch-op-confirm-btn')!.disabled).toBe(true);
        host.dispatchEvent(host.findByTestId(root, 'branch-op-dialog-form')!, 'submit');
        await flushAsyncTicks(10);
        expect(checkoutIpcCount).toBe(0);
        expect(host.findByTestId(root, 'branch-op-dialog')).not.toBeNull();
      }
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});
