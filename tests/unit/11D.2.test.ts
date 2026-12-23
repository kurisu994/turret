// 11D.2 单仓身份设置（RepoIdentity.svelte）客户端真实挂载单元测试（b09 / Q11）

import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import type * as SvelteStoreNamespace from 'svelte/store';
import { describe, expect, it, vi } from 'vitest';
import type { CommandError } from '$lib/ipc';
import type {
  GpgSignSetting,
  IdentityValueOrigin,
  RepoIdentityFieldWriteResult,
  RepoIdentityRequest,
  RepoIdentitySnapshot,
  RepoIdentityUpdateRequest,
  RepoIdentityUpdateResponse,
} from '$lib/ipc_m11';
import {
  REPO_ROOT,
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  mount,
  unmount,
  type TestElementNode,
} from '../ui/a-shared';

const svelteStoreClientUrl = pathToFileURL(
  fs.realpathSync(
    path.resolve(REPO_ROOT, 'node_modules/svelte/src/store/index-client.js'),
  ),
).href;
const { fromStore, writable }: typeof SvelteStoreNamespace = await import(
  svelteStoreClientUrl
);

interface RepoIdentityMountProps extends Record<string, unknown> {
  repoId: string | null;
  repoLabel?: string | null;
  onClose?: () => void;
  onSaved?: (response: RepoIdentityUpdateResponse) => void;
  onSavingChange?: (saving: boolean) => void;
  getIdentity?: (request: RepoIdentityRequest) => Promise<RepoIdentitySnapshot>;
  setIdentity?: (
    request: RepoIdentityUpdateRequest,
  ) => Promise<RepoIdentityUpdateResponse>;
  generateOperationId?: () => string;
}

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason?: unknown) => void;
}

/** 创建可手工精确控序的 Deferred 句柄，用于确定性复现异步竞态 */
function createDeferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** 构造单仓身份快照夹具 */
function makeIdentitySnapshot(
  overrides: Partial<RepoIdentitySnapshot> = {},
): RepoIdentitySnapshot {
  return {
    repoId: 'repo-alpha',
    gitDirPath: '/tmp/turret-isolated/alpha/.git',
    commonGitDirPath: '/tmp/turret-isolated/alpha/.git',
    sharesGitDir: false,
    configVersion: 'cfg-v1',
    userName: {
      localValue: 'Alice Local',
      effectiveValue: 'Alice Local',
      origin: 'Local',
    },
    userEmail: {
      localValue: null,
      effectiveValue: 'alice@global.example.com',
      origin: 'Global',
    },
    gpgSign: {
      localSetting: 'Inherit',
      effectiveEnabled: true,
      origin: 'System',
    },
    ...overrides,
  };
}

/** 刷新多轮微任务并同步提交 Svelte 5 客户端视图更新 */
async function flushAsync(rounds = 10): Promise<void> {
  await flushMicrotasks(rounds);
  flushSync();
}

/** 模拟用户在文本输入框中输入文本 */
function typeIntoInput(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  el: TestElementNode,
  value: string,
): void {
  el.value = value;
  host.dispatchEvent(el, 'input');
}

/** 模拟用户修改下拉选择框的值 */
function selectOption(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  el: TestElementNode,
  value: string,
): void {
  el.value = value;
  host.dispatchEvent(el, 'change');
}

/** 挂载真实编译后的 RepoIdentity.svelte 客户端组件 */
async function mountRepoIdentity(
  props: RepoIdentityMountProps,
): Promise<{
  host: ReturnType<typeof createInMemorySvelteRenderer>;
  root: TestElementNode;
  cleanup: () => Promise<void>;
}> {
  const host = createInMemorySvelteRenderer();
  const restoreGlobals = host.installDomGlobals();
  const root = host.createHostRoot();
  let mounted: Record<string, unknown> | null = null;

  try {
    const ClientRepoIdentity =
      await compileClientSvelteComponent<RepoIdentityMountProps>(
        'src/components/settings/RepoIdentity.svelte',
        host.renderer,
      );
    mounted = mount(ClientRepoIdentity, {
      target: root,
      renderer: host.renderer,
      props,
    });
    flushSync();
  } catch (err) {
    restoreGlobals();
    throw err;
  }

  return {
    host,
    root,
    async cleanup(): Promise<void> {
      if (mounted !== null) {
        await unmount(mounted);
        flushSync();
        mounted = null;
      }
      restoreGlobals();
    },
  };
}

