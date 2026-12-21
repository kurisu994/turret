import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import {
  DEFAULT_AI_CHAR_BUDGET,
  DEFAULT_AI_SETTINGS,
  DEFAULT_GENERAL_SETTINGS,
  DEFAULT_RECENT_TITLE_LIMIT,
  DEFAULT_SETTINGS_STORAGE_KEY,
  MAX_AI_CHAR_BUDGET,
  MAX_RECENT_TITLE_LIMIT,
  MIN_AI_CHAR_BUDGET,
  MIN_RECENT_TITLE_LIMIT,
  SecretAdapterError,
  classifySecretAdapterError,
  createAiSettingsFormController,
  createDefaultStorageAdapter,
  createGeneralSettingsFormController,
  createMemoryStorageAdapter,
  createSettingsStore,
  createUnavailableSecretAdapter,
  defaultSecretAdapter,
  parsePersistedSettingsPayload,
  parseStrictIntegerInput,
  redactSecretFromMessage,
  serializePersistedSettings,
  toPersistedSettingsPayload,
  validateAiSettings,
  validateApiKeyInput,
  validateBaseUrl,
  validateCharBudget,
  validateGeneralSettings,
  validateGitPath,
  validateModel,
  validateRecentTitleLimit,
  type PersistedAiSettings,
  type SecretAdapter,
  type StorageAdapter,
} from '$stores/settings.svelte';
import GeneralSettings from '../../src/components/settings/GeneralSettings.svelte';
import AiSettings from '../../src/components/settings/AiSettings.svelte';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

/**
 * 构造可审计的测试用系统凭据适配器：
 * - 故意不暴露任何 getApiKey 读取接口，并用 Proxy 监控所有属性访问，确保代码绝不尝试调用 getApiKey；
 * - 仅维护配置状态布尔集合与脱敏调用日志，支持注入异常或可控延迟以验证异步竞态与错误脱敏。
 */
function createAuditedSecretAdapter(options?: {
  initialConfigured?: readonly string[];
  onSetApiKey?: (account: string, apiKey: string) => Promise<void> | void;
  onClearApiKey?: (account: string) => Promise<void> | void;
  onHasApiKey?: (account: string, configured: boolean) => Promise<boolean> | boolean;
}) {
  const configuredAccounts = new Set<string>(options?.initialConfigured ?? []);
  const accessedProperties: string[] = [];
  const calls: Array<{
    method: 'setApiKey' | 'clearApiKey' | 'hasApiKey';
    account: string;
    keyLength?: number;
  }> = [];

  const target: SecretAdapter = {
    async setApiKey(account: string, apiKey: string): Promise<void> {
      calls.push({ method: 'setApiKey', account, keyLength: apiKey.length });
      if (options?.onSetApiKey) {
        await options.onSetApiKey(account, apiKey);
      }
      configuredAccounts.add(account);
    },
    async clearApiKey(account: string): Promise<void> {
      calls.push({ method: 'clearApiKey', account });
      if (options?.onClearApiKey) {
        await options.onClearApiKey(account);
      }
      configuredAccounts.delete(account);
    },
    async hasApiKey(account: string): Promise<boolean> {
      const configured = configuredAccounts.has(account);
      calls.push({ method: 'hasApiKey', account });
      if (options?.onHasApiKey) {
        return await options.onHasApiKey(account, configured);
      }
      return configured;
    },
  };

  const adapter = new Proxy<SecretAdapter>(target, {
    get(obj, prop, receiver) {
      if (typeof prop === 'string') {
        accessedProperties.push(prop);
      }
      return Reflect.get(obj, prop, receiver);
    },
  });

  return {
    adapter,
    calls,
    accessedProperties,
    isConfigured(account: string): boolean {
      return configuredAccounts.has(account);
    },
  };
}

/** 按 data-testid 提取单个 HTML 起始标签，避免受属性渲染顺序影响 */
function extractTagByTestId(html: string, testId: string): string {
  const escaped = testId.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = new RegExp(`<[^>]*data-testid="${escaped}"[^>]*>`).exec(html);
  expect(match, `Expected element with data-testid="${testId}" to be rendered`).not.toBeNull();
  return match?.[0] ?? '';
}

describe('10D.4 General 设置：带空格路径、外部工具、跨实例持久化往返与 UI 渲染（a10）', () => {
  it('支持留空自动探测与带空格 Git 路径，保存后可跨新 Store 实例精确往返恢复', async () => {
    const storage = createMemoryStorageAdapter();
    const secrets = createAuditedSecretAdapter();

    // 校验各种带空格的跨平台合法路径
    expect(validateGitPath('')).toBeNull();
    expect(
      validateGitPath('/Applications/Xcode.app/Contents/Developer/usr/bin/git'),
    ).toBeNull();
    expect(validateGitPath('C:\\Program Files\\Git\\cmd\\git.exe')).toBeNull();
    expect(validateGitPath('/Users/jane doe/custom tools/git')).toBeNull();

    const store1 = createSettingsStore({ storage, secrets: secrets.adapter });
    const form1 = createGeneralSettingsFormController(() => store1);

    form1.setField('gitPath', '  /Users/jane doe/My Git Tools/bin/git  ');
    form1.setField(
      'externalEditor',
      '/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code --wait',
    );
    form1.setField('externalDiffTool', 'C:\\Program Files\\Beyond Compare 4\\BComp.exe');
    expect(form1.isDirty).toBe(true);

    const saveResult = form1.submit();
    expect(saveResult.ok).toBe(true);
    expect(saveResult.errors).toEqual({});
    expect(form1.isDirty).toBe(false);
    expect(form1.feedback?.kind).toBe('success');

    expect(store1.general).toEqual({
      gitPath: '/Users/jane doe/My Git Tools/bin/git',
      externalEditor:
        '/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code --wait',
      externalDiffTool: 'C:\\Program Files\\Beyond Compare 4\\BComp.exe',
    });

    // 重建全新 Store 实例，从同一个 StorageAdapter 完整恢复
    const store2 = createSettingsStore({ storage, secrets: secrets.adapter });
    expect(store2.general).toEqual(DEFAULT_GENERAL_SETTINGS);

    const loadRes = await store2.load();
    expect(loadRes.ok).toBe(true);
    expect(store2.isLoaded).toBe(true);
    expect(store2.general).toEqual({
      gitPath: '/Users/jane doe/My Git Tools/bin/git',
      externalEditor:
        '/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code --wait',
      externalDiffTool: 'C:\\Program Files\\Beyond Compare 4\\BComp.exe',
    });

    // 渲染 GeneralSettings.svelte 验证带空格路径与全部控件完整呈现
    const rendered = render(GeneralSettings, {
      props: { store: store2 },
    });
    expect(rendered.body).toContain('data-testid="general-settings-panel"');
    expect(rendered.body).toContain('data-testid="general-git-path-hint"');
    expect(rendered.body).toContain('C:\\Program Files\\Git\\cmd\\git.exe');
    expect(rendered.body).toContain(
      '/Applications/Xcode.app/Contents/Developer/usr/bin/git',
    );
    expect(rendered.body).toContain('data-testid="general-save-button"');
    expect(rendered.body).toContain('data-testid="general-reset-button"');

    const gitInputTag = extractTagByTestId(rendered.body, 'general-git-path-input');
    expect(gitInputTag).toContain('value="/Users/jane doe/My Git Tools/bin/git"');

    const editorInputTag = extractTagByTestId(
      rendered.body,
      'general-external-editor-input',
    );
    expect(editorInputTag).toContain(
      'value="/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code --wait"',
    );

    const diffToolTag = extractTagByTestId(
      rendered.body,
      'general-external-diff-tool-input',
    );
    expect(diffToolTag).toContain(
      'value="C:\\Program Files\\Beyond Compare 4\\BComp.exe"',
    );

    // 测试表单重置默认仅恢复常规设置，不影响已保存的 AI 设置
    store2.saveAi({
      baseUrl: 'https://openrouter.ai/api/v1',
      model: 'claude-3-5-sonnet',
      systemPrompt: 'Custom prompt',
      charBudget: 32_000,
      includeRecentTitles: true,
      recentTitleLimit: 10,
    });
    const form2 = createGeneralSettingsFormController(() => store2);
    const resetRes = form2.resetToDefaults();
    expect(resetRes.ok).toBe(true);
    expect(store2.general).toEqual(DEFAULT_GENERAL_SETTINGS);
    expect(store2.ai.baseUrl).toBe('https://openrouter.ai/api/v1');
    expect(store2.ai.charBudget).toBe(32_000);
  });

  it('拒绝含 NUL 或控制字符的 General 路径并在 GeneralSettings.svelte 渲染错误提示', () => {
    const storage = createMemoryStorageAdapter();
    const secrets = createAuditedSecretAdapter();
    const store = createSettingsStore({ storage, secrets: secrets.adapter });

    const invalidResult = validateGeneralSettings({
      gitPath: '/usr/bin/git\0--evil',
      externalEditor: 'code\n--wait',
      externalDiffTool: 'opendiff\r',
    });
    expect(invalidResult.valid).toBe(false);
    expect(invalidResult.errors.gitPath).toBeTruthy();
    expect(invalidResult.errors.externalEditor).toBeTruthy();
    expect(invalidResult.errors.externalDiffTool).toBeTruthy();

    const saveRes = store.saveGeneral({
      gitPath: '/usr/bin/git\0bad',
      externalEditor: 'code\n--wait',
      externalDiffTool: 'opendiff\x1b',
    });
    expect(saveRes.ok).toBe(false);
    expect(storage.getItem(DEFAULT_SETTINGS_STORAGE_KEY)).toBeNull();
    expect(store.general).toEqual(DEFAULT_GENERAL_SETTINGS);

    const errorRender = render(GeneralSettings, {
      props: { store },
    });
    expect(errorRender.body).toContain('data-testid="general-git-path-error"');
    expect(errorRender.body).toContain('data-testid="general-external-editor-error"');
    expect(errorRender.body).toContain('data-testid="general-external-diff-tool-error"');
    expect(errorRender.body).toContain('aria-invalid="true"');
  });
});

