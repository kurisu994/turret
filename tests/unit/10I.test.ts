// 10I 波次前端全部 P0 / R2 回归单测（10D-P0-01 / 10E-P0-04 / 10E-P0-05 / 10E-P0-06 / 10F-P0-02 / 10F-P0-03 / 10F-P0-04 / 10F-P0-07 / 10I-R2 P0-04/P0-07/P0-09/P0-10/R2-NEW-P0-01/R2-NEW-P1-02）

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
  buildAiConfigClearActionId,
  classifyAiEndpointBindingError,
  createIpcChannel,
  extractConfirmedAiConfigVersion,
  invokeAiSecretStatus,
  setIpcTransportAdapter,
  type AiConfigAuthorityState,
  type AiGenerateCommitRequest,
  type AiSecretStatusProbeResult,
  type CommandError,
  type IpcChannelLike,
  type IpcEventEnvelope,
  type IpcStreamFrame,
  type WindowKind,
} from '$lib/ipc';
import { PRODUCTION_DELIVERED_WAVES, createActionsStore } from '$stores/actions.svelte';
import {
  DEFAULT_TERMINAL_FRAME_GRACE_MS,
  createAiControlsController,
  createDraftStore,
  getAiErrorGuidance,
  invokeClearAiRuntimeConfig,
  invokeSyncAiRuntimeConfig,
  syncDispatchedAiConfigVersionFloor,
  type AiConfigurationReadiness,
  type AiGenerationHandle,
  type AiGenerationTransport,
  type AiRuntimeConfigSyncPayload,
  type DraftStore,
  type StartAiGenerationOptions,
  type StartAiGenerationParams,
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
  BASE_URL_CREDENTIAL_KEYS,
  DEFAULT_AI_SETTINGS,
  DEFAULT_SETTINGS_STORAGE_KEY,
  MAX_BASE_URL_PERCENT_DECODE_PASSES,
  SecretAdapterError,
  createIpcSecretAdapter,
  createMemoryStorageAdapter,
  createSettingsStore,
  normalizeAiEndpointFingerprint,
  validateBaseUrl,
  type AiSettingsState,
  type SettingsStore,
  type StorageAdapter,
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

interface AppAiConfigStateLike {
  latestConfigVersion: number;
  authoritativeWatermark: number;
  authoritativeActiveVersion: number | null;
  confirmedConfigVersion: number;
  confirmedBaseUrl: string | null;
  confirmedModel: string | null;
  bootstrapped: boolean;
  syncInFlight: boolean;
  syncError: CommandError | null;
  recoveryBlocked: boolean;
  recoveryBlockReason: string | null;
  endpointBindingRequired: boolean;
  configConfirmed: boolean;
}

interface AppAiConfigControllerLike {
  getState(): AppAiConfigStateLike;
  getLastSyncedFingerprint(): string | null;
  raiseVersionFloor(
    remoteConfirmedVersion: number | null | undefined,
    remoteActiveVersion?: number | null,
  ): void;
  bootstrap(options?: { isMounted?: () => boolean }): Promise<{
    ok: boolean;
    synced: boolean;
    cleared: boolean;
  }>;
  clearBackendConfig(options?: {
    markRecoveryBlocked?: boolean;
    blockReason?: string | null;
    unboundCredentialOnly?: boolean;
  }): Promise<boolean>;
  syncRuntimeConfig(aiState: AiSettingsState): Promise<boolean>;
  handleUserExplicitAiSave(savedAi: AiSettingsState): Promise<boolean>;
  handleUserResetAi(resetAi: AiSettingsState): Promise<boolean>;
  handleUserApiKeyChange(): Promise<boolean>;
  evaluateReadiness(): AiConfigurationReadiness;
  startGuardedAiGeneration(
    params: StartAiGenerationParams,
    options?: StartAiGenerationOptions,
  ): AiGenerationHandle;
}

const createAppAiConfigController = readModuleExport<
  (options: {
    settings: SettingsStore;
    draft: DraftStore;
    syncConfig?: (
      payload: AiRuntimeConfigSyncPayload,
    ) => Promise<AiConfigAuthorityState | void>;
    clearConfig?: (
      configVersion?: number | null,
      expectedBaseConfigVersion?: number | null,
    ) => Promise<AiConfigAuthorityState | void>;
    probeSecretStatus?: () => Promise<AiSecretStatusProbeResult>;
    canDispatchIpc?: () => boolean;
    onStateChange?: (state: AppAiConfigStateLike) => void;
  }) => AppAiConfigControllerLike
>(AppModule, 'createAppAiConfigController');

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
    vi.useRealTimers();
    setIpcTransportAdapter(null);
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  // ==========================================================================
  // 1. 10D-P0-01 & 10I-R2 P0-04: Base URL 16 轮不动点解码、25 项凭据键集一致、非法/超限百分号拒绝、只读快照与 saveGeneral() 全量重验
  // ==========================================================================
  it('10D-P0-01: rejects ;api_key=, /api_%252525256Bey=demo, /credentials=demo, >16-pass non-converging and malformed percent sequences, freezes exposed views, and enforces full re-validation in saveGeneral/load', async () => {
    expect(MAX_BASE_URL_PERCENT_DECODE_PASSES).toBe(16);

    // 前后端 25 项敏感凭据键集合 100% 对齐（显式包含 credentials / credential / api_key / apikey / token / access_token / auth / authorization / key / secret / password / passwd / pwd 等）
    const expectedBackendKeys = [
      'api_key',
      'api-key',
      'apikey',
      'access_token',
      'access-token',
      'accesstoken',
      'refresh_token',
      'refresh-token',
      'refreshtoken',
      'auth_token',
      'auth-token',
      'authtoken',
      'client_secret',
      'client-secret',
      'clientsecret',
      'token',
      'secret',
      'password',
      'passwd',
      'pwd',
      'key',
      'authorization',
      'auth',
      'credentials',
      'credential',
    ];
    expect([...BASE_URL_CREDENTIAL_KEYS]).toEqual(expectedBackendKeys);

    // 16 轮正好解出 /api_key=demo 的向量（15 次 %25 + 6B -> 第 16 轮解出 'k'）
    const exactly16PassApiKey = `https://example.test/v1/api_${'%25'.repeat(15)}6Bey=demo`;
    // 超过 16 轮仍未收敛到不动点的深层编码（16 次 %25 + 61 -> 第 16 轮后仍余 %61）
    const over16PassNonConvergingBenign = `https://example.test/v1/a${'%25'.repeat(16)}61`;
    const over16PassNonConvergingKey = `https://example.test/v1/api_${'%25'.repeat(16)}6Bey=demo`;

    // 路径参数凭据、多层键名编码、credentials 变体、超 16 轮未收敛编码与非法/不完整百分号序列全部拒绝
    for (const maliciousUrl of [
      'https://api.example.com/v1;api_key=sk-leak-123',
      'https://api.example.com/v1;token=tok-leak',
      'https://api.example.com/v1;credentials=cred-leak',
      'https://api.example.com/v1/credentials=demo',
      'https://api.example.com/v1/CREDENTIALS=demo',
      'https://api.example.com/v1/credential=demo',
      'https://api.example.com/v1%3Fapi_key%3Dsk-leak-456',
      'https://api.example.com/v1%3fapi_key%3dsk-leak-lower',
      'https://api.example.com/v1%23fragment-secret',
      'https://user%40api.example.com/v1',
      'https://api.example.com/v1%3Bsecret%3Dabc',
      'https://api.example.com/v1%253Fapi_key%253Ddouble-encoded',
      // 3 层百分号编码与大小写变体
      'https://example.test/v1%25253Bapi_key%25253Ddemo',
      'https://example.test/v1%25253bAPI_KEY%25253ddemo',
      'https://example.test/v1%252523secret',
      'https://user%252540example.test/v1',
      // P0-04 核心反例：5 层编码键名字符（4 轮解码后仍为 /api_%6Bey=demo，第 5 轮露出 /api_key=demo）
      'https://example.test/v1/api_%252525256Bey=demo',
      'https://example.test/api_%252525256Bey=demo',
      // 16 轮边界与超过 16 轮未收敛编码
      exactly16PassApiKey,
      over16PassNonConvergingBenign,
      over16PassNonConvergingKey,
      // 非法与不完整百分号编码序列（含解码后暴露的非法序列）
      'https://example.test/v1/foo%',
      'https://example.test/v1/foo%2',
      'https://example.test/v1/foo%ZZ',
      'https://example.test/v1/foo%2G',
      'https://example.test/v1/foo%25ZZ',
      'https://example.test/v1/foo%252',
      'https://example.test/v1%252525252525',
    ]) {
      expect(
        validateBaseUrl(maliciousUrl),
        `Expected Base URL to be rejected: ${maliciousUrl}`,
      ).not.toBeNull();
    }

    // 正常合法地址与合法单层 UTF-8 路径编码第 1 轮收敛放行
    expect(validateBaseUrl('https://api.example.com/v1')).toBeNull();
    expect(validateBaseUrl('http://127.0.0.1:11434/v1')).toBeNull();
    expect(validateBaseUrl('https://api.example.com/v1/%E4%B8%AD%E6%96%87')).toBeNull();

    // 规范化端点指纹与后端 client.rs::normalize_endpoint_fingerprint 严格一致
    expect(normalizeAiEndpointFingerprint('https://API.OpenAI.com:443/v1/')).toBe(
      'https://api.openai.com/v1/chat/completions',
    );
    expect(normalizeAiEndpointFingerprint('http://[0:0:0:0:0:0:0:1]:80/v1')).toBe(
      'http://[::1]/v1/chat/completions',
    );
    expect(normalizeAiEndpointFingerprint('http://127.0.0.1:11434/')).toBe(
      'http://127.0.0.1:11434/v1/chat/completions',
    );
    expect(normalizeAiEndpointFingerprint('https://example.test/v1/credentials=demo')).toBeNull();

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

    // 持久化脏数据（含多层百分号编码 Base URL）在 load() 时必须被净化回安全默认值、回写存储并标记端点未确认/恢复阻断态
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
    const dirtyLoadRes = await store.load();
    expect(dirtyLoadRes.ok).toBe(true);
    expect(dirtyLoadRes.endpointConfirmationRequired).toBe(true);
    expect(dirtyLoadRes.recoveryBlocked).toBe(true);
    expect(dirtyLoadRes.recoveryBlockCode).toBe('base_url_sanitized');
    expect(store.endpointConfirmationRequired).toBe(true);
    expect(store.recoveryBlocked).toBe(true);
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

    // 合法 saveGeneral() 通过完整重验并安全持久化，但绝不静默解除 AI 端点未确认阻断态
    const okGeneralRes = store.saveGeneral({
      gitPath: '/usr/bin/git',
      externalEditor: 'zed',
      externalDiffTool: 'opendiff',
    });
    expect(okGeneralRes.ok).toBe(true);
    expect(store.general.externalEditor).toBe('zed');
    expect(store.endpointConfirmationRequired).toBe(true);
    expect(store.recoveryBlocked).toBe(true);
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

  // ==========================================================================
  // 9. R2-NEW-P0-01 & P0-07: 配置恢复失败/JSON 损坏/缺失但存在历史凭据元数据/原 URL 净化回落时严禁同步默认端点、发送带版本 ai.config.clear、阻断生成直至显式重新保存确认
  // ==========================================================================
  it('R2-NEW-P0-01: blocks default endpoint sync and AI generation with versioned ai.config.clear across storage error, corrupt JSON, missing settings with credential metadata, and sanitized URL until explicit re-save confirmation', async () => {
    const privateBaseUrl = 'https://private.llm.internal/v1';
    const privateFingerprint = normalizeAiEndpointFingerprint(privateBaseUrl)!;
    expect(privateFingerprint).toBe('https://private.llm.internal/v1/chat/completions');

    interface RecordedBackendState {
      watermark: number;
      active: {
        configVersion: number;
        baseUrl: string;
        model: string;
      } | null;
      syncCalls: Array<{
        configVersion?: number;
        expectedBaseConfigVersion?: number | null;
        baseUrl?: string;
        model?: string;
      }>;
      clearCalls: Array<{
        rawActionId: string;
        configVersion: number | null;
        expectedBaseConfigVersion: number | null;
      }>;
      secretSetCalls: Array<{ apiKey?: string; baseUrl?: string }>;
      generateRequests: AiGenerateCommitRequest[];
    }

    const createMockBackend = (options: {
      initialWatermark: number;
      configured: boolean;
      boundEndpointFingerprint: string | null;
      malformedStatusPayload?: unknown;
      useMalformedStatus?: boolean;
    }): RecordedBackendState => {
      const state: RecordedBackendState = {
        watermark: options.initialWatermark,
        active: null,
        syncCalls: [],
        clearCalls: [],
        secretSetCalls: [],
        generateRequests: [],
      };
      let currentConfigured = options.configured;
      let currentBoundFingerprint = options.boundEndpointFingerprint;

      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command !== IPC_COMMANDS.ACTION_DISPATCH) {
            throw new Error(`Unexpected IPC command: ${command}`);
          }
          const actionId = String(args?.actionId ?? '');
          if (actionId === 'ai.secret.status') {
            if (options.useMalformedStatus === true) {
              const malformed: unknown = options.malformedStatusPayload;
              return malformed as T;
            }
            const hasBound = currentBoundFingerprint !== null;
            const bindingRequired = currentConfigured && !hasBound;
            const activeVer = state.active?.configVersion ?? null;
            const res: unknown = {
              configured: currentConfigured,
              confirmedConfigVersion: state.watermark,
              activeConfigVersion: activeVer,
              boundEndpointFingerprint: currentBoundFingerprint,
              hasBoundEndpoint: hasBound,
              endpointBindingRequired: bindingRequired,
              details: {
                account: 'default',
                confirmedConfigVersion: state.watermark,
                activeConfigVersion: activeVer,
                boundEndpointFingerprint: currentBoundFingerprint,
                hasBoundEndpoint: hasBound,
                endpointBindingRequired: bindingRequired,
              },
            };
            return res as T;
          }
          if (actionId.startsWith('ai.secret.set:')) {
            const parsed = JSON.parse(actionId.slice('ai.secret.set:'.length)) as {
              apiKey?: string;
              baseUrl?: string;
            };
            state.secretSetCalls.push(parsed);
            currentConfigured = true;
            currentBoundFingerprint =
              typeof parsed.baseUrl === 'string'
                ? normalizeAiEndpointFingerprint(parsed.baseUrl)
                : null;
            const empty: unknown = null;
            return empty as T;
          }
          if (actionId === 'ai.secret.clear') {
            currentConfigured = false;
            currentBoundFingerprint = null;
            const empty: unknown = null;
            return empty as T;
          }
          if (actionId.startsWith('ai.config.sync:')) {
            const parsed = JSON.parse(actionId.slice('ai.config.sync:'.length)) as {
              configVersion?: number;
              expectedBaseConfigVersion?: number | null;
              baseUrl?: string;
              model?: string;
            };
            state.syncCalls.push(parsed);
            if (
              typeof parsed.configVersion !== 'number' ||
              !Number.isSafeInteger(parsed.configVersion) ||
              parsed.configVersion < 1
            ) {
              const err: CommandError = {
                code: 'InvalidInput',
                message: 'configVersion must be >= 1',
                retryable: false,
                details: {
                  confirmedConfigVersion: state.watermark,
                  activeConfigVersion: state.active?.configVersion ?? null,
                },
              };
              throw err;
            }
            if (parsed.configVersion <= state.watermark) {
              const err: CommandError = {
                code: 'StaleState',
                message: 'stale_config_version',
                retryable: false,
                details: {
                  reason: 'stale_config_version',
                  conflictKind: 'version_not_greater_than_watermark',
                  latestConfigVersion: state.watermark,
                  confirmedConfigVersion: state.watermark,
                  activeConfigVersion: state.active?.configVersion ?? null,
                  incomingConfigVersion: parsed.configVersion,
                },
              };
              throw err;
            }
            if (
              typeof parsed.expectedBaseConfigVersion === 'number' &&
              parsed.expectedBaseConfigVersion !== state.watermark
            ) {
              const err: CommandError = {
                code: 'StaleState',
                message: 'stale_config_version',
                retryable: false,
                details: {
                  reason: 'stale_config_version',
                  conflictKind: 'base_version_mismatch',
                  latestConfigVersion: state.watermark,
                  confirmedConfigVersion: state.watermark,
                  activeConfigVersion: state.active?.configVersion ?? null,
                  incomingConfigVersion: parsed.configVersion,
                  expectedBaseConfigVersion: parsed.expectedBaseConfigVersion,
                },
              };
              throw err;
            }
            state.watermark = parsed.configVersion;
            state.active = {
              configVersion: parsed.configVersion,
              baseUrl: String(parsed.baseUrl ?? ''),
              model: String(parsed.model ?? ''),
            };
            const okRes: unknown = {
              confirmedConfigVersion: state.watermark,
              activeConfigVersion: state.active.configVersion,
            };
            return okRes as T;
          }
          if (actionId === 'ai.config.clear' || actionId.startsWith('ai.config.clear:')) {
            let ver: number | null = null;
            let expectedBase: number | null = null;
            if (actionId.startsWith('ai.config.clear:')) {
              const parsed = JSON.parse(actionId.slice('ai.config.clear:'.length)) as {
                configVersion?: number | null;
                expectedBaseConfigVersion?: number | null;
              };
              ver = typeof parsed.configVersion === 'number' ? parsed.configVersion : null;
              expectedBase =
                typeof parsed.expectedBaseConfigVersion === 'number'
                  ? parsed.expectedBaseConfigVersion
                  : null;
            }
            state.clearCalls.push({
              rawActionId: actionId,
              configVersion: ver,
              expectedBaseConfigVersion: expectedBase,
            });
            if (
              (state.watermark > 0 || state.active !== null) &&
              (ver === null || ver <= state.watermark)
            ) {
              const err: CommandError = {
                code: 'StaleState',
                message: 'stale_config_version',
                retryable: false,
                details: {
                  reason: 'stale_config_version',
                  conflictKind: 'version_not_greater_than_watermark',
                  latestConfigVersion: state.watermark,
                  confirmedConfigVersion: state.watermark,
                  activeConfigVersion: state.active?.configVersion ?? null,
                  incomingConfigVersion: ver,
                  ...(expectedBase !== null
                    ? { expectedBaseConfigVersion: expectedBase }
                    : {}),
                },
              };
              throw err;
            }
            if (expectedBase !== null && expectedBase !== state.watermark) {
              const err: CommandError = {
                code: 'StaleState',
                message: 'stale_config_version',
                retryable: false,
                details: {
                  reason: 'stale_config_version',
                  conflictKind: 'base_version_mismatch',
                  latestConfigVersion: state.watermark,
                  confirmedConfigVersion: state.watermark,
                  activeConfigVersion: state.active?.configVersion ?? null,
                  incomingConfigVersion: ver,
                  expectedBaseConfigVersion: expectedBase,
                },
              };
              throw err;
            }
            if (ver !== null && ver > state.watermark) {
              state.watermark = ver;
            }
            state.active = null;
            const okRes: unknown = {
              confirmedConfigVersion: state.watermark,
              activeConfigVersion: null,
            };
            return okRes as T;
          }
          throw new Error(`Unexpected action_dispatch: ${actionId}`);
        },
      });
      return state;
    };

    const createCaptureTransport = (
      recorded: AiGenerateCommitRequest[],
    ): AiGenerationTransport => ({
      async createChannel(onMessage, binding) {
        return await createIpcChannel<IpcStreamFrame>(onMessage, binding);
      },
      async generateCommitMessage(request, channel) {
        recorded.push(request);
        channel.emitLocal?.({
          kind: 'delta',
          requestId: request.requestId,
          operationId: request.operationId,
          seq: 1,
          chunk: 'feat: confirmed private endpoint commit',
        });
        channel.emitLocal?.({
          kind: 'completed',
          requestId: request.requestId,
          operationId: request.operationId,
          seq: 2,
          stateVersion: 1,
        });
      },
      async cancelGeneration() {},
    });

    // 场景 A：本地设置读取失败（storage.getItem 抛错）-> 严禁同步默认端点，发带版本 ai.config.clear，阻断生成
    {
      const backend = createMockBackend({
        initialWatermark: 3,
        configured: true,
        boundEndpointFingerprint: privateFingerprint,
      });
      const failingStorage: StorageAdapter = {
        getItem() {
          throw new Error('EACCES: localStorage read denied');
        },
        setItem() {},
      };
      const settings = createSettingsStore({
        storage: failingStorage,
        secrets: createIpcSecretAdapter(),
      });
      const draft = createDraftStore({
        repoId: 'repo-r2-a',
        indexVersion: 1,
        aiTransport: createCaptureTransport(backend.generateRequests),
      });
      const appAi = createAppAiConfigController({ settings, draft });

      const boot = await appAi.bootstrap();
      expect(boot.ok).toBe(false);
      expect(boot.synced).toBe(false);
      expect(boot.cleared).toBe(true);
      expect(settings.endpointConfirmationRequired).toBe(true);
      expect(settings.recoveryBlocked).toBe(true);
      expect(settings.recoveryBlockCode).toBe('storage_read_failed');
      expect(settings.recoveryBlockReason).toContain('读取失败');
      expect(backend.syncCalls).toHaveLength(0);
      expect(backend.clearCalls).toHaveLength(1);
      expect(backend.clearCalls[0].configVersion).toBe(4);
      expect(backend.clearCalls[0].expectedBaseConfigVersion).toBe(3);
      expect(backend.clearCalls[0].rawActionId).toBe(buildAiConfigClearActionId(4, 3));
      expect(draft.confirmedAiConfigBinding).toBeNull();
      expect(appAi.evaluateReadiness().configured).toBe(false);

      const blockedGen = appAi.startGuardedAiGeneration({
        repoId: 'repo-r2-a',
        indexVersion: 1,
      });
      expect(blockedGen.started).toBe(false);
      expect(backend.generateRequests).toHaveLength(0);
    }

    // 场景 B：本地设置 JSON 损坏 -> 严禁同步默认端点，发带版本 ai.config.clear，阻断生成
    {
      const backend = createMockBackend({
        initialWatermark: 2,
        configured: true,
        boundEndpointFingerprint: privateFingerprint,
      });
      const storage = createMemoryStorageAdapter({
        [DEFAULT_SETTINGS_STORAGE_KEY]: '{broken-json',
      });
      const settings = createSettingsStore({
        storage,
        secrets: createIpcSecretAdapter(),
      });
      const draft = createDraftStore({
        repoId: 'repo-r2-b',
        indexVersion: 1,
        aiTransport: createCaptureTransport(backend.generateRequests),
      });
      const appAi = createAppAiConfigController({ settings, draft });

      const boot = await appAi.bootstrap();
      expect(boot.ok).toBe(false);
      expect(boot.synced).toBe(false);
      expect(boot.cleared).toBe(true);
      expect(settings.endpointConfirmationRequired).toBe(true);
      expect(settings.recoveryBlocked).toBe(true);
      expect(settings.recoveryBlockCode).toBe('json_corrupted');
      expect(backend.syncCalls).toHaveLength(0);
      expect(backend.clearCalls).toHaveLength(1);
      expect(backend.clearCalls[0].configVersion).toBe(3);
      expect(draft.confirmedAiConfigBinding).toBeNull();
      expect(appAi.evaluateReadiness().configured).toBe(false);
      expect(
        appAi.startGuardedAiGeneration({ repoId: 'repo-r2-b', indexVersion: 1 }).started,
      ).toBe(false);
      expect(backend.generateRequests).toHaveLength(0);
    }

    // 场景 C：本地设置缺失但检测到历史凭据元数据 -> 严禁将默认 https://api.openai.com/v1 同步后端；
    // 重置默认/单改密钥均不得绕过确认态；仅用户显式保存私有端点后解除阻断、推进版本并绑定生成请求三元组
    {
      const backend = createMockBackend({
        initialWatermark: 5,
        configured: true,
        boundEndpointFingerprint: privateFingerprint,
      });
      const storage = createMemoryStorageAdapter(); // 空存储（配置缺失）
      const settings = createSettingsStore({
        storage,
        secrets: createIpcSecretAdapter(),
      });
      const draft = createDraftStore({
        repoId: 'repo-r2-c',
        indexVersion: 2,
        aiTransport: createCaptureTransport(backend.generateRequests),
      });
      const appAi = createAppAiConfigController({ settings, draft });

      const boot = await appAi.bootstrap();
      expect(boot.ok).toBe(false);
      expect(boot.synced).toBe(false);
      expect(boot.cleared).toBe(true);
      expect(settings.ai.baseUrl).toBe(DEFAULT_AI_SETTINGS.baseUrl);
      expect(settings.endpointConfirmationRequired).toBe(true);
      expect(settings.recoveryBlocked).toBe(true);
      expect(settings.recoveryBlockCode).toBe('missing_settings_with_credentials');
      expect(backend.syncCalls).toHaveLength(0);
      expect(backend.clearCalls).toHaveLength(1);
      expect(backend.clearCalls[0].configVersion).toBe(6);
      expect(backend.active).toBeNull();
      expect(draft.confirmedAiConfigBinding).toBeNull();

      // 即使未确认时触发 resetDefaults 或 apiKeyChange 回调，仍严禁同步默认端点
      expect(await appAi.handleUserResetAi(settings.ai)).toBe(false);
      expect(await appAi.handleUserApiKeyChange()).toBe(false);
      expect(backend.syncCalls).toHaveLength(0);
      expect(backend.clearCalls).toHaveLength(3);
      expect(backend.clearCalls[1].configVersion).toBe(7);
      expect(backend.clearCalls[2].configVersion).toBe(8);

      // AiControls 控制器受 aiReadiness.configured=false 门控阻断生成
      const controlsBlocked = createAiControlsController({
        getStore: () => draft,
        getActions: () => null,
        getAiConfigured: () => appAi.evaluateReadiness().configured,
        getAiUnconfiguredReason: () => appAi.evaluateReadiness().reason,
      });
      expect(controlsBlocked.canStartGenerate).toBe(false);
      expect(controlsBlocked.startGenerate().started).toBe(false);
      expect(backend.generateRequests).toHaveLength(0);

      // 用户在设置中显式保存并重新确认私有端点 -> 解除阻断、推进 configVersion 同步后端并写入 draftStore 绑定
      const saveRes = settings.saveAi({
        baseUrl: privateBaseUrl,
        model: 'private-coder-v2',
        systemPrompt: settings.ai.systemPrompt,
        charBudget: settings.ai.charBudget,
        includeRecentTitles: settings.ai.includeRecentTitles,
        recentTitleLimit: settings.ai.recentTitleLimit,
      });
      expect(saveRes.ok).toBe(true);
      expect(settings.endpointConfirmationRequired).toBe(false);
      expect(settings.recoveryBlocked).toBe(false);
      expect(settings.endpointBindingMismatch).toBe(false);

      const synced = await appAi.handleUserExplicitAiSave(settings.ai);
      expect(synced).toBe(true);
      expect(backend.syncCalls).toHaveLength(1);
      expect(backend.syncCalls[0]).toMatchObject({
        configVersion: 9,
        baseUrl: privateBaseUrl,
        model: 'private-coder-v2',
      });
      expect(draft.confirmedAiConfigBinding).toEqual({
        configVersion: 9,
        expectedBaseUrl: privateBaseUrl,
        expectedModel: 'private-coder-v2',
      });
      expect(appAi.evaluateReadiness().configured).toBe(true);

      // 确认后经生产 AiControls / startGuardedAiGeneration 发起生成，请求完整携带 configVersion / expectedBaseUrl / expectedModel
      const genHandle = appAi.startGuardedAiGeneration({
        repoId: 'repo-r2-c',
        indexVersion: 2,
      });
      expect(genHandle.started).toBe(true);
      const outcome = await genHandle.done;
      expect(outcome.terminal).toBe('completed');
      expect(backend.generateRequests).toHaveLength(1);
      expect(backend.generateRequests[0]).toMatchObject({
        repoId: 'repo-r2-c',
        configVersion: 9,
        expectedBaseUrl: privateBaseUrl,
        expectedModel: 'private-coder-v2',
      });

      // 若用户随后改配到官方默认端点但未重新保存对应 API Key，endpointBindingMismatch 仍阻断生成直至重新保存密钥
      const switchRes = settings.saveAi({
        ...settings.ai,
        baseUrl: DEFAULT_AI_SETTINGS.baseUrl,
      });
      expect(switchRes.ok).toBe(true);
      expect(settings.endpointBindingMismatch).toBe(true);
      expect(await appAi.handleUserExplicitAiSave(settings.ai)).toBe(true);
      expect(appAi.evaluateReadiness().configured).toBe(false);
      expect(appAi.evaluateReadiness().reason).toContain('不一致');
      expect(
        appAi.startGuardedAiGeneration({ repoId: 'repo-r2-c', indexVersion: 2 }).started,
      ).toBe(false);

      // 重新保存新端点对应的 API Key（携带 baseUrl 绑定）后，endpointBindingMismatch 消除并恢复就绪
      const rebindKey = await settings.saveApiKey('sk-new-openai-key');
      expect(rebindKey.ok).toBe(true);
      expect(backend.secretSetCalls[0]).toEqual({
        apiKey: 'sk-new-openai-key',
        baseUrl: DEFAULT_AI_SETTINGS.baseUrl,
      });
      expect(settings.endpointBindingMismatch).toBe(false);
      expect(appAi.evaluateReadiness().configured).toBe(true);
    }

    // 场景 D：原保存 URL 被校验拒绝回落默认端点 -> 阻断同步与生成，直到重新保存有效端点
    {
      const backend = createMockBackend({
        initialWatermark: 0,
        configured: true,
        boundEndpointFingerprint: privateFingerprint,
      });
      const storage = createMemoryStorageAdapter({
        [DEFAULT_SETTINGS_STORAGE_KEY]: JSON.stringify({
          version: 1,
          general: { gitPath: '', externalEditor: '', externalDiffTool: '' },
          ai: {
            baseUrl: 'https://private.llm.internal/v1/api_%252525256Bey=demo',
            model: 'private-coder',
            systemPrompt: '',
            charBudget: 24000,
            includeRecentTitles: false,
            recentTitleLimit: 5,
          },
        }),
      });
      const settings = createSettingsStore({
        storage,
        secrets: createIpcSecretAdapter(),
      });
      const draft = createDraftStore({
        repoId: 'repo-r2-d',
        indexVersion: 1,
        aiTransport: createCaptureTransport(backend.generateRequests),
      });
      const appAi = createAppAiConfigController({ settings, draft });

      const boot = await appAi.bootstrap();
      expect(boot.ok).toBe(false);
      expect(boot.synced).toBe(false);
      expect(boot.cleared).toBe(true);
      expect(settings.endpointConfirmationRequired).toBe(true);
      expect(settings.recoveryBlocked).toBe(true);
      expect(settings.recoveryBlockCode).toBe('base_url_sanitized');
      expect(backend.syncCalls).toHaveLength(0);
      expect(backend.clearCalls).toHaveLength(1);
      expect(backend.clearCalls[0].configVersion).toBe(1);
      expect(appAi.evaluateReadiness().configured).toBe(false);
    }

    // 场景 E：ai.secret.status 畸形响应（缺少布尔 configured）严格按 SerializationError 拒收，绝不默认 true
    {
      const backend = createMockBackend({
        initialWatermark: 1,
        configured: false,
        boundEndpointFingerprint: null,
        useMalformedStatus: true,
        malformedStatusPayload: { confirmedConfigVersion: 1 },
      });
      const settings = createSettingsStore({
        storage: createMemoryStorageAdapter(),
        secrets: createIpcSecretAdapter(),
      });
      const draft = createDraftStore({ repoId: 'repo-r2-e', indexVersion: 1 });
      const appAi = createAppAiConfigController({ settings, draft });

      const boot = await appAi.bootstrap();
      expect(boot.ok).toBe(false);
      expect(settings.ai.apiKeyConfigured).toBe(false);
      expect(settings.apiKeyErrorCode).toBe('SerializationError');
      expect(backend.syncCalls).toHaveLength(0);
      expect(backend.clearCalls).toHaveLength(1);
      expect(appAi.evaluateReadiness().configured).toBe(false);
    }

    // 直接验证 invokeClearAiRuntimeConfig 发送带正整数版本号的 ai.config.clear 载荷
    const clearDispatchIds: string[] = [];
    setIpcTransportAdapter({
      async invoke<T>(_command: string, args?: Record<string, unknown>): Promise<T> {
        clearDispatchIds.push(String(args?.actionId ?? ''));
        const empty: unknown = null;
        return empty as T;
      },
    });
    await invokeClearAiRuntimeConfig(12);
    expect(clearDispatchIds).toEqual(['ai.config.clear:{"configVersion":12}']);
  });

  // ==========================================================================
  // 10. P0-10 五步场景回归: B 读 (A,1,1) -> B 写 (B,2,2) 普通 I/O 失败 -> A 写 (A,1,2) -> B 未重读 flush 携带基线 (A,1,1) 提交 (B,2,3) -> 后端基线 CAS 拒绝，B 暂停且 A 布局无损
  // ==========================================================================
  it('10I-P0-10-5step: keeps confirmed baseline (A,1,1) after ordinary IoError so B late flush (B,2,3) is rejected by baseline CAS while A (A,1,2) stays intact', async () => {
    const disk = new Map<string, VersionedLayoutSnapshot>();
    const saveLog: Array<{
      writerId?: string;
      writeEpoch?: number;
      writeSequence?: number;
      expectedBaseWriterId?: string;
      expectedBaseEpoch?: number;
      expectedBaseSequence?: number;
      ratio: number;
      outcome: 'saved' | 'io_error' | 'stale_base';
    }> = [];
    let failNextWindowBSaveWithIo = false;

    const stripBaseFields = (snap: VersionedLayoutSnapshot): VersionedLayoutSnapshot => {
      const copy: VersionedLayoutSnapshot = { ...snap };
      delete copy.expectedBaseWriterId;
      delete copy.expectedBaseEpoch;
      delete copy.expectedBaseSequence;
      return copy;
    };

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepo = (args?.repoId as string | null | undefined) ?? null;
          const reqKind = (args?.windowKind as WindowKind | undefined) ?? 'main';
          const key = `${reqKind}::${reqRepo ?? '__global__'}`;
          const existing = disk.get(key);
          const res: unknown = existing
            ? { ...existing }
            : { ...DEFAULT_MAIN_LAYOUT, repoId: reqRepo, windowKind: reqKind };
          return res as T;
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          const incoming = args?.layout as VersionedLayoutSnapshot;
          const key = `${incoming.windowKind}::${incoming.repoId ?? '__global__'}`;

          if (incoming.writerId === 'window-B' && failNextWindowBSaveWithIo) {
            failNextWindowBSaveWithIo = false;
            saveLog.push({
              writerId: incoming.writerId,
              writeEpoch: incoming.writeEpoch,
              writeSequence: incoming.writeSequence,
              expectedBaseWriterId: incoming.expectedBaseWriterId,
              expectedBaseEpoch: incoming.expectedBaseEpoch,
              expectedBaseSequence: incoming.expectedBaseSequence,
              ratio: incoming.workingCopyComposerRatio,
              outcome: 'io_error',
            });
            const ioErr: CommandError = {
              code: 'IoError',
              message: 'transient disk write error while saving layout',
              retryable: true,
              details: { reason: 'simulated_io_failure' },
            };
            throw ioErr;
          }

          const existing = disk.get(key);
          if (existing !== undefined) {
            const baseMatches =
              incoming.expectedBaseWriterId === existing.writerId &&
              incoming.expectedBaseEpoch === existing.writeEpoch &&
              incoming.expectedBaseSequence === existing.writeSequence;
            if (!baseMatches) {
              saveLog.push({
                writerId: incoming.writerId,
                writeEpoch: incoming.writeEpoch,
                writeSequence: incoming.writeSequence,
                expectedBaseWriterId: incoming.expectedBaseWriterId,
                expectedBaseEpoch: incoming.expectedBaseEpoch,
                expectedBaseSequence: incoming.expectedBaseSequence,
                ratio: incoming.workingCopyComposerRatio,
                outcome: 'stale_base',
              });
              const staleErr: CommandError = {
                code: 'StaleState',
                message: 'stale_layout_base_version',
                retryable: false,
                details: {
                  reason: 'stale_layout_base_version',
                  existingWriterId: existing.writerId,
                  existingWriteEpoch: existing.writeEpoch,
                  existingWriteSequence: existing.writeSequence,
                  expectedBaseWriterId: incoming.expectedBaseWriterId ?? null,
                  expectedBaseEpoch: incoming.expectedBaseEpoch ?? null,
                  expectedBaseSequence: incoming.expectedBaseSequence ?? null,
                },
              };
              throw staleErr;
            }
          }

          disk.set(key, stripBaseFields(incoming));
          saveLog.push({
            writerId: incoming.writerId,
            writeEpoch: incoming.writeEpoch,
            writeSequence: incoming.writeSequence,
            expectedBaseWriterId: incoming.expectedBaseWriterId,
            expectedBaseEpoch: incoming.expectedBaseEpoch,
            expectedBaseSequence: incoming.expectedBaseSequence,
            ratio: incoming.workingCopyComposerRatio,
            outcome: 'saved',
          });
          const empty: unknown = undefined;
          return empty as T;
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    });

    const adapter = createDefaultLayoutPersistenceAdapter();
    const winA = createLayoutStore({ adapter, writerId: 'window-A', debounceMs: 0 });
    const winB = createLayoutStore({ adapter, writerId: 'window-B', debounceMs: 0 });
    const repoId = 'repo-p010-5step';

    // 初始：A 写入 (A, 1, 1)
    await winA.loadForRepo(repoId);
    winA.setWorkingCopyComposerRatio(0.30, { commit: true });
    await winA.flush();
    expect(disk.get(`main::${repoId}`)).toMatchObject({
      writerId: 'window-A',
      writeEpoch: 1,
      writeSequence: 1,
    });

    // 步骤 1：B 读取 (A, 1, 1)
    await winB.loadForRepo(repoId);
    expect(winB.getConfirmedBaseline(repoId)).toEqual({
      writerId: 'window-A',
      writeEpoch: 1,
      writeSequence: 1,
    });

    // 步骤 2：B 尝试写 (B, 2, 2) 遭遇普通 I/O 失败 -> 已确认基线必须停留在 (A, 1, 1)
    failNextWindowBSaveWithIo = true;
    winB.setWorkingCopyComposerRatio(0.45, { commit: true });
    await winB.flush();
    expect(winB.isWritePaused).toBe(false);
    expect(winB.isDirty).toBe(true);
    expect(winB.lastError?.code).toBe('IoError');
    expect(winB.getConfirmedBaseline(repoId)).toEqual({
      writerId: 'window-A',
      writeEpoch: 1,
      writeSequence: 1,
    });

    // 步骤 3：A 成功写入 (A, 1, 2)，比例 0.64
    winA.setWorkingCopyComposerRatio(0.64, { commit: true });
    await winA.flush();
    expect(disk.get(`main::${repoId}`)).toMatchObject({
      writerId: 'window-A',
      writeEpoch: 1,
      writeSequence: 2,
    });
    expect(disk.get(`main::${repoId}`)?.workingCopyComposerRatio).toBeCloseTo(0.64, 6);

    // 步骤 4 & 5：B 未重读调用 flush()，携带原始基线 (A, 1, 1) 提交 (B, 2, 3) -> 后端因基线不符拒绝，B 进入冲突暂停态且 A 的 (A, 1, 2) 完好无损
    await winB.flush();
    const bRetryAttempt = saveLog[saveLog.length - 1];
    expect(bRetryAttempt).toMatchObject({
      writerId: 'window-B',
      writeEpoch: 2,
      writeSequence: 3,
      expectedBaseWriterId: 'window-A',
      expectedBaseEpoch: 1,
      expectedBaseSequence: 1,
      outcome: 'stale_base',
    });
    expect(winB.isWritePaused).toBe(true);
    expect(winB.isScopeWritePaused(repoId)).toBe(true);
    expect(winB.staleConflict?.error.code).toBe('StaleState');
    expect(winB.staleConflict?.error.details).toMatchObject({
      reason: 'stale_layout_base_version',
    });
    expect(winB.staleConflict?.existingWriterId).toBe('window-A');
    expect(winB.staleConflict?.existingWriteEpoch).toBe(1);
    expect(winB.staleConflict?.existingWriteSequence).toBe(2);

    // 验证磁盘中 A 的 (A, 1, 2) 布局 0.64 完好无损
    expect(disk.get(`main::${repoId}`)).toMatchObject({
      writerId: 'window-A',
      writeEpoch: 1,
      writeSequence: 2,
    });
    expect(disk.get(`main::${repoId}`)?.workingCopyComposerRatio).toBeCloseTo(0.64, 6);
  });

  // ==========================================================================
  // 11. R2-NEW-P1-02: 反向时序测试——生成 invoke 先 resolve、延迟后才到达 completed 终态帧，宽限期内不误判且终态到达后正常结单清理定时器；真正超时仍准确报 missing_terminal_frame
  // ==========================================================================
  it('R2-NEW-P1-02: waits within terminal grace window when invoke resolves before delayed completed frame, cleans timers on terminal/cancel, and still reports missing_terminal_frame on real timeout', async () => {
    expect(DEFAULT_TERMINAL_FRAME_GRACE_MS).toBeGreaterThanOrEqual(500);

    vi.useFakeTimers();
    try {
      // 场景 A：generateCommitMessage 立即 resolve，延迟 200ms 后才到达 delta + completed 终态帧（宽限期 500ms）
      let capturedChannelA: IpcChannelLike<IpcStreamFrame> | null = null;
      const transportA: AiGenerationTransport = {
        async createChannel(onMessage, binding) {
          return await createIpcChannel<IpcStreamFrame>(onMessage, binding);
        },
        async generateCommitMessage(_request, channel) {
          capturedChannelA = channel;
          // 刻意先于终态 Channel 帧直接 resolve
        },
        async cancelGeneration() {},
      };

      const draftA = createDraftStore({
        repoId: 'repo-p102-a',
        indexVersion: 1,
        initialSubject: 'keep original',
        aiTransport: transportA,
        terminalFrameGraceMs: 500,
      });

      const handleA = draftA.startAiGeneration({
        repoId: 'repo-p102-a',
        indexVersion: 1,
      });
      expect(handleA.started).toBe(true);
      const reqIdA = handleA.identity!.requestId;
      const opIdA = handleA.identity!.operationId;

      // 推进微任务与 200ms 延迟（仍在 500ms 宽限期内）：绝不误判 missing_terminal_frame，也不提前销毁 Channel
      await vi.advanceTimersByTimeAsync(200);
      expect(capturedChannelA).not.toBeNull();
      expect(draftA.isGenerating).toBe(true);
      expect(draftA.streamPhase).toBe('streaming');
      expect(draftA.streamError).toBeNull();
      expect(capturedChannelA!.isDisposed).toBe(false);
      expect(draftA.pendingTerminalGraceTimerCount).toBe(1);

      // 延迟到达大帧 delta + completed 终态帧 -> 正确结单并立即清理定时器与 Channel
      capturedChannelA!.emitLocal?.({
        kind: 'delta',
        requestId: reqIdA,
        operationId: opIdA,
        seq: 1,
        chunk: 'feat(ai): delayed terminal frame arrives cleanly\n\nBody intact.',
      });
      capturedChannelA!.emitLocal?.({
        kind: 'completed',
        requestId: reqIdA,
        operationId: opIdA,
        seq: 2,
        stateVersion: 1,
      });

      const outcomeA = await handleA.done;
      expect(outcomeA.terminal).toBe('completed');
      expect(outcomeA.error).toBeNull();
      expect(draftA.streamPhase).toBe('completed');
      expect(draftA.previewSubject).toBe('feat(ai): delayed terminal frame arrives cleanly');
      expect(draftA.previewBody).toBe('Body intact.');
      expect(capturedChannelA!.isDisposed).toBe(true);
      expect(draftA.pendingTerminalGraceTimerCount).toBe(0);

      // 继续推进远超宽限期的时间，确认无残留定时器误触发错误
      await vi.advanceTimersByTimeAsync(1_000);
      expect(draftA.streamPhase).toBe('completed');
      expect(draftA.streamError).toBeNull();

      // 场景 B：invoke 先 resolve 后始终未到达任何终态帧 -> 超过 250ms 宽限期后准确报 missing_terminal_frame 并清理资源
      let capturedChannelB: IpcChannelLike<IpcStreamFrame> | null = null;
      const transportB: AiGenerationTransport = {
        async createChannel(onMessage, binding) {
          return await createIpcChannel<IpcStreamFrame>(onMessage, binding);
        },
        async generateCommitMessage(_request, channel) {
          capturedChannelB = channel;
        },
        async cancelGeneration() {},
      };

      const draftB = createDraftStore({
        repoId: 'repo-p102-b',
        indexVersion: 1,
        initialSubject: 'preserved subject on timeout',
        initialBody: 'preserved body on timeout',
        aiTransport: transportB,
        terminalFrameGraceMs: 250,
      });

      const handleB = draftB.startAiGeneration({
        repoId: 'repo-p102-b',
        indexVersion: 1,
      });
      expect(handleB.started).toBe(true);

      await vi.advanceTimersByTimeAsync(100);
      expect(draftB.streamPhase).toBe('streaming');
      expect(draftB.pendingTerminalGraceTimerCount).toBe(1);
      expect(capturedChannelB!.isDisposed).toBe(false);

      await vi.advanceTimersByTimeAsync(200);
      const outcomeB = await handleB.done;
      expect(outcomeB.terminal).toBe('failed');
      expect(outcomeB.error?.code).toBe('Internal');
      expect(outcomeB.error?.details).toMatchObject({
        reason: 'missing_terminal_frame',
      });
      expect(draftB.streamPhase).toBe('failed');
      expect(draftB.pendingTerminalGraceTimerCount).toBe(0);
      expect(capturedChannelB!.isDisposed).toBe(true);
      expect(draftB.subject).toBe('preserved subject on timeout');
      expect(draftB.body).toBe('preserved body on timeout');

      // 场景 C：宽限期内显式取消（含底层取消短暂失败）立即清理宽限定时器且绝不覆写 cancel_failed 态
      let capturedChannelC: IpcChannelLike<IpcStreamFrame> | null = null;
      const transportC: AiGenerationTransport = {
        async createChannel(onMessage, binding) {
          return await createIpcChannel<IpcStreamFrame>(onMessage, binding);
        },
        async generateCommitMessage(_request, channel) {
          capturedChannelC = channel;
        },
        async cancelGeneration() {
          const err: CommandError = {
            code: 'IoError',
            message: 'cancel transient error',
            retryable: true,
            details: null,
          };
          throw err;
        },
      };

      const draftC = createDraftStore({
        repoId: 'repo-p102-c',
        indexVersion: 1,
        aiTransport: transportC,
        terminalFrameGraceMs: 300,
      });
      const handleC = draftC.startAiGeneration({
        repoId: 'repo-p102-c',
        indexVersion: 1,
      });
      expect(handleC.started).toBe(true);
      const reqIdC = handleC.identity!.requestId;

      await vi.advanceTimersByTimeAsync(50);
      expect(draftC.pendingTerminalGraceTimerCount).toBe(1);

      const stopC = await draftC.stopAiGeneration('user_cancel');
      expect(stopC.ok).toBe(false);
      expect(stopC.phase).toBe('cancel_failed');
      expect(draftC.pendingTerminalGraceTimerCount).toBe(0);
      expect(capturedChannelC!.isDisposed).toBe(false);

      await vi.advanceTimersByTimeAsync(500);
      expect(draftC.getCancelLifecycle(reqIdC)?.phase).toBe('cancel_failed');
      expect(draftC.lastCancelErrorRequestId).toBe(reqIdC);

      draftC.dispose();
      expect(draftC.pendingTerminalGraceTimerCount).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });

  // ==========================================================================
  // 12. P0-07 R2: 双窗口同水位竞争（均从 v5 出发：B sync 新配置先完成，A 迟到 clear 不可清掉 B 的新配置且绝不盲目重试覆盖；反之 A 先 clear 时 B sync 自动按权威水位重试收敛）
  // ==========================================================================
  it('P0-07-R2-dual-window-race: rejects late same-watermark clear from window A with CAS baseline without retrying over window B new config, and retries legitimate window B sync against authoritative watermark', async () => {
    const endpointB = 'https://window-b.llm.internal/v1';
    const endpointBFp = normalizeAiEndpointFingerprint(endpointB)!;
    const endpointA = 'https://window-a.llm.internal/v1';

    let backendWatermark = 5;
    let backendActive: { configVersion: number; baseUrl: string; model: string } | null = {
      configVersion: 5,
      baseUrl: endpointA,
      model: 'model-v5',
    };
    const clearCalls: Array<{
      configVersion: number | null;
      expectedBaseConfigVersion: number | null;
      outcome: 'ok' | 'stale';
    }> = [];
    const syncCalls: Array<{
      configVersion: number | null;
      baseUrl: string;
      model: string;
      outcome: 'ok' | 'stale';
    }> = [];
    let holdNextClear: ReturnType<typeof createDeferred<void>> | null = null;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        expect(command).toBe(IPC_COMMANDS.ACTION_DISPATCH);
        const actionId = String(args?.actionId ?? '');
        if (actionId === 'ai.secret.status') {
          const res: unknown = {
            configured: true,
            confirmedConfigVersion: backendWatermark,
            activeConfigVersion: backendActive?.configVersion ?? null,
            boundEndpointFingerprint: endpointBFp,
            hasBoundEndpoint: true,
            endpointBindingRequired: false,
            details: {
              account: 'default',
              confirmedConfigVersion: backendWatermark,
              activeConfigVersion: backendActive?.configVersion ?? null,
              boundEndpointFingerprint: endpointBFp,
              hasBoundEndpoint: true,
              endpointBindingRequired: false,
            },
          };
          return res as T;
        }
        if (actionId.startsWith('ai.config.sync:')) {
          const parsed = JSON.parse(actionId.slice('ai.config.sync:'.length)) as {
            configVersion?: number;
            expectedBaseConfigVersion?: number | null;
            baseUrl?: string;
            model?: string;
          };
          const ver = parsed.configVersion ?? 0;
          if (ver <= backendWatermark) {
            syncCalls.push({
              configVersion: ver,
              baseUrl: String(parsed.baseUrl ?? ''),
              model: String(parsed.model ?? ''),
              outcome: 'stale',
            });
            const err: CommandError = {
              code: 'StaleState',
              message: `拒绝过期 AI 配置同步：收到 configVersion=${ver}，当前权威水位=${backendWatermark}`,
              retryable: false,
              details: {
                reason: 'stale_config_version',
                conflictKind: 'version_not_greater_than_watermark',
                latestConfigVersion: backendWatermark,
                confirmedConfigVersion: backendWatermark,
                activeConfigVersion: backendActive?.configVersion ?? null,
                incomingConfigVersion: ver,
              },
            };
            throw err;
          }
          backendWatermark = ver;
          backendActive = {
            configVersion: ver,
            baseUrl: String(parsed.baseUrl ?? ''),
            model: String(parsed.model ?? ''),
          };
          syncCalls.push({
            configVersion: ver,
            baseUrl: backendActive.baseUrl,
            model: backendActive.model,
            outcome: 'ok',
          });
          const res: unknown = {
            confirmedConfigVersion: backendWatermark,
            activeConfigVersion: backendActive.configVersion,
          };
          return res as T;
        }
        if (actionId.startsWith('ai.config.clear:')) {
          if (holdNextClear !== null) {
            const gate = holdNextClear;
            holdNextClear = null;
            await gate.promise;
          }
          const parsed = JSON.parse(actionId.slice('ai.config.clear:'.length)) as {
            configVersion?: number | null;
            expectedBaseConfigVersion?: number | null;
          };
          const ver = typeof parsed.configVersion === 'number' ? parsed.configVersion : null;
          const expectedBase =
            typeof parsed.expectedBaseConfigVersion === 'number'
              ? parsed.expectedBaseConfigVersion
              : null;

          if (ver === null || ver <= backendWatermark) {
            clearCalls.push({
              configVersion: ver,
              expectedBaseConfigVersion: expectedBase,
              outcome: 'stale',
            });
            const err: CommandError = {
              code: 'StaleState',
              message: `拒绝同版本或过期 AI 配置清除：收到 configVersion=${String(ver)}，当前权威水位=${backendWatermark}`,
              retryable: false,
              details: {
                reason: 'stale_config_version',
                conflictKind: 'version_not_greater_than_watermark',
                latestConfigVersion: backendWatermark,
                confirmedConfigVersion: backendWatermark,
                activeConfigVersion: backendActive?.configVersion ?? null,
                incomingConfigVersion: ver,
                ...(expectedBase !== null
                  ? { expectedBaseConfigVersion: expectedBase }
                  : {}),
              },
            };
            throw err;
          }
          if (expectedBase !== null && expectedBase !== backendWatermark) {
            clearCalls.push({
              configVersion: ver,
              expectedBaseConfigVersion: expectedBase,
              outcome: 'stale',
            });
            const err: CommandError = {
              code: 'StaleState',
              message: `拒绝基线不匹配的 AI 配置清除：期望基线=${expectedBase}，当前权威水位=${backendWatermark}`,
              retryable: false,
              details: {
                reason: 'stale_config_version',
                conflictKind: 'base_version_mismatch',
                latestConfigVersion: backendWatermark,
                confirmedConfigVersion: backendWatermark,
                activeConfigVersion: backendActive?.configVersion ?? null,
                incomingConfigVersion: ver,
                expectedBaseConfigVersion: expectedBase,
              },
            };
            throw err;
          }
          backendWatermark = ver;
          backendActive = null;
          clearCalls.push({
            configVersion: ver,
            expectedBaseConfigVersion: expectedBase,
            outcome: 'ok',
          });
          const res: unknown = {
            confirmedConfigVersion: backendWatermark,
            activeConfigVersion: null,
          };
          return res as T;
        }
        throw new Error(`Unexpected action_dispatch: ${actionId}`);
      },
    });

    // 两个独立窗口实例 A、B 均从后端权威水位 v5 出发
    const storageA = createMemoryStorageAdapter();
    const settingsA = createSettingsStore({
      storage: storageA,
      secrets: createIpcSecretAdapter(),
    });
    const draftA = createDraftStore({ repoId: 'repo-p007-a', indexVersion: 1 });
    const winA = createAppAiConfigController({ settings: settingsA, draft: draftA });
    winA.raiseVersionFloor(5, 5);

    const storageB = createMemoryStorageAdapter({
      [DEFAULT_SETTINGS_STORAGE_KEY]: JSON.stringify({
        version: 1,
        general: { gitPath: '', externalEditor: '', externalDiffTool: '' },
        ai: {
          baseUrl: endpointB,
          model: 'model-win-b',
          systemPrompt: 'window B prompt',
          charBudget: 24000,
          includeRecentTitles: false,
          recentTitleLimit: 5,
        },
      }),
    });
    const settingsB = createSettingsStore({
      storage: storageB,
      secrets: createIpcSecretAdapter(),
    });
    await settingsB.load();
    const draftB = createDraftStore({ repoId: 'repo-p007-b', indexVersion: 1 });
    const winB = createAppAiConfigController({ settings: settingsB, draft: draftB });
    winB.raiseVersionFloor(5, 5);

    // 1. 同水位并发竞争：A 先发起 clear（挂起在途，分配 v6 + expectedBaseConfigVersion=5），B 并发 sync 新配置（v6）并抢先完成
    const clearGate = createDeferred<void>();
    holdNextClear = clearGate;
    const pendingClearA = winA.clearBackendConfig({
      markRecoveryBlocked: true,
      blockReason: '窗口 A 配置恢复异常',
    });

    const syncOkB = await winB.syncRuntimeConfig(settingsB.ai);
    expect(syncOkB).toBe(true);
    expect(backendWatermark).toBe(6);
    expect(backendActive).toEqual({
      configVersion: 6,
      baseUrl: endpointB,
      model: 'model-win-b',
    });
    expect(draftB.confirmedAiConfigBinding).toEqual({
      configVersion: 6,
      expectedBaseUrl: endpointB,
      expectedModel: 'model-win-b',
    });

    // 释放 A 的迟到 clear：后端拒绝同版本 + 旧基线 clear，且 A 绝不盲目重试清掉 B 的 v6 新配置
    clearGate.resolve();
    const clearOkA = await pendingClearA;
    expect(clearOkA).toBe(false);
    expect(clearCalls).toHaveLength(1);
    expect(clearCalls[0]).toEqual({
      configVersion: 6,
      expectedBaseConfigVersion: 5,
      outcome: 'stale',
    });
    // 关键断言：B 的 v6 活跃配置与本地确认绑定完好无损，A 已同步权威水位至 6 且自身未确认
    expect(backendWatermark).toBe(6);
    expect(backendActive).toEqual({
      configVersion: 6,
      baseUrl: endpointB,
      model: 'model-win-b',
    });
    expect(winA.getState().authoritativeWatermark).toBe(6);
    expect(winA.getState().authoritativeActiveVersion).toBe(6);
    expect(winA.getState().configConfirmed).toBe(false);
    expect(draftA.confirmedAiConfigBinding).toBeNull();
    expect(winB.getState().confirmedConfigVersion).toBe(6);
    expect(winB.evaluateReadiness().configured).toBe(true);

    // 2. 反向竞争：若 A 合法基于最新基线 v6 清除后（后端推进到 v7, active=null），另一落后窗口 C（停留在 v6）发起合法 sync：
    // 首次 sync(v7) 撞 StaleState 后应按后端权威水位自动重试 sync(v8) 并成功生效
    const clearLatestOk = await winA.clearBackendConfig();
    expect(clearLatestOk).toBe(true);
    expect(backendWatermark).toBe(7);
    expect(backendActive).toBeNull();

    const draftC = createDraftStore({ repoId: 'repo-p007-c', indexVersion: 1 });
    const winC = createAppAiConfigController({ settings: settingsB, draft: draftC });
    winC.raiseVersionFloor(6, 6); // 模拟落后窗口停留在 v6
    const syncOkC = await winC.syncRuntimeConfig(settingsB.ai);
    expect(syncOkC).toBe(true);
    expect(backendWatermark).toBe(8);
    expect(backendActive).toEqual({
      configVersion: 8,
      baseUrl: endpointB,
      model: 'model-win-b',
    });
    expect(draftC.confirmedAiConfigBinding).toEqual({
      configVersion: 8,
      expectedBaseUrl: endpointB,
      expectedModel: 'model-win-b',
    });
    expect(syncCalls.some((c) => c.configVersion === 7 && c.outcome === 'stale')).toBe(true);
    expect(syncCalls.some((c) => c.configVersion === 8 && c.outcome === 'ok')).toBe(true);
  });

  // ==========================================================================
  // 13. P0-07 R2: 迟到旧失败回调隔离（v7 成功确认后，v6 迟到失败回调到达绝不可清空 v7 的本地确认绑定；同理旧 clear 迟到完成/失败也不得清空更新的 v9 绑定）
  // ==========================================================================
  it('P0-07-R2-late-failure-callback: prevents late v6 sync failure (IoError or StaleState) and late v8 clear callback from clearing newer confirmed bindings (v7 / v9)', async () => {
    const endpointV6 = 'https://v6.llm.internal/v1';
    const endpointV7 = 'https://v7.llm.internal/v1';
    const endpointV9 = 'https://v9.llm.internal/v1';

    const syncGates = new Map<number, ReturnType<typeof createDeferred<AiConfigAuthorityState>>>();
    const clearGates = new Map<number, ReturnType<typeof createDeferred<AiConfigAuthorityState>>>();

    const storage = createMemoryStorageAdapter();
    const settings = createSettingsStore({
      storage,
      secrets: {
        setApiKey: () => undefined,
        clearApiKey: () => undefined,
        hasApiKey: () => true,
      },
    });
    await settings.load();
    settings.saveAi({
      baseUrl: endpointV6,
      model: 'model-v6',
      systemPrompt: 'prompt v6',
      charBudget: 24000,
      includeRecentTitles: false,
      recentTitleLimit: 5,
    });

    const generatedReqs: AiGenerateCommitRequest[] = [];
    const draft = createDraftStore({
      repoId: 'repo-p007-late',
      indexVersion: 2,
      aiTransport: {
        async createChannel(onMessage, binding) {
          return await createIpcChannel<IpcStreamFrame>(onMessage, binding);
        },
        async generateCommitMessage(req, channel) {
          generatedReqs.push(req);
          channel.emitLocal?.({
            kind: 'completed',
            requestId: req.requestId,
            operationId: req.operationId,
            seq: 1,
            stateVersion: 1,
          });
        },
        async cancelGeneration() {},
      },
    });

    const appAi = createAppAiConfigController({
      settings,
      draft,
      async syncConfig(payload) {
        const ver = payload.configVersion ?? 0;
        const gate = createDeferred<AiConfigAuthorityState>();
        syncGates.set(ver, gate);
        return await gate.promise;
      },
      async clearConfig(configVersion) {
        const ver = configVersion ?? 0;
        const gate = createDeferred<AiConfigAuthorityState>();
        clearGates.set(ver, gate);
        return await gate.promise;
      },
      canDispatchIpc: () => true,
    });
    appAi.raiseVersionFloor(5, 5);

    // 1. 先发起 v6 同步（挂起在途）
    const pendingV6 = appAi.syncRuntimeConfig({
      ...settings.ai,
      baseUrl: endpointV6,
      model: 'model-v6',
    });
    expect(syncGates.has(6)).toBe(true);

    // 2. 用户随即修改配置并保存 v7，v7 抢先完成确认
    settings.saveAi({
      ...settings.ai,
      baseUrl: endpointV7,
      model: 'model-v7',
    });
    const pendingV7 = appAi.syncRuntimeConfig(settings.ai);
    expect(syncGates.has(7)).toBe(true);

    syncGates.get(7)!.resolve({
      confirmedConfigVersion: 7,
      activeConfigVersion: 7,
      hasActiveConfigVersionField: true,
    });
    expect(await pendingV7).toBe(true);
    expect(appAi.getState().confirmedConfigVersion).toBe(7);
    expect(appAi.getState().configConfirmed).toBe(true);
    expect(draft.confirmedAiConfigBinding).toEqual({
      configVersion: 7,
      expectedBaseUrl: endpointV7,
      expectedModel: 'model-v7',
    });

    // 3. 挂起的 v6 迟到失败（模拟网络 IoError）：绝不可清空 v7 的本地确认绑定或污染 syncError/configConfirmed
    const lateIoErr: CommandError = {
      code: 'IoError',
      message: 'v6 request timed out after v7 already succeeded',
      retryable: true,
      details: { reason: 'late_v6_timeout' },
    };
    syncGates.get(6)!.reject(lateIoErr);
    expect(await pendingV6).toBe(false);

    expect(appAi.getState().confirmedConfigVersion).toBe(7);
    expect(appAi.getState().confirmedBaseUrl).toBe(endpointV7);
    expect(appAi.getState().confirmedModel).toBe('model-v7');
    expect(appAi.getState().syncError).toBeNull();
    expect(appAi.getState().syncInFlight).toBe(false);
    expect(appAi.getState().configConfirmed).toBe(true);
    expect(draft.confirmedAiConfigBinding).toEqual({
      configVersion: 7,
      expectedBaseUrl: endpointV7,
      expectedModel: 'model-v7',
    });
    expect(appAi.evaluateReadiness().configured).toBe(true);

    // 4. 确认 v7 绑定可正常发起带 v7 身份的生成请求
    const genHandle = appAi.startGuardedAiGeneration({
      repoId: 'repo-p007-late',
      indexVersion: 2,
    });
    expect(genHandle.started).toBe(true);
    await genHandle.done;
    expect(generatedReqs).toHaveLength(1);
    expect(generatedReqs[0]).toMatchObject({
      configVersion: 7,
      expectedBaseUrl: endpointV7,
      expectedModel: 'model-v7',
    });

    // 5. 同样验证迟到 clear(v8) 回调在 v9 已成功确认后到达，绝不清空 v9 的本地确认绑定
    const pendingClearV8 = appAi.clearBackendConfig();
    expect(clearGates.has(8)).toBe(true);

    settings.saveAi({
      ...settings.ai,
      baseUrl: endpointV9,
      model: 'model-v9',
    });
    const pendingSyncV9 = appAi.syncRuntimeConfig(settings.ai);
    expect(syncGates.has(9)).toBe(true);

    syncGates.get(9)!.resolve({
      confirmedConfigVersion: 9,
      activeConfigVersion: 9,
      hasActiveConfigVersionField: true,
    });
    expect(await pendingSyncV9).toBe(true);
    expect(draft.confirmedAiConfigBinding).toEqual({
      configVersion: 9,
      expectedBaseUrl: endpointV9,
      expectedModel: 'model-v9',
    });

    // 迟到的 clear(v8) 收到 StaleState 失败 -> 绝不清空 v9 绑定
    const lateClearErr: CommandError = {
      code: 'StaleState',
      message: 'late v8 clear rejected',
      retryable: false,
      details: {
        reason: 'stale_config_version',
        conflictKind: 'version_not_greater_than_watermark',
        latestConfigVersion: 9,
        confirmedConfigVersion: 9,
        activeConfigVersion: 9,
        incomingConfigVersion: 8,
        expectedBaseConfigVersion: 7,
      },
    };
    clearGates.get(8)!.reject(lateClearErr);
    expect(await pendingClearV8).toBe(false);

    expect(appAi.getState().confirmedConfigVersion).toBe(9);
    expect(appAi.getState().configConfirmed).toBe(true);
    expect(appAi.getState().syncError).toBeNull();
    expect(draft.confirmedAiConfigBinding).toEqual({
      configVersion: 9,
      expectedBaseUrl: endpointV9,
      expectedModel: 'model-v9',
    });

    // 6. 验证 syncRuntimeConfig 在途期间切换至 recoveryBlocked 后，成功回调返回 false 时 syncInFlight 必回落为 false 且绝不写入确认绑定
    const pendingBlockedV10 = appAi.syncRuntimeConfig(settings.ai);
    expect(syncGates.has(10)).toBe(true);
    expect(appAi.getState().syncInFlight).toBe(true);
    storage.setItem(DEFAULT_SETTINGS_STORAGE_KEY, '{corrupted-mid-sync');
    await settings.load();
    expect(settings.recoveryBlocked).toBe(true);

    syncGates.get(10)!.resolve({
      confirmedConfigVersion: 10,
      activeConfigVersion: 10,
      hasActiveConfigVersionField: true,
    });
    expect(await pendingBlockedV10).toBe(false);
    expect(appAi.getState().syncInFlight).toBe(false);
    expect(appAi.getState().configConfirmed).toBe(false);
    expect(draft.confirmedAiConfigBinding).toBeNull();
  });

  // ==========================================================================
  // 14. R2-NEW-P0-01 R2: 未绑定端点旧凭据提示（明确提示重新保存密钥建立端点绑定、阻断自动同步/生成、绝不静默回落默认端点，及后端生成 AuthFailed(ai_endpoint_binding_missing) 中文指引）
  // ==========================================================================
  it('R2-NEW-P0-01-unbound-credential: blocks auto-sync and generation with clear re-save guidance without silent default-endpoint fallback, and translates AuthFailed(ai_endpoint_binding_missing) cleanly', async () => {
    const privateBaseUrl = 'https://corp-gateway.internal/v1';
    let watermark = 4;
    let activeConfig: { configVersion: number; baseUrl: string; model: string } | null = null;
    let keyConfigured = true;
    let boundFingerprint: string | null = null; // 模拟旧版遗留的已配置但未绑定端点凭据
    const syncCalls: Array<{ baseUrl?: string; model?: string; configVersion?: number }> = [];
    const secretSetCalls: Array<{ apiKey?: string; baseUrl?: string }> = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        expect(command).toBe(IPC_COMMANDS.ACTION_DISPATCH);
        const actionId = String(args?.actionId ?? '');
        if (actionId === 'ai.secret.status') {
          const hasBound = boundFingerprint !== null;
          const res: unknown = {
            configured: keyConfigured,
            confirmedConfigVersion: watermark,
            activeConfigVersion: activeConfig?.configVersion ?? null,
            boundEndpointFingerprint: boundFingerprint,
            hasBoundEndpoint: hasBound,
            endpointBindingRequired: keyConfigured && !hasBound,
            details: {
              account: 'default',
              confirmedConfigVersion: watermark,
              activeConfigVersion: activeConfig?.configVersion ?? null,
              boundEndpointFingerprint: boundFingerprint,
              hasBoundEndpoint: hasBound,
              endpointBindingRequired: keyConfigured && !hasBound,
            },
          };
          return res as T;
        }
        if (actionId.startsWith('ai.secret.set:')) {
          const parsed = JSON.parse(actionId.slice('ai.secret.set:'.length)) as {
            apiKey?: string;
            baseUrl?: string;
          };
          secretSetCalls.push(parsed);
          keyConfigured = true;
          boundFingerprint =
            typeof parsed.baseUrl === 'string'
              ? normalizeAiEndpointFingerprint(parsed.baseUrl)
              : null;
          const empty: unknown = null;
          return empty as T;
        }
        if (actionId.startsWith('ai.config.sync:')) {
          const parsed = JSON.parse(actionId.slice('ai.config.sync:'.length)) as {
            configVersion?: number;
            baseUrl?: string;
            model?: string;
          };
          syncCalls.push(parsed);
          const ver = parsed.configVersion ?? 0;
          watermark = ver;
          activeConfig = {
            configVersion: ver,
            baseUrl: String(parsed.baseUrl ?? ''),
            model: String(parsed.model ?? ''),
          };
          const okRes: unknown = {
            confirmedConfigVersion: watermark,
            activeConfigVersion: activeConfig.configVersion,
          };
          return okRes as T;
        }
        if (actionId === 'ai.config.clear' || actionId.startsWith('ai.config.clear:')) {
          if (actionId.startsWith('ai.config.clear:')) {
            const parsed = JSON.parse(actionId.slice('ai.config.clear:'.length)) as {
              configVersion?: number;
            };
            if (typeof parsed.configVersion === 'number' && parsed.configVersion > watermark) {
              watermark = parsed.configVersion;
            }
          }
          activeConfig = null;
          const okRes: unknown = {
            confirmedConfigVersion: watermark,
            activeConfigVersion: null,
          };
          return okRes as T;
        }
        throw new Error(`Unexpected action_dispatch: ${actionId}`);
      },
    });

    // 场景 A：本地配置完好但系统凭据未绑定端点 -> 阻断自动同步与生成，明确提示重新保存 API Key 建立端点绑定，绝不静默回落默认端点
    const storageA = createMemoryStorageAdapter({
      [DEFAULT_SETTINGS_STORAGE_KEY]: JSON.stringify({
        version: 1,
        general: { gitPath: '', externalEditor: '', externalDiffTool: '' },
        ai: {
          baseUrl: privateBaseUrl,
          model: 'corp-coder',
          systemPrompt: '',
          charBudget: 24000,
          includeRecentTitles: false,
          recentTitleLimit: 5,
        },
      }),
    });
    const settingsA = createSettingsStore({
      storage: storageA,
      secrets: createIpcSecretAdapter(),
    });
    const draftA = createDraftStore({ repoId: 'repo-unbound-a', indexVersion: 1 });
    const appAiA = createAppAiConfigController({ settings: settingsA, draft: draftA });

    const bootA = await appAiA.bootstrap();
    expect(bootA.ok).toBe(false);
    expect(bootA.synced).toBe(false);
    expect(bootA.cleared).toBe(true);
    expect(settingsA.ai.apiKeyConfigured).toBe(true);
    expect(settingsA.hasBoundEndpoint).toBe(false);
    expect(settingsA.endpointBindingRequired).toBe(true);
    expect(settingsA.recoveryBlocked).toBe(true);
    expect(settingsA.recoveryBlockCode).toBe('unbound_endpoint_credential');
    expect(syncCalls).toHaveLength(0);
    expect(activeConfig).toBeNull();

    const readinessBlocked = appAiA.evaluateReadiness();
    expect(readinessBlocked.configured).toBe(false);
    expect(readinessBlocked.reason).toContain('尚未绑定');
    expect(readinessBlocked.reason).toContain('重新保存 API Key');

    const guardedBlocked = appAiA.startGuardedAiGeneration({
      repoId: 'repo-unbound-a',
      indexVersion: 1,
    });
    expect(guardedBlocked.started).toBe(false);
    const blockedOutcome = await guardedBlocked.done;
    expect(blockedOutcome.error?.code).toBe('AuthFailed');
    expect(classifyAiEndpointBindingError(blockedOutcome.error)).toBe('missing');

    // 仅保存非敏感 AI 配置而不重新保存 API Key，仍必须维持阻断，严禁自动同步
    expect(settingsA.saveAi({ ...settingsA.ai }).ok).toBe(true);
    expect(settingsA.endpointBindingRequired).toBe(true);
    expect(await appAiA.handleUserExplicitAiSave(settingsA.ai)).toBe(false);
    expect(syncCalls).toHaveLength(0);
    expect(appAiA.evaluateReadiness().configured).toBe(false);

    // 用户在设置页重新保存 API Key -> 携带已核对的私有端点建立绑定 -> 解除阻断并自动同步私有端点（绝非默认 OpenAI 端点）
    const rebindRes = await settingsA.saveApiKey('sk-corp-rebound-key');
    expect(rebindRes.ok).toBe(true);
    expect(secretSetCalls).toEqual([
      { apiKey: 'sk-corp-rebound-key', baseUrl: privateBaseUrl },
    ]);
    expect(settingsA.endpointBindingRequired).toBe(false);
    expect(settingsA.hasBoundEndpoint).toBe(true);
    expect(settingsA.recoveryBlocked).toBe(false);

    expect(await appAiA.handleUserApiKeyChange()).toBe(true);
    expect(syncCalls).toHaveLength(1);
    expect(syncCalls[0].baseUrl).toBe(privateBaseUrl);
    expect(syncCalls[0].baseUrl).not.toBe(DEFAULT_AI_SETTINGS.baseUrl);
    expect(appAiA.evaluateReadiness().configured).toBe(true);

    // 模拟运行期 $effect 检测到仅未绑定凭据并调用 clearBackendConfig({ markRecoveryBlocked: true, unboundCredentialOnly: true }) 后，
    // 用户不修改 Base URL（不递增 aiSaveRevision）直接重新保存 API Key 即可解除阻断并恢复同步就绪
    boundFingerprint = null;
    await settingsA.refreshApiKeyStatus();
    expect(settingsA.endpointBindingRequired).toBe(true);
    expect(
      await appAiA.clearBackendConfig({
        markRecoveryBlocked: true,
        unboundCredentialOnly: true,
        blockReason: '已保存的 API Key 尚未绑定 AI 端点，请重新保存 API Key 以建立端点绑定',
      }),
    ).toBe(true);
    expect(appAiA.getState().recoveryBlocked).toBe(true);
    expect(appAiA.evaluateReadiness().configured).toBe(false);

    const saveRevBeforeRebind = settingsA.aiSaveRevision;
    expect((await settingsA.saveApiKey('sk-corp-rebound-second')).ok).toBe(true);
    expect(settingsA.aiSaveRevision).toBe(saveRevBeforeRebind);
    expect(settingsA.endpointBindingRequired).toBe(false);
    expect(await appAiA.handleUserApiKeyChange()).toBe(true);
    expect(appAiA.getState().recoveryBlocked).toBe(false);
    expect(appAiA.evaluateReadiness().configured).toBe(true);

    // 场景 B：后端生成入口直接返回 AuthFailed(ai_endpoint_binding_missing) -> AiControlsController 输出清晰中文指引且保留原草稿
    const backendUnboundErr: CommandError = {
      code: 'AuthFailed',
      message: 'API key has no bound endpoint',
      retryable: false,
      details: {
        reason: 'ai_endpoint_binding_missing',
        account: 'default',
        configured: true,
        hasBoundEndpoint: false,
        targetEndpointFingerprint: 'https://api.openai.com/v1/chat/completions',
        confirmedConfigVersion: watermark,
      },
    };
    const draftErr = createDraftStore({
      repoId: 'repo-unbound-err',
      indexVersion: 1,
      initialSubject: 'keep my commit draft',
      aiTransport: {
        async createChannel(onMessage, binding) {
          return await createIpcChannel<IpcStreamFrame>(onMessage, binding);
        },
        async generateCommitMessage(req, channel) {
          channel.emitLocal?.({
            kind: 'failed',
            requestId: req.requestId,
            operationId: req.operationId,
            seq: 1,
            error: backendUnboundErr,
          });
        },
        async cancelGeneration() {},
      },
    });
    const controlsErr = createAiControlsController({
      getStore: () => draftErr,
      getActions: () => null,
      getAiConfigured: () => true,
    });
    const genErrHandle = controlsErr.startGenerate();
    expect(genErrHandle.started).toBe(true);
    const errOutcome = await genErrHandle.done;
    expect(errOutcome.terminal).toBe('failed');
    expect(classifyAiEndpointBindingError(errOutcome.error)).toBe('missing');
    const guidance = getAiErrorGuidance(errOutcome.error);
    expect(guidance).toContain('尚未绑定 AI 端点');
    expect(guidance).toContain('重新保存 API Key');
    expect(controlsErr.errorGuidance).toBe(guidance);
    expect(draftErr.subject).toBe('keep my commit draft');

    // 场景 C：本地配置缺失 + 旧凭据未绑定端点 -> 绝不静默回落或绑定默认端点 https://api.openai.com/v1，
    // 必须先显式保存确认真实端点再重新保存 API Key 建立绑定后才放行同步与生成
    keyConfigured = true;
    boundFingerprint = null;
    activeConfig = null;
    const syncCallsBeforeC = syncCalls.length;
    const secretSetCallsBeforeC = secretSetCalls.length;

    const settingsC = createSettingsStore({
      storage: createMemoryStorageAdapter(),
      secrets: createIpcSecretAdapter(),
    });
    const draftC = createDraftStore({ repoId: 'repo-unbound-c', indexVersion: 1 });
    const appAiC = createAppAiConfigController({ settings: settingsC, draft: draftC });

    const bootC = await appAiC.bootstrap();
    expect(bootC.ok).toBe(false);
    expect(bootC.synced).toBe(false);
    expect(settingsC.endpointConfirmationRequired).toBe(true);
    expect(settingsC.endpointBindingRequired).toBe(true);
    expect(syncCalls.length).toBe(syncCallsBeforeC);

    // 未确认端点前尝试保存密钥：严禁附带默认 OpenAI 端点建立绑定
    const prematureKeySave = await settingsC.saveApiKey('sk-premature-key');
    expect(prematureKeySave.ok).toBe(true);
    expect(secretSetCalls[secretSetCallsBeforeC]).toEqual({
      apiKey: 'sk-premature-key',
    });
    expect(settingsC.endpointBindingRequired).toBe(true);
    expect(await appAiC.handleUserApiKeyChange()).toBe(false);
    expect(syncCalls.length).toBe(syncCallsBeforeC);

    // 显式保存确认私有端点后，因密钥尚未建立绑定仍必须阻断同步
    expect(
      settingsC.saveAi({
        ...settingsC.ai,
        baseUrl: privateBaseUrl,
        model: 'corp-coder-v2',
      }).ok,
    ).toBe(true);
    expect(settingsC.endpointConfirmationRequired).toBe(false);
    expect(settingsC.endpointBindingRequired).toBe(true);
    expect(await appAiC.handleUserExplicitAiSave(settingsC.ai)).toBe(false);
    expect(syncCalls.length).toBe(syncCallsBeforeC);

    // 确认私有端点后重新保存 API Key -> 建立私有端点绑定并完成同步就绪
    expect((await settingsC.saveApiKey('sk-corp-final-bound')).ok).toBe(true);
    expect(secretSetCalls[secretSetCallsBeforeC + 1]).toEqual({
      apiKey: 'sk-corp-final-bound',
      baseUrl: privateBaseUrl,
    });
    expect(settingsC.endpointBindingRequired).toBe(false);
    expect(await appAiC.handleUserApiKeyChange()).toBe(true);
    expect(syncCalls.length).toBe(syncCallsBeforeC + 1);
    expect(syncCalls[syncCallsBeforeC].baseUrl).toBe(privateBaseUrl);
    expect(appAiC.evaluateReadiness().configured).toBe(true);
  });
});