describe('11D.2 RepoIdentity：空仓态、继承来源全枚举与 linked worktree 共享提示（b09）', () => {
  it('repoId 为 null 时显示空仓中文提示且不发起读取请求', async () => {
    const getIdentitySpy = vi.fn(async (req: RepoIdentityRequest) =>
      makeIdentitySnapshot({ repoId: req.repoId }),
    );
    const { host, root, cleanup } = await mountRepoIdentity({
      repoId: null,
      getIdentity: getIdentitySpy,
    });

    try {
      await flushAsync();
      expect(getIdentitySpy).not.toHaveBeenCalled();
      expect(host.findByTestId(root, 'repo-identity-panel')).not.toBeNull();
      const emptyBanner = host.findByTestId(root, 'repo-identity-empty');
      expect(emptyBanner).not.toBeNull();
      expect(host.getTextContent(emptyBanner!)).toContain('当前未打开仓库');
      expect(host.findByTestId(root, 'repo-identity-save-btn')).toBeNull();
      expect(host.findByTestId(root, 'repo-identity-shared-notice')).toBeNull();
    } finally {
      await cleanup();
    }
  });

  it('准确映射五种 IdentityValueOrigin（Local / Global / System / Inherited / Unset）与生效值，并展示 linked worktree 共享提示', async () => {
    const repoIdSignal = fromStore(writable<string | null>('repo-worktree-1'));
    const snapshotsByRepo: Record<string, RepoIdentitySnapshot> = {
      'repo-worktree-1': makeIdentitySnapshot({
        repoId: 'repo-worktree-1',
        gitDirPath: '/tmp/turret-isolated/main/.git/worktrees/wt-1',
        commonGitDirPath: '/tmp/turret-isolated/main/.git',
        sharesGitDir: true,
        configVersion: 'cfg-wt-1',
        userName: {
          localValue: 'Worktree Alice',
          effectiveValue: 'Worktree Alice',
          origin: 'Local',
        },
        userEmail: {
          localValue: null,
          effectiveValue: 'alice@global.example.com',
          origin: 'Global',
        },
        gpgSign: {
          localSetting: 'Inherit',
          effectiveEnabled: true,
          origin: 'System',
        },
      }),
      'repo-origin-extra': makeIdentitySnapshot({
        repoId: 'repo-origin-extra',
        sharesGitDir: false,
        configVersion: 'cfg-extra-1',
        userName: {
          localValue: null,
          effectiveValue: 'Included Corp User',
          origin: 'Inherited',
        },
        userEmail: {
          localValue: null,
          effectiveValue: null,
          origin: 'Unset',
        },
        gpgSign: {
          localSetting: 'Disabled',
          effectiveEnabled: false,
          origin: 'Local',
        },
      }),
    };

    const getIdentitySpy = vi.fn(
      async (req: RepoIdentityRequest) => snapshotsByRepo[req.repoId],
    );

    const { host, root, cleanup } = await mountRepoIdentity({
      get repoId() {
        return repoIdSignal.current;
      },
      repoLabel: 'Linked Worktree 1',
      getIdentity: getIdentitySpy,
    });

    try {
      await flushAsync();
      expect(getIdentitySpy).toHaveBeenCalledWith({ repoId: 'repo-worktree-1' });

      // 1. sharesGitDir === true 必须醒目展示公共 Git 目录共享提示与截断 title
      const sharedNotice = host.findByTestId(root, 'repo-identity-shared-notice');
      expect(sharedNotice).not.toBeNull();
      expect(sharedNotice!.getAttribute('data-common-git-dir')).toBe(
        '/tmp/turret-isolated/main/.git',
      );
      const sharedText = host.getTextContent(sharedNotice!);
      expect(sharedText).toContain('linked worktree');
      expect(sharedText).toContain('/tmp/turret-isolated/main/.git');

      // 2. 验证 Local / Global / System 三种来源标签与生效值
      const userNameOrigin = host.findByTestId(root, 'repo-identity-userName-origin');
      const userEmailOrigin = host.findByTestId(root, 'repo-identity-userEmail-origin');
      const gpgSignOrigin = host.findByTestId(root, 'repo-identity-gpgSign-origin');
      expect(userNameOrigin?.getAttribute('data-origin')).toBe(
        'Local' satisfies IdentityValueOrigin,
      );
      expect(host.getTextContent(userNameOrigin!)).toContain('本地仓库覆盖');
      expect(userEmailOrigin?.getAttribute('data-origin')).toBe(
        'Global' satisfies IdentityValueOrigin,
      );
      expect(host.getTextContent(userEmailOrigin!)).toContain('继承自全局配置');
      expect(gpgSignOrigin?.getAttribute('data-origin')).toBe(
        'System' satisfies IdentityValueOrigin,
      );
      expect(host.getTextContent(gpgSignOrigin!)).toContain('继承自系统配置');

      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('Worktree Alice');
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userEmail-effective')!),
      ).toContain('alice@global.example.com');
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-gpgSign-effective')!),
      ).toContain('已启用');

      // 3. 切到第二仓库验证 Inherited / Unset 来源且 sharesGitDir === false 不展示共享提示
      repoIdSignal.current = 'repo-origin-extra';
      flushSync();
      await flushAsync();

      expect(host.findByTestId(root, 'repo-identity-shared-notice')).toBeNull();
      const extraNameOrigin = host.findByTestId(root, 'repo-identity-userName-origin');
      const extraEmailOrigin = host.findByTestId(root, 'repo-identity-userEmail-origin');
      const extraGpgOrigin = host.findByTestId(root, 'repo-identity-gpgSign-origin');
      expect(extraNameOrigin?.getAttribute('data-origin')).toBe(
        'Inherited' satisfies IdentityValueOrigin,
      );
      expect(host.getTextContent(extraNameOrigin!)).toContain('继承自外部配置');
      expect(extraEmailOrigin?.getAttribute('data-origin')).toBe(
        'Unset' satisfies IdentityValueOrigin,
      );
      expect(host.getTextContent(extraEmailOrigin!)).toContain('未设置');
      expect(extraGpgOrigin?.getAttribute('data-origin')).toBe(
        'Local' satisfies IdentityValueOrigin,
      );
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userEmail-effective')!),
      ).toContain('未设置');
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-gpgSign-effective')!),
      ).toContain('已禁用');
    } finally {
      await cleanup();
    }
  });
});

