// Milestone 2 Wave 1B（20C.3）界面与壳层端到端回归测试：
// - 真实挂载 UndoPreview.svelte 验证加载、预览错误、影响范围新旧对比、外部二次修改勾选覆盖、硬阻断禁用、取消/Esc 零写入与无障碍属性；
// - 真实挂载生产 App.svelte 验证工具栏撤销入口、原生菜单同步、严格文本焦点优先（input/textarea/contenteditable 不拦截 Cmd/Ctrl+Z）、
//   非输入焦点触发预览、Cmd+Shift+Z/Ctrl+Y 不拦截原生重做、StaleState 自动重拉预览并重置覆盖勾选，以及切仓/关仓隔离。

import { afterEach, describe, expect, it, vi } from 'vitest';
import { TAURI_ACTION_EVENT_NAME } from '$lib/actions';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  emitLocalIpcEvent,
  setIpcTransportAdapter,
  type AppBootstrapResponse,
  type CommandError,
  type RepoSnapshot,
} from '$lib/ipc';
import type {
  BookmarkStoreSnapshot,
  RefTreeSnapshot,
  WindowFocusResponse,
} from '$lib/ipc_m11';
import {
  UNDO_REVALIDATION_TOKEN_PREFIX,
  type ExecuteUndoRequest,
  type ExecuteUndoResponse,
  type UndoEntrySummary,
  type UndoPreviewRequest,
  type UndoPreviewResponse,
  type UndoStateRequest,
  type UndoStateResponse,
} from '$lib/ipc_m2';
import { draftStore } from '$stores/draft.svelte';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import { undoStore } from '$stores/undo.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  mount,
  unmount,
  type TestElementNode,
} from './a-shared';

const TOKEN_A = `${UNDO_REVALIDATION_TOKEN_PREFIX}${'a1b2c3d4'.repeat(8)}`;
const TOKEN_B = `${UNDO_REVALIDATION_TOKEN_PREFIX}${'5e6f7a8b'.repeat(8)}`;
const TOKEN_BLOCKED = `${UNDO_REVALIDATION_TOKEN_PREFIX}${'99887766'.repeat(8)}`;

function asIpcResult<T>(value: unknown): T {
  return value as T;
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
  return seed.toString(16).padStart(40, 'b');
}

function makeMockBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-test',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-m2-w1b-ui-app-data',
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
  const repoId = overrides.repoId ?? 'repo-w1b-a';
  return {
    repoId,
    worktreePath: `/tmp/${repoId}`,
    gitDirPath: `/tmp/${repoId}/.git`,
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
    files: [
      {
        repoPath: 'src/app.ts',
        displayPath: 'src/app.ts',
        oldPath: null,
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
        isConflicted: false,
      },
    ],
    allowedActions: {
      hasStagedChanges: false,
      canCommit: false,
      canStage: true,
      canUnstage: false,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    },
    ...overrides,
  };
}

function makeRefs(repoId: string, headOid: string, stateVersion: number): RefTreeSnapshot {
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
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
    ],
    remoteBranches: [],
    tags: [],
  };
}

function makeTopEntry(overrides: Partial<UndoEntrySummary> = {}): UndoEntrySummary {
  return {
    entryId: 'undo-entry-101',
    repoId: 'repo-w1b-a',
    actionKind: 'FileDiscard',
    summary: '丢弃文件「src/app.ts」更改',
    createdAtMs: 1_730_000_200_000,
    affectedPaths: ['src/app.ts'],
    affectedRefs: ['HEAD', 'refs/heads/main'],
    ...overrides,
  };
}

function makePreview(
  overrides: Partial<UndoPreviewResponse> = {},
): UndoPreviewResponse {
  return {
    repoId: 'repo-w1b-a',
    entryId: 'undo-entry-101',
    actionKind: 'FileDiscard',
    summary: '丢弃文件「src/app.ts」更改',
    createdAtMs: 1_730_000_200_000,
    scopeItems: [
      {
        kind: 'Head',
        target: 'HEAD',
        currentValue: 'main @ 22222222',
        restoreTargetValue: 'main @ 11111111',
        description: '恢复分支引用指向',
      },
      {
        kind: 'WorktreeFile',
        target: 'src/app.ts',
        currentValue: '常规文件（144 字节）',
        restoreTargetValue: '常规文件（128 字节）',
        description: '恢复工作区文件「src/app.ts」至丢弃前内容',
      },
    ],
    hasExternalChanges: false,
    externalChanges: [],
    canExecute: true,
    blockingReason: null,
    requiresOverwriteConfirmation: false,
    revalidationToken: TOKEN_A,
    observedStateVersion: 10,
    observedIndexVersion: 3,
    ...overrides,
  };
}

function createDeferred<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** 构造可模拟真实浏览器 window/document 焦点（与内存渲染节点 el.focus() 同步）与键盘事件分发的测试环境 */
function installMockWindowAndDocument(options?: {
  platform?: 'macos' | 'windows';
  host?: ReturnType<typeof createInMemorySvelteRenderer>;
}) {
  const listeners = new Map<string, Set<(event: KeyboardEvent) => void>>();
  let currentActiveElement: TestElementNode | null = null;
  let restoreHostGlobals: (() => void) | null = null;

  if (options?.host !== undefined) {
    restoreHostGlobals = options.host.installDomGlobals();
    const baseWindow = globalThis.window;
    const origAdd = baseWindow.addEventListener.bind(baseWindow);
    const origRemove = baseWindow.removeEventListener.bind(baseWindow);
    baseWindow.addEventListener = ((
      type: string,
      cb: EventListenerOrEventListenerObject,
      opts?: boolean | AddEventListenerOptions,
    ) => {
      if (typeof cb === 'function') {
        let set = listeners.get(type);
        if (!set) {
          set = new Set();
          listeners.set(type, set);
        }
        set.add(cb as (event: KeyboardEvent) => void);
      }
      origAdd(type, cb, opts);
    }) as typeof baseWindow.addEventListener;
    baseWindow.removeEventListener = ((
      type: string,
      cb: EventListenerOrEventListenerObject,
      opts?: boolean | EventListenerOptions,
    ) => {
      if (typeof cb === 'function') {
        listeners.get(type)?.delete(cb as (event: KeyboardEvent) => void);
      }
      origRemove(type, cb, opts);
    }) as typeof baseWindow.removeEventListener;
  } else {
    const mockWindow = {
      innerWidth: 1280,
      addEventListener(type: string, cb: (event: KeyboardEvent) => void) {
        let set = listeners.get(type);
        if (!set) {
          set = new Set();
          listeners.set(type, set);
        }
        set.add(cb);
      },
      removeEventListener(type: string, cb: (event: KeyboardEvent) => void) {
        listeners.get(type)?.delete(cb);
      },
      matchMedia: () => ({
        matches: false,
        addEventListener: () => {},
        removeEventListener: () => {},
      }),
    };

    const mockDocument = {
      get activeElement() {
        return currentActiveElement;
      },
      hasFocus: () => true,
      documentElement: {
        dataset: {} as Record<string, string>,
        removeAttribute: () => {},
      },
    };

    vi.stubGlobal('window', mockWindow);
    vi.stubGlobal('document', mockDocument);
  }

  const isMac = (options?.platform ?? 'macos') === 'macos';
  const mockNavigator = {
    platform: isMac ? 'MacIntel' : 'Win32',
    userAgent: isMac
      ? 'Mozilla/5.0 (Macintosh; Intel Mac OS X 14_5)'
      : 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)',
  };

  vi.stubGlobal('navigator', mockNavigator);

  function getActiveElement(): TestElementNode | null {
    if (options?.host !== undefined) {
      const active: unknown = document.activeElement;
      return active !== null && typeof active === 'object'
        ? (active as TestElementNode)
        : null;
    }
    return currentActiveElement;
  }

  function dispatchWindowKeyDown(init: {
    key: string;
    code: string;
    metaKey?: boolean;
    ctrlKey?: boolean;
    shiftKey?: boolean;
    altKey?: boolean;
    target?: TestElementNode | null;
  }): { prevented: boolean } {
    let prevented = false;
    const resolvedTarget: unknown = init.target ?? getActiveElement() ?? null;
    const event = {
      key: init.key,
      code: init.code,
      metaKey: init.metaKey ?? false,
      ctrlKey: init.ctrlKey ?? false,
      shiftKey: init.shiftKey ?? false,
      altKey: init.altKey ?? false,
      repeat: false,
      isComposing: false,
      target: resolvedTarget as EventTarget | null,
      get defaultPrevented() {
        return prevented;
      },
      preventDefault() {
        prevented = true;
      },
      stopPropagation() {},
    } as KeyboardEvent;

    for (const cb of [...(listeners.get('keydown') ?? [])]) {
      cb(event);
    }
    return { prevented };
  }

  function setActiveElement(el: TestElementNode | null): void {
    currentActiveElement = el;
    if (options?.host !== undefined) {
      options.host.setActiveElement(el);
    }
    for (const cb of [...(listeners.get('focusin') ?? [])]) {
      cb({} as KeyboardEvent);
    }
  }

  function cleanup(): void {
    restoreHostGlobals?.();
    restoreHostGlobals = null;
  }

  return {
    getActiveElement,
    setActiveElement,
    dispatchWindowKeyDown,
    cleanup,
  };
}

function collectText(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  node: TestElementNode | null,
): string {
  if (!node) {
    return '';
  }
  return host.getTextContent(node).replace(/\s+/g, ' ').trim();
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

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  setIpcTransportAdapter(null);
  undoStore.reset();
  repoStore.reset();
  draftStore.reset();
  layoutStore.reset();
});