describe('10D.4 AI 设置：持久化往返、API Key 生命周期与零明文回显红线（a10 & Q10）', () => {
  it('AI 全部非敏感配置（Base URL、Model、多行 Prompt、预算与近期标题）跨新 Store 实例精确往返', async () => {
    const storage = createMemoryStorageAdapter();
    const secrets = createAuditedSecretAdapter();
    const store1 = createSettingsStore({ storage, secrets: secrets.adapter });

    const customAi: PersistedAiSettings = {
      baseUrl: 'https://api.example.com/openai/v1',
      model: 'gpt-4.1-mini',
      systemPrompt: 'Line 1: Summarize intent clearly.\nLine 2: Keep subject <= 50 chars.',
      charBudget: 48_000,
      includeRecentTitles: true,
      recentTitleLimit: 12,
    };

    const form1 = createAiSettingsFormController(() => store1);
    form1.setBaseUrl(customAi.baseUrl);
    form1.setModel(customAi.model);
    form1.setSystemPrompt(customAi.systemPrompt);
    form1.setCharBudgetText(String(customAi.charBudget));
    form1.setIncludeRecentTitles(customAi.includeRecentTitles);
    form1.setRecentTitleLimitText(String(customAi.recentTitleLimit));
    expect(form1.isDirty).toBe(true);

    const saveRes = form1.submitConfig();
    expect(saveRes.ok).toBe(true);
    expect(form1.isDirty).toBe(false);
    expect(form1.feedback?.kind).toBe('success');

    // 新建 Store 实例并加载，验证非敏感配置精确往返，且 apiKeyConfigured 来自 hasApiKey()
    const store2 = createSettingsStore({ storage, secrets: secrets.adapter });
    await store2.load();
    expect(store2.ai).toEqual({
      ...customAi,
      apiKeyConfigured: false,
    });

    const rendered = render(AiSettings, {
      props: { store: store2 },
    });
    expect(extractTagByTestId(rendered.body, 'ai-base-url-input')).toContain(
      `value="${customAi.baseUrl}"`,
    );
    expect(extractTagByTestId(rendered.body, 'ai-model-input')).toContain(
      `value="${customAi.model}"`,
    );
    expect(rendered.body).toContain('Line 1: Summarize intent clearly.');
    expect(rendered.body).toContain('Line 2: Keep subject &lt;= 50 chars.');
    expect(extractTagByTestId(rendered.body, 'ai-char-budget-input')).toContain(
      'value="48000"',
    );
    expect(
      extractTagByTestId(rendered.body, 'ai-include-recent-titles-toggle'),
    ).toContain('checked=""');
    expect(extractTagByTestId(rendered.body, 'ai-recent-title-limit-input')).toContain(
      'value="12"',
    );
  });

  it('a10 & Q10 核心红线：写入 sk-live-super-secret-9999 后立即清空输入框、零落盘、重新挂载与重建 Store 零明文回显，清除后切回未配置', async () => {
    const SECRET_KEY = 'sk-live-super-secret-9999';
    const storage = createMemoryStorageAdapter();
    const secrets = createAuditedSecretAdapter();

    const store1 = createSettingsStore({ storage, secrets: secrets.adapter });
    const form1 = createAiSettingsFormController(() => store1);

    // 初始状态：未配置，清除按钮禁用，密码框为空
    const initialRender = render(AiSettings, {
      props: { store: store1 },
    });
    expect(extractTagByTestId(initialRender.body, 'ai-api-key-status')).toContain(
      'data-configured="false"',
    );
    expect(initialRender.body).toContain('未配置');
    expect(extractTagByTestId(initialRender.body, 'ai-api-key-clear-button')).toContain(
      'disabled=""',
    );
    const initialKeyInput = extractTagByTestId(initialRender.body, 'ai-api-key-input');
    expect(initialKeyInput).toContain('type="password"');
    expect(initialKeyInput).toContain('autocomplete="off"');
    expect(initialKeyInput).toContain('value=""');

    // 先保存一份常规 AI 配置，再写入明文密钥
    store1.saveAi({
      baseUrl: 'https://api.openai.com/v1',
      model: 'gpt-4o',
      systemPrompt: 'Write concise commit messages.',
      charBudget: 24_000,
      includeRecentTitles: true,
      recentTitleLimit: 5,
    });

    form1.setApiKeyDraft(SECRET_KEY);
    expect(form1.apiKeyDraft).toBe(SECRET_KEY);

    const saveKeyRes = await form1.submitApiKey();
    expect(saveKeyRes).toEqual({
      ok: true,
      configured: true,
      error: null,
    });

    // 保存成功后：状态切换为已配置，输入框草稿立即清空
    expect(store1.ai.apiKeyConfigured).toBe(true);
    expect(form1.apiKeyDraft).toBe('');
    expect(form1.apiKeyFeedback?.kind).toBe('success');
    expect(form1.apiKeyFeedback?.message).not.toContain(SECRET_KEY);
    expect(secrets.isConfigured('default')).toBe(true);

    // 关键安全断言 1：持久化 Storage 中绝不含任何明文密钥或敏感键名
    const rawStored = storage.getItem(DEFAULT_SETTINGS_STORAGE_KEY);
    expect(rawStored).not.toBeNull();
    expect(rawStored).not.toContain(SECRET_KEY);
    expect(rawStored).not.toContain('apiKey');
    expect(rawStored).not.toContain('apiKeyConfigured');
    expect(JSON.stringify(storage.snapshot())).not.toContain(SECRET_KEY);

    // 关键安全断言 2：销毁旧表单会话、重建全新 Store 并重新挂载 AiSettings.svelte
    form1.clearAllDrafts();
    const freshStore = createSettingsStore({ storage, secrets: secrets.adapter });
    const loadRes = await freshStore.load();
    expect(loadRes.ok).toBe(true);
    expect(freshStore.ai.apiKeyConfigured).toBe(true);

    // 确认全程从未尝试访问或调用任何 getApiKey 方法（仅调用 setApiKey / hasApiKey）
    expect(secrets.accessedProperties).not.toContain('getApiKey');
    expect(secrets.calls.some((c) => c.method === 'hasApiKey')).toBe(true);

    const freshForm = createAiSettingsFormController(() => freshStore);
    expect(freshForm.apiKeyDraft).toBe('');

    const remountRender = render(AiSettings, {
      props: { store: freshStore },
    });
    const statusTag = extractTagByTestId(remountRender.body, 'ai-api-key-status');
    expect(statusTag).toContain('data-configured="true"');
    expect(remountRender.body).toContain('已配置');
    expect(
      extractTagByTestId(remountRender.body, 'ai-api-key-clear-button'),
    ).not.toContain('disabled=""');

    const remountKeyInput = extractTagByTestId(remountRender.body, 'ai-api-key-input');
    expect(remountKeyInput).toContain('type="password"');
    expect(remountKeyInput).toContain('autocomplete="off"');
    expect(remountKeyInput).toContain('value=""');

    // 整个 DOM HTML、导出快照、Store 状态与持久化 JSON 中零明文密钥出现
    expect(remountRender.body).not.toContain(SECRET_KEY);
    expect(remountRender.head).not.toContain(SECRET_KEY);
    expect(JSON.stringify(freshStore.ai)).not.toContain(SECRET_KEY);
    expect(JSON.stringify(freshStore.getPersistedSnapshot())).not.toContain(SECRET_KEY);
    expect(JSON.stringify(freshStore.getPersistedSnapshot())).not.toContain('apiKey');
    expect(JSON.stringify(storage.snapshot())).not.toContain(SECRET_KEY);

    // 清除密钥 -> 状态切换为未配置，UI 徽标与按钮同步更新
    const clearRes = await freshForm.clearApiKey();
    expect(clearRes).toEqual({
      ok: true,
      configured: false,
      error: null,
    });
    expect(freshStore.ai.apiKeyConfigured).toBe(false);
    expect(freshForm.apiKeyDraft).toBe('');
    expect(secrets.isConfigured('default')).toBe(false);

    const clearedRender = render(AiSettings, {
      props: { store: freshStore },
    });
    expect(extractTagByTestId(clearedRender.body, 'ai-api-key-status')).toContain(
      'data-configured="false"',
    );
    expect(clearedRender.body).toContain('未配置');
    expect(extractTagByTestId(clearedRender.body, 'ai-api-key-clear-button')).toContain(
      'disabled=""',
    );
    expect(clearedRender.body).not.toContain(SECRET_KEY);
  });

  it('防御脏数据与异常路径：剥离注入的未知密钥字段、净化历史脏 URL、脱敏全部凭据异常并拦截正/反向竞态', async () => {
    const SECRET_KEY = 'sk-live-super-secret-9999';

    // 1. 白名单序列化彻底剥离对象中混入的未知敏感键
    const pollutedAi = {
      ...DEFAULT_AI_SETTINGS,
      apiKey: SECRET_KEY,
      secretToken: 'tok-leak',
    };
    const safePayload = toPersistedSettingsPayload(DEFAULT_GENERAL_SETTINGS, pollutedAi);
    const serialized = serializePersistedSettings(safePayload);
    expect(serialized).not.toContain(SECRET_KEY);
    expect(serialized).not.toContain('tok-leak');
    expect(serialized).not.toContain('apiKey');
    expect(serialized).not.toContain('apiKeyConfigured');

    // 2. 存储中即便被外部篡改写入非法字段或明文密钥，解析时也自动丢弃并回退安全默认值
    const corruptedRaw = JSON.stringify({
      version: 1,
      general: {
        gitPath: '/usr/bin/git\0bad',
        externalEditor: 'code --wait',
        externalDiffTool: '',
      },
      ai: {
        baseUrl: 'ftp://evil.example.com',
        model: '   ',
        systemPrompt: 'ok',
        charBudget: -50,
        includeRecentTitles: true,
        recentTitleLimit: 999,
        apiKey: SECRET_KEY,
        apiKeyConfigured: true,
      },
    });
    const parsed = parsePersistedSettingsPayload(corruptedRaw);
    expect(parsed.general.gitPath).toBe(DEFAULT_GENERAL_SETTINGS.gitPath);
    expect(parsed.general.externalEditor).toBe('code --wait');
    expect(parsed.ai.baseUrl).toBe(DEFAULT_AI_SETTINGS.baseUrl);
    expect(parsed.ai.model).toBe(DEFAULT_AI_SETTINGS.model);
    expect(parsed.ai.charBudget).toBe(DEFAULT_AI_CHAR_BUDGET);
    expect(parsed.ai.recentTitleLimit).toBe(DEFAULT_RECENT_TITLE_LIMIT);
    expect(JSON.stringify(parsed)).not.toContain(SECRET_KEY);
    expect('apiKey' in parsed.ai).toBe(false);
    expect('apiKeyConfigured' in parsed.ai).toBe(false);

    // 3. P0-01 历史脏数据恢复净化：带 query/大小写变体/编码参数/fragment/凭据/非回环 http 的历史 baseUrl 立即净化回退并回写存储，绝不在 UI 回显
    const dirtyBaseUrls = [
      'https://gateway.invalid/v1?api_key=FAKE_TEST_MARKER',
      'https://gateway.invalid/v1?API_KEY=FAKE_TEST_MARKER',
      'https://gateway.invalid/v1?%61%70%69%5f%6b%65%79=FAKE_TEST_MARKER',
      'https://gateway.invalid/v1#api_key=FAKE_TEST_MARKER',
      'https://user:FAKE_TEST_MARKER@gateway.invalid/v1',
      'http://remote.gateway.invalid/v1',
    ];
    for (const dirtyUrl of dirtyBaseUrls) {
      const dirtyStorage = createMemoryStorageAdapter({
        [DEFAULT_SETTINGS_STORAGE_KEY]: JSON.stringify({
          version: 1,
          general: {
            gitPath: '/usr/bin/git',
            externalEditor: '',
            externalDiffTool: '',
          },
          ai: {
            baseUrl: dirtyUrl,
            model: 'gpt-4o-mini',
            systemPrompt: 'Keep concise',
            charBudget: 24_000,
            includeRecentTitles: false,
            recentTitleLimit: 5,
            apiKey: SECRET_KEY,
          },
        }),
      });
      const dirtySecrets = createAuditedSecretAdapter();
      const dirtyStore = createSettingsStore({
        storage: dirtyStorage,
        secrets: dirtySecrets.adapter,
      });
      const dirtyLoad = await dirtyStore.load();
      expect(dirtyLoad.ok).toBe(true);
      expect(dirtyStore.ai.baseUrl).toBe(DEFAULT_AI_SETTINGS.baseUrl);
      expect(dirtyStore.ai.systemPrompt).toBe('Keep concise');
      expect(dirtyStore.general.gitPath).toBe('/usr/bin/git');

      // 持久化存储已被净化回写，不含历史脏 URL 或密钥标记
      const cleanedStored = dirtyStorage.getItem(DEFAULT_SETTINGS_STORAGE_KEY);
      expect(cleanedStored).not.toBeNull();
      expect(cleanedStored).not.toContain('FAKE_TEST_MARKER');
      expect(cleanedStored).not.toContain(SECRET_KEY);
      expect(cleanedStored).not.toContain(dirtyUrl);

      // UI 文本框绝不回显脏 URL
      const dirtyRender = render(AiSettings, { props: { store: dirtyStore } });
      expect(extractTagByTestId(dirtyRender.body, 'ai-base-url-input')).toContain(
        `value="${DEFAULT_AI_SETTINGS.baseUrl}"`,
      );
      expect(dirtyRender.body).not.toContain('FAKE_TEST_MARKER');
      expect(dirtyRender.body).not.toContain(dirtyUrl);
      expect(dirtyRender.body).not.toContain(SECRET_KEY);
    }

    // 3b. 只读存储写回净化失败时，内存中仍回退安全默认值且 UI 绝不回显脏 URL
    const readOnlyDirtyStorage: StorageAdapter = {
      getItem: () =>
        JSON.stringify({
          version: 1,
          general: { gitPath: '', externalEditor: '', externalDiffTool: '' },
          ai: {
            baseUrl: 'https://gateway.invalid/v1?Api_Key=READONLY_DIRTY_MARKER',
            model: '',
            systemPrompt: 'ok',
            charBudget: 24_000,
            includeRecentTitles: false,
            recentTitleLimit: 5,
          },
        }),
      setItem: () => {
        throw new Error('ReadOnlyStorage');
      },
    };
    const readOnlyStore = createSettingsStore({
      storage: readOnlyDirtyStorage,
      secrets: createAuditedSecretAdapter().adapter,
    });
    const readOnlyLoad = await readOnlyStore.load();
    expect(readOnlyLoad.ok).toBe(true);
    expect(readOnlyStore.ai.baseUrl).toBe(DEFAULT_AI_SETTINGS.baseUrl);
    expect(readOnlyStore.ai.model).toBe(DEFAULT_AI_SETTINGS.model);
    const readOnlyRender = render(AiSettings, { props: { store: readOnlyStore } });
    expect(readOnlyRender.body).not.toContain('READONLY_DIRTY_MARKER');

    // 4. P2-07 凭据适配器异常脱敏：setApiKey / hasApiKey / clearApiKey 抛出的敏感模式及任意不透明凭据标记均绝不回显到 Store 或 UI
    const LEAK_PAYLOAD =
      'Keychain denied: sk-live-super-secret-9999 Bearer my-bearer-secret-888 password=SuperPass123 token=tok_secret_777 key=kv_secret_666 OPAQUE_FAKE_CREDENTIAL_MARKER_555';
    const leakedTokens = [
      'sk-live-super-secret-9999',
      'my-bearer-secret-888',
      'SuperPass123',
      'tok_secret_777',
      'kv_secret_666',
      'OPAQUE_FAKE_CREDENTIAL_MARKER_555',
    ];

    // 4a. setApiKey 异常脱敏
    const failingSetSecrets = createAuditedSecretAdapter({
      onSetApiKey: (_account, key) => {
        throw new Error(`${LEAK_PAYLOAD} extra=${key}`);
      },
    });
    const failSetStore = createSettingsStore({
      storage: createMemoryStorageAdapter(),
      secrets: failingSetSecrets.adapter,
    });
    const failSetRes = await failSetStore.saveApiKey(SECRET_KEY);
    expect(failSetRes.ok).toBe(false);
    expect(failSetRes.configured).toBe(false);
    expect(failSetRes.code).toBe('AuthFailed');
    expect(failSetStore.ai.apiKeyConfigured).toBe(false);
    const failSetRender = render(AiSettings, { props: { store: failSetStore } });
    for (const token of leakedTokens) {
      expect(failSetRes.error).not.toContain(token);
      expect(failSetStore.apiKeyError).not.toContain(token);
      expect(failSetRender.body).not.toContain(token);
    }

    // 4b. hasApiKey 异常脱敏
    const failingHasSecrets = createAuditedSecretAdapter({
      onHasApiKey: () => {
        throw new Error(LEAK_PAYLOAD);
      },
    });
    const failHasStore = createSettingsStore({
      storage: createMemoryStorageAdapter(),
      secrets: failingHasSecrets.adapter,
    });
    const failLoadRes = await failHasStore.load();
    expect(failLoadRes.ok).toBe(false);
    expect(failHasStore.apiKeyError).toBeTruthy();
    const failHasRender = render(AiSettings, { props: { store: failHasStore } });
    for (const token of leakedTokens) {
      expect(failLoadRes.error).not.toContain(token);
      expect(failHasStore.apiKeyError).not.toContain(token);
      expect(failHasRender.body).not.toContain(token);
    }

    // 4c. clearApiKey 异常脱敏
    const failingClearSecrets = createAuditedSecretAdapter({
      initialConfigured: ['default'],
      onClearApiKey: () => {
        throw new Error(LEAK_PAYLOAD);
      },
    });
    const failClearStore = createSettingsStore({
      storage: createMemoryStorageAdapter(),
      secrets: failingClearSecrets.adapter,
    });
    await failClearStore.load();
    const failClearRes = await failClearStore.clearApiKey();
    expect(failClearRes.ok).toBe(false);
    expect(failClearRes.code).toBe('AuthFailed');
    const failClearRender = render(AiSettings, { props: { store: failClearStore } });
    for (const token of leakedTokens) {
      expect(failClearRes.error).not.toContain(token);
      expect(failClearStore.apiKeyError).not.toContain(token);
      expect(failClearRender.body).not.toContain(token);
    }

    // 4d. 纯函数脱敏覆盖显式密钥与 sk- / Bearer / Basic / password / token / key= / URL 凭据
    expect(
      redactSecretFromMessage(`err: ${SECRET_KEY} / ${SECRET_KEY}`, [SECRET_KEY]),
    ).toBe('err: [REDACTED] / [REDACTED]');
    const scrubbedPattern = redactSecretFromMessage(
      'https://alice:pwd123@host/v1 Bearer bear-tok-999 Basic YWRtaW46c2Vj password=p1 token=t2 key=k3 api_key="k4" sk-proj-abcd1234',
    );
    expect(scrubbedPattern).not.toContain('pwd123');
    expect(scrubbedPattern).not.toContain('bear-tok-999');
    expect(scrubbedPattern).not.toContain('YWRtaW46c2Vj');
    expect(scrubbedPattern).not.toContain('p1');
    expect(scrubbedPattern).not.toContain('t2');
    expect(scrubbedPattern).not.toContain('k3');
    expect(scrubbedPattern).not.toContain('k4');
    expect(scrubbedPattern).not.toContain('sk-proj-abcd1234');
    expect(classifySecretAdapterError(new Error(LEAK_PAYLOAD), 'check').message).not.toContain(
      'OPAQUE_FAKE_CREDENTIAL_MARKER_555',
    );

    // 5. P2-06 正向异步竞态防护：早发起的慢 hasApiKey(false) 晚于 saveApiKey 到达，绝不得覆盖已配置状态
    let resolveSlowHasKey!: (value: boolean) => void;
    const forwardRaceSecrets = createAuditedSecretAdapter({
      onHasApiKey: () =>
        new Promise<boolean>((resolve) => {
          resolveSlowHasKey = resolve;
        }),
    });
    const forwardRaceStore = createSettingsStore({
      storage: createMemoryStorageAdapter(),
      secrets: forwardRaceSecrets.adapter,
    });
    const slowRefresh = forwardRaceStore.refreshApiKeyStatus();
    const fastSave = await forwardRaceStore.saveApiKey(SECRET_KEY);
    expect(fastSave.ok).toBe(true);
    expect(forwardRaceStore.ai.apiKeyConfigured).toBe(true);

    resolveSlowHasKey(false);
    await slowRefresh;
    expect(forwardRaceStore.ai.apiKeyConfigured).toBe(true);

    // 6. P2-06 反向异步竞态防护（save 场景）：saveApiKey 启动后、完成前发起的 hasApiKey(false) 迟到返回，绝不得将已保存状态改回 false
    let resolveInFlightSave!: () => void;
    let resolveReverseHasKey!: (value: boolean) => void;
    const reverseSaveSecrets = createAuditedSecretAdapter({
      onSetApiKey: () =>
        new Promise<void>((resolve) => {
          resolveInFlightSave = resolve;
        }),
      onHasApiKey: () =>
        new Promise<boolean>((resolve) => {
          resolveReverseHasKey = resolve;
        }),
    });
    const reverseSaveStore = createSettingsStore({
      storage: createMemoryStorageAdapter(),
      secrets: reverseSaveSecrets.adapter,
    });
    const pendingSave = reverseSaveStore.saveApiKey(SECRET_KEY);
    const midFlightRefresh = reverseSaveStore.refreshApiKeyStatus();
    resolveInFlightSave();
    const reverseSaveRes = await pendingSave;
    expect(reverseSaveRes.ok).toBe(true);
    expect(reverseSaveStore.ai.apiKeyConfigured).toBe(true);

    resolveReverseHasKey(false);
    await midFlightRefresh;
    expect(reverseSaveStore.ai.apiKeyConfigured).toBe(true);

    // 7. P2-06 反向异步竞态防护（clear 场景）：clearApiKey 启动后、完成前发起的 hasApiKey(true) 迟到返回，绝不得将已清除状态改回 true
    let resolveInFlightClear!: () => void;
    let resolveReverseClearHasKey!: (value: boolean) => void;
    let initialClearLoadDone = false;
    const reverseClearSecrets = createAuditedSecretAdapter({
      initialConfigured: ['default'],
      onClearApiKey: () =>
        new Promise<void>((resolve) => {
          resolveInFlightClear = resolve;
        }),
      onHasApiKey: (_account, configured) => {
        if (!initialClearLoadDone) {
          initialClearLoadDone = true;
          return configured;
        }
        return new Promise<boolean>((resolve) => {
          resolveReverseClearHasKey = resolve;
        });
      },
    });
    const reverseClearStore = createSettingsStore({
      storage: createMemoryStorageAdapter(),
      secrets: reverseClearSecrets.adapter,
    });
    await reverseClearStore.load();
    expect(reverseClearStore.ai.apiKeyConfigured).toBe(true);

    const pendingClear = reverseClearStore.clearApiKey();
    const midFlightClearRefresh = reverseClearStore.refreshApiKeyStatus();
    resolveInFlightClear();
    const reverseClearRes = await pendingClear;
    expect(reverseClearRes.ok).toBe(true);
    expect(reverseClearStore.ai.apiKeyConfigured).toBe(false);

    resolveReverseClearHasKey(true);
    await midFlightClearRefresh;
    expect(reverseClearStore.ai.apiKeyConfigured).toBe(false);
  });
});