describe('11D.2 RepoIdentity：局部变更补丁、三态签名、本地校验与 Q11 严格白名单（b09 / Q11）', () => {
  it('只改一项时其余两项严格提交 { op: "keep" }，完整携带版本与公共 gitdir 校验信息，支持 clear 恢复继承与三态 gpgSign', async () => {
    let opCounter = 0;
    const submittedRequests: RepoIdentityUpdateRequest[] = [];
    const savedResponses: RepoIdentityUpdateResponse[] = [];

    const initialSnapshot = makeIdentitySnapshot({
      repoId: 'repo-patch-only',
      commonGitDirPath: '/tmp/turret-isolated/patch-only/.git',
      configVersion: 'cfg-patch-v1',
      userName: {
        localValue: 'Old Local Name',
        effectiveValue: 'Old Local Name',
        origin: 'Local',
      },
      userEmail: {
        localValue: 'old@local.example.com',
        effectiveValue: 'old@local.example.com',
        origin: 'Local',
      },
      gpgSign: {
        localSetting: 'Inherit',
        effectiveEnabled: false,
        origin: 'Global',
      },
    });

    const afterNameSnapshot = makeIdentitySnapshot({
      ...initialSnapshot,
      configVersion: 'cfg-patch-v2',
      userName: {
        localValue: 'New Work Name',
        effectiveValue: 'New Work Name',
        origin: 'Local',
      },
    });

    const afterClearAndGpgSnapshot = makeIdentitySnapshot({
      ...afterNameSnapshot,
      configVersion: 'cfg-patch-v3',
      userEmail: {
        localValue: null,
        effectiveValue: 'fallback@global.example.com',
        origin: 'Global',
      },
      gpgSign: {
        localSetting: 'Enabled',
        effectiveEnabled: true,
        origin: 'Local',
      },
    });

    const setIdentitySpy = vi.fn(
      async (req: RepoIdentityUpdateRequest): Promise<RepoIdentityUpdateResponse> => {
        submittedRequests.push(req);
        if (submittedRequests.length === 1) {
          return {
            repoId: req.repoId,
            operationId: req.operationId,
            allSucceeded: true,
            results: [
              {
                field: 'userName',
                gitConfigKey: 'user.name',
                requestedOp: 'set',
                succeeded: true,
                error: null,
              },
            ],
            snapshot: afterNameSnapshot,
          };
        }
        return {
          repoId: req.repoId,
          operationId: req.operationId,
          allSucceeded: true,
          results: [
            {
              field: 'userEmail',
              gitConfigKey: 'user.email',
              requestedOp: 'clear',
              succeeded: true,
              error: null,
            },
            {
              field: 'gpgSign',
              gitConfigKey: 'commit.gpgSign',
              requestedOp: 'set',
              succeeded: true,
              error: null,
            },
          ],
          snapshot: afterClearAndGpgSnapshot,
        };
      },
    );

    const { host, root, cleanup } = await mountRepoIdentity({
      repoId: 'repo-patch-only',
      getIdentity: async () => initialSnapshot,
      setIdentity: setIdentitySpy,
      generateOperationId: () => `op-identity-${++opCounter}`,
      onSaved: (res) => savedResponses.push(res),
    });

    try {
      await flushAsync();

      // 初始三项均为 keep，保存按钮禁用
      const saveBtn = host.findByTestId(root, 'repo-identity-save-btn')!;
      expect(saveBtn.disabled).toBe(true);
      expect(host.findByTestId(root, 'repo-identity-userName-mode')?.value).toBe('keep');
      expect(host.findByTestId(root, 'repo-identity-userEmail-mode')?.value).toBe('keep');
      expect(host.findByTestId(root, 'repo-identity-gpgSign-mode')?.value).toBe('keep');

      // 仅编辑 user.name 输入框：自动切至 set 模式，其余两项保持 keep
      const nameInput = host.findByTestId(root, 'repo-identity-userName-input')!;
      typeIntoInput(host, nameInput, 'New Work Name');

      expect(host.findByTestId(root, 'repo-identity-userName-mode')?.value).toBe('set');
      expect(host.findByTestId(root, 'repo-identity-userEmail-mode')?.value).toBe('keep');
      expect(host.findByTestId(root, 'repo-identity-gpgSign-mode')?.value).toBe('keep');
      expect(saveBtn.disabled).toBe(false);

      host.dispatchEvent(saveBtn, 'click');
      await flushAsync();

      expect(submittedRequests).toHaveLength(1);
      const req1 = submittedRequests[0];
      // Q11 严格白名单键检查：绝不发送额外越界字段
      expect(Object.keys(req1).sort()).toEqual([
        'expectedCommonGitDirPath',
        'expectedConfigVersion',
        'gpgSign',
        'operationId',
        'repoId',
        'userEmail',
        'userName',
      ]);
      expect(req1).toEqual({
        repoId: 'repo-patch-only',
        operationId: 'op-identity-1',
        expectedConfigVersion: 'cfg-patch-v1',
        expectedCommonGitDirPath: '/tmp/turret-isolated/patch-only/.git',
        userName: { op: 'set', value: 'New Work Name' },
        userEmail: { op: 'keep' },
        gpgSign: { op: 'keep' },
      });
      expect(Object.keys(req1.userEmail)).toEqual(['op']);
      expect(Object.keys(req1.gpgSign)).toEqual(['op']);

      // 保存后刷新回读状态，三项重置回 keep，并触发 onSaved
      expect(savedResponses).toHaveLength(1);
      expect(savedResponses[0].allSucceeded).toBe(true);
      expect(host.findByTestId(root, 'repo-identity-userName-mode')?.value).toBe('keep');
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('New Work Name');
      const nameResult = host.findByTestId(root, 'repo-identity-result-userName');
      expect(nameResult?.getAttribute('data-succeeded')).toBe('true');

      // 第二次编辑：清除 user.email 本地覆盖 + 将 commit.gpgSign 改为 Enabled，保持 user.name 不变
      const emailMode = host.findByTestId(root, 'repo-identity-userEmail-mode')!;
      selectOption(host, emailMode, 'clear');

      const gpgSelect = host.findByTestId(root, 'repo-identity-gpgSign-select')!;
      selectOption(host, gpgSelect, 'Enabled' satisfies GpgSignSetting);
      expect(host.findByTestId(root, 'repo-identity-gpgSign-mode')?.value).toBe('set');

      host.dispatchEvent(saveBtn, 'click');
      await flushAsync();

      expect(submittedRequests).toHaveLength(2);
      expect(submittedRequests[1]).toEqual({
        repoId: 'repo-patch-only',
        operationId: 'op-identity-2',
        expectedConfigVersion: 'cfg-patch-v2',
        expectedCommonGitDirPath: '/tmp/turret-isolated/patch-only/.git',
        userName: { op: 'keep' },
        userEmail: { op: 'clear' },
        gpgSign: { op: 'set', value: 'Enabled' },
      });
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userEmail-origin')!),
      ).toContain('继承自全局配置');
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-gpgSign-effective')!),
      ).toContain('已启用');
    } finally {
      await cleanup();
    }
  });

  it('提交前通过 validateRepoIdentityUpdateRequest 拦截空值与控制字符/换行，绝不发出非法请求', async () => {
    const setIdentitySpy = vi.fn(async () => {
      throw new Error('不应发起非法保存请求');
    });

    const { host, root, cleanup } = await mountRepoIdentity({
      repoId: 'repo-validate',
      getIdentity: async () =>
        makeIdentitySnapshot({
          repoId: 'repo-validate',
          userName: {
            localValue: null,
            effectiveValue: 'Global User',
            origin: 'Global',
          },
        }),
      setIdentity: setIdentitySpy,
    });

    try {
      await flushAsync();

      const nameMode = host.findByTestId(root, 'repo-identity-userName-mode')!;
      const nameInput = host.findByTestId(root, 'repo-identity-userName-input')!;
      const saveBtn = host.findByTestId(root, 'repo-identity-save-btn')!;

      // 1. 设为空白值并保存 -> 必须被本地拦截并展示清晰中文错误
      selectOption(host, nameMode, 'set');
      typeIntoInput(host, nameInput, '   ');
      host.dispatchEvent(saveBtn, 'click');
      await flushAsync();

      expect(setIdentitySpy).not.toHaveBeenCalled();
      const emptyErr = host.findByTestId(root, 'repo-identity-error');
      expect(emptyErr).not.toBeNull();
      expect(emptyErr!.getAttribute('role')).toBe('alert');
      expect(host.getTextContent(emptyErr!)).toContain('非空字符串');

      // 2. 包含换行/控制字符 -> 必须被本地拦截，不得发出请求
      typeIntoInput(host, nameInput, 'Alice\nInjected');
      host.dispatchEvent(saveBtn, 'click');
      await flushAsync();

      expect(setIdentitySpy).not.toHaveBeenCalled();
      const ctrlErr = host.findByTestId(root, 'repo-identity-error');
      expect(ctrlErr).not.toBeNull();
      expect(host.getTextContent(ctrlErr!)).toContain('控制字符');
    } finally {
      await cleanup();
    }
  });
});