describe('20C.3 UndoPreview.svelte 组件渲染、状态分流与取消安全', () => {
  it('覆盖加载中、预览错误、硬阻断禁用、外部二次修改显式勾选确认、常规执行及取消/Esc 零写入', async () => {
    const env = installMockWindowAndDocument({ platform: 'macos' });
    const host = createInMemorySvelteRenderer();
    const UndoPreview = await compileClientSvelteComponent(
      'src/components/working-copy/UndoPreview.svelte',
      host.renderer,
    );

    const onConfirm = vi.fn();
    const onCancel = vi.fn();
    const onRefreshPreview = vi.fn();
    const onOverwriteChange = vi.fn();

    // 1. 加载中态：展示骨架提示且禁用确认按钮
    const root1 = host.createHostRoot();
    const m1 = mount(UndoPreview, {
      target: root1,
      renderer: host.renderer,
      props: {
        open: true,
        repoName: 'turret',
        headBranch: 'main',
        topEntry: makeTopEntry(),
        previewLoading: true,
        preview: null,
        previewError: null,
        executing: false,
        executeError: null,
        overwriteConfirmed: false,
        onOverwriteConfirmedChange: onOverwriteChange,
        onConfirm,
        onRefreshPreview,
        onCancel,
      },
    });
    flushSync();

    const dialog1 = host.findByTestId(root1, 'undo-preview-dialog')!;
    expect(dialog1.getAttribute('role')).toBe('dialog');
    expect(dialog1.getAttribute('aria-modal')).toBe('true');
    expect(dialog1.getAttribute('aria-labelledby')).toBe('undo-preview-title');
    expect(host.findByTestId(root1, 'undo-preview-loading')).not.toBeNull();
    expect(host.findByTestId(root1, 'undo-preview-confirm-btn')!.disabled).toBe(true);
    await unmount(m1);

    // 2. 预览错误态（空栈）：展示错误与重试/关闭按钮
    const root2 = host.createHostRoot();
    const m2 = mount(UndoPreview, {
      target: root2,
      renderer: host.renderer,
      props: {
        open: true,
        previewLoading: false,
        preview: null,
        previewError: {
          code: 'InvalidInput',
          message: '当前仓库没有可撤销的本地操作。',
          retryable: false,
          details: null,
        } satisfies CommandError,
        executing: false,
        executeError: null,
        overwriteConfirmed: false,
        onOverwriteConfirmedChange: onOverwriteChange,
        onConfirm,
        onRefreshPreview,
        onCancel,
      },
    });
    flushSync();
    expect(
      collectText(host, host.findByTestId(root2, 'undo-preview-error')),
    ).toContain('没有可撤销的本地操作');
    host.dispatchEvent(host.findByTestId(root2, 'undo-preview-retry-btn')!, 'click');
    expect(onRefreshPreview).toHaveBeenCalledTimes(1);
    expect(host.findByTestId(root2, 'undo-preview-confirm-btn')!.disabled).toBe(true);
    await unmount(m2);

    // 3. 硬阻断态（canExecute=false）：展示阻断原因、不渲染覆盖勾选、永久禁用确认
    const root3 = host.createHostRoot();
    const m3 = mount(UndoPreview, {
      target: root3,
      renderer: host.renderer,
      props: {
        open: true,
        previewLoading: false,
        preview: makePreview({
          canExecute: false,
          blockingReason: '当前仓库存在未解决的合并冲突，禁止通用撤销。',
          requiresOverwriteConfirmation: false,
          hasExternalChanges: true,
          externalChanges: [
            {
              kind: 'RepoOperationActive',
              target: '仓库状态',
              description: '仓库处于 Merging 状态',
            },
          ],
          revalidationToken: TOKEN_BLOCKED,
        }),
        previewError: null,
        executing: false,
        executeError: null,
        overwriteConfirmed: true,
        onOverwriteConfirmedChange: onOverwriteChange,
        onConfirm,
        onRefreshPreview,
        onCancel,
      },
    });
    flushSync();
    expect(
      collectText(host, host.findByTestId(root3, 'undo-preview-blocking-reason')),
    ).toContain('未解决的合并冲突');
    expect(host.findByTestId(root3, 'undo-preview-overwrite-checkbox')).toBeNull();
    const blockedConfirmBtn = host.findByTestId(root3, 'undo-preview-confirm-btn')!;
    expect(blockedConfirmBtn.disabled).toBe(true);
    host.dispatchEvent(blockedConfirmBtn, 'click');
    expect(onConfirm).not.toHaveBeenCalled();
    await unmount(m3);

    // 4. 外部二次修改需显式勾选确认覆盖：展示影响范围新旧值、外部二改清单；未勾选禁用，勾选后启用；Esc/取消零写入
    const extPreview = makePreview({
      canExecute: true,
      requiresOverwriteConfirmation: true,
      hasExternalChanges: true,
      externalChanges: [
        {
          kind: 'WorktreeFileModified',
          target: 'src/app.ts',
          expectedPostWriteValue: '96 字节',
          actualCurrentValue: '144 字节',
          description: '文件在丢弃后被外部再次修改',
        },
      ],
    });

    const root4 = host.createHostRoot();
    const m4 = mount(UndoPreview, {
      target: root4,
      renderer: host.renderer,
      props: {
        open: true,
        repoName: 'turret',
        headBranch: 'main',
        topEntry: makeTopEntry(),
        previewLoading: false,
        preview: extPreview,
        previewError: null,
        executing: false,
        executeError: null,
        overwriteConfirmed: false,
        onOverwriteConfirmedChange: onOverwriteChange,
        onConfirm,
        onRefreshPreview,
        onCancel,
      },
    });
    flushSync();

    expect(
      collectText(host, host.findByTestId(root4, 'undo-preview-summary')),
    ).toContain('丢弃文件更改 (Discard File)');
    expect(host.findByTestId(root4, 'undo-scope-group-refs')).not.toBeNull();
    expect(host.findByTestId(root4, 'undo-scope-group-worktree')).not.toBeNull();
    expect(
      collectText(host, host.findByTestId(root4, 'undo-preview-scope-list')),
    ).toContain('常规文件（144 字节）');
    expect(
      collectText(host, host.findByTestId(root4, 'undo-preview-scope-list')),
    ).toContain('常规文件（128 字节）');
    expect(
      collectText(host, host.findByTestId(root4, 'undo-preview-external-list')),
    ).toContain('工作区文件已被修改');

    const confirmDisabledBtn = host.findByTestId(root4, 'undo-preview-confirm-btn')!;
    expect(confirmDisabledBtn.disabled).toBe(true);
    expect(collectText(host, confirmDisabledBtn)).toContain('确认覆盖并撤销');

    const checkbox = host.findByTestId(root4, 'undo-preview-overwrite-checkbox')!;
    checkbox.checked = true;
    host.dispatchEvent(checkbox, 'change', { currentTarget: checkbox });
    expect(onOverwriteChange).toHaveBeenCalledWith(true);

    // Esc 与取消按钮仅关闭预览，绝不触发 onConfirm
    const escRes = env.dispatchWindowKeyDown({ key: 'Escape', code: 'Escape' });
    expect(escRes.prevented).toBe(true);
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onConfirm).not.toHaveBeenCalled();

    host.dispatchEvent(host.findByTestId(root4, 'undo-preview-cancel-btn')!, 'click');
    expect(onCancel).toHaveBeenCalledTimes(2);
    expect(onConfirm).not.toHaveBeenCalled();
    await unmount(m4);

    // 5. 勾选确认后可触发 onConfirm；执行中锁定取消与 Esc
    const root5 = host.createHostRoot();
    const m5 = mount(UndoPreview, {
      target: root5,
      renderer: host.renderer,
      props: {
        open: true,
        previewLoading: false,
        preview: extPreview,
        previewError: null,
        executing: false,
        executeError: null,
        overwriteConfirmed: true,
        onOverwriteConfirmedChange: onOverwriteChange,
        onConfirm,
        onRefreshPreview,
        onCancel,
      },
    });
    flushSync();
    const confirmEnabledBtn = host.findByTestId(root5, 'undo-preview-confirm-btn')!;
    expect(confirmEnabledBtn.disabled).toBe(false);
    host.dispatchEvent(confirmEnabledBtn, 'click');
    expect(onConfirm).toHaveBeenCalledTimes(1);
    await unmount(m5);

    const root6 = host.createHostRoot();
    const cancelCountBeforeExec = onCancel.mock.calls.length;
    const m6 = mount(UndoPreview, {
      target: root6,
      renderer: host.renderer,
      props: {
        open: true,
        previewLoading: false,
        preview: extPreview,
        previewError: null,
        executing: true,
        executeError: null,
        overwriteConfirmed: true,
        onOverwriteConfirmedChange: onOverwriteChange,
        onConfirm,
        onRefreshPreview,
        onCancel,
      },
    });
    flushSync();
    expect(host.findByTestId(root6, 'undo-preview-cancel-btn')!.disabled).toBe(true);
    expect(host.findByTestId(root6, 'undo-preview-confirm-btn')!.disabled).toBe(true);
    env.dispatchWindowKeyDown({ key: 'Escape', code: 'Escape' });
    expect(onCancel.mock.calls.length).toBe(cancelCountBeforeExec);
    await unmount(m6);
  });

  it('W1B-R1-P1-05 / P2-04 / P2-05：覆盖文案不夸大范围且空引用不补当前分支；保留连续空格并转义特殊路径；执行中聚焦 tabindex=-1 容器并保持 Tab 循环与焦点恢复', async () => {
    const host = createInMemorySvelteRenderer();
    const env = installMockWindowAndDocument({ platform: 'macos', host });
    try {
      const UndoPreview = await compileClientSvelteComponent(
        'src/components/working-copy/UndoPreview.svelte',
        host.renderer,
      );

      // 模拟打开前获得焦点的外部触发按钮
      const triggerBtn = host.renderer.createElement('button');
      host.renderer.setAttribute(triggerBtn, 'data-testid', 'external-trigger-btn');
      const outerHost = host.createHostRoot();
      host.renderer.insert(outerHost, triggerBtn, null);
      triggerBtn.focus();
      expect(env.getActiveElement()).toBe(triggerBtn);

      const worktreePreview = makePreview({
        actionKind: 'FileDiscard',
        scopeItems: [
          {
            kind: 'WorktreeFile',
            target: 'src/a  b.txt',
            currentValue: '10 字节',
            restoreTargetValue: '20 字节',
            description: '恢复含连续空格的工作区文件',
          },
          {
            kind: 'WorktreeFile',
            target: 'src/line\nbreak\tfile.txt',
            currentValue: '10 字节',
            restoreTargetValue: '20 字节',
            description: '恢复含换行与制表符的工作区文件',
          },
        ],
        hasExternalChanges: true,
        requiresOverwriteConfirmation: true,
        externalChanges: [
          {
            kind: 'IndexModified',
            target: 'index_only.txt',
            description: '外部向暂存区加入了无关文件 index_only.txt',
          },
        ],
      });
      const worktreeTopEntry = makeTopEntry({
        actionKind: 'FileDiscard',
        affectedPaths: ['src/a  b.txt'],
        affectedRefs: [],
      });

      const root = host.createHostRoot();
      let executingState = false;
      const mounted = mount(UndoPreview, {
        target: root,
        renderer: host.renderer,
        props: {
          open: true,
          repoName: 'turret',
          headBranch: 'main',
          topEntry: worktreeTopEntry,
          previewLoading: false,
          preview: worktreePreview,
          previewError: null,
          get executing() {
            return executingState;
          },
          executeError: null,
          overwriteConfirmed: false,
          onOverwriteConfirmedChange: () => {},
          onConfirm: () => {},
          onRefreshPreview: () => {},
          onCancel: () => {},
        },
      });
      flushSync();

      // 1. P1-05：空引用列表不自动补入当前分支 main；覆盖文案不夸大范围
      expect(host.findByTestId(root, 'undo-preview-related-refs')).toBeNull();
      const leadText = collectText(
        host,
        host.findByTestId(root, 'undo-preview-external-lead'),
      );
      expect(leadText).not.toContain('继续撤销将用原操作前快照覆盖这些改动');
      expect(leadText).toContain('撤销影响范围');
      const overwriteLabelText = collectText(
        host,
        host.findByTestId(root, 'undo-preview-overwrite-confirm-label'),
      );
      expect(overwriteLabelText).toContain(
        '我已核对上述变化，允许撤销操作覆盖恢复范围内的改动。',
      );

      // 2. P2-05：保留连续空格原文并对换行、制表符做可辨识转义
      const scopeTargets = root.querySelectorAll('[data-testid="undo-scope-target"]');
      expect(scopeTargets).toHaveLength(2);
      expect(host.getTextContent(scopeTargets[0])).toBe('src/a  b.txt');
      expect(host.getTextContent(scopeTargets[1])).toBe(
        'src/line\\nbreak\\tfile.txt',
      );

      // 3. P2-04：对话框具备 tabindex=-1，打开后焦点落在取消按钮，Tab 循环被约束在对话框内
      const dialog = host.findByTestId(root, 'undo-preview-dialog')!;
      expect(dialog.getAttribute('tabindex')).toBe('-1');
      const cancelBtn = host.findByTestId(root, 'undo-preview-cancel-btn')!;
      expect(env.getActiveElement()).toBe(cancelBtn);

      // 末元素（cancelBtn，此时 confirmBtn 禁用）按 Tab 应循环回到首个可聚焦元素（closeBtn）
      const closeBtn = host.findByTestId(root, 'undo-preview-close-btn')!;
      const tabFromLast = env.dispatchWindowKeyDown({ key: 'Tab', code: 'Tab' });
      expect(tabFromLast.prevented).toBe(true);
      expect(env.getActiveElement()).toBe(closeBtn);

      // 首元素按 Shift+Tab 回到末元素 cancelBtn
      const shiftTabFromFirst = env.dispatchWindowKeyDown({
        key: 'Tab',
        code: 'Tab',
        shiftKey: true,
      });
      expect(shiftTabFromFirst.prevented).toBe(true);
      expect(env.getActiveElement()).toBe(cancelBtn);

      // 卸载关闭后焦点恢复至打开前触发元素 triggerBtn
      await unmount(mounted);
      expect(env.getActiveElement()).toBe(triggerBtn);

      // 4. P2-04：执行中所有控件均禁用时，主动聚焦 dialogEl（tabindex=-1），按 Tab 焦点不逸出
      const execRoot = host.createHostRoot();
      executingState = true;
      const execMounted = mount(UndoPreview, {
        target: execRoot,
        renderer: host.renderer,
        props: {
          open: true,
          previewLoading: false,
          preview: worktreePreview,
          previewError: null,
          executing: true,
          executeError: null,
          overwriteConfirmed: true,
          onOverwriteConfirmedChange: () => {},
          onConfirm: () => {},
          onRefreshPreview: () => {},
          onCancel: () => {},
        },
      });
      flushSync();
      const execDialog = host.findByTestId(execRoot, 'undo-preview-dialog')!;
      expect(execDialog.getAttribute('tabindex')).toBe('-1');
      expect(env.getActiveElement()).toBe(execDialog);
      const tabDuringExec = env.dispatchWindowKeyDown({ key: 'Tab', code: 'Tab' });
      expect(tabDuringExec.prevented).toBe(true);
      expect(env.getActiveElement()).toBe(execDialog);
      await unmount(execMounted);
    } finally {
      env.cleanup();
    }
  });
});

