import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { render } from 'svelte/server';
import type * as SvelteStoreNamespace from 'svelte/store';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  getActiveIpcChannelCount,
  setIpcTransportAdapter,
  type CommandError,
  type IpcChannelLike,
} from '$lib/ipc';
import {
  CLONE_PHASES,
  type BookmarkFolder,
  type CloneCancelRequest,
  type CloneCancelResponse,
  type CloneCleanupStatus,
  type ClonePhase,
  type CloneRepoRequest,
  type CloneRepoResponse,
  type CloneStreamFrame,
  type SyncAuthMode,
} from '$lib/ipc_m11';
import CloneDialog from '../../src/components/bookmarks/CloneDialog.svelte';
import * as CloneDialogModule from '../../src/components/bookmarks/CloneDialog.svelte';
import CloneProgress from '../../src/components/bookmarks/CloneProgress.svelte';
import * as CloneProgressModule from '../../src/components/bookmarks/CloneProgress.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  mount,
  readModuleExport,
  unmount,
  type TestElementNode,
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

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason?: unknown) => void;
}

/** 创建可手工精确控序的 Deferred 句柄，用于复现流式进度、取消等待与终态竞态 */
function createDeferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

interface CloneDialogResult {
  repoId: string;
  worktreePath: string;
  folderId: string | null;
}

type CloneDialogChannelLike = IpcChannelLike<CloneStreamFrame> & {
  dispose?: () => void;
  close?: () => void;
};

interface CloneDialogMountProps extends Record<string, unknown> {
  open: boolean;
  folderId: string | null;
  suggestedTargetPath: string | null;
  folders?: readonly BookmarkFolder[];
  onClose: () => void;
  onCloned: (result: CloneDialogResult) => void;
  onCloseCoordinatorReady?: (
    coordinator: {
      isActive: () => boolean;
      cancelAndWaitForTerminal: () => Promise<{
        status: string;
        cleanupStatus: CloneCleanupStatus | null;
        retainedTempPath: string | null;
      }>;
    } | null,
  ) => void;
  cloneRepo?: (
    request: CloneRepoRequest,
    onEvent: IpcChannelLike<CloneStreamFrame>,
  ) => Promise<CloneRepoResponse>;
  cancelClone?: (request: CloneCancelRequest) => Promise<CloneCancelResponse>;
  createChannel?: (
    operationId: string,
    onFrame: (frame: CloneStreamFrame) => void,
  ) => CloneDialogChannelLike | Promise<CloneDialogChannelLike>;
  generateOperationId?: () => string;
  checkTargetPath?: (targetPath: string) => string | null;
}

/** 可控测试流通道：故意不提前过滤异 operationId / 旧 seq / 终态后追帧，以直接验证组件自身过滤护栏 */
interface MockCloneChannelHandle {
  channel: CloneDialogChannelLike;
  emitRaw: (frame: unknown) => void;
  closeCalls: () => number;
}

function createRawTestChannel(
  onFrame: (frame: CloneStreamFrame) => void,
): MockCloneChannelHandle {
  let disposed = false;
  let cancelled = false;
  let closeCount = 0;

  const closeFn = (): void => {
    closeCount += 1;
    disposed = true;
  };

  const emitRaw = (frame: unknown): void => {
    Reflect.apply(onFrame, undefined, [frame]);
  };

  const channel: CloneDialogChannelLike = {
    get isDisposed() {
      return disposed;
    },
    get isCancelled() {
      return cancelled;
    },
    rawChannel: {
      onmessage: onFrame,
    },
    cancel() {
      cancelled = true;
      closeFn();
    },
    dispose: closeFn,
    close: closeFn,
  };

  return {
    channel,
    emitRaw,
    closeCalls: () => closeCount,
  };
}

// 读取组件 <script module> 导出纯函数，兼容 tsc --noEmit 与 svelte-check
const CLONE_PHASE_LABELS = readModuleExport<Readonly<Record<ClonePhase, string>>>(
  CloneProgressModule,
  'CLONE_PHASE_LABELS',
);
const getClonePhaseLabel = readModuleExport<(phase: ClonePhase) => string>(
  CloneProgressModule,
  'getClonePhaseLabel',
);
const formatClonePercent = readModuleExport<(percent: number | null) => string>(
  CloneProgressModule,
  'formatClonePercent',
);
const formatCloneCounts = readModuleExport<
  (received: number | null, total: number | null, isTerminal?: boolean) => string
>(CloneProgressModule, 'formatCloneCounts');
const deriveRepoNameFromRemoteUrl = readModuleExport<
  (rawUrl: string) => string | null
>(CloneDialogModule, 'deriveRepoNameFromRemoteUrl');
const buildAutoTargetPath = readModuleExport<
  (basePath: string | null, remoteUrl: string) => string
>(CloneDialogModule, 'buildAutoTargetPath');
const redactCloneText = readModuleExport<(input: string) => string>(
  CloneDialogModule,
  'redactCloneText',
);
const redactCloneProgressText = readModuleExport<(input: string) => string>(
  CloneProgressModule,
  'redactCloneText',
);
const isExistingTargetPathError = readModuleExport<
  (error: CommandError) => boolean
>(CloneDialogModule, 'isExistingTargetPathError');
const formatCloneError = readModuleExport<(error: CommandError) => string>(
  CloneDialogModule,
  'formatCloneError',
);

/** 向输入元素写入文本并派发 input 事件 */
function typeIntoInput(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  el: TestElementNode | null,
  value: string,
): void {
  expect(el).not.toBeNull();
  el!.value = value;
  host.dispatchEvent(el!, 'input');
}

/** 切换 select 元素值并派发 change 事件 */
function selectOptionValue(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  el: TestElementNode | null,
  value: string,
): void {
  expect(el).not.toBeNull();
  el!.value = value;
  host.dispatchEvent(el!, 'change');
}

afterEach(() => {
  setIpcTransportAdapter(null);
});