describe('11D.2 RepoIdentity：取消恢复编辑与切仓隔离（b09）', () => {
  it('点击取消放弃未保存编辑并恢复已加载快照态，干净态下点击取消才触发 onClose', async () => {
    const onCloseSpy = vi.fn();
    const setIdentitySpy = vi.fn(async () => {
      throw new Error('取消流程不应触发保存');
    });

    const snap = makeIdentitySnapshot({
      repoId: 'repo-cancel',
      userName: {
        localValue: 'Original Name',
        effectiveValue: 'Original Name',
        origin: 'Local',
      },
      userEmail: {
        localValue: 'orig@example.com',
        effectiveValue: 'orig@example.com',
        origin: 'Local',
      },
      gpgSign: {
        localSetting: 'Enabled',
        effectiveEnabled: true,
        origin: 'Local',
      },
    });

    const { host, root, cleanup } = await mountRepoIdentity({
      repoId: 'repo-cancel',
      getIdentity: async () => snap,
      setIdentity: setIdentitySpy,
      onClose: onCloseSpy,
    });

    try {
      await flushAsync();

      const nameInput = host.findByTestId(root, 'repo-identity-userName-input')!;
      const emailMode = host.findByTestId(root, 'repo-identity-userEmail-mode')!;
      const gpgSelect = host.findByTestId(root, 'repo-identity-gpgSign-select')!;
      const cancelBtn = host.findByTestId(root, 'repo-identity-cancel-btn')!;
      const saveBtn = host.findByTestId(root, 'repo-identity-save-btn')!;

      // 编辑全部三项并触发一次本地校验错误
      typeIntoInput(host, nameInput, '   ');
      selectOption(host, emailMode, 'clear');
      selectOption(host, gpgSelect, 'Disabled');
      host.dispatchEvent(saveBtn, 'click');
      await flushAsync();
      expect(host.findByTestId(root, 'repo-identity-error')).not.toBeNull();

      // 第一次点击取消：放弃全部未保存编辑并清空错误，恢复快照基线，不直接关闭面板
      host.dispatchEvent(cancelBtn, 'click');
      await flushAsync();

      expect(onCloseSpy).not.toHaveBeenCalled();
      expect(setIdentitySpy).not.toHaveBeenCalled();
      expect(host.findByTestId(root, 'repo-identity-error')).toBeNull();
      expect(host.findByTestId(root, 'repo-identity-userName-mode')?.value).toBe('keep');
      expect(host.findByTestId(root, 'repo-identity-userEmail-mode')?.value).toBe('keep');
      expect(host.findByTestId(root, 'repo-identity-gpgSign-mode')?.value).toBe('keep');
      expect(host.findByTestId(root, 'repo-identity-userName-input')?.value).toBe(
        'Original Name',
      );
      expect(host.findByTestId(root, 'repo-identity-userEmail-input')?.value).toBe(
        'orig@example.com',
      );
      expect(host.findByTestId(root, 'repo-identity-gpgSign-select')?.value).toBe(
        'Enabled',
      );
      expect(saveBtn.disabled).toBe(true);

      // 干净态下再次点击取消：触发 onClose 通知父容器关闭
      host.dispatchEvent(cancelBtn, 'click');
      flushSync();
      expect(onCloseSpy).toHaveBeenCalledTimes(1);
    } finally {
      await cleanup();
    }
  });

  it('切仓（repoId 从 A 切到 B）立即丢弃 A 未保存编辑与旧结果并加载 B 身份', async () => {
    const repoIdSignal = fromStore(writable<string | null>('repo-a'));
    const snapA = makeIdentitySnapshot({
      repoId: 'repo-a',
      configVersion: 'cfg-a-1',
      userName: {
        localValue: 'Repo A User',
        effectiveValue: 'Repo A User',
        origin: 'Local',
      },
      userEmail: {
        localValue: 'a@work.example.com',
        effectiveValue: 'a@work.example.com',
        origin: 'Local',
      },
      gpgSign: {
        localSetting: 'Enabled',
        effectiveEnabled: true,
        origin: 'Local',
      },
    });
    const snapB = makeIdentitySnapshot({
      repoId: 'repo-b',
      configVersion: 'cfg-b-1',
      userName: {
        localValue: null,
        effectiveValue: 'Global Personal',
        origin: 'Global',
      },
      userEmail: {
        localValue: 'oss@personal.example.org',
        effectiveValue: 'oss@personal.example.org',
        origin: 'Local',
      },
      gpgSign: {
        localSetting: 'Disabled',
        effectiveEnabled: false,
        origin: 'Local',
      },
    });

    const requestedRepos: string[] = [];
    const { host, root, cleanup } = await mountRepoIdentity({
      get repoId() {
        return repoIdSignal.current;
      },
      getIdentity: async (req) => {
        requestedRepos.push(req.repoId);
        return req.repoId === 'repo-a' ? snapA : snapB;
      },
    });

    try {
      await flushAsync();
      expect(requestedRepos).toEqual(['repo-a']);

      // 在 A 上做出多项未保存编辑
      typeIntoInput(
        host,
        host.findByTestId(root, 'repo-identity-userName-input')!,
        'Unsaved Dirty A',
      );
      selectOption(
        host,
        host.findByTestId(root, 'repo-identity-userEmail-mode')!,
        'clear',
      );
      expect(host.findByTestId(root, 'repo-identity-panel')?.getAttribute('data-dirty')).toBe(
        'true',
      );

      // 切到 B 仓库
      repoIdSignal.current = 'repo-b';
      flushSync();
      await flushAsync();

      expect(requestedRepos).toEqual(['repo-a', 'repo-b']);
      expect(host.findByTestId(root, 'repo-identity-panel')?.getAttribute('data-dirty')).toBe(
        'false',
      );
      expect(host.findByTestId(root, 'repo-identity-userName-mode')?.value).toBe('keep');
      expect(host.findByTestId(root, 'repo-identity-userEmail-mode')?.value).toBe('keep');
      expect(host.findByTestId(root, 'repo-identity-gpgSign-mode')?.value).toBe('keep');
      expect(host.findByTestId(root, 'repo-identity-userName-input')?.value).toBe('');
      expect(host.findByTestId(root, 'repo-identity-userEmail-input')?.value).toBe(
        'oss@personal.example.org',
      );
      expect(host.findByTestId(root, 'repo-identity-gpgSign-select')?.value).toBe(
        'Disabled',
      );
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('Global Personal');
      expect(host.getTextContent(root)).not.toContain('Unsaved Dirty A');
    } finally {
      await cleanup();
    }
  });
});