describe('20C.3 生产主壳 App.svelte 端到端接线、文本焦点优先与 StaleState 闭环', () => {
  async function mountAppWithUndoMock(options: {
    platform: 'macos' | 'windows';
    initialSnapshot?: RepoSnapshot;
    undoStateByRepo?: Record<string, UndoStateResponse>;
    onGetUndoState?: (
      req: UndoStateRequest,
    ) => Promise<UndoStateResponse> | UndoStateResponse;
    onPreview?: (req: UndoPreviewRequest) => Promise<UndoPreviewResponse> | UndoPreviewResponse;
    onExecute?: (req: ExecuteUndoRequest) => Promise<ExecuteUndoResponse> | ExecuteUndoResponse;
    onCommit?: (req: Record<string, unknown>) => Promise<RepoSnapshot> | RepoSnapshot;
    onGetSnapshot?: (repoId: string) => Promise<RepoSnapshot> | RepoSnapshot;
    useHostFocus?: boolean;
  }) {
    const host = createInMemorySvelteRenderer();
    const env = installMockWindowAndDocument({
      platform: options.platform,
      host: options.useHostFocus ? host : undefined,
    });
    const App = await compileClientSvelteComponent('src/App.svelte', host.renderer);

    const initialSnap = options.initialSnapshot ?? makeSnapshot({ repoId: 'repo-w1b-a' });
    let latestSnap = initialSnap;
    const undoStates: Record<string, UndoStateResponse> = {
      [initialSnap.repoId]: {
        repoId: initialSnap.repoId,
        canUndo: true,
        stackDepth: 2,
        maxStackDepth: 50,
        topEntry: makeTopEntry({ repoId: initialSnap.repoId }),
      },
      ...(options.undoStateByRepo ?? {}),
    };

    const stateCalls: UndoStateRequest[] = [];
    const previewCalls: UndoPreviewRequest[] = [];
    const executeCalls: ExecuteUndoRequest[] = [];
    const menuSyncPayloads: Array<{
      items: Array<{ id: string; enabled: boolean }>;
    }> = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        switch (command) {
          case IPC_COMMANDS.PING: {
            const req = readRequestArg<{ nonce?: string }>(args);
            return asIpcResult<T>({
              pong: 'pong',
              nonce: req?.nonce ?? 'test',
              serverTimeMs: Date.now(),
              platform: options.platform,
            });
          }
          case IPC_COMMANDS.APP_BOOTSTRAP:
            return asIpcResult<T>({
              ...makeMockBootstrap(),
              platform: options.platform,
            });
          case IPC_COMMANDS.LAYOUT_LOAD:
            return asIpcResult<T>({ ...DEFAULT_MAIN_LAYOUT });
          case IPC_COMMANDS.LAYOUT_SAVE:
            return asIpcResult<T>({ saved: true });
          case IPC_COMMANDS.BOOKMARKS_LIST:
            return asIpcResult<T>(makeEmptyBookmarks());
          case IPC_COMMANDS.REPO_GET_SNAPSHOT: {
            const targetRepoId =
              typeof args?.repoId === 'string' ? args.repoId : latestSnap.repoId;
            if (options.onGetSnapshot) {
              latestSnap = await options.onGetSnapshot(targetRepoId);
              return asIpcResult<T>(latestSnap);
            }
            return asIpcResult<T>(latestSnap);
          }
          case IPC_COMMANDS.REPO_LIST_REFS:
            return asIpcResult<T>(
              makeRefs(
                latestSnap.repoId,
                latestSnap.headOid ?? makeOid(100),
                latestSnap.stateVersion,
              ),
            );
          case IPC_COMMANDS.REPO_LIST_REMOTES:
            return asIpcResult<T>({
              repoId: latestSnap.repoId,
              stateVersion: latestSnap.stateVersion,
              remotes: [],
            });
          case IPC_COMMANDS.REPO_LIST_TAGS:
            return asIpcResult<T>({
              repoId: latestSnap.repoId,
              stateVersion: latestSnap.stateVersion,
              tags: [],
            });
          case IPC_COMMANDS.REPO_GET_DIFF:
            return asIpcResult<T>({
              repoId: latestSnap.repoId,
              repoPath: 'src/app.ts',
              displayPath: 'src/app.ts',
              basis: 'Unstaged',
              ignoreWhitespace: false,
              stateVersion: latestSnap.stateVersion,
              indexVersion: latestSnap.indexVersion,
              kind: 'Text',
              hunks: [],
              totalLines: 0,
              totalBytes: 0,
              isSummaryOnly: false,
            });
          case IPC_COMMANDS.REPO_COMMIT: {
            const req = readRequestArg<Record<string, unknown>>(args);
            if (options.onCommit) {
              latestSnap = await options.onCommit(req);
              return asIpcResult<T>(latestSnap);
            }
            latestSnap = makeSnapshot({
              repoId: latestSnap.repoId,
              stateVersion: latestSnap.stateVersion + 1,
              indexVersion: latestSnap.indexVersion + 1,
            });
            return asIpcResult<T>(latestSnap);
          }
          case IPC_COMMANDS.REPO_GET_UNDO_STATE: {
            const req = readRequestArg<UndoStateRequest>(args);
            stateCalls.push(req);
            if (options.onGetUndoState) {
              return asIpcResult<T>(await options.onGetUndoState(req));
            }
            const found = undoStates[req.repoId] ?? {
              repoId: req.repoId,
              canUndo: false,
              stackDepth: 0,
              maxStackDepth: 50,
              topEntry: null,
            };
            return asIpcResult<T>(structuredClone(found));
          }
          case IPC_COMMANDS.REPO_PREVIEW_UNDO: {
            const req = readRequestArg<UndoPreviewRequest>(args);
            previewCalls.push(req);
            if (options.onPreview) {
              return asIpcResult<T>(await options.onPreview(req));
            }
            return asIpcResult<T>(makePreview({ repoId: req.repoId }));
          }
          case IPC_COMMANDS.REPO_EXECUTE_UNDO: {
            const req = readRequestArg<ExecuteUndoRequest>(args);
            executeCalls.push(req);
            if (options.onExecute) {
              return asIpcResult<T>(await options.onExecute(req));
            }
            return asIpcResult<T>({
              operationId: req.operationId,
              undoneEntryId: req.entryId,
              actionKind: 'FileDiscard',
              summary: '丢弃文件「src/app.ts」更改',
              overwroteExternalChanges: req.allowOverwriteExternalChanges === true,
              snapshot: makeSnapshot({
                repoId: req.repoId,
                stateVersion: req.expectedStateVersion + 1,
                indexVersion: (req.expectedIndexVersion ?? 3) + 1,
              }),
              remainingUndoCount: 0,
              nextUndoEntry: null,
            } satisfies ExecuteUndoResponse);
          }
          case IPC_COMMANDS.ACTION_DISPATCH: {
            const actionId = typeof args?.actionId === 'string' ? args.actionId : '';
            if (actionId.startsWith('menu.sync:')) {
              menuSyncPayloads.push(
                JSON.parse(actionId.slice('menu.sync:'.length)) as {
                  items: Array<{ id: string; enabled: boolean }>;
                },
              );
              return asIpcResult<T>({ accepted: true });
            }
            if (actionId.startsWith('dialog.pick_directory:')) {
              return asIpcResult<T>({
                status: 'unsupported',
              });
            }
            return asIpcResult<T>({ accepted: true });
          }
          case IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO: {
            const resp: WindowFocusResponse = {
              outcome: 'OpenedNew',
              windowLabel: 'main',
              repoId: initialSnap.repoId,
              canonicalWorktreePath: initialSnap.worktreePath,
              canonicalGitDirPath: initialSnap.gitDirPath,
              snapshot: initialSnap,
            };
            return asIpcResult<T>(resp);
          }
          default:
            return asIpcResult<T>({});
        }
      },
    });

    const root = host.createHostRoot();
    const mounted = mount(App, {
      target: root,
      renderer: host.renderer,
      props: {
        windowLabel: 'main',
      },
    });
    await flushAsyncTicks(18);
    await openRepoThroughToolbar(host, root, initialSnap.worktreePath);
    await flushAsyncTicks(14);

    return {
      env,
      host,
      root,
      mounted,
      stateCalls,
      previewCalls,
      executeCalls,
      menuSyncPayloads,
      undoStates,
      setLatestSnapshot(snap: RepoSnapshot) {
        latestSnap = snap;
      },
    };
  }

  it('macOS 下输入框/textarea/contenteditable 按 Cmd+Z 不拦截且不触发仓库撤销，非输入框触发预览，Cmd+Shift+Z 绝不拦截', async () => {
    const ctx = await mountAppWithUndoMock({ platform: 'macos' });
    try {
      // 工具栏撤销按钮可见、启用并展示当前可撤销摘要 tooltip
      const undoBtn = ctx.host.findByTestId(ctx.root, 'toolbar-btn-undo');
      expect(undoBtn).not.toBeNull();
      expect(undoBtn!.disabled).toBe(false);
      expect(undoBtn!.getAttribute('title')).toContain('丢弃文件「src/app.ts」更改');

      // 原生菜单同步包含 edit.undo=true 且不包含 edit.redo
      const latestMenu = ctx.menuSyncPayloads[ctx.menuSyncPayloads.length - 1];
      expect(latestMenu?.items.find((i) => i.id === 'edit.undo')?.enabled).toBe(true);
      expect(latestMenu?.items.find((i) => i.id === 'edit.redo')).toBeUndefined();

      // 1. Composer <input> 聚焦按 Cmd+Z：不 preventDefault，不触发仓库撤销
      const subjectInput = ctx.host.findByTestId(ctx.root, 'composer-subject-input')!;
      expect(subjectInput).not.toBeNull();
      ctx.env.setActiveElement(subjectInput);
      const inputUndo = ctx.env.dispatchWindowKeyDown({
        key: 'z',
        code: 'KeyZ',
        metaKey: true,
        target: subjectInput,
      });
      await flushAsyncTicks(8);
      expect(inputUndo.prevented).toBe(false);
      expect(ctx.previewCalls).toHaveLength(0);
      expect(ctx.executeCalls).toHaveLength(0);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).toBeNull();

      // 2. Composer <textarea> 聚焦按 Cmd+Z：不 preventDefault，不触发仓库撤销
      const bodyTextarea = ctx.host.findByTestId(ctx.root, 'composer-body-input')!;
      expect(bodyTextarea).not.toBeNull();
      ctx.env.setActiveElement(bodyTextarea);
      const textareaUndo = ctx.env.dispatchWindowKeyDown({
        key: 'z',
        code: 'KeyZ',
        metaKey: true,
        target: bodyTextarea,
      });
      await flushAsyncTicks(8);
      expect(textareaUndo.prevented).toBe(false);
      expect(ctx.previewCalls).toHaveLength(0);

      // 3. contenteditable 区域子节点聚焦按 Cmd+Z：不 preventDefault，不触发仓库撤销
      const ceHost = ctx.host.renderer.createElement('div');
      ctx.host.renderer.setAttribute(ceHost, 'contenteditable', 'true');
      const ceInnerSpan = ctx.host.renderer.createElement('span');
      ctx.host.renderer.insert(ceHost, ceInnerSpan, null);
      ctx.env.setActiveElement(ceInnerSpan);
      const ceUndo = ctx.env.dispatchWindowKeyDown({
        key: 'z',
        code: 'KeyZ',
        metaKey: true,
        target: ceInnerSpan,
      });
      await flushAsyncTicks(8);
      expect(ceUndo.prevented).toBe(false);
      expect(ctx.previewCalls).toHaveLength(0);

      // 4. 非输入区域按 Cmd+Shift+Z（Redo）：不 preventDefault，不触发仓库撤销或重做
      const fileListSlot = ctx.host.findByTestId(ctx.root, 'file-list-slot')!;
      ctx.env.setActiveElement(fileListSlot);
      const macRedo = ctx.env.dispatchWindowKeyDown({
        key: 'z',
        code: 'KeyZ',
        metaKey: true,
        shiftKey: true,
        target: fileListSlot,
      });
      await flushAsyncTicks(8);
      expect(macRedo.prevented).toBe(false);
      expect(ctx.previewCalls).toHaveLength(0);
      expect(ctx.executeCalls).toHaveLength(0);

      // 5. 非输入区域按 Cmd+Z：触发只读预览，打开 UndoPreview，按 Esc 安全取消零写入
      const macUndo = ctx.env.dispatchWindowKeyDown({
        key: 'z',
        code: 'KeyZ',
        metaKey: true,
        target: fileListSlot,
      });
      await flushAsyncTicks(12);
      expect(macUndo.prevented).toBe(true);
      expect(ctx.previewCalls).toHaveLength(1);
      expect(ctx.executeCalls).toHaveLength(0);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).not.toBeNull();

      // 预览打开期间再按 Cmd+Z 不重复发起预览
      await sleepMs(90);
      ctx.env.dispatchWindowKeyDown({
        key: 'z',
        code: 'KeyZ',
        metaKey: true,
        target: fileListSlot,
      });
      await flushAsyncTicks(8);
      expect(ctx.previewCalls).toHaveLength(1);

      // 按 Esc 安全关闭预览，绝不调用 repo_execute_undo
      ctx.env.dispatchWindowKeyDown({ key: 'Escape', code: 'Escape' });
      await flushAsyncTicks(8);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).toBeNull();
      expect(ctx.executeCalls).toHaveLength(0);
    } finally {
      await unmount(ctx.mounted);
    }
  });

  it('Windows 下 Ctrl+Z 严格遵循文本焦点优先、Ctrl+Y 不触发仓库重做，且完整走通外部修改 -> StaleState 自动重验 -> 覆盖撤销闭环', async () => {
    let previewStep = 0;
    const ctx = await mountAppWithUndoMock({
      platform: 'windows',
      onPreview: () => {
        previewStep += 1;
        return makePreview({
          repoId: 'repo-w1b-a',
          canExecute: true,
          requiresOverwriteConfirmation: true,
          hasExternalChanges: true,
          externalChanges: [
            {
              kind: 'WorktreeFileModified',
              target: 'src/app.ts',
              expectedPostWriteValue: '96 字节',
              actualCurrentValue: previewStep === 1 ? '144 字节' : '160 字节',
              description:
                previewStep === 1
                  ? '文件在丢弃后已被外部修改'
                  : '重新核验：文件再次被外部修改至 160 字节',
            },
          ],
          revalidationToken: previewStep === 1 ? TOKEN_A : TOKEN_B,
          observedStateVersion: previewStep === 1 ? 10 : 11,
          observedIndexVersion: previewStep === 1 ? 3 : 4,
        });
      },
      onExecute: (req) => {
        if (req.revalidationToken === TOKEN_A) {
          const err: CommandError = {
            code: 'StaleState',
            message: '仓库状态在确认期间已更新为 v11',
            retryable: true,
            details: { latestStateVersion: 11 },
            latestStateVersion: 11,
            latestIndexVersion: 4,
          };
          throw err;
        }
        ctx.undoStates['repo-w1b-a'] = {
          repoId: 'repo-w1b-a',
          canUndo: false,
          stackDepth: 0,
          maxStackDepth: 50,
          topEntry: null,
        };
        return {
          operationId: req.operationId,
          undoneEntryId: req.entryId,
          actionKind: 'FileDiscard',
          summary: '丢弃文件「src/app.ts」更改',
          overwroteExternalChanges: true,
          snapshot: makeSnapshot({
            repoId: 'repo-w1b-a',
            stateVersion: 12,
            indexVersion: 5,
          }),
          remainingUndoCount: 0,
          nextUndoEntry: null,
        };
      },
    });

    try {
      // 1. Windows 输入框内按 Ctrl+Z 与 Ctrl+Y 均不拦截
      const subjectInput = ctx.host.findByTestId(ctx.root, 'composer-subject-input')!;
      ctx.env.setActiveElement(subjectInput);
      expect(
        ctx.env.dispatchWindowKeyDown({
          key: 'z',
          code: 'KeyZ',
          ctrlKey: true,
          target: subjectInput,
        }).prevented,
      ).toBe(false);
      expect(
        ctx.env.dispatchWindowKeyDown({
          key: 'y',
          code: 'KeyY',
          ctrlKey: true,
          target: subjectInput,
        }).prevented,
      ).toBe(false);
      await flushAsyncTicks(6);
      expect(ctx.previewCalls).toHaveLength(0);

      // 2. 非输入区按 Ctrl+Y 不拦截；按 Ctrl+Z 打开撤销预览
      const fileListSlot = ctx.host.findByTestId(ctx.root, 'file-list-slot')!;
      ctx.env.setActiveElement(fileListSlot);
      expect(
        ctx.env.dispatchWindowKeyDown({
          key: 'y',
          code: 'KeyY',
          ctrlKey: true,
          target: fileListSlot,
        }).prevented,
      ).toBe(false);
      expect(ctx.previewCalls).toHaveLength(0);

      expect(
        ctx.env.dispatchWindowKeyDown({
          key: 'z',
          code: 'KeyZ',
          ctrlKey: true,
          target: fileListSlot,
        }).prevented,
      ).toBe(true);
      await flushAsyncTicks(12);
      expect(ctx.previewCalls).toHaveLength(1);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).not.toBeNull();

      // 3. 外部二改场景：未勾选时确认按钮禁用，勾选后提交命中 StaleState
      const confirmBtn1 = ctx.host.findByTestId(ctx.root, 'undo-preview-confirm-btn')!;
      expect(confirmBtn1.disabled).toBe(true);

      const checkbox1 = ctx.host.findByTestId(ctx.root, 'undo-preview-overwrite-checkbox')!;
      checkbox1.checked = true;
      ctx.host.dispatchEvent(checkbox1, 'change', { currentTarget: checkbox1 });
      flushSync();
      expect(confirmBtn1.disabled).toBe(false);

      ctx.host.dispatchEvent(confirmBtn1, 'click');
      await flushAsyncTicks(16);

      // StaleState 后：预览保持打开、展示中文过期提示、自动发起第二次预览拿 TOKEN_B、复选框重置为未勾选
      expect(ctx.executeCalls).toHaveLength(1);
      expect(ctx.executeCalls[0].revalidationToken).toBe(TOKEN_A);
      expect(ctx.previewCalls).toHaveLength(2);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).not.toBeNull();
      expect(
        collectText(
          ctx.host,
          ctx.host.findByTestId(ctx.root, 'undo-preview-stale-notice'),
        ),
      ).toContain('自动重新获取最新撤销预览');
      const checkbox2 = ctx.host.findByTestId(ctx.root, 'undo-preview-overwrite-checkbox')!;
      expect(checkbox2.checked).toBe(false);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-confirm-btn')!.disabled).toBe(
        true,
      );

      // 4. 重新勾选覆盖并提交：携带新令牌 TOKEN_B 成功执行，关闭弹窗、更新快照与工具栏禁用态
      checkbox2.checked = true;
      ctx.host.dispatchEvent(checkbox2, 'change', { currentTarget: checkbox2 });
      flushSync();
      ctx.host.dispatchEvent(
        ctx.host.findByTestId(ctx.root, 'undo-preview-confirm-btn')!,
        'click',
      );
      await flushAsyncTicks(18);

      expect(ctx.executeCalls).toHaveLength(2);
      expect(ctx.executeCalls[1].revalidationToken).toBe(TOKEN_B);
      expect(ctx.executeCalls[1].allowOverwriteExternalChanges).toBe(true);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).toBeNull();
      expect(repoStore.snapshot?.stateVersion).toBe(12);
      expect(ctx.host.findByTestId(ctx.root, 'toolbar-btn-undo')!.disabled).toBe(true);
    } finally {
      await unmount(ctx.mounted);
    }
  });

  it('切仓时自动关闭陈旧撤销预览并切换至目标仓独立状态，绝不执行写入', async () => {
    const ctx = await mountAppWithUndoMock({
      platform: 'macos',
      undoStateByRepo: {
        'repo-w1b-b': {
          repoId: 'repo-w1b-b',
          canUndo: false,
          stackDepth: 0,
          maxStackDepth: 50,
          topEntry: null,
        },
      },
    });
    try {
      // 在仓 A 通过工具栏按钮打开撤销预览
      const undoBtn = ctx.host.findByTestId(ctx.root, 'toolbar-btn-undo')!;
      ctx.host.dispatchEvent(undoBtn, 'click');
      await flushAsyncTicks(12);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).not.toBeNull();

      // 切换到仓 B -> 仓 A 预览立即关闭且绝不调用 repo_execute_undo，按钮转为仓 B 禁用态
      const nextGen = repoStore.selectRepo('repo-w1b-b');
      repoStore.applySnapshot(
        makeSnapshot({ repoId: 'repo-w1b-b', stateVersion: 1, indexVersion: 1 }),
        { generation: nextGen },
      );
      await flushAsyncTicks(14);

      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).toBeNull();
      expect(ctx.executeCalls).toHaveLength(0);
      expect(ctx.host.findByTestId(ctx.root, 'toolbar-btn-undo')!.disabled).toBe(true);
    } finally {
      await unmount(ctx.mounted);
    }
  });

  it('W1B-R1-P0-01：撤销预览打开期间投递真实原生菜单动作（turret:action）严禁打开下层模态框或劫持键盘焦点', async () => {
    const ctx = await mountAppWithUndoMock({
      platform: 'macos',
      useHostFocus: true,
    });
    try {
      // 打开撤销预览，焦点默认停靠在安全取消按钮
      ctx.host.dispatchEvent(
        ctx.host.findByTestId(ctx.root, 'toolbar-btn-undo')!,
        'click',
      );
      await flushAsyncTicks(14);

      const undoDialog = ctx.host.findByTestId(ctx.root, 'undo-preview-dialog');
      const undoCancelBtn = ctx.host.findByTestId(
        ctx.root,
        'undo-preview-cancel-btn',
      );
      expect(undoDialog).not.toBeNull();
      expect(undoCancelBtn).not.toBeNull();
      expect(ctx.env.getActiveElement()).toBe(undoCancelBtn);

      // 原生菜单同步中，会打开新模态或切换上下文的动作均已同步为 disabled
      const latestMenu = ctx.menuSyncPayloads[ctx.menuSyncPayloads.length - 1];
      for (const blockedActionId of [
        'repo.open_quickly',
        'file.clone_repo',
        'file.open_repo',
        'app.settings',
        'window.bookmarks',
        'view.history',
      ]) {
        expect(
          latestMenu?.items.find((item) => item.id === blockedActionId)?.enabled,
        ).toBe(false);
      }

      // 依次投递真实原生菜单事件 turret:action（模拟迟到菜单事件绕过禁用态场景）
      let seq = 1001;
      for (const actionId of [
        'repo.open_quickly',
        'file.clone_repo',
        'file.open_repo',
        'window.bookmarks',
      ]) {
        emitLocalIpcEvent({
          eventName: TAURI_ACTION_EVENT_NAME,
          repoId: 'repo-w1b-a',
          stateVersion: 10,
          seq: seq++,
          payload: {
            actionId,
            repoId: 'repo-w1b-a',
            invocationId: `inv-p0-${actionId}`,
            windowLabel: 'main',
            selectionEpoch: repoStore.selectionGeneration,
          },
        });
      }
      await flushAsyncTicks(14);

      // 仅存在撤销预览一个活动模态框，下层 OpenQuickly / Clone / OpenRepo 均未打开，焦点仍稳停在撤销预览内
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).not.toBeNull();
      expect(ctx.host.findByTestId(ctx.root, 'open-quickly-dialog')).toBeNull();
      expect(ctx.host.findByTestId(ctx.root, 'clone-dialog')).toBeNull();
      expect(ctx.host.findByTestId(ctx.root, 'toolbar-open-repo-prompt')).toBeNull();
      expect(ctx.root.querySelectorAll('[role="dialog"]')).toHaveLength(1);
      expect(ctx.env.getActiveElement()).toBe(undoCancelBtn);
    } finally {
      await unmount(ctx.mounted);
      ctx.env.cleanup();
    }
  });

  it('W1B-R1-P1-01：撤销已落盘但写后重扫失败（StaleState+needsRecovery）时立即清除旧预览并激活恢复锁，刷新恢复后重同步快照与撤销栈', async () => {
    let recoveredOnce = false;
    const ctx = await mountAppWithUndoMock({
      platform: 'macos',
      onExecute: () => {
        ctx.undoStates['repo-w1b-a'] = {
          repoId: 'repo-w1b-a',
          canUndo: false,
          stackDepth: 0,
          maxStackDepth: 50,
          topEntry: null,
          lastSkippedReason: '撤销操作已应用但写后重扫失败，已消费旧记录',
        };
        const err: CommandError = {
          code: 'StaleState',
          message: '撤销已落盘，但写后重扫仓库状态失败',
          retryable: true,
          details: {
            needsRecovery: true,
            rescanError: 'index lock timeout',
          },
        };
        throw err;
      },
      onGetSnapshot: (repoId) => {
        recoveredOnce = true;
        return makeSnapshot({
          repoId,
          stateVersion: 11,
          indexVersion: 4,
        });
      },
    });
    try {
      ctx.host.dispatchEvent(
        ctx.host.findByTestId(ctx.root, 'toolbar-btn-undo')!,
        'click',
      );
      await flushAsyncTicks(12);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).not.toBeNull();

      ctx.host.dispatchEvent(
        ctx.host.findByTestId(ctx.root, 'undo-preview-confirm-btn')!,
        'click',
      );
      await flushAsyncTicks(16);

      // 不得走普通过期重拉预览，立即关闭旧预览、禁用撤销入口并弹出顶部恢复横幅
      expect(ctx.previewCalls).toHaveLength(1);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).toBeNull();
      expect(ctx.host.findByTestId(ctx.root, 'toolbar-btn-undo')!.disabled).toBe(true);
      expect(ctx.host.findByTestId(ctx.root, 'branch-recovery-banner')).not.toBeNull();

      // 点击顶部「刷新恢复」：同步推进快照至 v11、解锁恢复态并重新查询权威撤销栈
      const stateCallsBeforeRecover = ctx.stateCalls.length;
      ctx.host.dispatchEvent(
        ctx.host.findByTestId(ctx.root, 'branch-recovery-refresh-btn')!,
        'click',
      );
      await flushAsyncTicks(18);

      expect(recoveredOnce).toBe(true);
      expect(repoStore.snapshot?.stateVersion).toBe(11);
      expect(ctx.host.findByTestId(ctx.root, 'branch-recovery-banner')).toBeNull();
      expect(ctx.stateCalls.length).toBeGreaterThan(stateCallsBeforeRecover);
      expect(undoStore.canUndo).toBe(false);
    } finally {
      await unmount(ctx.mounted);
    }
  });

  it('W1B-R1-P1-02：提交快照广播早于撤销记录入栈（可控 Promise 屏障）时，写完成后按仓补发摘要查询刷新工具栏撤销按钮', async () => {
    const commitGate = createDeferred<RepoSnapshot>();
    const initialStagedSnap = makeSnapshot({
      repoId: 'repo-w1b-a',
      stateVersion: 10,
      indexVersion: 3,
      files: [
        {
          repoPath: 'src/app.ts',
          displayPath: 'src/app.ts',
          oldPath: null,
          indexStatus: 'Modified',
          worktreeStatus: 'Unmodified',
          isConflicted: false,
        },
      ],
      allowedActions: {
        hasStagedChanges: true,
        canCommit: true,
        canStage: false,
        canUnstage: true,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: true,
      },
    });
    const ctx = await mountAppWithUndoMock({
      platform: 'macos',
      initialSnapshot: initialStagedSnap,
      undoStateByRepo: {
        'repo-w1b-a': {
          repoId: 'repo-w1b-a',
          canUndo: false,
          stackDepth: 0,
          maxStackDepth: 50,
          topEntry: null,
        },
      },
      onCommit: () => commitGate.promise,
    });
    try {
      // 初始撤销栈为空，撤销按钮禁用
      const undoBtn = ctx.host.findByTestId(ctx.root, 'toolbar-btn-undo')!;
      expect(undoBtn.disabled).toBe(true);

      // 填写提交说明并点击提交按钮（提交 IPC 暂由 commitGate 屏障挂起）
      const subjectInput = ctx.host.findByTestId(ctx.root, 'composer-subject-input')!;
      subjectInput.value = 'feat: 先广播后入栈回归';
      ctx.host.dispatchEvent(subjectInput, 'input');
      flushSync();
      const composerForm = ctx.root.querySelector('.composer-form')!;
      ctx.host.dispatchEvent(composerForm, 'submit');
      await flushAsyncTicks(6);

      // 1. 后端先广播新快照 v11（此时后端撤销记录尚未入栈，repo_get_undo_state 仍返回空栈）
      const committedSnapV11 = makeSnapshot({
        repoId: 'repo-w1b-a',
        stateVersion: 11,
        indexVersion: 4,
        headOid: makeOid(101),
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
      });
      ctx.setLatestSnapshot(committedSnapV11);
      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId: 'repo-w1b-a',
        stateVersion: 11,
        seq: 2001,
        payload: { snapshot: committedSnapV11 },
      });
      await flushAsyncTicks(12);
      expect(repoStore.snapshot?.stateVersion).toBe(11);
      expect(ctx.host.findByTestId(ctx.root, 'toolbar-btn-undo')!.disabled).toBe(true);
      const stateCallsBeforeCommitDone = ctx.stateCalls.length;

      // 2. 后端随后完成入栈并让 REPO_COMMIT 返回同版本 v11（前端单调性检查将跳过 v11，但仍须补发撤销摘要查询）
      ctx.undoStates['repo-w1b-a'] = {
        repoId: 'repo-w1b-a',
        canUndo: true,
        stackDepth: 1,
        maxStackDepth: 50,
        topEntry: makeTopEntry({
          entryId: 'undo-commit-11',
          actionKind: 'Commit',
          summary: '提交「feat: 先广播后入栈回归」',
        }),
      };
      commitGate.resolve(committedSnapV11);
      await flushAsyncTicks(16);

      expect(ctx.stateCalls.length).toBeGreaterThan(stateCallsBeforeCommitDone);
      const refreshedUndoBtn = ctx.host.findByTestId(ctx.root, 'toolbar-btn-undo')!;
      expect(refreshedUndoBtn.disabled).toBe(false);
      expect(refreshedUndoBtn.getAttribute('title')).toContain(
        '提交「feat: 先广播后入栈回归」',
      );
    } finally {
      await unmount(ctx.mounted);
    }
  });

  it('W1B-R1-P1-03：覆盖勾选后接收更新版本广播快照立即作废旧预览并重拉；StaleState 二次预览失败不展示已刷新提示', async () => {
    let previewRound = 0;
    let failThirdPreview = false;
    const ctx = await mountAppWithUndoMock({
      platform: 'macos',
      onPreview: () => {
        previewRound += 1;
        if (failThirdPreview) {
          const err: CommandError = {
            code: 'ExternalLock',
            message: '检测到 index.lock',
            retryable: true,
            details: null,
          };
          throw err;
        }
        return makePreview({
          repoId: 'repo-w1b-a',
          canExecute: true,
          requiresOverwriteConfirmation: true,
          hasExternalChanges: true,
          externalChanges: [
            {
              kind: 'WorktreeFileModified',
              target: 'src/app.ts',
              description: previewRound === 1 ? 'v10 外部修改' : 'v11 最新外部修改',
            },
          ],
          revalidationToken: previewRound === 1 ? TOKEN_A : TOKEN_B,
          observedStateVersion: previewRound === 1 ? 10 : 11,
          observedIndexVersion: previewRound === 1 ? 3 : 4,
        });
      },
      onExecute: () => {
        const err: CommandError = {
          code: 'StaleState',
          message: '仓库状态在执行瞬间已变化',
          retryable: true,
          details: null,
        };
        throw err;
      },
    });
    try {
      ctx.host.dispatchEvent(
        ctx.host.findByTestId(ctx.root, 'toolbar-btn-undo')!,
        'click',
      );
      await flushAsyncTicks(12);

      // 勾选覆盖确认
      const checkbox1 = ctx.host.findByTestId(
        ctx.root,
        'undo-preview-overwrite-checkbox',
      )!;
      checkbox1.checked = true;
      ctx.host.dispatchEvent(checkbox1, 'change', { currentTarget: checkbox1 });
      flushSync();
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-confirm-btn')!.disabled).toBe(
        false,
      );

      // 投递同仓 v11 广播快照 -> 立即作废旧预览与覆盖确认勾选并重新拉取 v11 预览
      const snapV11 = makeSnapshot({
        repoId: 'repo-w1b-a',
        stateVersion: 11,
        indexVersion: 4,
      });
      ctx.setLatestSnapshot(snapV11);
      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId: 'repo-w1b-a',
        stateVersion: 11,
        seq: 3001,
        payload: { snapshot: snapV11 },
      });
      await flushAsyncTicks(16);

      expect(ctx.previewCalls).toHaveLength(2);
      expect(undoStore.preview?.revalidationToken).toBe(TOKEN_B);
      expect(undoStore.preview?.observedStateVersion).toBe(11);
      const checkbox2 = ctx.host.findByTestId(
        ctx.root,
        'undo-preview-overwrite-checkbox',
      )!;
      expect(checkbox2.checked).toBe(false);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-confirm-btn')!.disabled).toBe(
        true,
      );

      // 再次勾选覆盖提交 -> 命中 StaleState 且二次预览失败：仅展示无法加载撤销预览，绝不展示“预览状态已过期并已刷新”
      checkbox2.checked = true;
      ctx.host.dispatchEvent(checkbox2, 'change', { currentTarget: checkbox2 });
      flushSync();
      failThirdPreview = true;
      ctx.host.dispatchEvent(
        ctx.host.findByTestId(ctx.root, 'undo-preview-confirm-btn')!,
        'click',
      );
      await flushAsyncTicks(16);

      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-error')).not.toBeNull();
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-stale-notice')).toBeNull();
    } finally {
      await unmount(ctx.mounted);
    }
  });

  it('W1B-R1-P2-01 & P2-02：Windows QWERTZ Ctrl+Z 打开挂起预览后按 Esc 立即释放入口锁，再次 Ctrl+Z 发起新预览并丢弃迟到响应', async () => {
    const preview1 = createDeferred<UndoPreviewResponse>();
    const preview2 = createDeferred<UndoPreviewResponse>();
    let callNum = 0;

    const ctx = await mountAppWithUndoMock({
      platform: 'windows',
      onPreview: () => {
        callNum += 1;
        return callNum === 1 ? preview1.promise : preview2.promise;
      },
    });
    try {
      const fileListSlot = ctx.host.findByTestId(ctx.root, 'file-list-slot')!;
      ctx.env.setActiveElement(fileListSlot);

      // QWERTZ Ctrl+Y（key='y', code='KeyZ'）绝不误触发撤销
      const qwertzRedo = ctx.env.dispatchWindowKeyDown({
        key: 'y',
        code: 'KeyZ',
        ctrlKey: true,
        target: fileListSlot,
      });
      await flushAsyncTicks(6);
      expect(qwertzRedo.prevented).toBe(false);
      expect(ctx.previewCalls).toHaveLength(0);

      // QWERTZ Ctrl+Z（key='z', code='KeyY'）正确触发第 1 次预览（挂起不返回）
      const qwertzUndo1 = ctx.env.dispatchWindowKeyDown({
        key: 'z',
        code: 'KeyY',
        ctrlKey: true,
        target: fileListSlot,
      });
      await flushAsyncTicks(8);
      expect(qwertzUndo1.prevented).toBe(true);
      expect(ctx.previewCalls).toHaveLength(1);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-loading')).not.toBeNull();

      // 预览 IPC 尚未返回时按 Esc 关闭 -> 立即释放工具栏锁与去重窗口
      ctx.env.dispatchWindowKeyDown({ key: 'Escape', code: 'Escape' });
      await flushAsyncTicks(8);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).toBeNull();

      // 立即再次按 QWERTZ Ctrl+Z -> 必须能发起第 2 次新预览
      const qwertzUndo2 = ctx.env.dispatchWindowKeyDown({
        key: 'z',
        code: 'KeyY',
        ctrlKey: true,
        target: fileListSlot,
      });
      await flushAsyncTicks(8);
      expect(qwertzUndo2.prevented).toBe(true);
      expect(ctx.previewCalls).toHaveLength(2);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).not.toBeNull();

      // 第 1 次迟到响应晚到被丢弃，第 2 次响应正常渲染
      preview1.resolve(makePreview({ summary: '过期旧预览 1' }));
      await flushAsyncTicks(8);
      expect(undoStore.preview).toBeNull();

      preview2.resolve(makePreview({ summary: '最新有效预览 2' }));
      await flushAsyncTicks(10);
      expect(
        collectText(
          ctx.host,
          ctx.host.findByTestId(ctx.root, 'undo-preview-summary-text'),
        ),
      ).toContain('最新有效预览 2');
    } finally {
      await unmount(ctx.mounted);
    }
  });

  it('W1B-R1-P2-06 & 关仓事件：摘要查询失败不误报空栈并提供点击重新查询入口；关仓事件立即清理在途预览', async () => {
    let failStateQuery = true;
    const ctx = await mountAppWithUndoMock({
      platform: 'macos',
      onGetUndoState: (req) => {
        if (failStateQuery) {
          const err: CommandError = {
            code: 'IoError',
            message: '临时 IO 异常',
            retryable: true,
            details: null,
          };
          throw err;
        }
        return {
          repoId: req.repoId,
          canUndo: true,
          stackDepth: 1,
          maxStackDepth: 50,
          topEntry: makeTopEntry({
            repoId: req.repoId,
            summary: '恢复查询后的撤销项',
          }),
        };
      },
    });
    try {
      // 首次摘要查询失败：不展示“当前没有可撤销的本地操作”，按钮进入 error 态且可点击重新查询，原生菜单 edit.undo 禁用
      const errorBtn = ctx.host.findByTestId(ctx.root, 'toolbar-btn-undo')!;
      expect(errorBtn.getAttribute('data-undo-state')).toBe('error');
      expect(errorBtn.getAttribute('data-can-undo')).toBe('false');
      expect(errorBtn.disabled).toBe(false);
      expect(errorBtn.getAttribute('title')).toContain('撤销状态查询失败');
      expect(errorBtn.getAttribute('title')).not.toContain(
        '当前没有可撤销的本地操作',
      );
      const menuDuringError = ctx.menuSyncPayloads[ctx.menuSyncPayloads.length - 1];
      expect(
        menuDuringError?.items.find((item) => item.id === 'edit.undo')?.enabled,
      ).toBe(false);

      // 点击按钮触发重新查询 -> 恢复 ready 态
      failStateQuery = false;
      ctx.host.dispatchEvent(errorBtn, 'click');
      await flushAsyncTicks(14);

      const readyBtn = ctx.host.findByTestId(ctx.root, 'toolbar-btn-undo')!;
      expect(readyBtn.getAttribute('data-undo-state')).toBe('ready');
      expect(readyBtn.getAttribute('data-can-undo')).toBe('true');
      expect(readyBtn.disabled).toBe(false);
      expect(readyBtn.getAttribute('title')).toContain('恢复查询后的撤销项');

      // 打开预览后收到后端关仓事件 turret:repo-closed -> 立即清理预览与该仓撤销缓存
      ctx.host.dispatchEvent(readyBtn, 'click');
      await flushAsyncTicks(12);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).not.toBeNull();

      emitLocalIpcEvent({
        eventName: 'turret:repo-closed',
        repoId: 'repo-w1b-a',
        stateVersion: null,
        seq: 4001,
        payload: { repoId: 'repo-w1b-a' },
      });
      await flushAsyncTicks(12);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).toBeNull();
      expect(undoStore.activeRepoId).toBeNull();
      expect(undoStore.getRepoState('repo-w1b-a').canUndo).toBe(false);
      expect(undoStore.getRepoState('repo-w1b-a').previewOpen).toBe(false);
    } finally {
      await unmount(ctx.mounted);
    }
  });

  it('W1B-R1-P1-03 遗漏 A（生产 App）：首次预览在途期间广播推进至 v11，作废迟到 v10 响应并重拉 v11，绝不提交旧版本与旧覆盖授权', async () => {
    const preview1 = createDeferred<UndoPreviewResponse>();
    const preview2 = createDeferred<UndoPreviewResponse>();
    let previewStep = 0;

    const ctx = await mountAppWithUndoMock({
      platform: 'macos',
      onPreview: () => {
        previewStep += 1;
        return previewStep === 1 ? preview1.promise : preview2.promise;
      },
    });
    try {
      // 1. 仓库初始 v10，首次点击工具栏撤销，挂起第 1 次预览（此时 preview === null）
      expect(repoStore.snapshot?.stateVersion).toBe(10);
      ctx.host.dispatchEvent(
        ctx.host.findByTestId(ctx.root, 'toolbar-btn-undo')!,
        'click',
      );
      await flushAsyncTicks(10);
      expect(ctx.previewCalls).toHaveLength(1);
      expect(undoStore.preview).toBeNull();
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-loading')).not.toBeNull();

      // 2. 在途期间投递同仓 v11 广播快照，repoStore 接纳后必须立刻作废挂起中的 v10 预览并发起第 2 次预览
      const snapV11 = makeSnapshot({
        repoId: 'repo-w1b-a',
        stateVersion: 11,
        indexVersion: 4,
      });
      ctx.setLatestSnapshot(snapV11);
      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId: 'repo-w1b-a',
        stateVersion: 11,
        seq: 5001,
        payload: { snapshot: snapV11 },
      });
      await flushAsyncTicks(12);
      expect(repoStore.snapshot?.stateVersion).toBe(11);
      expect(ctx.previewCalls).toHaveLength(2);

      // 3. 释放迟到 v10 预览响应：必须严格丢弃，绝不展示 v10 或启用提交
      preview1.resolve(
        makePreview({
          repoId: 'repo-w1b-a',
          requiresOverwriteConfirmation: true,
          hasExternalChanges: true,
          externalChanges: [
            {
              kind: 'WorktreeFileModified',
              target: 'src/app.ts',
              description: '过期 v10 外部修改',
            },
          ],
          revalidationToken: TOKEN_A,
          observedStateVersion: 10,
          observedIndexVersion: 3,
        }),
      );
      await flushAsyncTicks(10);
      expect(undoStore.preview).toBeNull();
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-loading')).not.toBeNull();
      expect(
        ctx.host.findByTestId(ctx.root, 'undo-preview-confirm-btn')!.disabled,
      ).toBe(true);

      // 4. 释放最新 v11 预览响应，勾选覆盖并提交 -> 仅发送 v11 与新令牌
      preview2.resolve(
        makePreview({
          repoId: 'repo-w1b-a',
          requiresOverwriteConfirmation: true,
          hasExternalChanges: true,
          externalChanges: [
            {
              kind: 'WorktreeFileModified',
              target: 'src/app.ts',
              description: '最新 v11 外部修改',
            },
          ],
          revalidationToken: TOKEN_B,
          observedStateVersion: 11,
          observedIndexVersion: 4,
        }),
      );
      await flushAsyncTicks(12);
      expect(undoStore.preview?.observedStateVersion).toBe(11);
      expect(undoStore.preview?.revalidationToken).toBe(TOKEN_B);
      expect(
        collectText(
          ctx.host,
          ctx.host.findByTestId(ctx.root, 'undo-preview-stale-notice'),
        ),
      ).toContain('state v11');

      const checkbox = ctx.host.findByTestId(
        ctx.root,
        'undo-preview-overwrite-checkbox',
      )!;
      expect(checkbox.checked).toBe(false);
      checkbox.checked = true;
      ctx.host.dispatchEvent(checkbox, 'change', { currentTarget: checkbox });
      flushSync();

      ctx.host.dispatchEvent(
        ctx.host.findByTestId(ctx.root, 'undo-preview-confirm-btn')!,
        'click',
      );
      await flushAsyncTicks(14);
      expect(ctx.executeCalls).toHaveLength(1);
      expect(ctx.executeCalls[0].expectedStateVersion).toBe(11);
      expect(ctx.executeCalls[0].revalidationToken).toBe(TOKEN_B);
      expect(ctx.executeCalls[0].allowOverwriteExternalChanges).toBe(true);
    } finally {
      await unmount(ctx.mounted);
    }
  });

  it('W1B-R1-P1-03 遗漏 B（生产 App）：执行期间收到 v11 快照后返回普通失败（IoError），立即作废旧预览与覆盖授权并重拉 v11，保留失败提示', async () => {
    const exec1Gate = createDeferred<ExecuteUndoResponse>();
    const preview2Gate = createDeferred<UndoPreviewResponse>();
    let previewRound = 0;
    let execRound = 0;

    const ctx = await mountAppWithUndoMock({
      platform: 'macos',
      onPreview: () => {
        previewRound += 1;
        if (previewRound === 1) {
          return makePreview({
            repoId: 'repo-w1b-a',
            requiresOverwriteConfirmation: true,
            hasExternalChanges: true,
            externalChanges: [
              {
                kind: 'WorktreeFileModified',
                target: 'src/app.ts',
                description: 'v10 外部修改',
              },
            ],
            revalidationToken: TOKEN_A,
            observedStateVersion: 10,
            observedIndexVersion: 3,
          });
        }
        return preview2Gate.promise;
      },
      onExecute: (req) => {
        execRound += 1;
        if (execRound === 1) {
          return exec1Gate.promise;
        }
        return {
          operationId: req.operationId,
          undoneEntryId: req.entryId,
          actionKind: 'FileDiscard',
          summary: '丢弃文件「src/app.ts」更改',
          overwroteExternalChanges: req.allowOverwriteExternalChanges === true,
          snapshot: makeSnapshot({
            repoId: req.repoId,
            stateVersion: req.expectedStateVersion + 1,
            indexVersion: (req.expectedIndexVersion ?? 3) + 1,
          }),
          remainingUndoCount: 0,
          nextUndoEntry: null,
        } satisfies ExecuteUndoResponse;
      },
    });
    try {
      // 1. 打开 v10 预览、勾选覆盖并点击确认，挂起执行请求
      ctx.host.dispatchEvent(
        ctx.host.findByTestId(ctx.root, 'toolbar-btn-undo')!,
        'click',
      );
      await flushAsyncTicks(12);

      const checkbox1 = ctx.host.findByTestId(
        ctx.root,
        'undo-preview-overwrite-checkbox',
      )!;
      checkbox1.checked = true;
      ctx.host.dispatchEvent(checkbox1, 'change', { currentTarget: checkbox1 });
      flushSync();

      ctx.host.dispatchEvent(
        ctx.host.findByTestId(ctx.root, 'undo-preview-confirm-btn')!,
        'click',
      );
      await flushAsyncTicks(10);
      expect(ctx.executeCalls).toHaveLength(1);
      expect(ctx.executeCalls[0].expectedStateVersion).toBe(10);
      expect(undoStore.executing).toBe(true);

      // 2. 执行在途期间投递同仓 v11 广播快照（保持 indexVersion=3 不变）
      const snapV11 = makeSnapshot({
        repoId: 'repo-w1b-a',
        stateVersion: 11,
        indexVersion: 3,
      });
      ctx.setLatestSnapshot(snapV11);
      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId: 'repo-w1b-a',
        stateVersion: 11,
        seq: 5101,
        payload: { snapshot: snapV11 },
      });
      await flushAsyncTicks(10);
      expect(repoStore.snapshot?.stateVersion).toBe(11);
      expect(undoStore.executing).toBe(true);
      expect(ctx.previewCalls).toHaveLength(1);

      // 3. 返回普通 IoError（无 needsRecovery/partialRecovery/headRollbackFailed）：
      //    立即作废旧预览与覆盖确认、禁用确认按钮、保留失败提示并自动发起第 2 次预览
      const ioErr: CommandError = {
        code: 'IoError',
        message: '目标工作区文件暂时不可写',
        retryable: true,
        details: null,
      };
      exec1Gate.reject(ioErr);
      await flushAsyncTicks(12);

      expect(ctx.previewCalls).toHaveLength(2);
      expect(undoStore.preview).toBeNull();
      expect(undoStore.overwriteConfirmed).toBe(false);
      expect(
        ctx.host.findByTestId(ctx.root, 'undo-preview-confirm-btn')!.disabled,
      ).toBe(true);
      const execErrBanner = ctx.host.findByTestId(
        ctx.root,
        'undo-preview-execute-error',
      )!;
      expect(execErrBanner).not.toBeNull();
      expect(execErrBanner.getAttribute('data-error-code')).toBe('IoError');

      // 尝试直接点击确认按钮绝不会以旧 v10 再次发送执行请求
      ctx.host.dispatchEvent(
        ctx.host.findByTestId(ctx.root, 'undo-preview-confirm-btn')!,
        'click',
      );
      await flushAsyncTicks(6);
      expect(ctx.executeCalls).toHaveLength(1);

      // 4. 释放第 2 次 v11 预览：覆盖勾选仍为 false，必须重新勾选后才发送 v11 新令牌
      preview2Gate.resolve(
        makePreview({
          repoId: 'repo-w1b-a',
          requiresOverwriteConfirmation: true,
          hasExternalChanges: true,
          externalChanges: [
            {
              kind: 'WorktreeFileModified',
              target: 'src/app.ts',
              description: 'v11 最新外部修改',
            },
          ],
          revalidationToken: TOKEN_B,
          observedStateVersion: 11,
          observedIndexVersion: 3,
        }),
      );
      await flushAsyncTicks(12);

      expect(undoStore.preview?.observedStateVersion).toBe(11);
      expect(undoStore.preview?.revalidationToken).toBe(TOKEN_B);
      expect(
        ctx.host.findByTestId(ctx.root, 'undo-preview-execute-error'),
      ).not.toBeNull();
      expect(
        ctx.host.findByTestId(ctx.root, 'undo-preview-stale-notice'),
      ).not.toBeNull();
      const checkbox2 = ctx.host.findByTestId(
        ctx.root,
        'undo-preview-overwrite-checkbox',
      )!;
      expect(checkbox2.checked).toBe(false);
      expect(
        ctx.host.findByTestId(ctx.root, 'undo-preview-confirm-btn')!.disabled,
      ).toBe(true);

      checkbox2.checked = true;
      ctx.host.dispatchEvent(checkbox2, 'change', { currentTarget: checkbox2 });
      flushSync();
      ctx.host.dispatchEvent(
        ctx.host.findByTestId(ctx.root, 'undo-preview-confirm-btn')!,
        'click',
      );
      await flushAsyncTicks(14);

      expect(ctx.executeCalls).toHaveLength(2);
      expect(ctx.executeCalls[1].expectedStateVersion).toBe(11);
      expect(ctx.executeCalls[1].revalidationToken).toBe(TOKEN_B);
      expect(ctx.executeCalls[1].allowOverwriteExternalChanges).toBe(true);
    } finally {
      await unmount(ctx.mounted);
    }
  });

  it('W1B-R1-P2-02（生产 App 真实工具栏路径）：Windows 下 key=Unidentified 与 key=я 搭配 code=KeyZ 正确回退物理键位触发撤销，且保持文本焦点优先与原生重做放行', async () => {
    const ctx = await mountAppWithUndoMock({
      platform: 'windows',
      useHostFocus: true,
    });
    try {
      const fileListSlot = ctx.host.findByTestId(ctx.root, 'file-list-slot')!;
      ctx.env.setActiveElement(fileListSlot);

      // 1. 非文本焦点下 key='Unidentified' + code='KeyZ' -> 走真实挂载工具栏路径触发撤销预览
      const unidentifiedUndo = ctx.env.dispatchWindowKeyDown({
        key: 'Unidentified',
        code: 'KeyZ',
        ctrlKey: true,
        target: fileListSlot,
      });
      await flushAsyncTicks(12);
      expect(unidentifiedUndo.prevented).toBe(true);
      expect(ctx.previewCalls).toHaveLength(1);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).not.toBeNull();

      ctx.env.dispatchWindowKeyDown({ key: 'Escape', code: 'Escape' });
      await flushAsyncTicks(8);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).toBeNull();

      // 2. 非文本焦点下非拉丁字符 key='я' + code='KeyZ' -> 同样经真实工具栏路径触发撤销预览
      ctx.env.setActiveElement(fileListSlot);
      const cyrillicUndo = ctx.env.dispatchWindowKeyDown({
        key: 'я',
        code: 'KeyZ',
        ctrlKey: true,
        target: fileListSlot,
      });
      await flushAsyncTicks(12);
      expect(cyrillicUndo.prevented).toBe(true);
      expect(ctx.previewCalls).toHaveLength(2);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).not.toBeNull();

      ctx.env.dispatchWindowKeyDown({ key: 'Escape', code: 'Escape' });
      await flushAsyncTicks(8);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).toBeNull();

      // 3. 回归保护：QWERTZ key='y'+code='KeyZ' 以及带 Shift 的重做组合仍放行原生重做，绝不拦截
      ctx.env.setActiveElement(fileListSlot);
      const qwertzRedo = ctx.env.dispatchWindowKeyDown({
        key: 'y',
        code: 'KeyZ',
        ctrlKey: true,
        target: fileListSlot,
      });
      const unidentifiedShiftRedo = ctx.env.dispatchWindowKeyDown({
        key: 'Unidentified',
        code: 'KeyZ',
        ctrlKey: true,
        shiftKey: true,
        target: fileListSlot,
      });
      const cyrillicShiftRedo = ctx.env.dispatchWindowKeyDown({
        key: 'я',
        code: 'KeyZ',
        ctrlKey: true,
        shiftKey: true,
        target: fileListSlot,
      });
      await flushAsyncTicks(8);
      expect(qwertzRedo.prevented).toBe(false);
      expect(unidentifiedShiftRedo.prevented).toBe(false);
      expect(cyrillicShiftRedo.prevented).toBe(false);
      expect(ctx.previewCalls).toHaveLength(2);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).toBeNull();

      // 4. 文本输入焦点优先保护：焦点在提交输入框内按 Unidentified / я + KeyZ 绝不拦截，也不触发撤销预览
      const subjectInput = ctx.host.findByTestId(ctx.root, 'composer-subject-input')!;
      ctx.env.setActiveElement(subjectInput);
      const textUnidentified = ctx.env.dispatchWindowKeyDown({
        key: 'Unidentified',
        code: 'KeyZ',
        ctrlKey: true,
        target: subjectInput,
      });
      const textCyrillic = ctx.env.dispatchWindowKeyDown({
        key: 'я',
        code: 'KeyZ',
        ctrlKey: true,
        target: subjectInput,
      });
      await flushAsyncTicks(8);
      expect(textUnidentified.prevented).toBe(false);
      expect(textCyrillic.prevented).toBe(false);
      expect(ctx.previewCalls).toHaveLength(2);
      expect(ctx.host.findByTestId(ctx.root, 'undo-preview-dialog')).toBeNull();
    } finally {
      await unmount(ctx.mounted);
      ctx.env.cleanup();
    }
  });
});