describe('10D.4 参数校验边界：非法 baseUrl / model / charBudget / recentTitleLimit / apiKey 拒绝与错误提示', () => {
  it('严格校验 baseUrl（与后端 client.rs 对齐）、model、charBudget、recentTitleLimit 与 apiKey 边界值', () => {
    // baseUrl 合法值：https:// 与回环 http://（localhost / 127.0.0.0/8 / [::1]）
    expect(validateBaseUrl('https://api.openai.com/v1')).toBeNull();
    expect(validateBaseUrl('  https://api.openai.com/v1  ')).toBeNull();
    expect(validateBaseUrl('HTTPS://API.OPENAI.COM/v1')).toBeNull();
    expect(validateBaseUrl('https://[2001:db8::1]:8443/v1')).toBeNull();
    expect(validateBaseUrl('http://localhost:11434/v1')).toBeNull();
    expect(validateBaseUrl('http://LOCALHOST/v1')).toBeNull();
    expect(validateBaseUrl('http://127.0.0.1:8080/v1/')).toBeNull();
    expect(validateBaseUrl('http://127.23.45.67:11434/v1')).toBeNull();
    expect(validateBaseUrl('http://[::1]:11434/v1')).toBeNull();
    expect(validateBaseUrl('http://[0:0:0:0:0:0:0:1]:11434/v1')).toBeNull();
    expect(
      validateBaseUrl('http://remote.example.com/v1', {
        allowInsecureRemoteHttp: true,
      }),
    ).toBeNull();

    // baseUrl 非法值：空值、控制字符、空白、非 http(s)、内嵌凭据
    expect(validateBaseUrl('')).not.toBeNull();
    expect(validateBaseUrl('   ')).not.toBeNull();
    expect(validateBaseUrl('ftp://bad')).not.toBeNull();
    expect(validateBaseUrl('not-a-url')).not.toBeNull();
    expect(validateBaseUrl('http:localhost/v1')).not.toBeNull();
    expect(validateBaseUrl('javascript:alert(1)')).not.toBeNull();
    expect(validateBaseUrl('https://')).not.toBeNull();
    expect(validateBaseUrl('https://user:pass@api.example.com/v1')).not.toBeNull();
    expect(validateBaseUrl('https://@api.example.com/v1')).not.toBeNull();
    expect(validateBaseUrl('https://api.example.com/v1\n')).not.toBeNull();
    expect(validateBaseUrl('https://api.example.com/v1\x85')).not.toBeNull();
    expect(validateBaseUrl('https://api.example.com/v1 /extra')).not.toBeNull();

    // P0-01 + P2-08：任何 query（含大小写变体与 URL 编码）、任何 fragment、花括号、非 IPv6 方括号、端口 0 与非回环 http:// 均严格拒绝
    expect(validateBaseUrl('https://gateway.invalid/v1?api_key=FAKE')).not.toBeNull();
    expect(validateBaseUrl('https://gateway.invalid/v1?API_KEY=FAKE')).not.toBeNull();
    expect(validateBaseUrl('https://gateway.invalid/v1?Api_Key=FAKE')).not.toBeNull();
    expect(validateBaseUrl('https://gateway.invalid/v1?key=FAKE')).not.toBeNull();
    expect(validateBaseUrl('https://gateway.invalid/v1?TOKEN=FAKE')).not.toBeNull();
    expect(
      validateBaseUrl('https://gateway.invalid/v1?%61%70%69%5f%6b%65%79=FAKE'),
    ).not.toBeNull();
    expect(validateBaseUrl('https://gateway.invalid/v1?api_key=sk%2D12345')).not.toBeNull();
    expect(validateBaseUrl('https://gateway.invalid/v1?')).not.toBeNull();
    expect(validateBaseUrl('https://gateway.invalid/v1#api_key=FAKE')).not.toBeNull();
    expect(validateBaseUrl('https://gateway.invalid/v1#frag')).not.toBeNull();
    expect(validateBaseUrl('https://gateway.invalid/v1#')).not.toBeNull();
    expect(validateBaseUrl('https://{a,b}.example.com/v1')).not.toBeNull();
    expect(validateBaseUrl('https://api.example.com/{v1,v2}')).not.toBeNull();
    expect(validateBaseUrl('https://host[1-2].example.com/v1')).not.toBeNull();
    expect(validateBaseUrl('https://api.example.com/[1-3]/v1')).not.toBeNull();
    expect(validateBaseUrl('https://[not-ipv6]/v1')).not.toBeNull();
    expect(validateBaseUrl('https://api.example.com:0/v1')).not.toBeNull();
    expect(validateBaseUrl('https://api.example.com:00/v1')).not.toBeNull();
    expect(validateBaseUrl('http://[::1]:0/v1')).not.toBeNull();
    expect(validateBaseUrl('https://api.example.com:/v1')).not.toBeNull();
    expect(validateBaseUrl('https://api.example.com:65536/v1')).not.toBeNull();
    expect(validateBaseUrl('http://api.openai.com/v1')).not.toBeNull();
    expect(validateBaseUrl('http://192.168.1.10:8080/v1')).not.toBeNull();
    expect(validateBaseUrl('http://localhost.evil.com/v1')).not.toBeNull();
    expect(validateBaseUrl('http://127.0.0.1.evil.com/v1')).not.toBeNull();
    expect(validateBaseUrl('http://127.1/v1')).not.toBeNull();
    expect(validateBaseUrl('http://2130706433/v1')).not.toBeNull();
    expect(validateBaseUrl('http://[2001:db8::1]/v1')).not.toBeNull();

    // model 校验：拒绝空值、纯空白与控制字符
    expect(validateModel('gpt-4o-mini')).toBeNull();
    expect(validateModel('')).not.toBeNull();
    expect(validateModel('   ')).not.toBeNull();
    expect(validateModel('gpt-4o\n')).not.toBeNull();
    expect(validateModel('gpt-4o\0')).not.toBeNull();

    // charBudget：正整数范围 1000..=200000，默认 24000
    expect(DEFAULT_AI_CHAR_BUDGET).toBe(24_000);
    expect(validateCharBudget(MIN_AI_CHAR_BUDGET)).toBeNull();
    expect(validateCharBudget(DEFAULT_AI_CHAR_BUDGET)).toBeNull();
    expect(validateCharBudget(MAX_AI_CHAR_BUDGET)).toBeNull();

    expect(validateCharBudget(0)).not.toBeNull();
    expect(validateCharBudget(-1)).not.toBeNull();
    expect(validateCharBudget(MIN_AI_CHAR_BUDGET - 1)).not.toBeNull();
    expect(validateCharBudget(MAX_AI_CHAR_BUDGET + 1)).not.toBeNull();
    expect(validateCharBudget(9_999_999)).not.toBeNull();
    expect(validateCharBudget(12_000.5)).not.toBeNull();
    expect(validateCharBudget(Number.NaN)).not.toBeNull();
    expect(validateCharBudget(Number.POSITIVE_INFINITY)).not.toBeNull();

    // recentTitleLimit：整数范围 0..=50，默认 5
    expect(DEFAULT_RECENT_TITLE_LIMIT).toBe(5);
    expect(validateRecentTitleLimit(MIN_RECENT_TITLE_LIMIT)).toBeNull();
    expect(validateRecentTitleLimit(DEFAULT_RECENT_TITLE_LIMIT)).toBeNull();
    expect(validateRecentTitleLimit(MAX_RECENT_TITLE_LIMIT)).toBeNull();

    expect(validateRecentTitleLimit(-1)).not.toBeNull();
    expect(validateRecentTitleLimit(MAX_RECENT_TITLE_LIMIT + 1)).not.toBeNull();
    expect(validateRecentTitleLimit(3.5)).not.toBeNull();
    expect(validateRecentTitleLimit(Number.NaN)).not.toBeNull();

    // 严格整数解析：拒绝空串（避免 Number('') === 0 绕过）与小数
    expect(Number.isNaN(parseStrictIntegerInput(''))).toBe(true);
    expect(Number.isNaN(parseStrictIntegerInput('   '))).toBe(true);
    expect(Number.isNaN(parseStrictIntegerInput('12.5'))).toBe(true);
    expect(Number.isNaN(parseStrictIntegerInput('abc'))).toBe(true);
    expect(parseStrictIntegerInput('0')).toBe(0);
    expect(parseStrictIntegerInput('24000')).toBe(24_000);

    // apiKey 校验：拒绝空白与控制字符
    expect(validateApiKeyInput('')).not.toBeNull();
    expect(validateApiKeyInput('   ')).not.toBeNull();
    expect(validateApiKeyInput('sk-bad\nkey')).not.toBeNull();
    expect(validateApiKeyInput('sk-valid-key-123')).toBeNull();

    // 综合校验对象
    const badAi = validateAiSettings({
      baseUrl: 'ftp://bad',
      model: 'gpt-4o\n',
      systemPrompt: 'bad\0prompt',
      charBudget: 0,
      includeRecentTitles: true,
      recentTitleLimit: 51,
    });
    expect(badAi.valid).toBe(false);
    expect(badAi.errors.baseUrl).toBeTruthy();
    expect(badAi.errors.model).toBeTruthy();
    expect(badAi.errors.systemPrompt).toBeTruthy();
    expect(badAi.errors.charBudget).toBeTruthy();
    expect(badAi.errors.recentTitleLimit).toBeTruthy();
  });

  it('非法 AI 配置拒绝保存、保留旧值并在 AiSettings.svelte 展示字段级错误提示', async () => {
    const storage = createMemoryStorageAdapter();
    const secrets = createAuditedSecretAdapter();
    const store = createSettingsStore({ storage, secrets: secrets.adapter });

    const invalidSave = store.saveAi({
      baseUrl: 'ftp://bad',
      model: 'gpt-4o-mini',
      systemPrompt: 'Valid prompt',
      charBudget: 9_999_999,
      includeRecentTitles: true,
      recentTitleLimit: -1,
    });
    expect(invalidSave.ok).toBe(false);
    expect(invalidSave.errors.baseUrl).toBeTruthy();
    expect(invalidSave.errors.charBudget).toBeTruthy();
    expect(invalidSave.errors.recentTitleLimit).toBeTruthy();

    // 未落盘且保持默认值
    expect(storage.getItem(DEFAULT_SETTINGS_STORAGE_KEY)).toBeNull();
    expect(store.ai.baseUrl).toBe(DEFAULT_AI_SETTINGS.baseUrl);
    expect(store.ai.charBudget).toBe(DEFAULT_AI_CHAR_BUDGET);
    expect(store.ai.recentTitleLimit).toBe(DEFAULT_RECENT_TITLE_LIMIT);

    // 非法空白 API Key 被拒绝且不调用 setApiKey
    const badKeyRes = await store.saveApiKey('   ');
    expect(badKeyRes.ok).toBe(false);
    expect(badKeyRes.error).toBeTruthy();
    expect(secrets.calls.filter((c) => c.method === 'setApiKey')).toHaveLength(0);

    // 渲染 AiSettings.svelte 验证全部错误提示与 aria-invalid 标记可见
    const rendered = render(AiSettings, {
      props: { store },
    });
    expect(rendered.body).toContain('data-testid="ai-base-url-error"');
    expect(rendered.body).toContain('data-testid="ai-char-budget-error"');
    expect(rendered.body).toContain('data-testid="ai-recent-title-limit-error"');
    expect(rendered.body).toContain('data-testid="ai-api-key-error"');
    expect(extractTagByTestId(rendered.body, 'ai-base-url-input')).toContain(
      'aria-invalid="true"',
    );
    expect(extractTagByTestId(rendered.body, 'ai-char-budget-input')).toContain(
      'aria-invalid="true"',
    );
    expect(extractTagByTestId(rendered.body, 'ai-recent-title-limit-input')).toContain(
      'aria-invalid="true"',
    );
    expect(extractTagByTestId(rendered.body, 'ai-api-key-input')).toContain(
      'aria-invalid="true"',
    );

    // 表单控制器同样拦截空字符串数字输入（如将 recentTitleLimit 设为空串）
    const form = createAiSettingsFormController(() => store);
    form.setBaseUrl('not-a-url');
    form.setCharBudgetText('0');
    form.setRecentTitleLimitText('');
    const formSubmitRes = form.submitConfig();
    expect(formSubmitRes.ok).toBe(false);
    expect(form.errors.baseUrl).toBeTruthy();
    expect(form.errors.charBudget).toBeTruthy();
    expect(form.errors.recentTitleLimit).toBeTruthy();
    expect(form.feedback?.kind).toBe('error');
  });

  it('P1-01 & P2-05：默认凭据适配器绝不伪造保存成功，默认存储适配器 QuotaExceededError 写入失败如实报错并保留草稿', async () => {
    // 1. P1-01：默认 SecretAdapter 未接入真实系统凭据 IPC 时显式抛出 NotImplemented，绝不伪造成功或 configured=true
    const unavailableAdapter = createUnavailableSecretAdapter();
    expect('getApiKey' in unavailableAdapter).toBe(false);
    expect('getApiKey' in defaultSecretAdapter).toBe(false);

    for (const op of [
      () => unavailableAdapter.setApiKey('default', 'sk-test-default-1234'),
      () => unavailableAdapter.clearApiKey('default'),
      () => unavailableAdapter.hasApiKey('default'),
    ]) {
      let caught: unknown = null;
      try {
        await op();
      } catch (err) {
        caught = err;
      }
      expect(caught).toBeInstanceOf(SecretAdapterError);
      expect((caught as SecretAdapterError).code).toBe('NotImplemented');
    }

    const defaultSecretStore = createSettingsStore({
      storage: createMemoryStorageAdapter(),
    });
    const defaultLoadRes = await defaultSecretStore.load();
    expect(defaultLoadRes.ok).toBe(false);
    expect(defaultSecretStore.ai.apiKeyConfigured).toBe(false);
    expect(defaultSecretStore.apiKeyErrorCode).toBe('NotImplemented');
    expect(defaultSecretStore.apiKeyUnavailable).toBe(true);

    const defaultForm = createAiSettingsFormController(() => defaultSecretStore);
    defaultForm.setApiKeyDraft('sk-never-fake-saved-9999');
    const defaultSaveKeyRes = await defaultForm.submitApiKey();
    expect(defaultSaveKeyRes.ok).toBe(false);
    expect(defaultSaveKeyRes.configured).toBe(false);
    expect(defaultSaveKeyRes.code).toBe('NotImplemented');
    expect(defaultSecretStore.ai.apiKeyConfigured).toBe(false);
    expect(defaultForm.apiKeyFeedback?.kind).toBe('error');
    expect(defaultForm.apiKeyFeedback?.message).not.toContain('已安全保存至系统凭据库');

    const defaultClearKeyRes = await defaultSecretStore.clearApiKey();
    expect(defaultClearKeyRes.ok).toBe(false);
    expect(defaultClearKeyRes.configured).toBe(false);
    expect(defaultClearKeyRes.code).toBe('NotImplemented');

    const unavailableRender = render(AiSettings, {
      props: { store: defaultSecretStore },
    });
    expect(unavailableRender.body).toContain('data-testid="ai-api-key-error"');
    const unavailableBadge = extractTagByTestId(
      unavailableRender.body,
      'ai-api-key-status',
    );
    expect(unavailableBadge).toContain('data-configured="false"');
    expect(unavailableBadge).toContain('data-unavailable="true"');
    expect(unavailableRender.body).toContain('凭据库未接入');
    expect(unavailableRender.body).not.toContain('已安全保存至系统凭据库');
    expect(unavailableRender.body).not.toContain('sk-never-fake-saved-9999');

    // 2. 无 DOM 环境下默认存储适配器可使用内存后备
    const defaultStorage = createDefaultStorageAdapter();
    defaultStorage.setItem('turret.test.fallback', 'ok-value');
    expect(defaultStorage.getItem('turret.test.fallback')).toBe('ok-value');
    defaultStorage.removeItem?.('turret.test.fallback');
    expect(defaultStorage.getItem('turret.test.fallback')).toBeNull();

    // 3. P2-05：默认 StorageAdapter 在 localStorage.setItem 抛出 QuotaExceededError 时绝不吞错，如实报错并保留表单草稿
    const existingRaw = serializePersistedSettings(
      toPersistedSettingsPayload(
        {
          gitPath: '/usr/bin/git',
          externalEditor: 'code --wait',
          externalDiffTool: '',
        },
        DEFAULT_AI_SETTINGS,
      ),
    );
    const quotaLocalStorage: Storage = {
      length: 1,
      clear: () => {},
      key: () => DEFAULT_SETTINGS_STORAGE_KEY,
      getItem: (key: string) =>
        key === DEFAULT_SETTINGS_STORAGE_KEY ? existingRaw : null,
      setItem: () => {
        throw new DOMException('The quota has been exceeded.', 'QuotaExceededError');
      },
      removeItem: () => {},
    };
    const originalLocalStorageDescriptor = Object.getOwnPropertyDescriptor(
      globalThis,
      'localStorage',
    );
    try {
      Object.defineProperty(globalThis, 'localStorage', {
        configurable: true,
        writable: true,
        value: quotaLocalStorage,
      });

      const quotaDefaultAdapter = createDefaultStorageAdapter();
      expect(() =>
        quotaDefaultAdapter.setItem(DEFAULT_SETTINGS_STORAGE_KEY, '{}'),
      ).toThrow(/QuotaExceededError/);

      const quotaStore = createSettingsStore({
        secrets: createAuditedSecretAdapter().adapter,
      });
      await quotaStore.load();
      expect(quotaStore.general.gitPath).toBe('/usr/bin/git');

      const generalForm = createGeneralSettingsFormController(() => quotaStore);
      generalForm.setField('gitPath', '/opt/new/git');
      const generalQuotaRes = generalForm.submit();
      expect(generalQuotaRes.ok).toBe(false);
      expect(generalQuotaRes.storageError).toContain('QuotaExceededError');
      expect(generalQuotaRes.storageError).toContain('无法持久化保存');
      // 保留表单草稿，且已提交 Store 值未被伪造更新
      expect(generalForm.isDirty).toBe(true);
      expect(generalForm.gitPath).toBe('/opt/new/git');
      expect(quotaStore.general.gitPath).toBe('/usr/bin/git');
      expect(quotaStore.storageError).toContain('QuotaExceededError');

      const generalErrRender = render(GeneralSettings, {
        props: { store: quotaStore },
      });
      expect(generalErrRender.body).toContain('data-testid="general-storage-error"');
      expect(generalErrRender.body).toContain('QuotaExceededError');

      const aiForm = createAiSettingsFormController(() => quotaStore);
      aiForm.setBaseUrl('https://api.example.com/v1');
      const aiQuotaRes = aiForm.submitConfig();
      expect(aiQuotaRes.ok).toBe(false);
      expect(aiQuotaRes.storageError).toContain('QuotaExceededError');
      expect(aiForm.isDirty).toBe(true);
      expect(aiForm.baseUrl).toBe('https://api.example.com/v1');
      expect(quotaStore.ai.baseUrl).toBe(DEFAULT_AI_SETTINGS.baseUrl);

      const aiErrRender = render(AiSettings, {
        props: { store: quotaStore },
      });
      expect(aiErrRender.body).toContain('data-testid="ai-storage-error"');
      expect(aiErrRender.body).toContain('QuotaExceededError');
    } finally {
      if (originalLocalStorageDescriptor !== undefined) {
        Object.defineProperty(
          globalThis,
          'localStorage',
          originalLocalStorageDescriptor,
        );
      } else {
        Reflect.deleteProperty(globalThis, 'localStorage');
      }
    }

    // 4. resetDefaults() 同时恢复 General 与 AI 默认值且不破坏已配置密钥状态
    const storage = createMemoryStorageAdapter();
    const secrets = createAuditedSecretAdapter({ initialConfigured: ['default'] });
    const store = createSettingsStore({ storage, secrets: secrets.adapter });
    await store.load();
    expect(store.ai.apiKeyConfigured).toBe(true);

    store.saveGeneral({
      gitPath: '/opt/custom/git',
      externalEditor: 'cursor --wait',
      externalDiffTool: 'opendiff',
    });
    store.saveAi({
      baseUrl: 'https://custom.llm.local/v1',
      model: 'llama-3',
      systemPrompt: 'Custom',
      charBudget: 8_000,
      includeRecentTitles: true,
      recentTitleLimit: 20,
    });

    const resetAllRes = store.resetDefaults();
    expect(resetAllRes.ok).toBe(true);
    expect(store.general).toEqual(DEFAULT_GENERAL_SETTINGS);
    expect(store.ai).toEqual({
      ...DEFAULT_AI_SETTINGS,
      apiKeyConfigured: true,
    });

    // 5. 自定义存储适配器写入异常时不伪造保存成功并记录 storageError
    const brokenStorage: StorageAdapter = {
      getItem: () => null,
      setItem: () => {
        throw new Error('QuotaExceededError: disk full');
      },
    };
    const brokenStore = createSettingsStore({
      storage: brokenStorage,
      secrets: createAuditedSecretAdapter().adapter,
    });
    const brokenSave = brokenStore.saveGeneral({
      gitPath: '/usr/local/bin/git',
      externalEditor: '',
      externalDiffTool: '',
    });
    expect(brokenSave.ok).toBe(false);
    expect(brokenSave.storageError).toContain('QuotaExceededError');
    expect(brokenStore.storageError).toContain('QuotaExceededError');
    expect(brokenStore.general).toEqual(DEFAULT_GENERAL_SETTINGS);
  });
});