describe('11D.2 RepoIdentity：部分失败回读与 StaleState 过期恢复（b09）', () => {
  it('部分失败（allSucceeded: false）时逐项展示成功/失败错误并以 response.snapshot 权威回读刷新界面', async () => {
    const initialSnapshot = makeIdentitySnapshot({
      repoId: 'repo-partial',
      configVersion: 'cfg-p-1',
      userName: {
        localValue: 'Old Name',
        effectiveValue: 'Old Name',
        origin: 'Local',
      },
      userEmail: {
        localValue: 'old@example.com',
        effectiveValue: 'old@example.com',
        origin: 'Local',
      },
      gpgSign: {
        localSetting: 'Inherit',
        effectiveEnabled: null,
        origin: 'Unset',
      },
    });

    // 后端模拟：user.name 写入成功，user.email 因权限/只读失败，回读快照仅反映 user.name 已生效
    const readbackSnapshot = makeIdentitySnapshot({
      ...initialSnapshot,
      configVersion: 'cfg-p-2',
      userName: {
        localValue: 'Updated Name',
        effectiveValue: 'Updated Name',
        origin: 'Local',
      },
      userEmail: {
        localValue: 'old@example.com',
        effectiveValue: 'old@example.com',
        origin: 'Local',
      },
    });

    const partialResults: RepoIdentityFieldWriteResult[] = [
      {
        field: 'userName',
        gitConfigKey: 'user.name',
        requestedOp: 'set',
        succeeded: true,
        error: null,
      },
      {
        field: 'userEmail',
        gitConfigKey: 'user.email',
        requestedOp: 'set',
        succeeded: false,
        error: {
          code: 'IoError',
          message: '无法写入本地配置 user.email（权限拒绝）',
          retryable: false,
          details: null,
        },
      },
      {
        field: 'gpgSign',
        gitConfigKey: 'commit.gpgSign',
        requestedOp: 'keep',
        succeeded: true,
        error: null,
      },
    ];

    const submittedRequests: RepoIdentityUpdateRequest[] = [];
    const onSavedSpy = vi.fn<(response: RepoIdentityUpdateResponse) => void>();

    const { host, root, cleanup } = await mountRepoIdentity({
      repoId: 'repo-partial',
      getIdentity: async () => initialSnapshot,
      setIdentity: async (req) => {
        submittedRequests.push(req);
        return {
          repoId: req.repoId,
          operationId: req.operationId,
          allSucceeded: false,
          results: partialResults,
          snapshot: readbackSnapshot,
        };
      },
      onSaved: onSavedSpy,
    });

    try {
      await flushAsync();

      typeIntoInput(
        host,
        host.findByTestId(root, 'repo-identity-userName-input')!,
        'Updated Name',
      );
      typeIntoInput(
        host,
        host.findByTestId(root, 'repo-identity-userEmail-input')!,
        'failed-new@example.com',
      );
      host.dispatchEvent(host.findByTestId(root, 'repo-identity-save-btn')!, 'click');
      await flushAsync();

      // onSaved 被调用，且不渲染全成功提示，展示部分失败汇总警告
      expect(onSavedSpy).toHaveBeenCalledTimes(1);
      expect(onSavedSpy.mock.calls[0][0].allSucceeded).toBe(false);
      expect(host.findByTestId(root, 'repo-identity-success')).toBeNull();
      const summaryErr = host.findByTestId(root, 'repo-identity-error');
      expect(summaryErr).not.toBeNull();
      expect(summaryErr!.getAttribute('role')).toBe('alert');

      // 界面严格按 response.snapshot 回读刷新：userName 更新为新值，userEmail 仍显示真实旧值
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('Updated Name');
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userEmail-effective')!),
      ).toContain('old@example.com');
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userEmail-effective')!),
      ).not.toContain('failed-new@example.com');

      // 逐项结果明细准确区分成功与失败
      const resName = host.findByTestId(root, 'repo-identity-result-userName');
      const resEmail = host.findByTestId(root, 'repo-identity-result-userEmail');
      const resGpg = host.findByTestId(root, 'repo-identity-result-gpgSign');
      expect(resName?.getAttribute('data-succeeded')).toBe('true');
      expect(resEmail?.getAttribute('data-succeeded')).toBe('false');
      expect(resEmail?.getAttribute('data-error-code')).toBe('IoError');
      expect(host.getTextContent(resEmail!)).toContain('无法写入本地配置 user.email（权限拒绝）');
      expect(resGpg?.getAttribute('data-succeeded')).toBe('true');

      // 已成功字段重置回 keep，失败字段保留以便核查/重试，重试时携带回读后的新 configVersion
      expect(host.findByTestId(root, 'repo-identity-userName-mode')?.value).toBe('keep');
      expect(host.findByTestId(root, 'repo-identity-userEmail-mode')?.value).toBe('set');
      expect(host.findByTestId(root, 'repo-identity-userEmail-input')?.value).toBe(
        'failed-new@example.com',
      );
      expect(host.findByTestId(root, 'repo-identity-gpgSign-mode')?.value).toBe('keep');

      host.dispatchEvent(host.findByTestId(root, 'repo-identity-save-btn')!, 'click');
      await flushAsync();
      expect(submittedRequests).toHaveLength(2);
      expect(submittedRequests[1].expectedConfigVersion).toBe('cfg-p-2');
      expect(submittedRequests[1].userName).toEqual({ op: 'keep' });
      expect(submittedRequests[1].userEmail).toEqual({
        op: 'set',
        value: 'failed-new@example.com',
      });
    } finally {
      await cleanup();
    }
  });

  it('setIdentity 抛出 StaleState 时展示过期横幅，点击重新加载拉取最新快照并恢复可保存状态', async () => {
    let getCalls = 0;
    const snapV1 = makeIdentitySnapshot({
      repoId: 'repo-stale',
      configVersion: 'cfg-stale-v1',
      userName: {
        localValue: 'Before External Edit',
        effectiveValue: 'Before External Edit',
        origin: 'Local',
      },
    });
    const snapV2 = makeIdentitySnapshot({
      repoId: 'repo-stale',
      configVersion: 'cfg-stale-v2',
      userName: {
        localValue: 'External CLI User',
        effectiveValue: 'External CLI User',
        origin: 'Local',
      },
    });
    const snapV3 = makeIdentitySnapshot({
      ...snapV2,
      configVersion: 'cfg-stale-v3',
      userName: {
        localValue: 'Reapplied Local User',
        effectiveValue: 'Reapplied Local User',
        origin: 'Local',
      },
    });

    const submittedVersions: string[] = [];
    const setIdentitySpy = vi.fn(
      async (req: RepoIdentityUpdateRequest): Promise<RepoIdentityUpdateResponse> => {
        submittedVersions.push(req.expectedConfigVersion);
        if (req.expectedConfigVersion === 'cfg-stale-v1') {
          const staleErr: CommandError = {
            code: 'StaleState',
            message: '本地 .git/config 已在外部被修改，请刷新后重试',
            retryable: true,
            details: { latestConfigVersion: 'cfg-stale-v2' },
          };
          throw staleErr;
        }
        return {
          repoId: req.repoId,
          operationId: req.operationId,
          allSucceeded: true,
          results: [
            {
              field: 'userName',
              gitConfigKey: 'user.name',
              requestedOp: 'set',
              succeeded: true,
              error: null,
            },
          ],
          snapshot: snapV3,
        };
      },
    );

    const { host, root, cleanup } = await mountRepoIdentity({
      repoId: 'repo-stale',
      getIdentity: async () => {
        getCalls += 1;
        return getCalls === 1 ? snapV1 : snapV2;
      },
      setIdentity: setIdentitySpy,
    });

    try {
      await flushAsync();
      expect(getCalls).toBe(1);

      // 触发过期写入
      typeIntoInput(
        host,
        host.findByTestId(root, 'repo-identity-userName-input')!,
        'My First Try',
      );
      host.dispatchEvent(host.findByTestId(root, 'repo-identity-save-btn')!, 'click');
      await flushAsync();

      const staleBanner = host.findByTestId(root, 'repo-identity-stale-banner');
      expect(staleBanner).not.toBeNull();
      expect(host.getTextContent(staleBanner!)).toContain('本地 .git/config 已在外部被修改');
      expect(host.findByTestId(root, 'repo-identity-save-btn')?.disabled).toBe(true);

      // 点击重新加载按钮（应位于过期横幅内且全页唯一）
      expect(host.findAllByTestId(root, 'repo-identity-reload-btn')).toHaveLength(1);
      const reloadBtn = host.findByTestId(staleBanner!, 'repo-identity-reload-btn');
      expect(reloadBtn).not.toBeNull();
      host.dispatchEvent(reloadBtn!, 'click');
      await flushAsync();

      expect(getCalls).toBe(2);
      expect(host.findByTestId(root, 'repo-identity-stale-banner')).toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('External CLI User');
      expect(host.findByTestId(root, 'repo-identity-userName-mode')?.value).toBe('keep');

      // 基于最新快照重新编辑并保存：携带 cfg-stale-v2 成功保存
      typeIntoInput(
        host,
        host.findByTestId(root, 'repo-identity-userName-input')!,
        'Reapplied Local User',
      );
      host.dispatchEvent(host.findByTestId(root, 'repo-identity-save-btn')!, 'click');
      await flushAsync();

      expect(submittedVersions).toEqual(['cfg-stale-v1', 'cfg-stale-v2']);
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('Reapplied Local User');
    } finally {
      await cleanup();
    }
  });
});

