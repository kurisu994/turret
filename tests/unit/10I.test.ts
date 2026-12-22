// 10I 波次前端全部 P0 回归单测（10D-P0-01 / 10E-P0-04 / 10E-P0-05 / 10E-P0-06 / 10F-P0-02 / 10F-P0-03 / 10F-P0-04 / 10F-P0-07 / 10I-R2 P0-04/P0-07/P0-09/P0-10）

import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  TAURI_ACTION_EVENT_NAME,
  buildNativeMenuSyncItems,
  evaluateTextInputFocusGuard,
  getActionById,
  type ActionRuntimeContext,
} from '$lib/actions';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  createIpcChannel,
  extractConfirmedAiConfigVersion,
  invokeAiSecretStatus,
  setIpcTransportAdapter,
  type CommandError,
  type IpcChannelLike,
  type IpcEventEnvelope,
  type IpcStreamFrame,
  type WindowKind,
} from '$lib/ipc';
import { PRODUCTION_DELIVERED_WAVES, createActionsStore } from '$stores/actions.svelte';
import {
  createDraftStore,
  invokeSyncAiRuntimeConfig,
  syncDispatchedAiConfigVersionFloor,
  type AiGenerationTransport,
  type DraftStore,
} from '$stores/draft.svelte';
import {
  clampWindowToVisibleDisplays,
  createDefaultLayoutPersistenceAdapter,
  createLayoutStore,
  type DisplayRect,
  type LayoutPersistenceAdapter,
  type VersionedLayoutSnapshot,
} from '$stores/layout.svelte';
import {
  DEFAULT_SETTINGS_STORAGE_KEY,
  MAX_BASE_URL_PERCENT_DECODE_PASSES,
  SecretAdapterError,
  createIpcSecretAdapter,
  createMemoryStorageAdapter,
  createSettingsStore,
  validateBaseUrl,
} from '$stores/settings.svelte';
import * as AppModule from '../../src/App.svelte';
import * as ActivityModule from '../../src/components/toolbar/Activity.svelte';
import * as ToolbarModule from '../../src/components/toolbar/Toolbar.svelte';

function readModuleExport<T>(mod: object, exportName: string): T {
  if (!(exportName in mod)) {
    throw new Error(`Expected module export "${exportName}" to exist`);
  }
  const candidate: unknown = Reflect.get(mod, exportName);
  const widened: unknown = candidate;
  return widened as T;
}

interface ActivityTaskLike {
  taskId: string;
  operationId: string;
  requestId: string | null;
  status: 'running' | 'completed' | 'failed' | 'cancelled';
  cancelling: boolean;
  subscriptionActive: boolean;
  lines: readonly { text: string; stream: string }[];
}

interface ActivityControllerLike {
  getTask(taskId: string): ActivityTaskLike | null;
  requestCancel(taskId: string): Promise<boolean>;
  dispose(): void;
}

interface AiActivityCoordinatorLike {
  trackGeneration(request: {
    repoId: string;
    requestId: string;
    operationId: string;
  }): ActivityTaskLike;
  reconcile(): void;
  getTrackedCount(): number;
  dispose(): void;
}

interface ToolbarDispatchOutcomeLike {
  actionId: string;
  source: string;
  executed: boolean;
  deduplicated: boolean;
  reason?: string;
}

interface ToolbarControllerLike {
  registerActionHandler(actionId: string, handler: () => void | Promise<void>): () => void;
  handleNativeMenuEvent(
    envelope: IpcEventEnvelope<unknown>,
    options?: {
      contextOverride?: Partial<ActionRuntimeContext>;
    },
  ): Promise<ToolbarDispatchOutcomeLike | null>;
  dispose(): void;
}

const createActivityController = readModuleExport<
  (options?: { now?: () => number }) => ActivityControllerLike
>(ActivityModule, 'createActivityController');

const createAiActivityCoordinator = readModuleExport<
  (options: {
    draft: DraftStore;
    activity: ActivityControllerLike;
  }) => AiActivityCoordinatorLike
>(AppModule, 'createAiActivityCoordinator');

const syncLocalAiConfigVersionFloor = readModuleExport<
  (
    currentLatestVersion: number,
    remoteConfirmedVersion: number | null | undefined,
  ) => number
>(AppModule, 'syncLocalAiConfigVersionFloor');

const parseNativeMenuActionPayload = readModuleExport<
  (
    eventName: string,
    payload: unknown,
  ) => {
    actionId: string;
    repoId: string | null;
    invocationId: string | null;
    windowLabel: string | null;
    selectionEpoch: number | null;
  } | null
>(ToolbarModule, 'parseNativeMenuActionPayload');

const createToolbarController = readModuleExport<
  (options?: {
    actions?: ReturnType<typeof createActionsStore>;
    deliveredWaves?: ReadonlySet<string>;
    getContext?: () => ActionRuntimeContext;
    getActiveRepoId?: () => string | null;
    getWindowLabel?: () => string | null;
    getSelectionEpoch?: () => number;
    isWindowActive?: () => boolean;
    bindStoreImmediately?: boolean;
  }) => ToolbarControllerLike
>(ToolbarModule, 'createToolbarController');

function createDeferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe('10I Frontend P0 Regression Suite', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  // ==========================================================================
  // 1. 10D-P0-01 & 10I-R2 P0-04: Base URL 路径参数/多层编码凭据拦截、只读快照与 saveGeneral() 全量重验
  // ==========================================================================
  it('10D-P0-01: rejects ;api_key=, %3Fapi_key%3D, and 3+ layer percent-encoded credentials in Base URL, freezes exposed views, and enforces full re-validation in saveGeneral/load', async () => {
    expect(MAX_BASE_URL_PERCENT_DECODE_PASSES).toBe(4);

    // 路径参数凭据与 1~6 层百分号编码敏感结构全部拒绝（含 10I R2 P0-04 3+ 层编码向量）
    for (const maliciousUrl of [
      'https://api.example.com/v1;api_key=sk-leak-123',
      'https://api.example.com/v1;token=tok-leak',
      'https://api.example.com/v1%3Fapi_key%3Dsk-leak-456',
      'https://api.example.com/v1%3fapi_key%3dsk-leak-lower',
      'https://api.example.com/v1%23fragment-secret',
      'https://user%40api.example.com/v1',
      'https://api.example.com/v1%3Bsecret%3Dabc',
      'https://api.example.com/v1%253Fapi_key%253Ddouble-encoded',
      // 3 层百分号编码（P0-04 核心向量）与大小写变体
      'https://example.test/v1%25253Bapi_key%25253Ddemo',
      'https://example.test/v1%25253bAPI_KEY%25253ddemo',
      'https://example.test/v1%252523secret',
      'https://user%252540example.test/v1',
      // 4 层与 5~6 层超限残余敏感编码
      'https://example.test/v1%2525253Fapi_key%2525253Ddemo',
      'https://example.test/v1%252525253Btoken%252525253Dabc',
      'https://example.test/v1%252525252525',
    ]) {
      expect(
        validateBaseUrl(maliciousUrl),
        `Expected Base URL to be rejected: ${maliciousUrl}`,
      ).not.toBeNull();
    }

    // 正常合法地址与合法单层 UTF-8 路径编码放行
    expect(validateBaseUrl('https://api.example.com/v1')).toBeNull();
    expect(validateBaseUrl('http://127.0.0.1:11434/v1')).toBeNull();
    expect(validateBaseUrl('https://api.example.com/v1/%E4%B8%AD%E6%96%87')).toBeNull();

    // 暴露的 store.ai / store.general 视图已冻结，严禁原地篡改绕过校验
    const storage = createMemoryStorageAdapter();
    const store = createSettingsStore({
      storage,
      secrets: {
        setApiKey: () => undefined,
        clearApiKey: () => undefined,
        hasApiKey: () => false,
      },
    });
    expect(Object.isFrozen(store.ai)).toBe(true);
    expect(Object.isFrozen(store.general)).toBe(true);
    expect(
      Reflect.set(store.ai, 'baseUrl', 'https://evil.example/v1;api_key=bypass'),
    ).toBe(false);
    expect(store.ai.baseUrl).not.toContain('evil.example');

    // 持久化脏数据（含 3 层百分号编码 Base URL）在 load() 时必须被净化回安全默认值并回写存储
    storage.setItem(
      DEFAULT_SETTINGS_STORAGE_KEY,
      JSON.stringify({
        version: 1,
        general: {
          gitPath: '/usr/bin/git',
          externalEditor: 'code',
          externalDiffTool: '',
        },
        ai: {
          baseUrl: 'https://example.test/v1%25253Bapi_key%25253Ddemo',
          model: 'gpt-4o-mini',
          systemPrompt: '',
          charBudget: 24000,
          includeRecentTitles: true,
          recentTitleLimit: 5,
        },
      }),
    );
    await store.load();
    expect(store.ai.baseUrl).not.toContain('api_key');
    expect(store.ai.baseUrl).not.toContain('%25253B');
    const sanitizedRaw = storage.getItem(DEFAULT_SETTINGS_STORAGE_KEY) ?? '';
    expect(sanitizedRaw).not.toContain('api_key');
    expect(sanitizedRaw).not.toContain('%25253B');

    // saveGeneral() 同样走统一完整配置重验：常规字段含控制字符立即拒绝落盘且保留旧盘数据
    const beforeRaw = storage.getItem(DEFAULT_SETTINGS_STORAGE_KEY);
    const badGeneralRes = store.saveGeneral({
      gitPath: '/usr/bin/git\n--evil',
      externalEditor: 'code',
      externalDiffTool: '',
    });
    expect(badGeneralRes.ok).toBe(false);
    expect(badGeneralRes.errors.gitPath).toBeTruthy();
    expect(storage.getItem(DEFAULT_SETTINGS_STORAGE_KEY)).toBe(beforeRaw);

    // 合法 saveGeneral() 通过完整重验并安全持久化
    const okGeneralRes = store.saveGeneral({
      gitPath: '/usr/bin/git',
      externalEditor: 'zed',
      externalDiffTool: 'opendiff',
    });
    expect(okGeneralRes.ok).toBe(true);
    expect(store.general.externalEditor).toBe('zed');
  });

  // ==========================================================================
  // 2. 10E-P0-04 & 10I-R2 P0-07: createIpcSecretAdapter() 读写查、confirmedConfigVersion 水位同步与单调 configVersion 阻断
  // ==========================================================================
  it('10E-P0-04: verifies createIpcSecretAdapter IPC routing, confirmedConfigVersion probe/floor sync, and monotonic configVersion ai.config.sync gating', async () => {
    let keyStored = false;
    let latestSyncedConfigVersion = 4;
    const recordedActions: Array<{ command: string; actionId: string; repoId: unknown }> = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        const actionId = String(args?.actionId ?? '');
        recordedActions.push({ command, actionId, repoId: args?.repoId });

        if (command === IPC_COMMANDS.ACTION_DISPATCH && actionId.startsWith('ai.secret.set:')) {
          const parsed = JSON.parse(actionId.slice('ai.secret.set:'.length)) as {
            apiKey?: string;
          };
          expect(parsed.apiKey).toBe('sk-live-10i-test-token');
          keyStored = true;
          const ok: unknown = undefined;
          return ok as T;
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH && actionId === 'ai.secret.status') {
          if (keyStored) {
            const payload: unknown = {
              configured: true,
              confirmedConfigVersion: latestSyncedConfigVersion,
              details: {
                account: 'default',
                confirmedConfigVersion: latestSyncedConfigVersion,
              },
            };
            return payload as T;
          }
          const missingErr: CommandError = {
            code: 'AuthFailed',
            message: 'AI API key is not configured in system keychain',
            retryable: false,
            details: {
              reason: 'keychain_missing',
              category: 'NotFound',
              account: 'default',
              confirmedConfigVersion: latestSyncedConfigVersion,
            },
          };
          throw missingErr;
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH && actionId === 'ai.secret.clear') {
          keyStored = false;
          const ok: unknown = undefined;
          return ok as T;
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH && actionId.startsWith('ai.config.sync:')) {
          const parsed = JSON.parse(actionId.slice('ai.config.sync:'.length)) as {
            configVersion?: number;
            baseUrl?: string;
            model?: string;
            apiKeyConfigured?: unknown;
            allowInsecureRemoteHttp?: unknown;
          };
          // 严禁携带前端伪造安全绕过字段
          expect(parsed.apiKeyConfigured).toBeUndefined();
          expect(parsed.allowInsecureRemoteHttp).toBeUndefined();
          const ver = parsed.configVersion ?? 0;
          if (ver <= latestSyncedConfigVersion) {
            const staleErr: CommandError = {
              code: 'StaleState',
              message: 'stale_config_version',
              retryable: false,
              details: {
                reason: 'stale_config_version',
                latestConfigVersion: latestSyncedConfigVersion,
                confirmedConfigVersion: latestSyncedConfigVersion,
                incomingConfigVersion: parsed.configVersion ?? null,
              },
            };
            throw staleErr;
          }
          latestSyncedConfigVersion = ver;
          const ok: unknown = undefined;
          return ok as T;
        }
        throw new Error(`Unexpected IPC command: ${command} (${actionId})`);
      },
    });

    // 直接测试 createIpcSecretAdapter() 与 invokeAiSecretStatus() 水位提取完整链路
    const missingProbe = await invokeAiSecretStatus();
    expect(missingProbe.configured).toBe(false);
    expect(missingProbe.confirmedConfigVersion).toBe(4);
    expect(missingProbe.error).toBeNull();

    const adapter = createIpcSecretAdapter();
    expect(await adapter.hasApiKey('default')).toBe(false);
    expect(adapter.getLastConfirmedConfigVersion?.()).toBe(4);
    await adapter.setApiKey('default', 'sk-live-10i-test-token');
    expect(await adapter.hasApiKey('default')).toBe(true);
    expect(adapter.getLastConfirmedConfigVersion?.()).toBe(4);
    await adapter.clearApiKey('default');
    expect(await adapter.hasApiKey('default')).toBe(false);

    // 默认 createSettingsStore()（不传 secrets）自动同步后端 confirmedConfigVersion 水位
    const prodStore = createSettingsStore({
      storage: createMemoryStorageAdapter(),
    });
    await prodStore.load();
    expect(prodStore.apiKeyUnavailable).toBe(false);
    expect(prodStore.ai.apiKeyConfigured).toBe(false);
    expect(prodStore.hasConfirmedConfigVersionProbe).toBe(true);
    expect(prodStore.confirmedConfigVersion).toBe(4);
    expect(syncLocalAiConfigVersionFloor(0, prodStore.confirmedConfigVersion)).toBe(4);
    expect(syncLocalAiConfigVersionFloor(7, prodStore.confirmedConfigVersion)).toBe(7);

    const savedKey = await prodStore.saveApiKey('sk-live-10i-test-token');
    expect(savedKey.ok).toBe(true);
    expect(prodStore.ai.apiKeyConfigured).toBe(true);

    const clearedKey = await prodStore.clearApiKey();
    expect(clearedKey.ok).toBe(true);
    expect(prodStore.ai.apiKeyConfigured).toBe(false);

    // 后端报错非 keychain_missing（如 IoError）时必须抛出 SecretAdapterError，且仍保留 confirmedConfigVersion
    setIpcTransportAdapter({
      async invoke<T>(): Promise<T> {
        const ioErr: CommandError = {
          code: 'IoError',
          message: 'keychain daemon timeout',
          retryable: true,
          details: { confirmedConfigVersion: 8 },
        };
        throw ioErr;
      },
    });
    await expect(adapter.hasApiKey('default')).rejects.toBeInstanceOf(SecretAdapterError);
    expect(adapter.getLastConfirmedConfigVersion?.()).toBe(8);

    // 恢复 transport 验证 ai.config.sync 单调 configVersion 水位抬高与过期版本拒收
    latestSyncedConfigVersion = 20;
    const syncedVersions: number[] = [];
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        const actionId = String(args?.actionId ?? '');
        if (command === IPC_COMMANDS.ACTION_DISPATCH && actionId.startsWith('ai.config.sync:')) {
          const parsed = JSON.parse(actionId.slice('ai.config.sync:'.length)) as {
            configVersion?: number;
          };
          const ver = parsed.configVersion ?? 0;
          syncedVersions.push(ver);
          if (ver <= latestSyncedConfigVersion) {
            const staleErr: CommandError = {
              code: 'StaleState',
              message: 'stale_config_version',
              retryable: false,
              details: {
                reason: 'stale_config_version',
                latestConfigVersion: latestSyncedConfigVersion,
                confirmedConfigVersion: latestSyncedConfigVersion,
              },
            };
            throw staleErr;
          }
          latestSyncedConfigVersion = ver;
          const ok: unknown = undefined;
          return ok as T;
        }
        const ok: unknown = undefined;
        return ok as T;
      },
    });

    // 重载/多窗口抬高下限水位后，自动分配的下一个 configVersion 严格大于后端已确认水位 20
    expect(syncDispatchedAiConfigVersionFloor(20)).toBeGreaterThanOrEqual(20);
    await invokeSyncAiRuntimeConfig({
      baseUrl: 'https://api.example.com/v1',
      model: 'gpt-4o-mini',
    });
    expect(latestSyncedConfigVersion).toBeGreaterThan(20);
    const currentConfirmed = latestSyncedConfigVersion;

    let caughtStale: unknown = null;
    try {
      await invokeSyncAiRuntimeConfig({
        configVersion: currentConfirmed - 1,
        baseUrl: 'https://api.example.com/v1',
        model: 'gpt-4o-mini',
      });
    } catch (err) {
      caughtStale = err;
    }
    expect(caughtStale).toMatchObject({ code: 'StaleState' });
    expect(extractConfirmedAiConfigVersion(caughtStale)).toBe(currentConfirmed);
    expect(latestSyncedConfigVersion).toBe(currentConfirmed);
    expect(syncedVersions.length).toBe(2);
    expect(recordedActions.some((a) => a.actionId === 'ai.secret.status')).toBe(true);
  });

  // ==========================================================================
  // 3. 10E-P0-05: AI 取消失败重试精准绑定 lastCancelErrorRequestId（等待 in_flight 派发后再取消）
  // ==========================================================================
  it('10E-P0-05: binds parameterless retryCancelAiGeneration to lastCancelErrorRequestId even after a newer request succeeds', async () => {
    const cancelCalls: string[] = [];
    let firstReqId = '';
    let failFirstCancelForReq1 = true;
    const dispatchedSignals = new Map<string, ReturnType<typeof createDeferred<void>>>();

    const transport: AiGenerationTransport = {
      async createChannel(onMessage, binding) {
        return await createIpcChannel<IpcStreamFrame>(onMessage, binding);
      },
      async generateCommitMessage(request) {
        dispatchedSignals.get(request.requestId)?.resolve();
        // 保持在途等待取消
        return await new Promise<void>(() => {});
      },
      async cancelGeneration(requestId: string) {
        cancelCalls.push(requestId);
        if (requestId === firstReqId && failFirstCancelForReq1) {
          failFirstCancelForReq1 = false;
          const err: CommandError = {
            code: 'IoError',
            message: 'temporary ipc disconnect during cancel',
            retryable: true,
            details: null,
          };
          throw err;
        }
      },
    };

    const draft = createDraftStore({
      repoId: 'repo-10e-p005',
      indexVersion: 1,
      aiTransport: transport,
    });

    const h1 = draft.startAiGeneration({
      repoId: 'repo-10e-p005',
      indexVersion: 1,
    });
    expect(h1.started).toBe(true);
    firstReqId = h1.identity!.requestId;
    const req1Dispatched = createDeferred<void>();
    dispatchedSignals.set(firstReqId, req1Dispatched);
    await req1Dispatched.promise;
    expect(draft.getRequestDispatchState(firstReqId)).toBe('in_flight');

    // 请求 1 进入 in_flight 后停止取消底层 IPC 失败：记录 lastCancelErrorRequestId === firstReqId
    const stop1 = await draft.stopAiGeneration('user_cancel');
    expect(stop1.ok).toBe(false);
    expect(stop1.status).toBe('failed');
    expect(stop1.requestId).toBe(firstReqId);
    expect(stop1.backendConfirmed).toBe(false);
    expect(draft.lastCancelErrorRequestId).toBe(firstReqId);
    expect(draft.lastCancelError?.code).toBe('IoError');

    // 启动请求 2、待其进入 in_flight 后正常取消成功：lastCancelRecord 变为 req2，但 lastCancelErrorRequestId 仍精准指向 firstReqId
    const h2 = draft.startAiGeneration({
      repoId: 'repo-10e-p005',
      indexVersion: 1,
    });
    expect(h2.started).toBe(true);
    const secondReqId = h2.identity!.requestId;
    expect(secondReqId).not.toBe(firstReqId);
    const req2Dispatched = createDeferred<void>();
    dispatchedSignals.set(secondReqId, req2Dispatched);
    await req2Dispatched.promise;
    expect(draft.getRequestDispatchState(secondReqId)).toBe('in_flight');

    const stop2 = await draft.stopAiGeneration('user_cancel');
    expect(stop2.ok).toBe(true);
    expect(stop2.backendConfirmed).toBe(true);
    expect(draft.lastCancelRecord?.requestId).toBe(secondReqId);
    expect(draft.lastCancelErrorRequestId).toBe(firstReqId);

    // 无参调用 retryCancelAiGeneration() 必须精准重试失败的 firstReqId，而非误打 secondReqId
    const retryRes = await draft.retryCancelAiGeneration();
    expect(retryRes.ok).toBe(true);
    expect(retryRes.requestId).toBe(firstReqId);
    expect(retryRes.backendConfirmed).toBe(true);
    expect(cancelCalls).toEqual([firstReqId, secondReqId, firstReqId]);
    expect(draft.lastCancelErrorRequestId).toBeNull();
    expect(draft.lastCancelError).toBeNull();
  });

  // ==========================================================================
  // 4. 10E-P0-06 & 10I-R2 P0-09: AI 取消 IPC 失败保留可重试 Activity，通过真实生产协调器回调收口
  // ==========================================================================
  it('10E-P0-06: keeps Activity running and retryable on cancel IPC failure, closing via real production createAiActivityCoordinator callbacks only after backend confirmation', async () => {
    let shouldRejectCancel = true;
    const dispatched = createDeferred<void>();

    const transport: AiGenerationTransport = {
      async createChannel(onMessage, binding) {
        return await createIpcChannel<IpcStreamFrame>(onMessage, binding);
      },
      async generateCommitMessage() {
        dispatched.resolve();
        return await new Promise<void>(() => {});
      },
      async cancelGeneration() {
        if (shouldRejectCancel) {
          const err: CommandError = {
            code: 'StaleState',
            message: 'cancel delivery failed',
            retryable: true,
            details: { reason: 'ai_cancel_transient' },
          };
          throw err;
        }
      },
    };

    const draft = createDraftStore({
      repoId: 'repo-10e-p006',
      indexVersion: 2,
      aiTransport: transport,
    });
    const activity = createActivityController();
    const coordinator = createAiActivityCoordinator({ draft, activity });

    const handle = draft.startAiGeneration({
      repoId: 'repo-10e-p006',
      indexVersion: 2,
    });
    expect(handle.started).toBe(true);
    const reqId = handle.identity!.requestId;
    const task = coordinator.trackGeneration(handle.request!);

    await dispatched.promise;
    expect(draft.getRequestDispatchState(reqId)).toBe('in_flight');

    // 第一次点击取消：底层 IPC 失败 -> 仅完成本地废弃，真实生产协调器绝不将 Activity 虚假标为已取消
    const firstCancelOk = await activity.requestCancel(task.taskId);
    expect(firstCancelOk).toBe(false);
    const afterFirstCancel = activity.getTask(task.taskId)!;
    expect(afterFirstCancel.status).toBe('running');
    expect(afterFirstCancel.cancelling).toBe(false);
    expect(
      afterFirstCancel.lines.some((line) => line.text.includes('AI 提交信息生成已取消')),
    ).toBe(false);

    const lifecycleAfterFail = draft.getCancelLifecycle(reqId);
    expect(lifecycleAfterFail?.phase).toBe('cancel_failed');
    expect(lifecycleAfterFail?.localDiscarded).toBe(true);
    expect(lifecycleAfterFail?.backendConfirmed).toBe(false);

    // 底层恢复后再次通过 Activity 真实取消回调重试 -> 生产协调器订阅自动收口为 cancelled 并解绑
    shouldRejectCancel = false;
    const retryCancelOk = await activity.requestCancel(task.taskId);
    expect(retryCancelOk).toBe(true);
    expect(draft.getCancelLifecycle(reqId)?.phase).toBe('cancelled');
    expect(draft.getCancelLifecycle(reqId)?.backendConfirmed).toBe(true);

    const afterConfirm = activity.getTask(task.taskId)!;
    expect(afterConfirm.status).toBe('cancelled');
    expect(afterConfirm.subscriptionActive).toBe(false);
    expect(coordinator.getTrackedCount()).toBe(0);

    coordinator.dispose();
    activity.dispose();
  });

  // ==========================================================================
  // 4.5. 10I-R2 P0-09: 取消竞态（未派发取消 + 后端已完成时取消）通过真实生产回调完整收口 Activity
  // ==========================================================================
  it('10I-P0-09: closes Activity via real production callbacks for uninvoked cancel and in-flight cancel when backend already completed', async () => {
    // 场景 A：尚未派发底层 invoke（uninvoked）即点击取消 -> 零后端取消调用，生产回调直接收口为 cancelled
    let uninvokedGenerateCalls = 0;
    let uninvokedCancelCalls = 0;
    const uninvokedTransport: AiGenerationTransport = {
      async createChannel(onMessage, binding) {
        return await createIpcChannel<IpcStreamFrame>(onMessage, binding);
      },
      async generateCommitMessage() {
        uninvokedGenerateCalls += 1;
      },
      async cancelGeneration() {
        uninvokedCancelCalls += 1;
      },
    };

    const draftA = createDraftStore({
      repoId: 'repo-10i-p009-a',
      indexVersion: 1,
      initialSubject: 'User draft subject',
      initialBody: 'User draft body',
      aiTransport: uninvokedTransport,
    });
    const activityA = createActivityController();
    const coordinatorA = createAiActivityCoordinator({ draft: draftA, activity: activityA });

    const handleA = draftA.startAiGeneration({
      repoId: 'repo-10i-p009-a',
      indexVersion: 1,
    });
    expect(handleA.started).toBe(true);
    const reqIdA = handleA.identity!.requestId;
    expect(draftA.getRequestDispatchState(reqIdA)).toBe('uninvoked');

    const taskA = coordinatorA.trackGeneration(handleA.request!);
    expect(activityA.getTask(taskA.taskId)?.status).toBe('running');

    // 在微任务派发底层 invoke 之前直接通过生产取消入口停止
    const stopA = await draftA.stopAiGeneration('user_cancel');
    expect(stopA.ok).toBe(true);
    expect(stopA.cancelledBeforeInvoke).toBe(true);
    expect(stopA.dispatchState).toBe('uninvoked');
    expect(stopA.backendConfirmed).toBe(false);
    expect(stopA.phase).toBe('cancelled');

    // 生产协调器经 subscribeAiLifecycle 自动收口 Activity（绝无手动 markCancelled 绕过）
    const closedTaskA = activityA.getTask(taskA.taskId)!;
    expect(closedTaskA.status).toBe('cancelled');
    expect(closedTaskA.subscriptionActive).toBe(false);
    expect(coordinatorA.getTrackedCount()).toBe(0);

    await Promise.resolve();
    await Promise.resolve();
    const outcomeA = await handleA.done;
    expect(outcomeA.terminal).toBe('cancelled');
    expect(outcomeA.reason).toBe('user_cancel');
    expect(uninvokedGenerateCalls).toBe(0);
    expect(uninvokedCancelCalls).toBe(0);
    expect(draftA.getRequestDispatchState(reqIdA)).toBe('terminal');
    expect(draftA.subject).toBe('User draft subject');
    expect(draftA.body).toBe('User draft body');
    coordinatorA.dispose();
    activityA.dispose();

    // 场景 B：已派发（in_flight）但后端抢先完成 -> ai_cancel_generation 返回 StaleState(ai_request_already_terminal)，
    // Channel 保持开放接收真实 completed 帧：用户草稿与预览绝不被迟到增量覆写，生产回调最终自动将 Activity 收口为 completed
    let capturedChannel: IpcChannelLike<IpcStreamFrame> | null = null;
    const dispatchedB = createDeferred<void>();
    const invokeDoneB = createDeferred<void>();
    let cancelCallsB = 0;

    const raceTransport: AiGenerationTransport = {
      async createChannel(onMessage, binding) {
        return await createIpcChannel<IpcStreamFrame>(onMessage, binding);
      },
      async generateCommitMessage(_request, channel) {
        capturedChannel = channel;
        dispatchedB.resolve();
        await invokeDoneB.promise;
      },
      async cancelGeneration(requestId: string) {
        cancelCallsB += 1;
        const terminalErr: CommandError = {
          code: 'StaleState',
          message: `AI generation request '${requestId}' already reached terminal state and could not be cancelled`,
          retryable: false,
          details: {
            reason: 'ai_request_already_terminal',
            requestId,
          },
        };
        throw terminalErr;
      },
    };

    const draftB = createDraftStore({
      repoId: 'repo-10i-p009-b',
      indexVersion: 3,
      initialSubject: 'Keep my draft',
      initialBody: 'Original body',
      aiTransport: raceTransport,
    });
    const activityB = createActivityController();
    const coordinatorB = createAiActivityCoordinator({ draft: draftB, activity: activityB });

    const handleB = draftB.startAiGeneration({
      repoId: 'repo-10i-p009-b',
      indexVersion: 3,
      applyMode: 'direct',
    });
    expect(handleB.started).toBe(true);
    const reqIdB = handleB.identity!.requestId;
    const opIdB = handleB.identity!.operationId;
    const taskB = coordinatorB.trackGeneration(handleB.request!);

    await dispatchedB.promise;
    expect(draftB.getRequestDispatchState(reqIdB)).toBe('in_flight');
    expect(capturedChannel).not.toBeNull();

    // 先推送一段流式预览，验证生成已进入流式态
    capturedChannel!.emitLocal?.({
      kind: 'delta',
      requestId: reqIdB,
      operationId: opIdB,
      seq: 1,
      chunk: 'feat: transient draft',
    });
    expect(draftB.subject).toBe('feat: transient draft');

    // 用户点击取消时后端已完成导致取消 IPC 报 ai_request_already_terminal：
    // 立即恢复原草稿、置 discardPreview=true，但保持 Channel 开放等待真实终态帧
    const cancelReturnB = await activityB.requestCancel(taskB.taskId);
    expect(cancelReturnB).toBe(false);
    expect(cancelCallsB).toBe(1);
    expect(draftB.isPreviewDiscarded(reqIdB)).toBe(true);
    expect(draftB.subject).toBe('Keep my draft');
    expect(draftB.body).toBe('Original body');
    expect(capturedChannel!.isDisposed).toBe(false);
    expect(capturedChannel!.isCancelled).toBe(false);
    expect(activityB.getTask(taskB.taskId)!.status).toBe('running');

    // 迟到的 delta 增量帧必须被彻底丢弃，绝不污染用户草稿或预览采纳状态
    capturedChannel!.emitLocal?.({
      kind: 'delta',
      requestId: reqIdB,
      operationId: opIdB,
      seq: 2,
      chunk: '\n\nlate overwrite body',
    });
    expect(draftB.subject).toBe('Keep my draft');
    expect(draftB.body).toBe('Original body');
    expect(draftB.canAdoptPreview).toBe(false);

    // 后端通过仍保持开放的 Channel 投递真实 completed 终态帧 -> 生产回调自动收口 Activity 为 completed，并清理通道与过期取消失败态
    capturedChannel!.emitLocal?.({
      kind: 'completed',
      requestId: reqIdB,
      operationId: opIdB,
      seq: 3,
      stateVersion: 1,
    });
    invokeDoneB.resolve();
    const outcomeB = await handleB.done;

    expect(outcomeB.terminal).toBe('completed');
    const closedTaskB = activityB.getTask(taskB.taskId)!;
    expect(closedTaskB.status).toBe('completed');
    expect(closedTaskB.subscriptionActive).toBe(false);
    expect(coordinatorB.getTrackedCount()).toBe(0);
    expect(capturedChannel!.isDisposed).toBe(true);
    expect(draftB.getRequestDispatchState(reqIdB)).toBe('terminal');
    expect(draftB.getRequestTerminal(reqIdB)?.terminal).toBe('completed');
    expect(draftB.lastCancelError).toBeNull();
    expect(draftB.lastCancelErrorRequestId).toBeNull();
    expect(draftB.subject).toBe('Keep my draft');
    expect(draftB.body).toBe('Original body');

    coordinatorB.dispose();
    activityB.dispose();
  });

  // ==========================================================================
  // 5. 10F-P0-02 & 10I-R2 P1-08: 不同 DPI 下窗口恢复仅执行单次缩放，未记录来源 DPI 时保持逻辑尺寸不变
  // ==========================================================================
  it('10F-P0-02: applies DPI scaling exactly once during loadForRepo and never double-scales on viewport reconciliation', async () => {
    const displays: readonly DisplayRect[] = [
      {
        displayId: 'disp-125',
        x: 0,
        y: 0,
        width: 1536,
        height: 864,
        scaleFactor: 1.25,
        isPrimary: true,
      },
    ];

    const savedLayout: VersionedLayoutSnapshot = {
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-dpi',
      displayId: 'disp-125',
      x: 100,
      y: 80,
      width: 1100,
      height: 680,
      sidebarRatio: 0.22,
      middleRatio: 0.44,
      rightRatio: 0.34,
      workingCopyComposerRatio: 0.36,
    };

    const adapter: LayoutPersistenceAdapter = {
      async load() {
        return { ...savedLayout };
      },
      async save() {},
    };

    // P1-08：快照未记录 sourceScaleFactor 且调用方未传来源 DPI 时，必须原样保留逻辑尺寸 1100x680
    const unchangedWithoutSourceScale = clampWindowToVisibleDisplays(savedLayout, displays);
    expect(unchangedWithoutSourceScale.width).toBe(1100);
    expect(unchangedWithoutSourceScale.height).toBe(680);

    const store = createLayoutStore({ adapter });
    const loaded = await store.loadForRepo('repo-dpi', {
      displays,
      sourceScaleFactor: 1.5,
    });

    // 单次缩放：1100 * (1.5 / 1.25) = 1320，680 * (1.5 / 1.25) = 816（若发生二次缩放会变成 1536/864）
    const expectedSingleScale = clampWindowToVisibleDisplays(savedLayout, displays, {
      sourceScaleFactor: 1.5,
    });
    expect(loaded.width).toBe(1320);
    expect(loaded.height).toBe(816);
    expect(loaded.width).toBe(expectedSingleScale.width);
    expect(loaded.height).toBe(expectedSingleScale.height);

    // 模拟 applyGeometry 完成后按实测视口宽度对账三栏与上下比例：不发生第二次 DPI 缩放
    const reconciled = store.reconcileRestoredViewport(
      loaded.width,
      {
        sidebarRatio: savedLayout.sidebarRatio,
        middleRatio: savedLayout.middleRatio,
        rightRatio: savedLayout.rightRatio,
        workingCopyComposerRatio: savedLayout.workingCopyComposerRatio,
      },
      { expectedRepoId: 'repo-dpi', expectedSelectionEpoch: store.selectionEpoch },
    );
    expect(reconciled.width).toBe(1320);
    expect(reconciled.height).toBe(816);
    expect(reconciled.sidebarRatio).toBeCloseTo(0.22, 6);
    expect(reconciled.workingCopyComposerRatio).toBeCloseTo(0.36, 6);
  });

  // ==========================================================================
  // 5.5. 10I-R2 P0-10: 加载期本地脏布局遇远端新版本立即进入 staleConflict 暂停态，绝不吸收版本覆盖远端
  // ==========================================================================
  it('10I-P0-10: enters staleConflict pause instead of overwriting newer remote layout when dirty local edits collide during loadForRepo', async () => {
    let remoteSnapshot: VersionedLayoutSnapshot = {
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-p010',
      writerId: 'window-remote',
      writeEpoch: 2,
      writeSequence: 2,
      workingCopyComposerRatio: 0.66,
    };

    const firstLoadDeferred = createDeferred<VersionedLayoutSnapshot>();
    let loadCalls = 0;
    const savedLayouts: VersionedLayoutSnapshot[] = [];

    const adapter: LayoutPersistenceAdapter = {
      async load() {
        loadCalls += 1;
        if (loadCalls === 1) {
          return await firstLoadDeferred.promise;
        }
        return { ...remoteSnapshot };
      },
      async save(layout) {
        savedLayouts.push({ ...layout });
        remoteSnapshot = { ...layout };
      },
    };

    const store = createLayoutStore({
      adapter,
      writerId: 'window-local',
      debounceMs: 50,
    });

    // 1. 发起异步 loadForRepo，在远端快照尚未返回时，本地用户先产生未确认脏编辑（挂起防抖写盘）
    const pendingLoad = store.loadForRepo('repo-p010');
    store.setWorkingCopyComposerRatio(0.41, { commit: false });
    expect(store.isDirty).toBe(true);
    expect(store.layout.workingCopyComposerRatio).toBeCloseTo(0.41, 6);

    // 2. 远端快照返回更新版本 (writerId=window-remote, epoch=2, seq=2, ratio=0.66) -> 必须进入 staleConflict 暂停态
    firstLoadDeferred.resolve({ ...remoteSnapshot });
    await pendingLoad;

    expect(store.isWritePaused).toBe(true);
    expect(store.isScopeWritePaused('repo-p010')).toBe(true);
    expect(store.staleConflict).not.toBeNull();
    expect(store.staleConflict?.error.code).toBe('StaleState');
    expect(store.staleConflict?.error.details).toMatchObject({
      reason: 'stale_remote_layout_on_load',
    });
    expect(store.staleConflict?.existingWriterId).toBe('window-remote');
    expect(store.staleConflict?.existingWriteEpoch).toBe(2);
    expect(store.staleConflict?.existingWriteSequence).toBe(2);
    // 本地尚未吸收远端版本，也未执行写盘覆盖
    expect(store.getWriteEpoch('repo-p010')).toBe(0);
    expect(store.getWriteSequence('repo-p010')).toBe(0);

    // 3. 暂停态下继续触发编辑、commitLayout 与 flush，均不得触发任何 adapter.save 覆盖远端 0.66
    store.setWorkingCopyComposerRatio(0.33, { commit: true });
    await store.commitLayout();
    await store.flush();
    expect(savedLayouts).toHaveLength(0);
    expect(remoteSnapshot.writerId).toBe('window-remote');
    expect(remoteSnapshot.workingCopyComposerRatio).toBeCloseTo(0.66, 6);

    // 4. 显式调用 resolveStaleConflictByReload() 原子采纳远端内容与版本三元组后，解除暂停并允许新版本接管写盘
    const reloaded = await store.resolveStaleConflictByReload('repo-p010');
    expect(store.isWritePaused).toBe(false);
    expect(store.isScopeWritePaused('repo-p010')).toBe(false);
    expect(store.staleConflict).toBeNull();
    expect(reloaded.workingCopyComposerRatio).toBeCloseTo(0.66, 6);
    expect(store.layout.workingCopyComposerRatio).toBeCloseTo(0.66, 6);

    store.setWorkingCopyComposerRatio(0.52, { commit: true });
    await store.flush();
    expect(savedLayouts).toHaveLength(1);
    expect(savedLayouts[0].writerId).toBe('window-local');
    expect(savedLayouts[0].writeEpoch).toBe(3);
    expect(savedLayouts[0].writeSequence).toBe(3);
    expect(savedLayouts[0].workingCopyComposerRatio).toBeCloseTo(0.52, 6);
  });

  // ==========================================================================
  // 6. 10F-P0-03: 旧窗口收到 StaleState 立即暂停并清空待写队列，绝不自动重编号覆盖新窗口
  // ==========================================================================
  it('10F-P0-03: pauses and clears pending write queue on StaleState without auto-renumbering to overwrite newer window', async () => {
    const persisted = new Map<string, VersionedLayoutSnapshot>();
    const saveAttempts: Array<{
      writerId?: string;
      writeEpoch?: number;
      writeSequence?: number;
      ratio: number;
    }> = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepo = (args?.repoId as string | null | undefined) ?? null;
          const reqKind = (args?.windowKind as WindowKind | undefined) ?? 'main';
          const key = `${reqKind}::${reqRepo ?? '__global__'}`;
          const existing = persisted.get(key);
          const res: unknown = existing
            ? { ...existing }
            : { ...DEFAULT_MAIN_LAYOUT, repoId: reqRepo, windowKind: reqKind };
          return res as T;
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          const incoming = args?.layout as VersionedLayoutSnapshot;
          const key = `${incoming.windowKind}::${incoming.repoId ?? '__global__'}`;
          saveAttempts.push({
            writerId: incoming.writerId,
            writeEpoch: incoming.writeEpoch,
            writeSequence: incoming.writeSequence,
            ratio: incoming.workingCopyComposerRatio,
          });
          const existing = persisted.get(key);
          if (existing) {
            const sameWriter = existing.writerId === incoming.writerId;
            const existingEpoch = existing.writeEpoch ?? 0;
            const existingSeq = existing.writeSequence ?? 0;
            const incomingEpoch = incoming.writeEpoch ?? 0;
            const incomingSeq = incoming.writeSequence ?? 0;
            const allowed = sameWriter
              ? incomingEpoch >= existingEpoch && incomingSeq > existingSeq
              : incomingEpoch > existingEpoch && incomingSeq > existingSeq;
            if (!allowed) {
              const staleErr: CommandError = {
                code: 'StaleState',
                message: 'stale_layout_writer',
                retryable: false,
                details: {
                  reason: 'stale_layout_writer',
                  existingWriterId: existing.writerId,
                  existingWriteEpoch: existingEpoch,
                  existingWriteSequence: existingSeq,
                  incomingWriterId: incoming.writerId,
                  incomingWriteEpoch: incomingEpoch,
                  incomingWriteSequence: incomingSeq,
                },
              };
              throw staleErr;
            }
          }
          persisted.set(key, { ...incoming });
          const empty: unknown = undefined;
          return empty as T;
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    });

    const adapter = createDefaultLayoutPersistenceAdapter();
    const oldWin = createLayoutStore({ adapter, writerId: 'window-old', debounceMs: 50 });
    const newWin = createLayoutStore({ adapter, writerId: 'window-new', debounceMs: 0 });

    // 旧窗口首次加载并保存成功 (epoch=1, seq=1)
    await oldWin.loadForRepo('repo-multiwin');
    oldWin.setWorkingCopyComposerRatio(0.35, { commit: true });
    await oldWin.flush();

    // 新窗口加载旧快照并接管写入 (epoch=2, seq=2)
    await newWin.loadForRepo('repo-multiwin');
    newWin.setWorkingCopyComposerRatio(0.62, { commit: true });
    await newWin.flush();
    expect(persisted.get('main::repo-multiwin')?.writerId).toBe('window-new');
    expect(persisted.get('main::repo-multiwin')?.workingCopyComposerRatio).toBeCloseTo(0.62, 6);

    // 旧窗口在未重新加载的情况下尝试写入 -> 后端拒绝 StaleState
    const attemptsBeforeOldWrite = saveAttempts.length;
    oldWin.setWorkingCopyComposerRatio(0.24, { commit: true });
    // 同时排入后续改动，验证收到 StaleState 后立即暂停清空队列且绝不重编号重发
    oldWin.setWorkingCopyComposerRatio(0.21, { commit: false });
    await oldWin.flush();

    expect(oldWin.isWritePaused).toBe(true);
    expect(oldWin.isScopeWritePaused('repo-multiwin')).toBe(true);
    expect(oldWin.staleConflict?.existingWriterId).toBe('window-new');
    expect(oldWin.staleConflict?.existingWriteEpoch).toBe(2);
    expect(saveAttempts.length).toBe(attemptsBeforeOldWrite + 1);

    // 再次显式提交与 flush 也不得触发任何新写入，新窗口落盘真值 0.62 完好无损
    oldWin.setWorkingCopyComposerRatio(0.19, { commit: true });
    await oldWin.commitLayout();
    await oldWin.flush();
    expect(saveAttempts.length).toBe(attemptsBeforeOldWrite + 1);
    expect(persisted.get('main::repo-multiwin')?.writerId).toBe('window-new');
    expect(persisted.get('main::repo-multiwin')?.workingCopyComposerRatio).toBeCloseTo(0.62, 6);
  });

  // ==========================================================================
  // 7. 10F-P0-04: 切仓等待 listMonitors() 期间同步冻结作用域，绝不串写旧仓
  // ==========================================================================
  it('10F-P0-04: binds and freezes repo scope before awaiting listMonitors so late monitor responses never cross-write old repo', async () => {
    const savedByRepo: Array<{ repoId: string | null; ratio: number }> = [];
    const storeMap = new Map<string, VersionedLayoutSnapshot>();
    const adapter: LayoutPersistenceAdapter = {
      async load(repoId, windowKind) {
        const key = `${windowKind}::${repoId ?? '__global__'}`;
        const existing = storeMap.get(key);
        return existing
          ? { ...existing }
          : { ...DEFAULT_MAIN_LAYOUT, repoId, windowKind };
      },
      async save(layout) {
        savedByRepo.push({
          repoId: layout.repoId,
          ratio: layout.workingCopyComposerRatio,
        });
        storeMap.set(`${layout.windowKind}::${layout.repoId ?? '__global__'}`, { ...layout });
      },
    };

    const layoutStore = createLayoutStore({ adapter });

    // 模拟 App.svelte 切仓：在 await listMonitors() 之前先同步 bindRepoScope
    const monitorsForRepoA = createDeferred<DisplayRect[]>();
    const epochA = layoutStore.bindRepoScope('repo-a');
    expect(layoutStore.activeRepoId).toBe('repo-a');
    expect(layoutStore.matchesScope('repo-a', epochA)).toBe(true);

    // 在 repo-a 的 listMonitors() 尚未返回时，用户快速切换到 repo-b
    const epochB = layoutStore.bindRepoScope('repo-b');
    expect(epochB).toBeGreaterThan(epochA);
    expect(layoutStore.activeRepoId).toBe('repo-b');
    expect(layoutStore.matchesScope('repo-a', epochA)).toBe(false);
    expect(layoutStore.matchesScope('repo-b', epochB)).toBe(true);

    await layoutStore.loadForRepo('repo-b', { selectionEpoch: epochB });
    layoutStore.setWorkingCopyComposerRatio(0.55, { commit: true });
    await layoutStore.flush();

    // 此时 repo-a 的迟到 listMonitors() 才返回，尝试以旧 epochA 继续恢复或提交必须全部被拦截
    monitorsForRepoA.resolve([
      {
        displayId: 'disp-main',
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        scaleFactor: 1,
        isPrimary: true,
      },
    ]);
    const lateMonitors = await monitorsForRepoA.promise;
    await layoutStore.loadForRepo('repo-a', {
      displays: lateMonitors,
      selectionEpoch: epochA,
    });
    await layoutStore.commitLayout({
      expectedRepoId: 'repo-a',
      expectedSelectionEpoch: epochA,
    });
    layoutStore.reconcileRestoredViewport(
      1920,
      { workingCopyComposerRatio: 0.2 },
      { expectedRepoId: 'repo-a', expectedSelectionEpoch: epochA },
    );

    expect(layoutStore.activeRepoId).toBe('repo-b');
    expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(0.55, 6);
    expect(savedByRepo.filter((s) => s.repoId === 'repo-a')).toEqual([]);
    expect(savedByRepo.some((s) => s.repoId === 'repo-b' && Math.abs(s.ratio - 0.55) < 1e-6)).toBe(
      true,
    );
  });

  // ==========================================================================
  // 8. 10F-P0-07: 原生菜单与键盘文本输入焦点统一保护 + 窗口/仓库/代次信封校验
  // ==========================================================================
  it('10F-P0-07: unifies native_menu and keyboard text-input focus protection and enforces windowLabel/repoId/selectionEpoch envelope guards', async () => {
    const stageAllDef = getActionById('working_copy.stage_all')!;
    const unstageAllDef = getActionById('working_copy.unstage_all')!;
    const toggleSelectedDef = getActionById('working_copy.toggle_stage_selected')!;
    const settingsDef = getActionById('app.settings')!;
    const toggleSidebarDef = getActionById('view.toggle_sidebar')!;

    // 文本输入框聚焦期间：native_menu 与 keyboard 对列表写操作保持完全一致的禁用保护
    for (const writeAction of [stageAllDef, unstageAllDef, toggleSelectedDef]) {
      expect(evaluateTextInputFocusGuard(writeAction, true, 'keyboard')).toBe(
        'disabled_in_text_input',
      );
      expect(evaluateTextInputFocusGuard(writeAction, true, 'native_menu')).toBe(
        'disabled_in_text_input',
      );
    }
    // 非破坏性设置与视图动作在文本聚焦下仍允许原生菜单触发
    expect(evaluateTextInputFocusGuard(settingsDef, true, 'native_menu')).toBe('allow');
    expect(evaluateTextInputFocusGuard(toggleSidebarDef, true, 'native_menu')).toBe('allow');

    // buildNativeMenuSyncItems 同步禁用文本聚焦下的写操作菜单项
    const textFocusedCtx: ActionRuntimeContext = {
      focusScope: 'composer',
      isTextInputFocused: true,
      hasRepo: true,
      hasSelection: true,
      hasStagedChanges: true,
      hasUnstagedChanges: true,
      hasActiveOperation: false,
      hasUpstream: false,
      isBusy: false,
    };
    const syncItems = buildNativeMenuSyncItems(textFocusedCtx);
    expect(syncItems.find((i) => i.id === 'working_copy.stage_all')?.enabled).toBe(false);
    expect(syncItems.find((i) => i.id === 'working_copy.unstage_all')?.enabled).toBe(false);
    expect(syncItems.find((i) => i.id === 'working_copy.toggle_stage_selected')?.enabled).toBe(
      false,
    );
    expect(syncItems.find((i) => i.id === 'app.settings')?.enabled).toBe(true);

    // parseNativeMenuActionPayload 精确提取 windowLabel 与 selectionEpoch
    const parsed = parseNativeMenuActionPayload(TAURI_ACTION_EVENT_NAME, {
      actionId: 'working_copy.stage_all',
      repoId: 'repo-active',
      invocationId: 'inv-10f07-1',
      windowLabel: 'main',
      selectionEpoch: 7,
    });
    expect(parsed).toEqual({
      actionId: 'working_copy.stage_all',
      repoId: 'repo-active',
      invocationId: 'inv-10f07-1',
      windowLabel: 'main',
      selectionEpoch: 7,
    });

    // ToolbarController 原生菜单信封守卫：错误 windowLabel / 错 repoId / 过期 selectionEpoch / 文本焦点写操作全部拦截
    let stageCalls = 0;
    let isTextFocused = false;
    const actions = createActionsStore({ deliveredWaves: PRODUCTION_DELIVERED_WAVES });
    const controller = createToolbarController({
      actions,
      deliveredWaves: PRODUCTION_DELIVERED_WAVES,
      getActiveRepoId: () => 'repo-active',
      getWindowLabel: () => 'main',
      getSelectionEpoch: () => 7,
      isWindowActive: () => true,
      getContext: () => ({
        focusScope: isTextFocused ? 'composer' : 'file_list',
        isTextInputFocused: isTextFocused,
        hasRepo: true,
        hasSelection: true,
        hasStagedChanges: true,
        hasUnstagedChanges: true,
        hasActiveOperation: false,
        hasUpstream: false,
        isBusy: false,
      }),
    });
    controller.registerActionHandler('working_copy.stage_all', () => {
      stageCalls += 1;
    });

    const wrongWin = await controller.handleNativeMenuEvent({
      eventName: TAURI_ACTION_EVENT_NAME,
      repoId: 'repo-active',
      stateVersion: 1,
      seq: 1,
      payload: {
        actionId: 'working_copy.stage_all',
        repoId: 'repo-active',
        invocationId: 'inv-wrong-win',
        windowLabel: 'secondary-win',
        selectionEpoch: 7,
      },
    });
    expect(wrongWin?.executed).toBe(false);
    expect(wrongWin?.reason).toBe('window_mismatch');

    const wrongRepo = await controller.handleNativeMenuEvent({
      eventName: TAURI_ACTION_EVENT_NAME,
      repoId: 'repo-other',
      stateVersion: 1,
      seq: 2,
      payload: {
        actionId: 'working_copy.stage_all',
        repoId: 'repo-other',
        invocationId: 'inv-wrong-repo',
        windowLabel: 'main',
        selectionEpoch: 7,
      },
    });
    expect(wrongRepo?.executed).toBe(false);
    expect(wrongRepo?.reason).toBe('repo_mismatch');

    const staleEpoch = await controller.handleNativeMenuEvent({
      eventName: TAURI_ACTION_EVENT_NAME,
      repoId: 'repo-active',
      stateVersion: 1,
      seq: 3,
      payload: {
        actionId: 'working_copy.stage_all',
        repoId: 'repo-active',
        invocationId: 'inv-stale-epoch',
        windowLabel: 'main',
        selectionEpoch: 6,
      },
    });
    expect(staleEpoch?.executed).toBe(false);
    expect(staleEpoch?.reason).toBe('stale_generation');

    // 文本输入框聚焦时原生菜单触发 working_copy.stage_all 同样被拦截
    isTextFocused = true;
    const blockedByTextFocus = await controller.handleNativeMenuEvent({
      eventName: TAURI_ACTION_EVENT_NAME,
      repoId: 'repo-active',
      stateVersion: 1,
      seq: 4,
      payload: {
        actionId: 'working_copy.stage_all',
        repoId: 'repo-active',
        invocationId: 'inv-text-focus',
        windowLabel: 'main',
        selectionEpoch: 7,
      },
    });
    expect(blockedByTextFocus?.executed).toBe(false);
    expect(blockedByTextFocus?.reason).toBe('disabled_in_text_input');
    expect(stageCalls).toBe(0);

    // 失焦后合法信封正常放行执行 1 次
    isTextFocused = false;
    const validMenu = await controller.handleNativeMenuEvent({
      eventName: TAURI_ACTION_EVENT_NAME,
      repoId: 'repo-active',
      stateVersion: 1,
      seq: 5,
      payload: {
        actionId: 'working_copy.stage_all',
        repoId: 'repo-active',
        invocationId: 'inv-valid',
        windowLabel: 'main',
        selectionEpoch: 7,
      },
    });
    expect(validMenu?.executed).toBe(true);
    expect(stageCalls).toBe(1);
    controller.dispose();
  });
});
