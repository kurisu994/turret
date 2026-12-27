// 打开仓库与启动台交互优化专项 UI 验收测试：
// 1. pickDirectoryDialog 协议构造与三态解析（selected 保留首尾空白 / cancelled / unsupported）；
// 2. 工具栏「打开仓库」优先系统目录选择器（选中直开、取消静默不弹输入框、unsupported 安全回退路径条）；
// 3. 左上角仓库摘要切换按钮唤起 Open Quickly，支持「浏览文件夹…」直开与粘贴本地路径回车直开；
// 4. 空仓启动默认展示 Bookmarks 启动台（隐藏空侧栏、保留底部环境卡），空仓打开原地复用当前窗口并自动切入 Working Copy；
// 5. Bookmarks 添加/Init 表单「浏览…」回填与 CloneDialog 双向父目录自动拼接子目录名；
// 6. 原生窗口 onDragDrop 悬停遮罩、拖入仓库直开及拖入非法路径脱敏错误提示。

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_DIFF_THRESHOLDS,
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  buildPickDirectoryActionId,
  parsePickDirectoryResponse,
  pickDirectoryDialog,
  setIpcTransportAdapter,
  type AppBootstrapResponse,
  type IpcTransportAdapter,
  type LayoutSnapshot,
  type NativeFileDropEvent,
  type NativeWindowBridge,
  type WindowKind,
} from '$lib/ipc';
import type {
  BookmarkStoreSnapshot,
  ListRefsRequest,
  RefTreeSnapshot,
  WindowFocusRequest,
  WindowFocusResponse,
} from '$lib/ipc_m11';
import { actionsStore } from '$stores/actions.svelte';
import { draftStore } from '$stores/draft.svelte';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  makeSnapshot,
  mount,
  unmount,
  type TestElementNode,
} from './a-shared';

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

function makeBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-ux',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-open-ux-data',
    defaultLayout: { ...DEFAULT_MAIN_LAYOUT },
    gitAvailable: true,
    gitVersion: 'git version 2.49.0',
    diffThresholds: { ...DEFAULT_DIFF_THRESHOLDS },
  };
}

function makeEmptyRefs(repoId: string, stateVersion = 1): RefTreeSnapshot {
  return {
    repoId,
    stateVersion,
    headRef: 'refs/heads/main',
    headOid: makeOid(10),
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: makeOid(10),
        isHead: true,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
    ],
    remoteBranches: [],
    tags: [],
    dirty: false,
    lastFetchTimestampMs: null,
  };
}

function createMockWindowBridge(): {
  bridge: NativeWindowBridge;
  emitDragDrop: (event: NativeFileDropEvent) => void;
} {
  let dropHandler: ((event: NativeFileDropEvent) => void) | null = null;
  const bridge: NativeWindowBridge = {
    readGeometry: async () => ({
      displayId: 'main-display',
      x: 0,
      y: 0,
      width: 1280,
      height: 800,
      scaleFactor: 2,
    }),
    listMonitors: async () => [
      {
        displayId: 'main-display',
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        scaleFactor: 2,
        isPrimary: true,
      },
    ],
    applyGeometry: async () => {},
    minimize: async () => {},
    close: async () => {},
    destroy: async () => {},
    onResized: async () => () => {},
    onMoved: async () => () => {},
    onScaleChanged: async () => () => {},
    onCloseRequested: async () => () => {},
    onDragDrop: async (handler) => {
      dropHandler = handler;
      return () => {
        dropHandler = null;
      };
    },
  };
  return {
    bridge,
    emitDragDrop: (event) => {
      dropHandler?.(event);
    },
  };
}

async function flushAsyncTicks(rounds = 12): Promise<void> {
  await flushMicrotasks(rounds);
  flushSync();
}

let logicalNowMs = 1_766_600_000_000;

function installLogicalClock(): void {
  logicalNowMs = 1_766_600_000_000;
  vi.spyOn(Date, 'now').mockImplementation(() => logicalNowMs);
  if (typeof performance !== 'undefined' && typeof performance.now === 'function') {
    vi.spyOn(performance, 'now').mockImplementation(() => logicalNowMs);
  }
}