describe('11D.2 RepoIdentity：跨仓异步竞态防护（迟到旧仓 getIdentity / setIdentity 响应与错误绝不污染当前仓）', () => {
  it('迟到的旧仓 getIdentity 成功响应与失败错误均被丢弃，不覆盖当前仓界面与编辑草稿', async () => {
    const repoIdSignal = fromStore(writable<string | null>('repo-slow-a'));
    const slowADeferred = createDeferred<RepoIdentitySnapshot>();
    const slowCDeferred = createDeferred<RepoIdentitySnapshot>();

    const snapB = makeIdentitySnapshot({
      repoId: 'repo-fast-b',
      configVersion: 'cfg-b-fast',
      userName: {
        localValue: 'Fast B User',
        effectiveValue: 'Fast B User',
        origin: 'Local',
      },
      userEmail: {
        localValue: 'b@fast.example.com',
        effectiveValue: 'b@fast.example.com',
        origin: 'Local',
      },
    });
    const snapD = makeIdentitySnapshot({
      repoId: 'repo-fast-d',
      configVersion: 'cfg-d-fast',
      userName: {
        localValue: 'Fast D User',
        effectiveValue: 'Fast D User',
        origin: 'Local',
      },
    });

    const { host, root, cleanup } = await mountRepoIdentity({
      get repoId() {
        return repoIdSignal.current;
      },
      getIdentity: (req) => {
        if (req.repoId === 'repo-slow-a') {
          return slowADeferred.promise;
        }
        if (req.repoId === 'repo-fast-b') {
          return Promise.resolve(snapB);
        }
        if (req.repoId === 'repo-slow-c') {
          return slowCDeferred.promise;
        }
        return Promise.resolve(snapD);
      },
    });

    try {
      await flushAsync();
      // 此时 repo-slow-a 尚未返回，立刻切仓至 repo-fast-b
      repoIdSignal.current = 'repo-fast-b';
      flushSync();
      await flushAsync();

      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('Fast B User');

      // 用户在 B 上开始编辑草稿
      typeIntoInput(
        host,
        host.findByTestId(root, 'repo-identity-userName-input')!,
        'Draft On B',
      );

      // 此时旧仓 repo-slow-a 的 getIdentity 迟到返回：必须彻底丢弃
      slowADeferred.resolve(
        makeIdentitySnapshot({
          repoId: 'repo-slow-a',
          configVersion: 'cfg-a-late',
          userName: {
            localValue: 'Stale Late A',
            effectiveValue: 'Stale Late A',
            origin: 'Local',
          },
        }),
      );
      await flushAsync();

      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('Fast B User');
      expect(host.findByTestId(root, 'repo-identity-userName-input')?.value).toBe('Draft On B');
      expect(host.findByTestId(root, 'repo-identity-userName-mode')?.value).toBe('set');
      expect(host.getTextContent(root)).not.toContain('Stale Late A');

      // 再测迟到旧仓 getIdentity 报错：切到 slow-c 后迅速切到 fast-d，slow-c 迟到 reject 不得污染 fast-d
      repoIdSignal.current = 'repo-slow-c';
      flushSync();
      await flushAsync();
      repoIdSignal.current = 'repo-fast-d';
      flushSync();
      await flushAsync();

      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('Fast D User');

      slowCDeferred.reject({
        code: 'IoError',
        message: 'stale slow-c load error',
        retryable: false,
        details: null,
      } satisfies CommandError);
      await flushAsync();

      expect(host.findByTestId(root, 'repo-identity-error')).toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('Fast D User');
    } finally {
      await cleanup();
    }
  });

  it('迟到的旧仓 setIdentity 成功响应与 StaleState 异常均被丢弃，不触发 onSaved 且不覆盖当前仓界面与草稿', async () => {
    const repoIdSignal = fromStore(writable<string | null>('repo-save-a'));
    const saveADeferred = createDeferred<RepoIdentityUpdateResponse>();
    const saveCDeferred = createDeferred<RepoIdentityUpdateResponse>();
    const onSavedSpy = vi.fn<(response: RepoIdentityUpdateResponse) => void>();

    const snapshots: Record<string, RepoIdentitySnapshot> = {
      'repo-save-a': makeIdentitySnapshot({
        repoId: 'repo-save-a',
        configVersion: 'cfg-save-a-1',
        userName: {
          localValue: 'Save A Initial',
          effectiveValue: 'Save A Initial',
          origin: 'Local',
        },
      }),
      'repo-save-b': makeIdentitySnapshot({
        repoId: 'repo-save-b',
        configVersion: 'cfg-save-b-1',
        userName: {
          localValue: 'Save B Initial',
          effectiveValue: 'Save B Initial',
          origin: 'Local',
        },
      }),
      'repo-save-c': makeIdentitySnapshot({
        repoId: 'repo-save-c',
        configVersion: 'cfg-save-c-1',
        userName: {
          localValue: 'Save C Initial',
          effectiveValue: 'Save C Initial',
          origin: 'Local',
        },
      }),
    };

    const { host, root, cleanup } = await mountRepoIdentity({
      get repoId() {
        return repoIdSignal.current;
      },
      getIdentity: async (req) => snapshots[req.repoId],
      setIdentity: (req) => {
        if (req.repoId === 'repo-save-a') {
          return saveADeferred.promise;
        }
        return saveCDeferred.promise;
      },
      onSaved: onSavedSpy,
    });

    try {
      await flushAsync();

      // 1. 在 A 上发起保存（挂起中），未返回前切到 B 并在 B 上输入新草稿
      typeIntoInput(
        host,
        host.findByTestId(root, 'repo-identity-userName-input')!,
        'Saving On A',
      );
      host.dispatchEvent(host.findByTestId(root, 'repo-identity-save-btn')!, 'click');
      await flushAsync();

      repoIdSignal.current = 'repo-save-b';
      flushSync();
      await flushAsync();

      typeIntoInput(
        host,
        host.findByTestId(root, 'repo-identity-userName-input')!,
        'Editing On B',
      );

      // A 的保存响应迟到返回：必须被静默丢弃，严禁触发 onSaved 或覆盖 B 的草稿/生效值/结果区
      saveADeferred.resolve({
        repoId: 'repo-save-a',
        operationId: 'op-stale-save-a',
        allSucceeded: true,
        results: [
          {
            field: 'userName',
            gitConfigKey: 'user.name',
            requestedOp: 'set',
            succeeded: true,
            error: null,
          },
        ],
        snapshot: makeIdentitySnapshot({
          repoId: 'repo-save-a',
          configVersion: 'cfg-save-a-2',
          userName: {
            localValue: 'Saving On A',
            effectiveValue: 'Saving On A',
            origin: 'Local',
          },
        }),
      });
      await flushAsync();

      expect(onSavedSpy).not.toHaveBeenCalled();
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('Save B Initial');
      expect(host.findByTestId(root, 'repo-identity-userName-input')?.value).toBe(
        'Editing On B',
      );
      expect(host.findByTestId(root, 'repo-identity-userName-mode')?.value).toBe('set');
      expect(host.findByTestId(root, 'repo-identity-save-btn')?.disabled).toBe(false);
      expect(host.findByTestId(root, 'repo-identity-result-userName')).toBeNull();
      expect(host.findByTestId(root, 'repo-identity-success')).toBeNull();

      // 2. 在 C 上发起保存（挂起中），切回 B 后 C 迟到抛出 StaleState：绝不可在 B 弹出过期横幅
      repoIdSignal.current = 'repo-save-c';
      flushSync();
      await flushAsync();

      typeIntoInput(
        host,
        host.findByTestId(root, 'repo-identity-userName-input')!,
        'Saving On C',
      );
      host.dispatchEvent(host.findByTestId(root, 'repo-identity-save-btn')!, 'click');
      await flushAsync();

      repoIdSignal.current = 'repo-save-b';
      flushSync();
      await flushAsync();

      saveCDeferred.reject({
        code: 'StaleState',
        message: 'stale save on C',
        retryable: true,
        details: null,
      } satisfies CommandError);
      await flushAsync();

      expect(host.findByTestId(root, 'repo-identity-stale-banner')).toBeNull();
      expect(host.findByTestId(root, 'repo-identity-error')).toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('Save B Initial');
    } finally {
      await cleanup();
    }
  });

  it('D-R1-P2-02：StaleState 点击重新加载失败时必须维持过期保护态并继续禁用保存，仅成功取得新快照后才解除', async () => {
    let getCount = 0;
    const snapV1 = makeIdentitySnapshot({
      repoId: 'repo-stale-reload-fail',
      configVersion: 'cfg-stale-v1',
    });
    const snapV2 = makeIdentitySnapshot({
      repoId: 'repo-stale-reload-fail',
      configVersion: 'cfg-stale-v2',
      userName: {
        localValue: 'Fresh Reloaded Alice',
        effectiveValue: 'Fresh Reloaded Alice',
        origin: 'Local',
      },
    });

    const getIdentitySpy = vi.fn(async () => {
      getCount += 1;
      if (getCount === 1) {
        return snapV1;
      }
      if (getCount === 2) {
        const ioErr: CommandError = {
          code: 'IoError',
          message: 'temporary read error during reload',
          retryable: true,
          details: null,
        };
        throw ioErr;
      }
      return snapV2;
    });
    const setIdentitySpy = vi.fn(async () => {
      const staleErr: CommandError = {
        code: 'StaleState',
        message: 'local config changed externally',
        retryable: true,
        details: null,
      };
      throw staleErr;
    });

    const { host, root, cleanup } = await mountRepoIdentity({
      repoId: 'repo-stale-reload-fail',
      getIdentity: getIdentitySpy,
      setIdentity: setIdentitySpy,
    });

    try {
      await flushAsync();
      typeIntoInput(
        host,
        host.findByTestId(root, 'repo-identity-userName-input')!,
        'Edited On V1',
      );
      host.dispatchEvent(host.findByTestId(root, 'repo-identity-save-btn')!, 'click');
      await flushAsync();

      expect(host.findByTestId(root, 'repo-identity-panel')?.getAttribute('data-stale')).toBe(
        'true',
      );
      expect(host.findByTestId(root, 'repo-identity-save-btn')?.disabled).toBe(true);

      // 第一次重载失败：必须继续保持 isStale=true 且禁用保存按钮
      host.dispatchEvent(host.findByTestId(root, 'repo-identity-reload-btn')!, 'click');
      await flushAsync();

      expect(host.findByTestId(root, 'repo-identity-panel')?.getAttribute('data-stale')).toBe(
        'true',
      );
      expect(host.findByTestId(root, 'repo-identity-stale-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'repo-identity-error')).not.toBeNull();
      expect(host.findByTestId(root, 'repo-identity-save-btn')?.disabled).toBe(true);

      // 第二次重载成功：解除 isStale 并刷新到 v2 快照
      host.dispatchEvent(host.findByTestId(root, 'repo-identity-reload-btn')!, 'click');
      await flushAsync();

      expect(host.findByTestId(root, 'repo-identity-panel')?.getAttribute('data-stale')).toBe(
        'false',
      );
      expect(host.findByTestId(root, 'repo-identity-stale-banner')).toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('Fresh Reloaded Alice');
    } finally {
      await cleanup();
    }
  });

  it('D-R1-P2-03：主工作树共享提示清晰区分主仓角色，且准确区分公共本地覆盖与 config.worktree 专属覆盖', async () => {
    const mainSharedWithWorktreeOverride = makeIdentitySnapshot({
      repoId: 'repo-main-shared',
      gitDirPath: '/tmp/turret-isolated/main-shared/.git',
      commonGitDirPath: '/tmp/turret-isolated/main-shared/.git',
      sharesGitDir: true,
      userName: {
        localValue: 'Common Local Name',
        effectiveValue: 'Worktree Specific Name',
        origin: 'Local',
      },
      gpgSign: {
        localSetting: 'Inherit',
        effectiveEnabled: false,
        origin: 'Local',
      },
    });

    const { host, root, cleanup } = await mountRepoIdentity({
      repoId: 'repo-main-shared',
      getIdentity: async () => mainSharedWithWorktreeOverride,
    });

    try {
      await flushAsync();
      const notice = host.findByTestId(root, 'repo-identity-shared-notice')!;
      expect(notice).not.toBeNull();
      expect(notice.getAttribute('data-share-role')).toBe('main-worktree');
      expect(host.getTextContent(notice)).toContain('主工作树共享配置提示');

      // 存在 config.worktree 覆盖时，切换为 clear 必须明确提示不会直接回退上级继承
      selectOption(host, host.findByTestId(root, 'repo-identity-userName-mode')!, 'clear');
      flushSync();
      const panelText = host.getTextContent(host.findByTestId(root, 'repo-identity-panel')!);
      expect(panelText).toContain('config.worktree');
      expect(panelText).toContain('仍优先覆盖生效值');
    } finally {
      await cleanup();
    }
  });

  it('D-R1-P1-04 & D-R1-P2-04：写后回读/重扫异常保留逐项落盘明细并准确触发 onSavingChange', async () => {
    const saveDeferred = createDeferred<RepoIdentityUpdateResponse>();
    const savingStates: boolean[] = [];

    const { host, root, cleanup } = await mountRepoIdentity({
      repoId: 'repo-post-write-err',
      getIdentity: async () => makeIdentitySnapshot({ repoId: 'repo-post-write-err' }),
      setIdentity: async () => await saveDeferred.promise,
      onSavingChange: (saving) => savingStates.push(saving),
    });

    try {
      await flushAsync();
      typeIntoInput(
        host,
        host.findByTestId(root, 'repo-identity-userName-input')!,
        'Written Before Rescan Fail',
      );
      host.dispatchEvent(host.findByTestId(root, 'repo-identity-save-btn')!, 'click');
      await flushAsync();
      expect(savingStates).toContain(true);

      const postWriteErr: CommandError = {
        code: 'IoError',
        message: 'post-write rescan failed',
        retryable: true,
        details: {
          reason: 'identity_post_write_failure',
          stage: 'post_write_repo_rescan',
          succeededFields: ['user.name'],
          failedFields: [],
          recoveryHint: '请重新加载仓库身份快照核对最终配置值。',
          fieldResults: [
            {
              field: 'userName',
              gitConfigKey: 'user.name',
              requestedOp: 'set',
              succeeded: true,
              error: null,
            },
            {
              field: 'userEmail',
              gitConfigKey: 'user.email',
              requestedOp: 'keep',
              succeeded: true,
              error: null,
            },
            {
              field: 'gpgSign',
              gitConfigKey: 'commit.gpgSign',
              requestedOp: 'keep',
              succeeded: true,
              error: null,
            },
          ],
        },
      };
      saveDeferred.reject(postWriteErr);
      await flushAsync();

      expect(savingStates[savingStates.length - 1]).toBe(false);
      const errBanner = host.findByTestId(root, 'repo-identity-error')!;
      expect(host.getTextContent(errBanner)).toContain('已落盘字段：user.name');
      expect(host.getTextContent(errBanner)).toContain('重新加载仓库身份快照');
      const userNameResult = host.findByTestId(root, 'repo-identity-result-userName')!;
      expect(userNameResult).not.toBeNull();
      expect(userNameResult.getAttribute('data-succeeded')).toBe('true');
    } finally {
      await cleanup();
    }
  });
});

describe('11D.2 静态纪律与 Q11 红线校验', () => {
  it('RepoIdentity.svelte 严格遵守 Svelte 5 Runes、Design Token、lint 规范与 Q11 仅限三项标准配置红线', () => {
    const source = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/settings/RepoIdentity.svelte'),
      'utf8',
    );

    // 禁止不安全强转、调试打印、TS 压制指令与跨层 Tauri 导入
    expect(source).not.toMatch(/\bas\s+unknown\s+as\b/);
    expect(source).not.toMatch(/\bconsole\.(?:log|debug)\s*\(/);
    expect(source).not.toMatch(/@ts-(?:ignore|nocheck)\b/);
    expect(source).not.toContain('@tauri-apps/api');

    // 严格 Svelte 5 Runes 语法
    expect(source).toContain('<script module lang="ts">');
    expect(source).toContain('$props()');
    expect(source).not.toMatch(/\bexport\s+let\b/);
    expect(source).not.toMatch(/^\s*\$:\s+/m);
    expect(source).not.toContain('createEventDispatcher');
    expect(source).not.toContain('{@const');

    // 样式仅消费 src/app.css Design Tokens，零硬编码 px / em
    const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(source);
    expect(styleMatch).not.toBeNull();
    const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
    expect(styleBody).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em)\b/);

    // Q11 红线：绝不暴露或发送 signingKey / gpg.format 等越界配置键
    expect(source).not.toMatch(/signingKey/i);
    expect(source).not.toMatch(/gpg\.format|gpgFormat/i);
  });
});