describe('11D.1 纯逻辑映射、路径推导、凭据脱敏与 SSR 渲染（b08）', () => {
  it('覆盖全部 10 个 ClonePhase 中文名、未知进度格式化与凭据脱敏', () => {
    const expectedLabels: Record<ClonePhase, string> = {
      Preparing: '准备中',
      Enumerating: '枚举对象',
      Counting: '统计对象',
      Compressing: '压缩对象',
      Receiving: '接收对象',
      Resolving: '解析增量',
      CheckingOut: '检出文件',
      Verifying: '校验仓库',
      Delivering: '交付仓库',
      CleaningUp: '正在清理',
    };

    for (const phase of CLONE_PHASES) {
      expect(CLONE_PHASE_LABELS[phase]).toBe(expectedLabels[phase]);
      expect(getClonePhaseLabel(phase)).toBe(expectedLabels[phase]);
    }

    expect(formatClonePercent(null)).toBe('未知进度');
    expect(formatClonePercent(0)).toBe('0%');
    expect(formatClonePercent(64)).toBe('64%');
    expect(formatClonePercent(100)).toBe('100%');

    expect(formatCloneCounts(64, 100)).toBe('64 / 100');
    expect(formatCloneCounts(42, null)).toBe('已接收 42');
    expect(formatCloneCounts(null, null, false)).toBe('等待传输计数…');

    expect(deriveRepoNameFromRemoteUrl('https://github.com/org/turret.git')).toBe(
      'turret',
    );
    expect(deriveRepoNameFromRemoteUrl('ssh://git@github.com:22/org/core.git')).toBe(
      'core',
    );
    expect(deriveRepoNameFromRemoteUrl('git@github.com:org/my-app.git')).toBe(
      'my-app',
    );
    expect(deriveRepoNameFromRemoteUrl('/tmp/bare/demo-repo.git')).toBe(
      'demo-repo',
    );
    expect(deriveRepoNameFromRemoteUrl('--upload-pack=evil')).toBeNull();

    expect(
      buildAutoTargetPath('/tmp/clones', 'https://github.com/org/turret.git'),
    ).toBe('/tmp/clones/turret');
    expect(
      buildAutoTargetPath('/tmp/clones/turret', 'https://github.com/org/turret.git'),
    ).toBe('/tmp/clones/turret');
    expect(
      buildAutoTargetPath('C:\\Projects', 'git@github.com:org/turret.git'),
    ).toBe('C:\\Projects\\turret');

    // D-R1-P1-06：统一隐藏完整 URL userinfo（含 user:pass@ 与 FAKE_TOKEN:x@）、敏感查询参数与 Bearer 令牌，且 CloneProgress 同源一致
    const redactSamples: Array<[string, string]> = [
      [
        'fatal: https://alice:super-secret-pass@example.com/org/repo.git',
        'fatal: https://***@example.com/org/repo.git',
      ],
      [
        'https://FAKE_TOKEN:x@example.invalid/repo.git',
        'https://***@example.invalid/repo.git',
      ],
      [
        'https://example.invalid/repo.git?access_token=FAKE_QUERY&ref=main&api_key=SECRET_KEY',
        'https://example.invalid/repo.git?access_token=***&ref=main&api_key=***',
      ],
      [
        'Authorization: Bearer FAKE_BEARER_TOKEN_123456',
        'Authorization: Bearer ***',
      ],
    ];
    for (const [raw, expected] of redactSamples) {
      expect(redactCloneText(raw)).toBe(expected);
      expect(redactCloneProgressText(raw)).toBe(expected);
    }

    // D-R1-P2-01：匹配后端真实错误模板（含空目录拒绝），绝不依据路径中的 empty 字样误判
    expect(
      isExistingTargetPathError({
        code: 'InvalidInput',
        message:
          "Target path '/tmp/demo' already exists; refusing to overwrite or delete existing directory",
        retryable: false,
        details: null,
      }),
    ).toBe(true);
    expect(
      isExistingTargetPathError({
        code: 'InvalidInput',
        message: "Failed inspecting '/tmp/empty': permission denied",
        retryable: false,
        details: null,
      }),
    ).toBe(false);
    expect(
      formatCloneError({
        code: 'InvalidInput',
        message:
          "Target path '/tmp/demo' already exists; refusing to overwrite or delete existing directory",
        retryable: false,
        details: null,
      }),
    ).toContain('目标路径已存在');
  });

  it('通过 svelte/server render 验证 CloneDialog 与 CloneProgress 的关键标记与无障碍属性', () => {
    const closedRender = render(CloneDialog, {
      props: {
        open: false,
        folderId: null,
        suggestedTargetPath: null,
        onClose: () => {},
        onCloned: () => {},
      },
    });
    expect(closedRender.body).not.toContain('data-testid="clone-dialog"');

    const openRender = render(CloneDialog, {
      props: {
        open: true,
        folderId: 'folder-work',
        suggestedTargetPath: '/tmp/turret-clones',
        onClose: () => {},
        onCloned: () => {},
      },
    });
    expect(openRender.body).toContain('data-testid="clone-dialog"');
    expect(openRender.body).toContain('role="dialog"');
    expect(openRender.body).toContain('aria-modal="true"');
    expect(openRender.body).toContain('data-testid="clone-remote-url-input"');
    expect(openRender.body).toContain('data-testid="clone-target-path-input"');
    expect(openRender.body).toContain('data-testid="clone-branch-input"');
    expect(openRender.body).toContain('data-testid="clone-auth-mode-select"');
    expect(openRender.body).toContain('data-testid="clone-submit-btn"');
    expect(openRender.body).toContain('data-testid="clone-close-btn"');

    const progressRender = render(CloneProgress, {
      props: {
        status: 'cancelled',
        phase: 'CleaningUp',
        percent: null,
        received: 18,
        total: null,
        targetPath: '/tmp/turret-clones/demo',
        cleanupStatus: 'RetainedUncertain',
        retainedTempPath: '/tmp/turret-clone-uncertain-ssr',
      },
    });
    expect(progressRender.body).toContain('data-testid="clone-progress"');
    expect(progressRender.body).toContain('未知进度');
    expect(progressRender.body).toContain('data-testid="clone-cleanup-status"');
    expect(progressRender.body).toContain('data-testid="clone-retained-path"');
    expect(progressRender.body).toContain('/tmp/turret-clone-uncertain-ssr');
  });
});