function advanceLogicalClockMs(deltaMs: number): void {
  logicalNowMs += deltaMs;
}

function findShellRoot(root: TestElementNode): TestElementNode {
  const found = root.querySelector('.turret-shell');
  expect(found).not.toBeNull();
  return found!;
}

describe('打开本地仓库与启动台交互优化专项验收', () => {
  beforeEach(() => {
    installLogicalClock();
    repoStore.reset();
    draftStore.reset();
    actionsStore.setFocusState('working_copy', false);
    layoutStore.reset();
    setIpcTransportAdapter(null);
  });

  afterEach(() => {
    setIpcTransportAdapter(null);
    repoStore.reset();
    draftStore.reset();
    actionsStore.setFocusState('working_copy', false);
    layoutStore.reset();
    vi.restoreAllMocks();
  });

  it('1. pickDirectoryDialog 协议构造与三态解析（selected 保留首尾空白 / cancelled / unsupported）', async () => {
    expect(buildPickDirectoryActionId()).toBe('dialog.pick_directory');
    const actionWithOpts = buildPickDirectoryActionId({
      title: '打开本地 Git 仓库',
      prompt: '打开',
      defaultPath: '/Users/dev/my-repo ',
      canCreateDirectories: true,
    });
    expect(actionWithOpts.startsWith('dialog.pick_directory:')).toBe(true);
    expect(JSON.parse(actionWithOpts.slice('dialog.pick_directory:'.length))).toEqual({
      title: '打开本地 Git 仓库',
      prompt: '打开',
      defaultPath: '/Users/dev/my-repo ',
      canCreateDirectories: true,
    });

    expect(parsePickDirectoryResponse(null)).toEqual({ status: 'unsupported' });
    expect(parsePickDirectoryResponse(undefined)).toEqual({ status: 'unsupported' });
    expect(parsePickDirectoryResponse({ supported: false, cancelled: false, path: null })).toEqual({
      status: 'unsupported',
    });
    expect(parsePickDirectoryResponse({ supported: true, cancelled: true, path: null })).toEqual({
      status: 'cancelled',
    });
    expect(
      parsePickDirectoryResponse({
        supported: true,
        cancelled: false,
        path: '/tmp/spaced-repo ',
      }),
    ).toEqual({
      status: 'selected',
      path: '/tmp/spaced-repo ',
    });

    // 无自定义 transport 且非 Tauri 运行时安全降级为 unsupported
    expect(await pickDirectoryDialog()).toEqual({ status: 'unsupported' });

    // NotImplemented 错误安全降级为 unsupported
    setIpcTransportAdapter({
      async invoke<T>(): Promise<T> {
        throw {
          code: 'NotImplemented',
          message: 'not implemented',
          retryable: false,
          details: null,
        };
      },
    });
    expect(await pickDirectoryDialog({ title: '测试' })).toEqual({ status: 'unsupported' });
  });

  it('2. 工具栏打开仓库优先走原生目录选择器（取消静默、选中直开、unsupported 回退输入条）', async () => {
    const repoPath = '/tmp/turret-open-ux/native-picked-repo';
    const repoId = 'repo-native-picked';
    const snap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: makeOid(10),
    });

    let pickerMode: 'cancelled' | 'selected' | 'unsupported' = 'cancelled';
    const focusRequests: WindowFocusRequest[] = [];

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeBootstrap());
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
          const empty: BookmarkStoreSnapshot = {
            schemaVersion: 1,
            folders: [],
            bookmarks: [],
            recents: [],
          };
          return asIpcResult<T>(empty);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = readRequestArg<ListRefsRequest>(args);
          return asIpcResult<T>(makeEmptyRefs(req.repoId));
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          focusRequests.push(req);
          const resp: WindowFocusResponse = {
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId,
            canonicalWorktreePath: repoPath,
            canonicalGitDirPath: `${repoPath}/.git`,
            snapshot: structuredClone(snap),
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId') ?? '';
          if (actionId === 'dialog.pick_directory' || actionId.startsWith('dialog.pick_directory:')) {
            if (pickerMode === 'cancelled') {
              return asIpcResult<T>({ supported: true, cancelled: true, path: null });
            }
            if (pickerMode === 'selected') {
              return asIpcResult<T>({ supported: true, cancelled: false, path: repoPath });
            }
            return asIpcResult<T>({ supported: false, cancelled: false, path: null });
          }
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
          return asIpcResult<T>(null);
        }
        throw new Error(`Unhandled IPC in test 2: ${command}`);
      },
    };
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const ClientApp = await compileClientSvelteComponent<AppMountProps>(
      'src/App.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const mounted = mount(ClientApp, {
      target: root,
      renderer: host.renderer,
      props: { windowLabel: 'main', windowBridge: null },
    });

    try {
      await flushAsyncTicks(12);
      const openBtn = host.findByTestId(root, 'toolbar-btn-open-repo')!;

      // (1) 原生选择器返回取消：静默结束，不展开底部路径输入框，不发开仓请求
      pickerMode = 'cancelled';
      host.dispatchEvent(openBtn, 'click');
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'toolbar-open-repo-prompt')).toBeNull();
      expect(focusRequests).toHaveLength(0);

      // (2) 原生选择器返回 unsupported：安全回退展示路径输入条，取消可关闭
      advanceLogicalClockMs(120);
      pickerMode = 'unsupported';
      host.dispatchEvent(openBtn, 'click');
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'toolbar-open-repo-prompt')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'toolbar-open-repo-cancel')!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'toolbar-open-repo-prompt')).toBeNull();

      // (3) 原生选择器选中目录：不弹输入框，直接原地打开并从 Bookmarks 自动切入 Working Copy
      advanceLogicalClockMs(120);
      pickerMode = 'selected';
      host.dispatchEvent(openBtn, 'click');
      await flushAsyncTicks(16);
      expect(host.findByTestId(root, 'toolbar-open-repo-prompt')).toBeNull();
      expect(focusRequests).toHaveLength(1);
      expect(focusRequests[0]).toMatchObject({
        path: repoPath,
        preferredWindowLabel: 'main',
      });
      expect(repoStore.activeRepoId).toBe(repoId);
      expect(findShellRoot(root).getAttribute('data-active-view')).toBe('working_copy');
    } finally {
      await unmount(mounted);
    }
  });

  it('3. 空仓默认进入 Bookmarks 启动台（无空侧栏、保留环境卡）且点击打开本地仓库/书签原地接管窗口，左上角摘要唤起 OpenQuickly 并支持浏览与粘贴路径', async () => {
    const repoAPath = '/tmp/turret-open-ux/repo-a';
    const repoAId = 'repo-a';
    const repoBPath = '/tmp/turret-open-ux/repo-b';
    const repoBId = 'repo-b';
    const repoCPath = '/tmp/turret-open-ux/repo-c';
    const repoCId = 'repo-c';

    const snapA = makeSnapshot({
      repoId: repoAId,
      worktreePath: repoAPath,
      gitDirPath: `${repoAPath}/.git`,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: makeOid(11),
    });
    const snapB = makeSnapshot({
      repoId: repoBId,
      worktreePath: repoBPath,
      gitDirPath: `${repoBPath}/.git`,
      headKind: 'Normal',
      headBranch: 'develop',
      headOid: makeOid(22),
    });
    const snapC = makeSnapshot({
      repoId: repoCId,
      worktreePath: repoCPath,
      gitDirPath: `${repoCPath}/.git`,
      headKind: 'Normal',
      headBranch: 'feature/quick',
      headOid: makeOid(33),
    });

    let nextPickedPath = repoAPath;
    const focusRequests: WindowFocusRequest[] = [];

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeBootstrap());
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
          const bmSnap: BookmarkStoreSnapshot = {
            schemaVersion: 1,
            folders: [],
            bookmarks: [
              {
                id: 'bm-a',
                name: 'repo-a',
                worktreePath: repoAPath,
                canonicalGitDirPath: `${repoAPath}/.git`,
                folderId: null,
                sortOrder: 0,
                addedAtMs: logicalNowMs,
                summary: null,
              },
            ],
            recents: [],
          };
          return asIpcResult<T>(bmSnap);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = readRequestArg<ListRefsRequest>(args);
          return asIpcResult<T>(makeEmptyRefs(req.repoId));
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          focusRequests.push(req);
          if (req.path === repoAPath) {
            return asIpcResult<T>({
              outcome: 'OpenedNew',
              windowLabel: req.preferredWindowLabel ?? 'repo-1',
              repoId: repoAId,
              canonicalWorktreePath: repoAPath,
              canonicalGitDirPath: `${repoAPath}/.git`,
              snapshot: structuredClone(snapA),
            });
          }
          if (req.path === repoBPath) {
            return asIpcResult<T>({
              outcome: 'OpenedNew',
              windowLabel: req.preferredWindowLabel ?? 'repo-2',
              repoId: repoBId,
              canonicalWorktreePath: repoBPath,
              canonicalGitDirPath: `${repoBPath}/.git`,
              snapshot: structuredClone(snapB),
            });
          }
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'repo-3',
            repoId: repoCId,
            canonicalWorktreePath: repoCPath,
            canonicalGitDirPath: `${repoCPath}/.git`,
            snapshot: structuredClone(snapC),
          });
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId') ?? '';
          if (actionId === 'dialog.pick_directory' || actionId.startsWith('dialog.pick_directory:')) {
            return asIpcResult<T>({
              supported: true,
              cancelled: false,
              path: nextPickedPath,
            });
          }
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
          return asIpcResult<T>(null);
        }
        throw new Error(`Unhandled IPC in test 3: ${command}`);
      },
    };
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const ClientApp = await compileClientSvelteComponent<AppMountProps>(
      'src/App.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const mounted = mount(ClientApp, {
      target: root,
      renderer: host.renderer,
      props: { windowLabel: 'main', windowBridge: null },
    });

    try {
      await flushAsyncTicks(12);

      // (1) 空仓启动默认进入 Bookmarks 启动台，隐藏空白侧边栏，底部保留 Git 环境就绪卡片
      const shellRoot = findShellRoot(root);
      expect(shellRoot.getAttribute('data-active-view')).toBe('bookmarks');
      expect(host.findByTestId(root, 'bookmarks-slot')).not.toBeNull();
      expect(host.findByTestId(root, 'sidebar-slot')).toBeNull();
      expect(host.findByTestId(root, 'empty-repo-guide-card')).not.toBeNull();

      // (2) 点击 Bookmarks 顶栏「打开本地仓库」，原地复用当前空窗口 main 并自动切入 Working Copy + 恢复侧栏
      const openLocalBtn = host.findByTestId(root, 'bookmarks-open-local-btn')!;
      expect(openLocalBtn).not.toBeNull();
      nextPickedPath = repoAPath;
      host.dispatchEvent(openLocalBtn, 'click');
      await flushAsyncTicks(16);
      expect(focusRequests[0]).toMatchObject({
        path: repoAPath,
        preferredWindowLabel: 'main',
      });
      expect(repoStore.activeRepoId).toBe(repoAId);
      expect(shellRoot.getAttribute('data-active-view')).toBe('working_copy');
      expect(host.findByTestId(root, 'sidebar-slot')).not.toBeNull();

      // (3) 点击左上角仓库摘要切换按钮唤起 Open Quickly，测试「浏览文件夹…」打开第二仓（已有仓时 preferredWindowLabel=null，不串当前仓）
      advanceLogicalClockMs(120);
      const switcherBtn = host.findByTestId(root, 'toolbar-repo-switcher')!;
      expect(switcherBtn).not.toBeNull();
      host.dispatchEvent(switcherBtn, 'click');
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'open-quickly-dialog')).not.toBeNull();

      nextPickedPath = repoBPath;
      const oqBrowseBtn = host.findByTestId(root, 'open-quickly-browse-btn')!;
      expect(oqBrowseBtn).not.toBeNull();
      host.dispatchEvent(oqBrowseBtn, 'click');
      await flushAsyncTicks(16);
      expect(focusRequests[1]).toMatchObject({
        path: repoBPath,
        preferredWindowLabel: null,
      });
      // 原窗口仍保持 repoA，OpenQuickly 已自动关闭
      expect(repoStore.activeRepoId).toBe(repoAId);
      expect(host.findByTestId(root, 'open-quickly-dialog')).toBeNull();

      // (4) 再次点击左上角摘要唤起 Open Quickly，在搜索框直接粘贴路径按 Enter 打开 repoC
      advanceLogicalClockMs(120);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-repo-switcher')!, 'click');
      await flushAsyncTicks(10);
      const oqInput = host.findByTestId(root, 'open-quickly-input')!;
      oqInput.value = repoCPath;
      host.dispatchEvent(oqInput, 'input');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'open-quickly-form')!, 'submit');
      await flushAsyncTicks(16);
      expect(focusRequests[2]).toMatchObject({
        path: repoCPath,
        preferredWindowLabel: null,
      });
      expect(host.findByTestId(root, 'open-quickly-dialog')).toBeNull();
    } finally {
      await unmount(mounted);
    }
  });

  it('4. Bookmarks 添加/Init 表单「浏览…」回填与 CloneDialog 双向父目录自动拼接仓库子目录', async () => {
    let nextPickedPath = '/tmp/turret-open-ux/existing-repo';

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({ ...structuredClone(DEFAULT_MAIN_LAYOUT), repoId: null });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>({
            schemaVersion: 1,
            folders: [],
            bookmarks: [],
            recents: [],
          });
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId') ?? '';
          if (actionId === 'dialog.pick_directory' || actionId.startsWith('dialog.pick_directory:')) {
            return asIpcResult<T>({
              supported: true,
              cancelled: false,
              path: nextPickedPath,
            });
          }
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
          return asIpcResult<T>(null);
        }
        throw new Error(`Unhandled IPC in test 4: ${command}`);
      },
    };
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const ClientApp = await compileClientSvelteComponent<AppMountProps>(
      'src/App.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const mounted = mount(ClientApp, {
      target: root,
      renderer: host.renderer,
      props: { windowLabel: 'main', windowBridge: null },
    });

    try {
      await flushAsyncTicks(12);

      // (1) 添加已有仓库表单点击「浏览…」回填路径
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-toggle-add-btn')!, 'click');
      flushSync();
      nextPickedPath = '/tmp/turret-open-ux/existing-repo';
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-add-browse-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'bookmarks-add-path-input')!.value).toBe(
        '/tmp/turret-open-ux/existing-repo',
      );

      // (2) Init 新仓库表单点击「浏览…」回填目标目录
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-toggle-init-btn')!, 'click');
      flushSync();
      nextPickedPath = '/tmp/turret-open-ux/fresh-init-dir';
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-init-browse-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'bookmarks-init-path-input')!.value).toBe(
        '/tmp/turret-open-ux/fresh-init-dir',
      );

      // (3) CloneDialog：先选父目录再填 URL，自动拼接 `<父目录>/<repo>`；再换选父目录同步更新
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-clone-btn')!, 'click');
      await flushAsyncTicks(8);

      nextPickedPath = '/Users/dev/workspace';
      host.dispatchEvent(host.findByTestId(root, 'clone-target-browse-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'clone-target-path-input')!.value).toBe(
        '/Users/dev/workspace',
      );

      const remoteInput = host.findByTestId(root, 'clone-remote-url-input')!;
      remoteInput.value = 'https://github.com/acme/turret-demo.git';
      host.dispatchEvent(remoteInput, 'input');
      flushSync();
      expect(host.findByTestId(root, 'clone-target-path-input')!.value).toBe(
        '/Users/dev/workspace/turret-demo',
      );

      // 先有 URL 再重新「浏览…」换另一个父目录，立即自动拼接新父目录与仓库名
      nextPickedPath = '/Users/dev/oss';
      host.dispatchEvent(host.findByTestId(root, 'clone-target-browse-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'clone-target-path-input')!.value).toBe(
        '/Users/dev/oss/turret-demo',
      );
    } finally {
      await unmount(mounted);
    }
  });

  it('5. 原生窗口 onDragDrop 悬停显示提示遮罩、拖入有效目录原地打开仓库、拖入非法路径展示脱敏错误提示', async () => {
    const droppedRepoPath = '/tmp/turret-open-ux/dropped-repo';
    const droppedRepoId = 'repo-dropped';
    const snapDropped = makeSnapshot({
      repoId: droppedRepoId,
      worktreePath: droppedRepoPath,
      gitDirPath: `${droppedRepoPath}/.git`,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: makeOid(44),
    });
    const invalidPath = '/tmp/not-a-git-repo';
    const { bridge, emitDragDrop } = createMockWindowBridge();
    const focusRequests: WindowFocusRequest[] = [];

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepoId = readArgString(args, 'repoId');
          return asIpcResult<T>({ ...structuredClone(DEFAULT_MAIN_LAYOUT), repoId: reqRepoId });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>({
            schemaVersion: 1,
            folders: [],
            bookmarks: [],
            recents: [],
          });
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = readRequestArg<ListRefsRequest>(args);
          return asIpcResult<T>(makeEmptyRefs(req.repoId));
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          focusRequests.push(req);
          if (req.path === invalidPath) {
            throw {
              code: 'NotARepo',
              message: '访问 https://user:secret_pwd@example.com/repo.git 目录不是有效 Git 仓库',
              retryable: false,
              details: null,
            };
          }
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: droppedRepoId,
            canonicalWorktreePath: droppedRepoPath,
            canonicalGitDirPath: `${droppedRepoPath}/.git`,
            snapshot: structuredClone(snapDropped),
          });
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
          return asIpcResult<T>(null);
        }
        throw new Error(`Unhandled IPC in test 5: ${command}`);
      },
    };
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const ClientApp = await compileClientSvelteComponent<AppMountProps>(
      'src/App.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const mounted = mount(ClientApp, {
      target: root,
      renderer: host.renderer,
      props: { windowLabel: 'main', windowBridge: bridge },
    });

    try {
      await flushAsyncTicks(12);

      // (1) enter 显示遮罩，leave 隐藏遮罩
      expect(host.findByTestId(root, 'repo-drop-overlay')).toBeNull();
      emitDragDrop({ type: 'enter', paths: [droppedRepoPath] });
      flushSync();
      expect(host.findByTestId(root, 'repo-drop-overlay')).not.toBeNull();

      emitDragDrop({ type: 'leave' });
      flushSync();
      expect(host.findByTestId(root, 'repo-drop-overlay')).toBeNull();

      // (2) 拖入有效仓库：自动隐藏遮罩、原地接管当前窗口并切入 Working Copy
      emitDragDrop({ type: 'enter', paths: [droppedRepoPath] });
      flushSync();
      emitDragDrop({ type: 'drop', paths: [droppedRepoPath] });
      await flushAsyncTicks(16);

      expect(host.findByTestId(root, 'repo-drop-overlay')).toBeNull();
      expect(focusRequests[0]).toMatchObject({
        path: droppedRepoPath,
        preferredWindowLabel: 'main',
      });
      expect(repoStore.activeRepoId).toBe(droppedRepoId);
      expect(findShellRoot(root).getAttribute('data-active-view')).toBe('working_copy');

      // (3) 拖入非 Git 目录：展示脱敏错误提示，且不覆盖当前已打开仓库
      emitDragDrop({ type: 'drop', paths: [invalidPath] });
      await flushAsyncTicks(12);
      const notice = host.findByTestId(root, 'shell-notice-bar');
      expect(notice).not.toBeNull();
      const noticeText = host.getTextContent(notice!);
      expect(noticeText).toContain('无法打开拖入的路径');
      expect(noticeText).not.toContain('secret_pwd');
      expect(repoStore.activeRepoId).toBe(droppedRepoId);
    } finally {
      await unmount(mounted);
    }
  });
});