describe('10D.4 静态纪律校验：Svelte 5 Runes、Design Token、lint 与零密钥回读红线', () => {
  it('Store 与两个设置面板组件严格遵守项目静态规范、Token 纪律且零明文回读/假内存凭据适配器', () => {
    const storeSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/stores/settings.svelte.ts'),
      'utf8',
    );
    expect(storeSource).not.toMatch(/\bas\s+unknown\s+as\b/);
    expect(storeSource).not.toMatch(/\bconsole\.(?:log|debug)\s*\(/);
    expect(storeSource).not.toMatch(/@ts-(?:ignore|nocheck)\b/);
    expect(storeSource).not.toContain('@tauri-apps/api');
    expect(storeSource).not.toMatch(/\bgetApiKey\s*\(/);
    expect(storeSource).not.toContain('createMemorySecretAdapter');

    const componentPaths = [
      'src/components/settings/GeneralSettings.svelte',
      'src/components/settings/AiSettings.svelte',
    ];
    for (const relPath of componentPaths) {
      const source = fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');

      expect(source).not.toMatch(/\bas\s+unknown\s+as\b/);
      expect(source).not.toMatch(/\bconsole\.(?:log|debug)\s*\(/);
      expect(source).not.toMatch(/@ts-(?:ignore|nocheck)\b/);
      expect(source).not.toContain('@tauri-apps/api');
      expect(source).not.toMatch(/\bgetApiKey\s*\(/);

      // 严格 Svelte 5 Runes，零 Svelte 4 遗留语法与已弃用 {@const}
      expect(source).toContain('<script module lang="ts">');
      expect(source).toContain('$props()');
      expect(source).not.toMatch(/\bexport\s+let\b/);
      expect(source).not.toMatch(/^\s*\$:\s+/m);
      expect(source).not.toContain('createEventDispatcher');
      expect(source).not.toContain('{@const');

      // 样式严格使用 app.css Design Tokens，零硬编码 px / em
      const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(source);
      expect(styleMatch).not.toBeNull();
      const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
      expect(styleBody).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em)\b/);
    }
  });
});