describe('11D.1 CloneDialog 与 CloneProgress 客户端真实挂载交互（b08）', () => {
  it('覆盖空值校验、参数注入拦截、已有非空目录提示、suggestedTargetPath 自动拼接与手改保护', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;

    const cloneRepoSpy = vi.fn(
      async (_req: CloneRepoRequest, _ch: IpcChannelLike<CloneStreamFrame>) => {
        const err: CommandError = {
          code: 'InvalidInput',
          message: 'Target path already exists and is not empty: /tmp/existing-nonempty',
          retryable: false,
          details: null,
        };
        throw err;
      },
    );
    const onClonedSpy = vi.fn();
    const onCloseSpy = vi.fn();
    const checkTargetPathSpy = vi.fn((targetPath: string): string | null =>
      targetPath === '/tmp/precheck-nonempty'
        ? '目标目录已存在且非空，请更换目标路径后再克隆。'
        : null,
    );

    try {
      const ClientCloneDialog = await compileClientSvelteComponent<CloneDialogMountProps>(
        'src/components/bookmarks/CloneDialog.svelte',
        host.renderer,
      );

      const root = host.createHostRoot();
      mounted = mount(ClientCloneDialog, {
        target: root,
        renderer: host.renderer,
        props: {
          open: true,
          folderId: 'folder-work',
          suggestedTargetPath: '/tmp/base-clones',
          onClose: onCloseSpy,
          onCloned: onClonedSpy,
          cloneRepo: cloneRepoSpy,
          checkTargetPath: checkTargetPathSpy,
          generateOperationId: () => 'op-validation-1',
        },
      });
      flushSync();

      const remoteInput = host.findByTestId(root, 'clone-remote-url-input');
      const targetInput = host.findByTestId(root, 'clone-target-path-input');
      const branchInput = host.findByTestId(root, 'clone-branch-input');
      const authSelect = host.findByTestId(root, 'clone-auth-mode-select');
      const submitBtn = host.findByTestId(root, 'clone-submit-btn');

      expect(targetInput?.value).toBe('/tmp/base-clones');
      expect(authSelect?.value).toBe('foregroundInteractive');

      // 1. 空远程地址校验拦截
      host.dispatchEvent(submitBtn!, 'click');
      await flushMicrotasks(6);
      flushSync();
      const emptyRemoteErr = host.findByTestId(root, 'clone-dialog-error');
      expect(emptyRemoteErr).not.toBeNull();
      expect(emptyRemoteErr?.getAttribute('role')).toBe('alert');
      expect(host.getTextContent(emptyRemoteErr!)).toContain('远程');
      expect(cloneRepoSpy).not.toHaveBeenCalled();

      // 2. 输入远程地址自动拼接仓库名到基准路径
      typeIntoInput(host, remoteInput, 'https://github.com/turret-dev/sample-repo.git');
      expect(targetInput?.value).toBe('/tmp/base-clones/sample-repo');

      // 3. 手动改写目标路径后清空 -> 命中空目标路径校验拦截，且后续修改 remoteUrl 不再覆盖手改路径
      typeIntoInput(host, targetInput, '');
      host.dispatchEvent(submitBtn!, 'click');
      await flushMicrotasks(6);
      flushSync();
      expect(host.getTextContent(host.findByTestId(root, 'clone-dialog-error')!)).toContain(
        '目标目录',
      );
      expect(cloneRepoSpy).not.toHaveBeenCalled();

      typeIntoInput(host, remoteInput, 'git@github.com:turret-dev/other-repo.git');
      expect(targetInput?.value).toBe('');

      // 4. 前导 `-` 选项注入校验（远程地址与分支）
      typeIntoInput(host, remoteInput, '--upload-pack=sh');
      typeIntoInput(host, targetInput, '/tmp/clean-target');
      host.dispatchEvent(submitBtn!, 'click');
      await flushMicrotasks(6);
      flushSync();
      expect(host.getTextContent(host.findByTestId(root, 'clone-dialog-error')!)).toContain(
        '"-"',
      );
      expect(cloneRepoSpy).not.toHaveBeenCalled();

      typeIntoInput(host, remoteInput, 'https://github.com/turret-dev/sample-repo.git');
      typeIntoInput(host, branchInput, '--evil-branch');
      host.dispatchEvent(submitBtn!, 'click');
      await flushMicrotasks(6);
      flushSync();
      expect(host.getTextContent(host.findByTestId(root, 'clone-dialog-error')!)).toContain(
        '分支',
      );
      expect(cloneRepoSpy).not.toHaveBeenCalled();
      typeIntoInput(host, branchInput, 'main');

      // 5. 前端预检查钩子 checkTargetPath 拦截已有非空目录
      typeIntoInput(host, targetInput, '/tmp/precheck-nonempty');
      host.dispatchEvent(submitBtn!, 'click');
      await flushMicrotasks(6);
      flushSync();
      expect(checkTargetPathSpy).toHaveBeenCalledWith('/tmp/precheck-nonempty');
      expect(host.getTextContent(host.findByTestId(root, 'clone-dialog-error')!)).toContain(
        '已存在且非空',
      );
      expect(cloneRepoSpy).not.toHaveBeenCalled();

      // 6. 后端返回已有非空目录错误时明确提示中文说明、绝不调用 onCloned，并允许继续修改重试
      selectOptionValue(host, authSelect, 'nonInteractive');
      typeIntoInput(host, targetInput, '/tmp/existing-nonempty');
      host.dispatchEvent(submitBtn!, 'click');
      await flushMicrotasks(8);
      flushSync();

      expect(cloneRepoSpy).toHaveBeenCalledTimes(1);
      expect(cloneRepoSpy.mock.calls[0]?.[0]).toEqual({
        remoteUrl: 'https://github.com/turret-dev/sample-repo.git',
        targetPath: '/tmp/existing-nonempty',
        branch: 'main',
        authMode: 'nonInteractive' satisfies SyncAuthMode,
        operationId: 'op-validation-1',
      });
      const backendDirErr = host.findByTestId(root, 'clone-dialog-error');
      expect(backendDirErr).not.toBeNull();
      expect(host.getTextContent(backendDirErr!)).toContain('目标目录已存在且非空');
      expect(onClonedSpy).not.toHaveBeenCalled();
      // 入口即拒绝未产生临时目录时停留在表单，可直接重新修改目标路径
      expect(host.findByTestId(root, 'clone-target-path-input')).not.toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('实时展示阶段中文名、精确百分比与计数、未知总量不伪造百分比，并拒绝旧 seq / 异 operationId / 终态后追帧，成功仅调用 onCloned 一次', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;

    const cloneDeferred = createDeferred<CloneRepoResponse>();
    let channelHandle: MockCloneChannelHandle | null = null;

    const cloneRepoSpy = vi.fn(
      async (
        _req: CloneRepoRequest,
        _onEvent: IpcChannelLike<CloneStreamFrame>,
      ): Promise<CloneRepoResponse> => await cloneDeferred.promise,
    );
    const onClonedSpy = vi.fn();
    const onCloseSpy = vi.fn();

    try {
      const ClientCloneDialog = await compileClientSvelteComponent<CloneDialogMountProps>(
        'src/components/bookmarks/CloneDialog.svelte',
        host.renderer,
      );

      const root = host.createHostRoot();
      mounted = mount(ClientCloneDialog, {
        target: root,
        renderer: host.renderer,
        props: {
          open: true,
          folderId: 'folder-core',
          suggestedTargetPath: null,
          onClose: onCloseSpy,
          onCloned: onClonedSpy,
          cloneRepo: cloneRepoSpy,
          createChannel: (_opId, onFrame) => {
            channelHandle = createRawTestChannel(onFrame);
            return channelHandle.channel;
          },
          generateOperationId: () => 'op-clone-stream-1',
        },
      });
      flushSync();

      typeIntoInput(
        host,
        host.findByTestId(root, 'clone-remote-url-input'),
        'https://github.com/turret-dev/turret.git',
      );
      typeIntoInput(
        host,
        host.findByTestId(root, 'clone-target-path-input'),
        '/tmp/clones/turret',
      );

      const submitBtn = host.findByTestId(root, 'clone-submit-btn')!;
      host.dispatchEvent(submitBtn, 'click');
      await flushMicrotasks(6);
      flushSync();

      // 克隆启动进行中已切换至进度视图并移除表单提交按钮，禁止重复提交
      expect(host.findByTestId(root, 'clone-submit-btn')).toBeNull();
      expect(cloneRepoSpy).toHaveBeenCalledTimes(1);
      expect(channelHandle).not.toBeNull();
      expect(host.findByTestId(root, 'clone-progress')).not.toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'clone-progress-phase')!),
      ).toBe('准备中');
      expect(
        host.getTextContent(host.findByTestId(root, 'clone-progress-percent')!),
      ).toBe('未知进度');

      // 1. 未知总量（percent: null, received: 42, total: null）：严格显示「未知进度」，绝不伪造百分比
      channelHandle!.emitRaw({
        kind: 'progress',
        operationId: 'op-clone-stream-1',
        seq: 1,
        phase: 'Enumerating',
        percent: null,
        received: 42,
        total: null,
        message: 'Enumerating objects: 42',
      } satisfies CloneStreamFrame);
      flushSync();

      expect(
        host.getTextContent(host.findByTestId(root, 'clone-progress-phase')!),
      ).toBe('枚举对象');
      const unknownPercentText = host.getTextContent(
        host.findByTestId(root, 'clone-progress-percent')!,
      );
      expect(unknownPercentText).toBe('未知进度');
      expect(unknownPercentText).not.toContain('%');
      expect(
        host.getTextContent(host.findByTestId(root, 'clone-progress-counts')!),
      ).toBe('已接收 42');
      const progressBar = host
        .findByTestId(root, 'clone-progress')
        ?.querySelector('[role="progressbar"]');
      expect(progressBar).not.toBeNull();
      expect(progressBar?.getAttribute('aria-valuenow')).toBeNull();
      expect(progressBar?.getAttribute('aria-valuetext')).toBe('未知进度');

      // 2. 有确定总量进度更新：Receiving 64% (64 / 100)
      channelHandle!.emitRaw({
        kind: 'progress',
        operationId: 'op-clone-stream-1',
        seq: 2,
        phase: 'Receiving',
        percent: 64,
        received: 64,
        total: 100,
        message: 'Receiving objects: 64% (64/100)',
      } satisfies CloneStreamFrame);
      flushSync();

      expect(
        host.getTextContent(host.findByTestId(root, 'clone-progress-phase')!),
      ).toBe('接收对象');
      expect(
        host.getTextContent(host.findByTestId(root, 'clone-progress-percent')!),
      ).toBe('64%');
      expect(
        host.getTextContent(host.findByTestId(root, 'clone-progress-counts')!),
      ).toBe('64 / 100');
      expect(progressBar?.getAttribute('aria-valuenow')).toBe('64');

      // 3. 乱序旧 seq（seq <= 2）、不同 operationId 与非法进度帧一律无效，不得回退状态或误触发完成
      channelHandle!.emitRaw({
        kind: 'progress',
        operationId: 'op-clone-stream-1',
        seq: 2,
        phase: 'Counting',
        percent: 10,
        received: 10,
        total: 100,
        message: 'duplicate seq should be ignored',
      } satisfies CloneStreamFrame);
      channelHandle!.emitRaw({
        kind: 'progress',
        operationId: 'op-clone-stream-1',
        seq: 1,
        phase: 'Preparing',
        percent: null,
        received: null,
        total: null,
        message: 'stale seq should be ignored',
      } satisfies CloneStreamFrame);
      channelHandle!.emitRaw({
        kind: 'progress',
        operationId: 'op-clone-other-session',
        seq: 99,
        phase: 'CheckingOut',
        percent: 99,
        received: 99,
        total: 100,
        message: 'foreign operationId progress',
      } satisfies CloneStreamFrame);
      channelHandle!.emitRaw({
        kind: 'completed',
        operationId: 'op-clone-other-session',
        seq: 100,
        repoId: 'repo-foreign',
        worktreePath: '/tmp/foreign',
        canonicalGitDirPath: '/tmp/foreign/.git',
        stateVersion: 1,
      } satisfies CloneStreamFrame);
      // 违反契约不变量（total === null 却携带 percent: 88）必须被 isCloneStreamFrame 拒收
      channelHandle!.emitRaw({
        kind: 'progress',
        operationId: 'op-clone-stream-1',
        seq: 3,
        phase: 'Resolving',
        percent: 88,
        received: 10,
        total: null,
        message: 'invalid forged percent',
      });
      flushSync();

      expect(
        host.getTextContent(host.findByTestId(root, 'clone-progress-phase')!),
      ).toBe('接收对象');
      expect(
        host.getTextContent(host.findByTestId(root, 'clone-progress-percent')!),
      ).toBe('64%');
      expect(
        host.getTextContent(host.findByTestId(root, 'clone-progress-counts')!),
      ).toBe('64 / 100');
      expect(onClonedSpy).not.toHaveBeenCalled();

      // 4. 切到下一未知总量阶段（Resolving, percent: null）必须恢复展示「未知进度」
      channelHandle!.emitRaw({
        kind: 'progress',
        operationId: 'op-clone-stream-1',
        seq: 3,
        phase: 'Resolving',
        percent: null,
        received: null,
        total: null,
        message: null,
      } satisfies CloneStreamFrame);
      flushSync();
      expect(
        host.getTextContent(host.findByTestId(root, 'clone-progress-phase')!),
      ).toBe('解析增量');
      expect(
        host.getTextContent(host.findByTestId(root, 'clone-progress-percent')!),
      ).toBe('未知进度');

      // 5. 流式 completed 帧到达 -> 触发 onCloned 恰好一次
      channelHandle!.emitRaw({
        kind: 'completed',
        operationId: 'op-clone-stream-1',
        seq: 4,
        repoId: 'repo-cloned-1',
        worktreePath: '/tmp/clones/turret',
        canonicalGitDirPath: '/tmp/clones/turret/.git',
        stateVersion: 1,
      } satisfies CloneStreamFrame);
      flushSync();

      expect(onClonedSpy).toHaveBeenCalledTimes(1);
      expect(onClonedSpy).toHaveBeenCalledWith({
        repoId: 'repo-cloned-1',
        worktreePath: '/tmp/clones/turret',
        folderId: 'folder-core',
      });

      // 6. 终态后追帧（更高 seq 的 progress 与重复 completed）一律忽略
      channelHandle!.emitRaw({
        kind: 'progress',
        operationId: 'op-clone-stream-1',
        seq: 5,
        phase: 'CheckingOut',
        percent: 50,
        received: 50,
        total: 100,
        message: 'late frame after completed',
      } satisfies CloneStreamFrame);
      channelHandle!.emitRaw({
        kind: 'completed',
        operationId: 'op-clone-stream-1',
        seq: 6,
        repoId: 'repo-cloned-1',
        worktreePath: '/tmp/clones/turret',
        canonicalGitDirPath: '/tmp/clones/turret/.git',
        stateVersion: 2,
      } satisfies CloneStreamFrame);
      flushSync();

      // 7. 随后 repoClone Promise 终态响应也返回 completed -> 绝不重复调用 onCloned
      cloneDeferred.resolve({
        operationId: 'op-clone-stream-1',
        terminalKind: 'completed',
        repoId: 'repo-cloned-1',
        worktreePath: '/tmp/clones/turret',
        cleanupStatus: 'NotNeeded',
        retainedTempPath: null,
      });
      await flushMicrotasks(8);
      flushSync();

      expect(onClonedSpy).toHaveBeenCalledTimes(1);
      expect(
        host.getTextContent(host.findByTestId(root, 'clone-progress-percent')!),
      ).toBe('100%');
      expect(channelHandle!.closeCalls()).toBeGreaterThanOrEqual(1);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('重复取消幂等、取消后严格等待清理终态才结束且进行中拦截关闭，并支持未接受取消时重试', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;

    const cloneDeferred = createDeferred<CloneRepoResponse>();
    let channelHandle: MockCloneChannelHandle | null = null;
    let cancelCallIndex = 0;

    const cloneRepoSpy = vi.fn(
      async (): Promise<CloneRepoResponse> => await cloneDeferred.promise,
    );
    const cancelCloneSpy = vi.fn(
      async (req: CloneCancelRequest): Promise<CloneCancelResponse> => {
        cancelCallIndex += 1;
        if (cancelCallIndex === 1) {
          // 首次模拟后端未接受取消且未到终态 -> 允许用户重试取消并展示提示
          return {
            operationId: req.operationId,
            accepted: false,
            alreadyTerminal: false,
            cleanupStatus: 'NotNeeded',
            retainedTempPath: null,
          };
        }
        return {
          operationId: req.operationId,
          accepted: true,
          alreadyTerminal: false,
          cleanupStatus: 'Cleaned',
          retainedTempPath: null,
        };
      },
    );
    const onClonedSpy = vi.fn();
    const onCloseSpy = vi.fn();

    try {
      const ClientCloneDialog = await compileClientSvelteComponent<CloneDialogMountProps>(
        'src/components/bookmarks/CloneDialog.svelte',
        host.renderer,
      );

      const root = host.createHostRoot();
      mounted = mount(ClientCloneDialog, {
        target: root,
        renderer: host.renderer,
        props: {
          open: true,
          folderId: null,
          suggestedTargetPath: null,
          onClose: onCloseSpy,
          onCloned: onClonedSpy,
          cloneRepo: cloneRepoSpy,
          cancelClone: cancelCloneSpy,
          createChannel: (_opId, onFrame) => {
            channelHandle = createRawTestChannel(onFrame);
            return channelHandle.channel;
          },
          generateOperationId: () => 'op-clone-cancel-1',
        },
      });
      flushSync();

      typeIntoInput(
        host,
        host.findByTestId(root, 'clone-remote-url-input'),
        'https://github.com/turret-dev/slow-repo.git',
      );
      typeIntoInput(
        host,
        host.findByTestId(root, 'clone-target-path-input'),
        '/tmp/clones/slow-repo',
      );
      host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
      await flushMicrotasks(6);
      flushSync();

      channelHandle!.emitRaw({
        kind: 'progress',
        operationId: 'op-clone-cancel-1',
        seq: 1,
        phase: 'Receiving',
        percent: 35,
        received: 35,
        total: 100,
        message: 'Receiving objects: 35% (35/100)',
      } satisfies CloneStreamFrame);
      flushSync();

      // 1. 首次取消返回 accepted=false && alreadyTerminal=false -> 给出提示并允许重试
      const cancelBtn = host.findByTestId(root, 'clone-cancel-btn');
      expect(cancelBtn).not.toBeNull();
      host.dispatchEvent(cancelBtn!, 'click');
      await flushMicrotasks(8);
      flushSync();

      expect(cancelCloneSpy).toHaveBeenCalledTimes(1);
      expect(host.findByTestId(root, 'clone-dialog-error')).not.toBeNull();
      expect(host.findByTestId(root, 'clone-cancel-btn')?.disabled).toBe(false);

      // 2. 再次点击取消并紧接着重复点击多次 -> 严格幂等，仅多发一次 cancelClone 且不报错
      const retryCancelBtn = host.findByTestId(root, 'clone-cancel-btn')!;
      host.dispatchEvent(retryCancelBtn, 'click');
      host.dispatchEvent(retryCancelBtn, 'click');
      host.dispatchEvent(retryCancelBtn, 'click');
      await flushMicrotasks(8);
      flushSync();

      expect(cancelCloneSpy).toHaveBeenCalledTimes(2);
      expect(cancelCloneSpy).toHaveBeenLastCalledWith({
        operationId: 'op-clone-cancel-1',
      });
      expect(host.findByTestId(root, 'clone-dialog-error')).toBeNull();
      expect(host.findByTestId(root, 'clone-cancel-btn')?.disabled).toBe(true);
      expect(host.getTextContent(host.findByTestId(root, 'clone-progress')!)).toContain(
        '正在取消，等待进程退出与临时目录清理',
      );

      // 3. 即使 cancelClone 已返回 accepted=true，未收到 cancelled 终态帧前仍未结束：
      //    不展示终态清理卡片，点击关闭按钮与按 Escape 均拦截关闭（绝不调用 onClose）
      expect(host.findByTestId(root, 'clone-cleanup-status')).toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'clone-close-btn')!, 'click');
      host.dispatchWindowEvent('keydown', {
        key: 'Escape',
        defaultPrevented: false,
        preventDefault: () => {},
        stopPropagation: () => {},
      });
      flushSync();
      expect(onCloseSpy).not.toHaveBeenCalled();
      expect(onClonedSpy).not.toHaveBeenCalled();

      // 4. 推入 CleaningUp 阶段进度（percent: null），仍处于取消等待态
      channelHandle!.emitRaw({
        kind: 'progress',
        operationId: 'op-clone-cancel-1',
        seq: 2,
        phase: 'CleaningUp',
        percent: null,
        received: null,
        total: null,
        message: 'Cleaning temporary clone directory',
      } satisfies CloneStreamFrame);
      flushSync();
      expect(
        host.getTextContent(host.findByTestId(root, 'clone-progress-phase')!),
      ).toBe('正在清理');
      expect(
        host.getTextContent(host.findByTestId(root, 'clone-progress-percent')!),
      ).toBe('未知进度');
      expect(host.findByTestId(root, 'clone-cleanup-status')).toBeNull();

      // 5. 收到 cancelled 终态帧（Cleaned）-> 正式结束取消并展示清理说明，绝不调用 onCloned
      channelHandle!.emitRaw({
        kind: 'cancelled',
        operationId: 'op-clone-cancel-1',
        seq: 3,
        cleanupStatus: 'Cleaned',
        retainedTempPath: null,
      } satisfies CloneStreamFrame);
      cloneDeferred.resolve({
        operationId: 'op-clone-cancel-1',
        terminalKind: 'cancelled',
        repoId: null,
        worktreePath: null,
        cleanupStatus: 'Cleaned',
        retainedTempPath: null,
      });
      await flushMicrotasks(8);
      flushSync();

      // 终态后追发 completed 帧绝不触发 onCloned
      channelHandle!.emitRaw({
        kind: 'completed',
        operationId: 'op-clone-cancel-1',
        seq: 4,
        repoId: 'repo-should-not-open',
        worktreePath: '/tmp/clones/slow-repo',
        canonicalGitDirPath: '/tmp/clones/slow-repo/.git',
        stateVersion: 1,
      } satisfies CloneStreamFrame);
      flushSync();

      expect(onClonedSpy).not.toHaveBeenCalled();
      const cleanupEl = host.findByTestId(root, 'clone-cleanup-status');
      expect(cleanupEl).not.toBeNull();
      expect(host.getTextContent(cleanupEl!)).toContain('临时目录已清理完成');
      expect(host.findByTestId(root, 'clone-retained-path')).toBeNull();

      // 6. 收到终态后点击关闭按钮即可安全关闭对话框
      host.dispatchEvent(host.findByTestId(root, 'clone-close-btn')!, 'click');
      flushSync();
      expect(onCloseSpy).toHaveBeenCalledTimes(1);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('进行中按 Escape 自动触发取消并拦截关闭，收到 RetainedUncertain / CleanupFailed 时明确警示保留路径 retainedTempPath 与原因，绝不调用 onCloned', async () => {
    const cases: ReadonlyArray<{
      label: string;
      terminalKind: 'cancelled' | 'failed';
      cleanupStatus: CloneCleanupStatus;
      retainedTempPath: string;
      expectedReasonKeyword: string;
      expectedErrorText?: string;
    }> = [
      {
        label: 'cancelled + RetainedUncertain',
        terminalKind: 'cancelled',
        cleanupStatus: 'RetainedUncertain',
        retainedTempPath: '/tmp/turret-clone-uncertain-01',
        expectedReasonKeyword: '归属存疑',
      },
      {
        label: 'failed + CleanupFailed',
        terminalKind: 'failed',
        cleanupStatus: 'CleanupFailed',
        retainedTempPath: '/tmp/turret-clone-failed-02',
        expectedReasonKeyword: '清理失败',
        expectedErrorText: 'https://***@example.com/private/repo.git',
      },
    ];

    for (const [idx, testCase] of cases.entries()) {
      const host = createInMemorySvelteRenderer();
      const restoreGlobals = host.installDomGlobals();
      let mounted: Record<string, unknown> | null = null;

      const cloneDeferred = createDeferred<CloneRepoResponse>();
      let channelHandle: MockCloneChannelHandle | null = null;
      const cancelSpy = vi.fn(
        async (req: CloneCancelRequest): Promise<CloneCancelResponse> => ({
          operationId: req.operationId,
          accepted: true,
          alreadyTerminal: false,
          cleanupStatus: testCase.cleanupStatus,
          retainedTempPath: testCase.retainedTempPath,
        }),
      );
      const onClonedSpy = vi.fn();
      const onCloseSpy = vi.fn();
      const opId = `op-clone-retained-${idx + 1}`;

      try {
        const ClientCloneDialog = await compileClientSvelteComponent<CloneDialogMountProps>(
          'src/components/bookmarks/CloneDialog.svelte',
          host.renderer,
        );

        const openSignal = fromStore(writable<boolean>(true));
        const root = host.createHostRoot();
        mounted = mount(ClientCloneDialog, {
          target: root,
          renderer: host.renderer,
          props: {
            get open() {
              return openSignal.current;
            },
            folderId: null,
            suggestedTargetPath: null,
            onClose: () => {
              onCloseSpy();
              openSignal.current = false;
            },
            onCloned: onClonedSpy,
            cloneRepo: async () => await cloneDeferred.promise,
            cancelClone: cancelSpy,
            createChannel: (_id, onFrame) => {
              channelHandle = createRawTestChannel(onFrame);
              return channelHandle.channel;
            },
            generateOperationId: () => opId,
          },
        });
        flushSync();

        typeIntoInput(
          host,
          host.findByTestId(root, 'clone-remote-url-input'),
          'https://alice:secret123@example.com/private/repo.git',
        );
        typeIntoInput(
          host,
          host.findByTestId(root, 'clone-target-path-input'),
          `/tmp/clones/retained-${idx + 1}`,
        );
        host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
        await flushMicrotasks(6);
        flushSync();

        // 模拟克隆进行中按 Escape：必须先拦截关闭并触发取消请求
        if (testCase.terminalKind === 'cancelled') {
          host.dispatchWindowEvent('keydown', {
            key: 'Escape',
            defaultPrevented: false,
            preventDefault: () => {},
            stopPropagation: () => {},
          });
          await flushMicrotasks(6);
          flushSync();
          expect(onCloseSpy).not.toHaveBeenCalled();
          expect(cancelSpy).toHaveBeenCalledTimes(1);
          expect(cancelSpy).toHaveBeenCalledWith({ operationId: opId });

          channelHandle!.emitRaw({
            kind: 'cancelled',
            operationId: opId,
            seq: 1,
            cleanupStatus: testCase.cleanupStatus,
            retainedTempPath: testCase.retainedTempPath,
          } satisfies CloneStreamFrame);
        } else {
          channelHandle!.emitRaw({
            kind: 'failed',
            operationId: opId,
            seq: 1,
            error: {
              code: 'AuthFailed',
              message:
                'Authentication failed for https://alice:secret123@example.com/private/repo.git',
              retryable: true,
              details: null,
            },
            cleanupStatus: testCase.cleanupStatus,
            retainedTempPath: testCase.retainedTempPath,
          } satisfies CloneStreamFrame);
        }

        cloneDeferred.resolve({
          operationId: opId,
          terminalKind: testCase.terminalKind,
          repoId: null,
          worktreePath: null,
          cleanupStatus: testCase.cleanupStatus,
          retainedTempPath: testCase.retainedTempPath,
        });
        await flushMicrotasks(8);
        flushSync();

        expect(onClonedSpy).not.toHaveBeenCalled();

        const cleanupCard = host.findByTestId(root, 'clone-cleanup-status');
        expect(cleanupCard, testCase.label).not.toBeNull();
        expect(cleanupCard?.getAttribute('role')).toBe('alert');
        expect(host.getTextContent(cleanupCard!)).toContain(
          testCase.expectedReasonKeyword,
        );

        const retainedPathEl = host.findByTestId(root, 'clone-retained-path');
        expect(retainedPathEl, testCase.label).not.toBeNull();
        expect(host.getTextContent(retainedPathEl!).trim()).toBe(
          testCase.retainedTempPath,
        );
        expect(retainedPathEl?.getAttribute('title')).toBe(
          testCase.retainedTempPath,
        );

        if (testCase.expectedErrorText !== undefined) {
          const errAlert = host.findByTestId(root, 'clone-dialog-error');
          expect(errAlert).not.toBeNull();
          const errText = host.getTextContent(errAlert!);
          expect(errText).toContain(testCase.expectedErrorText);
          expect(errText).not.toContain('secret123');
        }

        // 终态后按 Escape 可安全关闭弹窗
        host.dispatchWindowEvent('keydown', {
          key: 'Escape',
          defaultPrevented: false,
          preventDefault: () => {},
          stopPropagation: () => {},
        });
        flushSync();
        expect(onCloseSpy).toHaveBeenCalledTimes(1);
        expect(host.findByTestId(root, 'clone-dialog')).toBeNull();
      } finally {
        if (mounted !== null) {
          await unmount(mounted);
        }
        restoreGlobals();
      }
    }
  });

  it('使用生产默认 createOperationIpcChannel 通道链路时完成后可靠释放通道（零泄漏）', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    const initialActiveChannels = getActiveIpcChannelCount();

    const cloneRepoSpy = vi.fn(
      async (
        req: CloneRepoRequest,
        onEvent: IpcChannelLike<CloneStreamFrame>,
      ): Promise<CloneRepoResponse> => {
        const raw: unknown = onEvent.rawChannel;
        const onMessage: unknown =
          raw !== null && typeof raw === 'object'
            ? Reflect.get(raw, 'onmessage')
            : null;
        expect(typeof onMessage).toBe('function');
        const send = onMessage as (frame: CloneStreamFrame) => void;
        send({
          kind: 'progress',
          operationId: req.operationId,
          seq: 1,
          phase: 'CheckingOut',
          percent: 80,
          received: 80,
          total: 100,
          message: 'Checking out files: 80% (80/100)',
        });
        send({
          kind: 'completed',
          operationId: req.operationId,
          seq: 2,
          repoId: 'repo-default-channel',
          worktreePath: req.targetPath,
          canonicalGitDirPath: `${req.targetPath}/.git`,
          stateVersion: 1,
        });
        return {
          operationId: req.operationId,
          terminalKind: 'completed',
          repoId: 'repo-default-channel',
          worktreePath: req.targetPath,
          cleanupStatus: 'NotNeeded',
          retainedTempPath: null,
        };
      },
    );
    const onClonedSpy = vi.fn();

    try {
      const ClientCloneDialog = await compileClientSvelteComponent<CloneDialogMountProps>(
        'src/components/bookmarks/CloneDialog.svelte',
        host.renderer,
      );

      const root = host.createHostRoot();
      mounted = mount(ClientCloneDialog, {
        target: root,
        renderer: host.renderer,
        props: {
          open: true,
          folderId: null,
          suggestedTargetPath: '/tmp/default-channel-root',
          onClose: () => {},
          onCloned: onClonedSpy,
          cloneRepo: cloneRepoSpy,
        },
      });
      flushSync();

      typeIntoInput(
        host,
        host.findByTestId(root, 'clone-remote-url-input'),
        'https://github.com/turret-dev/default-ch.git',
      );
      host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
      await flushMicrotasks(10);
      flushSync();

      expect(cloneRepoSpy).toHaveBeenCalledTimes(1);
      expect(cloneRepoSpy.mock.calls[0]?.[0].targetPath).toBe(
        '/tmp/default-channel-root/default-ch',
      );
      expect(onClonedSpy).toHaveBeenCalledTimes(1);
      expect(onClonedSpy).toHaveBeenCalledWith({
        repoId: 'repo-default-channel',
        worktreePath: '/tmp/default-channel-root/default-ch',
        folderId: null,
      });
      expect(getActiveIpcChannelCount()).toBe(initialActiveChannels);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('D-R1-P1-05/P1-06/P1-07/P2-01/P2-05：保留含尾随空格的原始目标路径、移除原始远程地址 tooltip、支持独立分组选择与原生窗口关闭协调', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;

    const capturedRequests: CloneRepoRequest[] = [];
    const capturedPrechecks: string[] = [];
    const cloneDeferred = createDeferred<CloneRepoResponse>();
    let channelHandle: MockCloneChannelHandle | null = null;
    const cancelSpy = vi.fn(
      async (req: CloneCancelRequest): Promise<CloneCancelResponse> => ({
        operationId: req.operationId,
        accepted: true,
        alreadyTerminal: false,
        cleanupStatus: 'Cleaned',
        retainedTempPath: null,
      }),
    );

    let closeCoordinator: {
      isActive: () => boolean;
      cancelAndWaitForTerminal: () => Promise<{
        status: string;
        cleanupStatus: CloneCleanupStatus | null;
        retainedTempPath: string | null;
      }>;
    } | null = null;

    const folders: BookmarkFolder[] = [
      { id: 'folder-work', name: 'Work Repos', parentId: null, sortOrder: 0 },
      { id: 'folder-oss', name: 'OSS Repos', parentId: null, sortOrder: 1 },
    ];

    try {
      const ClientCloneDialog = await compileClientSvelteComponent<CloneDialogMountProps>(
        'src/components/bookmarks/CloneDialog.svelte',
        host.renderer,
      );
      const root = host.createHostRoot();
      mounted = mount(ClientCloneDialog, {
        target: root,
        renderer: host.renderer,
        props: {
          open: true,
          folderId: null,
          suggestedTargetPath: null,
          folders,
          onClose: () => {},
          onCloned: () => {},
          onCloseCoordinatorReady: (coord) => {
            closeCoordinator = coord;
          },
          checkTargetPath: (rawPath) => {
            capturedPrechecks.push(rawPath);
            return null;
          },
          createChannel: (_opId, onFrame) => {
            channelHandle = createRawTestChannel(onFrame);
            return channelHandle.channel;
          },
          cloneRepo: async (req) => {
            capturedRequests.push(req);
            return await cloneDeferred.promise;
          },
          cancelClone: cancelSpy,
          generateOperationId: () => 'op-r2-guard-1',
        },
      });
      flushSync();

      // D-R1-P2-01：界面明确提示目标目录必须尚不存在（禁止暗示允许已有空目录）
      const dialogText = host.getTextContent(host.findByTestId(root, 'clone-dialog')!);
      expect(dialogText).toContain('必须尚不存在');
      expect(dialogText).not.toContain('不存在或空的目录');

      // D-R1-P1-06：远程地址输入框不得在 title tooltip 中暴露原始含凭据 URL
      const remoteInput = host.findByTestId(root, 'clone-remote-url-input')!;
      const secretUrl = 'https://FAKE_TOKEN:x@example.invalid/repo.git?access_token=FAKE_QUERY';
      typeIntoInput(host, remoteInput, secretUrl);
      expect(remoteInput.getAttribute('title')).toBeNull();

      // D-R1-P1-05：保留用户输入目标路径中的尾随空格（绝不静默 trim）
      const targetInput = host.findByTestId(root, 'clone-target-path-input')!;
      const rawPathWithTrailingSpace = '/tmp/turret-demo-trailing ';
      typeIntoInput(host, targetInput, rawPathWithTrailingSpace);

      // D-R1-P2-05：独立分组下拉框可见且可选
      const folderSelect = host.findByTestId(root, 'clone-folder-select')!;
      expect(folderSelect).not.toBeNull();
      selectOptionValue(host, folderSelect, 'folder-oss');

      host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
      await flushMicrotasks(8);
      flushSync();

      expect(capturedPrechecks).toEqual([rawPathWithTrailingSpace]);
      expect(capturedRequests).toHaveLength(1);
      expect(capturedRequests[0].targetPath).toBe(rawPathWithTrailingSpace);

      // 进度界面中远程地址必须完整脱敏，绝不残留 FAKE_TOKEN 或 FAKE_QUERY
      const progressText = host.getTextContent(host.findByTestId(root, 'clone-progress')!);
      expect(progressText).not.toContain('FAKE_TOKEN');
      expect(progressText).not.toContain('FAKE_QUERY');
      expect(progressText).toContain('https://***@example.invalid/repo.git?access_token=***');

      // D-R1-P1-07：原生窗口关闭协调器检测到在途 Clone，发起取消并等待真实终态帧后才放行
      expect(closeCoordinator).not.toBeNull();
      expect(closeCoordinator!.isActive()).toBe(true);

      let waitSettled = false;
      const waitPromise = closeCoordinator!.cancelAndWaitForTerminal().then((res) => {
        waitSettled = true;
        return res;
      });
      await flushMicrotasks(8);
      flushSync();

      expect(cancelSpy).toHaveBeenCalledWith({ operationId: 'op-r2-guard-1' });
      expect(waitSettled).toBe(false);

      // 推送 cancelled 终态帧后，关闭协调器才释放等待并返回精确清理状态
      channelHandle!.emitRaw({
        kind: 'cancelled',
        operationId: 'op-r2-guard-1',
        seq: 2,
        cleanupStatus: 'Cleaned',
        retainedTempPath: null,
      } satisfies CloneStreamFrame);
      cloneDeferred.resolve({
        operationId: 'op-r2-guard-1',
        terminalKind: 'cancelled',
        repoId: null,
        worktreePath: null,
        cleanupStatus: 'Cleaned',
        retainedTempPath: null,
      });
      await flushMicrotasks(8);
      flushSync();

      const waitResult = await waitPromise;
      expect(waitSettled).toBe(true);
      expect(waitResult).toEqual({
        status: 'cancelled',
        cleanupStatus: 'Cleaned',
        retainedTempPath: null,
      });
      expect(closeCoordinator!.isActive()).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});
