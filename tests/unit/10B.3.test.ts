import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import {
  ACTION_CATALOG,
  getActionById,
  type ActionDispatchResult,
  type ActionRuntimeContext,
} from '$lib/actions';
import { normalizeCommandError, type RepoSnapshot } from '$lib/ipc';
import {
  CURRENT_DELIVERED_WAVES,
  createActionsStore,
  type ActionsStore,
  type LocalActionHandler,
} from '$stores/actions.svelte';
import {
  DEFAULT_FOCUS_DELIVERED_WAVES,
  PRIMARY_PANE_ORDER,
  SIDEBAR_SECTION_ORDER,
  SIDEBAR_SECTION_TITLES,
  buildBranchTree,
  createFocusStore,
  evaluateActionContextEligibility,
  flattenVisibleSidebarNodes,
  focusSidebarTreeNode,
  getNextFocusableNodeId,
  normalizeRemoteBranchRef,
  resolveEffectiveSelectedId,
  resolveExplicitFilePathsCopy,
  resolveExplicitSidebarRefCopy,
  resolveKeyboardAction,
  resolveSidebarKeyAction,
  toSidebarSelectionItem,
  type FocusKeyboardDispatchResult,
  type FocusablePaneTarget,
  type KeyboardEventLike,
  type SidebarBranchInput,
  type SidebarRemoteInput,
  type SidebarSubmoduleInput,
  type SidebarTagInput,
  type SidebarTreeDomRoot,
} from '$stores/focus.svelte';
import Sidebar from '../../src/components/sidebar/Sidebar.svelte';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

const SAMPLE_BRANCHES: readonly SidebarBranchInput[] = [
  { name: 'main', isHead: true, ahead: 2, behind: 1 },
  { name: 'develop' },
  { name: 'feature/auth/login', ahead: 1 },
  { name: 'feature/auth/oauth' },
  { name: 'fix/sidebar', behind: 3 },
];

const SAMPLE_REMOTES: readonly SidebarRemoteInput[] = [
  {
    name: 'origin',
    url: 'git@example.com:turret/app.git',
    branches: ['main', 'origin/develop'],
  },
  { name: 'upstream', url: 'git@example.com:upstream/app.git', branches: [] },
];

const SAMPLE_TAGS: readonly SidebarTagInput[] = [
  { name: 'v0.1.0', annotated: true },
  { name: 'v0.2.0-rc1' },
];

const SAMPLE_SUBMODULES: readonly SidebarSubmoduleInput[] = [
  { name: 'core', path: 'libs/core' },
];

function createKeyEvent(
  overrides: Partial<KeyboardEventLike> & { key: string },
): { event: KeyboardEventLike; wasPrevented: () => boolean } {
  let prevented = overrides.defaultPrevented ?? false;
  const event: KeyboardEventLike = {
    key: overrides.key,
    code: overrides.code,
    metaKey: overrides.metaKey ?? false,
    ctrlKey: overrides.ctrlKey ?? false,
    altKey: overrides.altKey ?? false,
    shiftKey: overrides.shiftKey ?? false,
    repeat: overrides.repeat ?? false,
    defaultPrevented: overrides.defaultPrevented ?? false,
    preventDefault() {
      prevented = true;
      overrides.preventDefault?.();
    },
  };
  return {
    event,
    wasPrevented: () => prevented,
  };
}

/**
 * 测试专用受控 ActionsStore 包装器：
 * 在不修改 10P 冻结 actions.svelte.ts 的前提下，仅在单测中显式注入未来波次（如 10B.3 / 10C.1）
 * 以验证完整动作派发、逐动作流程能力与并发防重入逻辑。
 */
function createTestActionsStoreWithWaves(extraWaves: readonly string[]): ActionsStore {
  const base = createActionsStore();
  const allowedWaves = new Set<string>([...CURRENT_DELIVERED_WAVES, ...extraWaves]);
  const testHandlers = new Map<string, LocalActionHandler>();
  let lastDispatchedAction: string | null = null;
  let lastDispatchResult: ActionDispatchResult | null = null;

  const fallbackContext = (): ActionRuntimeContext => ({
    focusScope: base.activeFocusScope,
    isTextInputFocused: base.isTextInputFocused,
    hasRepo: false,
    hasSelection: false,
    hasStagedChanges: false,
    hasUnstagedChanges: false,
    hasActiveOperation: false,
    hasUpstream: false,
    isBusy: false,
  });

  const canExecuteWithWaves = (
    actionId: string,
    ctx: ActionRuntimeContext = fallbackContext(),
  ): boolean => {
    const action = getActionById(actionId);
    if (!action) {
      return false;
    }
    if (CURRENT_DELIVERED_WAVES.has(action.implementedInWave)) {
      return base.canExecute(actionId, ctx);
    }
    if (!allowedWaves.has(action.implementedInWave)) {
      return false;
    }
    return (
      evaluateActionContextEligibility(action, ctx).eligible && base.hasHandler(actionId)
    );
  };

  return {
    get activeFocusScope() {
      return base.activeFocusScope;
    },
    get isTextInputFocused() {
      return base.isTextInputFocused;
    },
    get checkedActionIds() {
      return base.checkedActionIds;
    },
    get lastDispatchedAction() {
      return lastDispatchedAction ?? base.lastDispatchedAction;
    },
    get lastDispatchResult() {
      return lastDispatchResult ?? base.lastDispatchResult;
    },
    setFocusState: base.setFocusState,
    registerHandler(actionId: string, handler: LocalActionHandler): () => void {
      const unregisterBase = base.registerHandler(actionId, handler);
      testHandlers.set(actionId, handler);
      return () => {
        unregisterBase();
        if (testHandlers.get(actionId) === handler) {
          testHandlers.delete(actionId);
        }
      };
    },
    hasHandler: base.hasHandler,
    getHandler: base.getHandler,
    getRegisteredActionIds: base.getRegisteredActionIds,
    canExecute: canExecuteWithWaves,
    isChecked: base.isChecked,
    setChecked: base.setChecked,
    async dispatchAction(
      actionId: string,
      ctx: ActionRuntimeContext = fallbackContext(),
    ): Promise<ActionDispatchResult> {
      const action = getActionById(actionId);
      if (!action || CURRENT_DELIVERED_WAVES.has(action.implementedInWave)) {
        const res = await base.dispatchAction(actionId, ctx);
        lastDispatchResult = res;
        if (res.executed) {
          lastDispatchedAction = actionId;
        }
        return res;
      }

      if (!allowedWaves.has(action.implementedInWave)) {
        const res: ActionDispatchResult = {
          actionId,
          executed: false,
          reason: 'not_implemented',
        };
        lastDispatchResult = res;
        return res;
      }

      if (!evaluateActionContextEligibility(action, ctx).eligible) {
        const res: ActionDispatchResult = {
          actionId,
          executed: false,
          reason: 'disabled',
        };
        lastDispatchResult = res;
        return res;
      }

      const handler = testHandlers.get(actionId);
      if (!handler) {
        const res: ActionDispatchResult = {
          actionId,
          executed: false,
          reason: 'no_handler',
        };
        lastDispatchResult = res;
        return res;
      }

      try {
        await handler(ctx);
      } catch (err) {
        const res: ActionDispatchResult = {
          actionId,
          executed: false,
          reason: 'handler_error',
          error: normalizeCommandError(err),
        };
        lastDispatchResult = res;
        return res;
      }

      lastDispatchedAction = actionId;
      const ok: ActionDispatchResult = {
        actionId,
        executed: true,
      };
      lastDispatchResult = ok;
      return ok;
    },
    handleKeyDown: base.handleKeyDown,
  };
}

function makeRepoSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: 'repo-10b3',
    worktreePath: '/tmp/turret-demo',
    gitDirPath: '/tmp/turret-demo/.git',
    stateVersion: 3,
    indexVersion: 2,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: '0123456789abcdef0123456789abcdef01234567',
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [
      {
        repoPath: 'src/stores/focus.svelte.ts',
        displayPath: 'src/stores/focus.svelte.ts',
        indexStatus: 'Modified',
        worktreeStatus: 'Modified',
        oldPath: null,
        isConflicted: false,
      },
      {
        repoPath: 'src/components/sidebar/Sidebar.svelte',
        displayPath: 'src/components/sidebar/Sidebar.svelte',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Untracked',
        oldPath: null,
        isConflicted: false,
      },
    ],
    allowedActions: {
      hasStagedChanges: true,
      canCommit: true,
      canStage: true,
      canUnstage: true,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    },
    ...overrides,
  };
}

describe('10B.3 Sidebar 五分区、三项 WORKSPACE、远端去重、受控同步与 SSR 渲染（P1-24 / P2-03 / P2-04）', () => {
  it('严格按 WORKSPACE / BRANCHES / REMOTES / TAGS / SUBMODULES 顺序构建，WORKSPACE 包含三项且未交付项禁用不可选', () => {
    expect(SIDEBAR_SECTION_ORDER).toEqual([
      'workspace',
      'branches',
      'remotes',
      'tags',
      'submodules',
    ]);
    expect(SIDEBAR_SECTION_TITLES).toEqual({
      workspace: 'WORKSPACE',
      branches: 'BRANCHES',
      remotes: 'REMOTES',
      tags: 'TAGS',
      submodules: 'SUBMODULES',
    });

    const tree = buildBranchTree([
      ...SAMPLE_BRANCHES,
      { name: '   ' },
      { name: '/feature/auth/login/' },
    ]);

    // 根层：叶子分支在前（develop, main），斜杠聚合文件夹在后（feature, fix）
    expect(tree.map((node) => `${node.kind}:${node.name}`)).toEqual([
      'branch:develop',
      'branch:main',
      'folder:feature',
      'folder:fix',
    ]);

    const mainNode = tree[1];
    expect(mainNode.kind).toBe('branch');
    if (mainNode.kind === 'branch') {
      expect(mainNode.isHead).toBe(true);
      expect(mainNode.ahead).toBe(2);
      expect(mainNode.behind).toBe(1);
    }

    const featureFolder = tree[2];
    expect(featureFolder.kind).toBe('folder');
    if (featureFolder.kind === 'folder') {
      expect(featureFolder.id).toBe('branch-folder:feature');
      expect(featureFolder.branchCount).toBe(2);
      expect(featureFolder.depth).toBe(0);
      expect(featureFolder.children).toHaveLength(1);

      const authFolder = featureFolder.children[0];
      expect(authFolder.kind).toBe('folder');
      if (authFolder.kind === 'folder') {
        expect(authFolder.id).toBe('branch-folder:feature/auth');
        expect(authFolder.depth).toBe(1);
        expect(authFolder.branchCount).toBe(2);
        expect(authFolder.children.map((leaf) => leaf.id)).toEqual([
          'branch:feature/auth/login',
          'branch:feature/auth/oauth',
        ]);
      }
    }

    const visible = flattenVisibleSidebarNodes({
      workingCopyChangeCount: 4,
      branches: SAMPLE_BRANCHES,
      remotes: SAMPLE_REMOTES,
      tags: SAMPLE_TAGS,
    });

    const workingCopy = visible.find((n) => n.id === 'workspace:working_copy');
    const history = visible.find((n) => n.id === 'workspace:history');
    const stashes = visible.find((n) => n.id === 'workspace:stashes');
    const submodulesSection = visible.find((n) => n.id === 'section:submodules');
    const submodulesPlaceholder = visible.find((n) => n.id === 'submodules:placeholder');

    expect(workingCopy?.disabled).toBe(false);
    expect(workingCopy?.selectable).toBe(true);
    expect(workingCopy?.badgeCount).toBe(4);
    expect(workingCopy?.copyText).toBe('');

    // 未交付项默认明确禁用且不可选中
    expect(history?.label).toBe('History');
    expect(history?.disabled).toBe(true);
    expect(history?.selectable).toBe(false);
    expect(history?.plannedWave).toBe('11B.2');

    expect(stashes?.label).toBe('Stashes');
    expect(stashes?.disabled).toBe(true);
    expect(stashes?.selectable).toBe(false);
    expect(stashes?.plannedWave).toBe('12B.4');

    expect(submodulesSection?.label).toBe('SUBMODULES');
    expect(submodulesPlaceholder?.disabled).toBe(true);
    expect(submodulesPlaceholder?.selectable).toBe(false);
    expect(submodulesPlaceholder?.plannedWave).toBe('30B.4');

    // 即使传入具体 submodule 列表，30B.4 未交付前仍禁用不可选
    const withSubmodules = flattenVisibleSidebarNodes({
      submodules: SAMPLE_SUBMODULES,
    });
    const subNode = withSubmodules.find((n) => n.id === 'submodule:libs/core');
    expect(subNode?.disabled).toBe(true);
    expect(subNode?.selectable).toBe(false);
    expect(subNode?.plannedWave).toBe('30B.4');
  });

  it('修复 P2-04：规范化并去重远端分支（同时传入 main 与 origin/main 绝不产生重复节点 ID）', () => {
    expect(normalizeRemoteBranchRef('origin', 'main')).toEqual({
      displayLabel: 'main',
      fullRef: 'origin/main',
    });
    expect(normalizeRemoteBranchRef('origin', 'origin/main')).toEqual({
      displayLabel: 'main',
      fullRef: 'origin/main',
    });
    expect(normalizeRemoteBranchRef('origin', 'refs/remotes/origin/main')).toEqual({
      displayLabel: 'main',
      fullRef: 'origin/main',
    });
    expect(normalizeRemoteBranchRef('origin', 'refs/remotes/origin/origin/main')).toEqual({
      displayLabel: 'origin/main',
      fullRef: 'origin/origin/main',
    });

    const nodes = flattenVisibleSidebarNodes({
      remotes: [
        {
          name: 'origin',
          branches: [
            'main',
            'origin/main',
            'refs/remotes/origin/main',
            'origin/develop',
            'develop',
            '  feature/ui  ',
            'origin/feature/ui',
          ],
        },
        {
          name: 'origin',
          branches: ['main', 'release/v1'],
        },
      ],
      tags: [{ name: 'v1.0.0' }, { name: 'v1.0.0' }],
    });

    const allIds = nodes.map((n) => n.id);
    expect(new Set(allIds).size).toBe(allIds.length);

    const originMainNodes = nodes.filter((n) => n.id === 'remote-branch:origin/main');
    expect(originMainNodes).toHaveLength(1);
    expect(originMainNodes[0]?.label).toBe('main');
    expect(originMainNodes[0]?.fullName).toBe('origin/main');

    const originRemoteNode = nodes.find((n) => n.id === 'remote:origin');
    // 去重后为 develop / feature/ui / main / release/v1 共 4 条
    expect(originRemoteNode?.badgeCount).toBe(4);

    // 使用重复远端分支直接进行 SSR 渲染，确保 keyed each 零键冲突
    const { body } = render(Sidebar, {
      props: {
        remotes: [
          {
            name: 'origin',
            branches: ['main', 'origin/main', 'refs/remotes/origin/main'],
          },
        ],
      },
    });
    const matches = body.match(/data-node-id="remote-branch:origin\/main"/g) ?? [];
    expect(matches).toHaveLength(1);
  });

  it('使用 svelte/server 渲染 Sidebar.svelte 验证五分区顺序、三项 WORKSPACE、单一 Tab 停靠点与禁用态', () => {
    const { body } = render(Sidebar, {
      props: {
        workingCopyChangeCount: 5,
        branches: SAMPLE_BRANCHES,
        remotes: SAMPLE_REMOTES,
        tags: SAMPLE_TAGS,
        selectedId: 'workspace:working_copy',
      },
    });

    // 严格五分区顺序：WORKSPACE < BRANCHES < REMOTES < TAGS < SUBMODULES
    const workspacePos = body.indexOf('WORKSPACE');
    const branchesPos = body.indexOf('BRANCHES');
    const remotesPos = body.indexOf('REMOTES');
    const tagsPos = body.indexOf('TAGS');
    const submodulesPos = body.indexOf('SUBMODULES');
    expect(workspacePos).toBeGreaterThan(-1);
    expect(branchesPos).toBeGreaterThan(workspacePos);
    expect(remotesPos).toBeGreaterThan(branchesPos);
    expect(tagsPos).toBeGreaterThan(remotesPos);
    expect(submodulesPos).toBeGreaterThan(tagsPos);

    // WORKSPACE 完整包含三项且未交付项标记 disabled 与 aria-disabled="true"
    expect(body).toContain('data-testid="sidebar-item-working-copy"');
    expect(body).toContain('data-testid="sidebar-item-history"');
    expect(body).toContain('data-testid="sidebar-item-stashes"');
    expect(body).toContain('data-testid="sidebar-placeholder-submodules"');
    expect(body).toMatch(/aria-disabled="true"[^>]*data-node-id="workspace:history"/);
    expect(body).toMatch(/aria-disabled="true"[^>]*data-node-id="workspace:stashes"/);
    expect(body).toMatch(/aria-disabled="true"[^>]*data-node-id="submodules:placeholder"/);

    // P1-23 单一 Tab 停靠点（roving tabindex）：树容器为 tabindex="-1"，全树仅唯一一个 tabindex="0"
    expect(body).toMatch(/role="tree"[^>]*tabindex="-1"/);
    expect(body).not.toMatch(/role="tree"[^>]*tabindex="0"/);
    const zeroTabIndexes = body.match(/tabindex="0"/g) ?? [];
    expect(zeroTabIndexes).toHaveLength(1);

    // Working Copy 角标、HEAD、Ahead/Behind、分支目录层级与折叠态
    expect(body).toContain('data-focus-scope="sidebar"');
    expect(body).toContain('data-testid="working-copy-badge"');
    expect(body).toContain('data-change-count="5"');
    expect(body).toContain('aria-current="page"');
    expect(body).toContain('data-head="true"');
    expect(body).toContain('↑2');
    expect(body).toContain('↓1');
    expect(body).toContain('data-node-id="branch-folder:feature"');
    expect(body).toContain('data-node-id="branch:feature/auth/login"');
    expect(body).toContain('data-node-id="remote-branch:origin/main"');
    expect(body).toContain('data-node-id="tag:v0.1.0"');

    // 折叠态验证
    const collapsedRender = render(Sidebar, {
      props: {
        workingCopyChangeCount: 0,
        branches: SAMPLE_BRANCHES,
        remotes: SAMPLE_REMOTES,
        tags: SAMPLE_TAGS,
        selectedId: 'branch:main',
        initialCollapsedIds: ['branch-folder:feature', 'section:tags'],
      },
    });
    expect(collapsedRender.body).not.toContain('data-testid="working-copy-badge"');
    expect(collapsedRender.body).toContain('aria-expanded="false"');
    expect(collapsedRender.body).not.toContain('data-node-id="branch:feature/auth/login"');
    expect(collapsedRender.body).not.toContain('data-node-id="tag:v0.1.0"');
    expect(collapsedRender.body.match(/tabindex="0"/g) ?? []).toHaveLength(1);

    // 样式 Token 纪律与严禁越界剪贴板写入检查
    const sidebarSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/sidebar/Sidebar.svelte'),
      'utf8',
    );
    const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(sidebarSource);
    expect(styleMatch).not.toBeNull();
    const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
    expect(styleBody).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em)\b/);
    expect(sidebarSource).not.toContain('navigator.clipboard');
  });

  it('修复 P2-03：外部受控 selectedId 变更时立即同步高亮，且绝不选中未交付禁用项', () => {
    const visibleNodes = flattenVisibleSidebarNodes({
      branches: SAMPLE_BRANCHES,
      remotes: SAMPLE_REMOTES,
      tags: SAMPLE_TAGS,
      submodules: SAMPLE_SUBMODULES,
    });

    // 非受控模式（controlledSelectedId === undefined）遵循本地选中
    expect(
      resolveEffectiveSelectedId({
        controlledSelectedId: undefined,
        uncontrolledSelectedId: 'branch:develop',
        visibleNodes,
      }),
    ).toBe('branch:develop');

    // 受控模式（外部传入 selectedId）始终优先于旧的本地点击选择，随外部变更同步更新
    expect(
      resolveEffectiveSelectedId({
        controlledSelectedId: 'branch:main',
        uncontrolledSelectedId: 'branch:develop',
        visibleNodes,
      }),
    ).toBe('branch:main');
    expect(
      resolveEffectiveSelectedId({
        controlledSelectedId: 'workspace:working_copy',
        uncontrolledSelectedId: 'branch:develop',
        visibleNodes,
      }),
    ).toBe('workspace:working_copy');
    expect(
      resolveEffectiveSelectedId({
        controlledSelectedId: null,
        uncontrolledSelectedId: 'branch:develop',
        visibleNodes,
      }),
    ).toBeNull();

    // 未交付禁用项（History / Stashes / Submodule）无论受控或非受控均不可被设为选中态
    expect(
      resolveEffectiveSelectedId({
        controlledSelectedId: 'workspace:history',
        uncontrolledSelectedId: 'workspace:working_copy',
        visibleNodes,
      }),
    ).toBeNull();
    expect(
      resolveEffectiveSelectedId({
        controlledSelectedId: 'workspace:stashes',
        uncontrolledSelectedId: 'workspace:working_copy',
        visibleNodes,
      }),
    ).toBeNull();
    expect(
      resolveEffectiveSelectedId({
        controlledSelectedId: 'submodule:libs/core',
        uncontrolledSelectedId: 'workspace:working_copy',
        visibleNodes,
      }),
    ).toBeNull();

    // SSR 验证外部 selectedId 切换后精确渲染 aria-selected="true"
    const renderMain = render(Sidebar, {
      props: { branches: SAMPLE_BRANCHES, selectedId: 'branch:main' },
    });
    expect(renderMain.body).toMatch(
      /aria-selected="true"[^>]*data-node-id="branch:main"/,
    );
    expect(renderMain.body).toMatch(
      /aria-selected="false"[^>]*data-node-id="workspace:working_copy"/,
    );

    const renderDisabledAttempt = render(Sidebar, {
      props: { branches: SAMPLE_BRANCHES, selectedId: 'workspace:history' },
    });
    expect(renderDisabledAttempt.body).not.toContain('aria-selected="true"');
    expect(renderDisabledAttempt.body.match(/tabindex="0"/g) ?? []).toHaveLength(1);
  });
});

describe('10B.3 Sidebar 键盘导航、真实节点聚焦与不劫持 Cmd/Ctrl+C（P1-23 / P1-24 / P1-25）', () => {
  it('方向键跳过未交付禁用项，Enter 绝不选中禁用项，Cmd/Ctrl+C 绝不在侧边栏拦截', () => {
    const nodes = flattenVisibleSidebarNodes({
      workingCopyChangeCount: 2,
      branches: SAMPLE_BRANCHES,
      remotes: SAMPLE_REMOTES,
      tags: SAMPLE_TAGS,
    });

    // 从 Working Copy 按 ArrowDown 直接跳过禁用的 History 与 Stashes，落到 section:branches
    expect(
      resolveSidebarKeyAction(nodes, 'workspace:working_copy', { key: 'ArrowDown' }, 'macos'),
    ).toEqual({
      type: 'focus',
      nodeId: 'section:branches',
    });
    expect(
      resolveSidebarKeyAction(nodes, 'section:branches', { key: 'ArrowUp' }, 'macos'),
    ).toEqual({
      type: 'focus',
      nodeId: 'workspace:working_copy',
    });

    // Home / End 边界钳位，End 落到最后一个可用节点 section:submodules（跳过禁用 placeholder）
    expect(getNextFocusableNodeId(nodes, null, 'first')).toBe('section:workspace');
    expect(getNextFocusableNodeId(nodes, 'section:workspace', 'prev')).toBe(
      'section:workspace',
    );
    expect(getNextFocusableNodeId(nodes, 'workspace:working_copy', 'last')).toBe(
      'section:submodules',
    );

    // ArrowLeft 回父目录、收起目录；ArrowRight 展开目录或进入首子节点
    expect(
      resolveSidebarKeyAction(nodes, 'branch:feature/auth/login', { key: 'ArrowLeft' }, 'macos'),
    ).toEqual({
      type: 'focus',
      nodeId: 'branch-folder:feature/auth',
    });
    expect(
      resolveSidebarKeyAction(nodes, 'branch-folder:feature/auth', { key: 'ArrowLeft' }, 'macos'),
    ).toEqual({
      type: 'collapse',
      nodeId: 'branch-folder:feature/auth',
    });
    expect(
      resolveSidebarKeyAction(nodes, 'branch-folder:feature/auth', { key: 'ArrowRight' }, 'macos'),
    ).toEqual({
      type: 'focus',
      nodeId: 'branch:feature/auth/login',
    });

    const collapsedAuthNodes = flattenVisibleSidebarNodes({
      branches: SAMPLE_BRANCHES,
      collapsedIds: ['branch-folder:feature/auth'],
    });
    expect(
      resolveSidebarKeyAction(
        collapsedAuthNodes,
        'branch-folder:feature/auth',
        { key: 'ArrowRight' },
        'macos',
      ),
    ).toEqual({
      type: 'expand',
      nodeId: 'branch-folder:feature/auth',
    });

    // Enter 在分区和分支文件夹切换折叠，在可用分支确认选中，在未交付禁用项返回 none
    expect(
      resolveSidebarKeyAction(nodes, 'section:branches', { key: 'Enter' }, 'macos'),
    ).toEqual({
      type: 'toggle',
      nodeId: 'section:branches',
    });
    expect(
      resolveSidebarKeyAction(nodes, 'branch-folder:feature', { key: 'Enter' }, 'macos'),
    ).toEqual({
      type: 'toggle',
      nodeId: 'branch-folder:feature',
    });
    expect(
      resolveSidebarKeyAction(nodes, 'workspace:history', { key: 'Enter' }, 'macos'),
    ).toEqual({ type: 'none' });
    expect(
      resolveSidebarKeyAction(nodes, 'workspace:stashes', { key: 'Enter' }, 'macos'),
    ).toEqual({ type: 'none' });
    expect(
      resolveSidebarKeyAction(nodes, 'submodules:placeholder', { key: 'Enter' }, 'macos'),
    ).toEqual({ type: 'none' });

    const enterBranch = resolveSidebarKeyAction(
      nodes,
      'branch:feature/auth/login',
      { key: 'Enter' },
      'macos',
    );
    expect(enterBranch.type).toBe('select');
    if (enterBranch.type === 'select') {
      expect(enterBranch.node.fullName).toBe('feature/auth/login');
    }

    // P1-25：侧边栏严禁拦截 Cmd+C / Ctrl+C（无论 Working Copy 还是分支节点）
    expect(
      resolveSidebarKeyAction(
        nodes,
        'workspace:working_copy',
        { key: 'c', code: 'KeyC', metaKey: true },
        'macos',
      ),
    ).toEqual({ type: 'none' });
    expect(
      resolveSidebarKeyAction(
        nodes,
        'branch:feature/auth/login',
        { key: 'c', code: 'KeyC', metaKey: true },
        'macos',
      ),
    ).toEqual({ type: 'none' });
    expect(
      resolveSidebarKeyAction(
        nodes,
        'branch:feature/auth/login',
        { key: 'c', code: 'KeyC', ctrlKey: true },
        'windows',
      ),
    ).toEqual({ type: 'none' });

    // UI-2（P2-03）：外层侧栏 Space 键与 Enter 对齐（分支触发 select、分区/目录触发 toggle、禁用项不触发）
    const spaceBranch = resolveSidebarKeyAction(
      nodes,
      'branch:main',
      { key: ' ', code: 'Space' },
      'macos',
    );
    expect(spaceBranch.type).toBe('select');
    if (spaceBranch.type === 'select') {
      expect(spaceBranch.node.id).toBe('branch:main');
    }
    expect(
      resolveSidebarKeyAction(
        nodes,
        'section:branches',
        { key: ' ', code: 'Space' },
        'macos',
      ),
    ).toEqual({
      type: 'toggle',
      nodeId: 'section:branches',
    });
    expect(
      resolveSidebarKeyAction(
        nodes,
        'submodules:placeholder',
        { key: ' ', code: 'Space' },
        'macos',
      ),
    ).toEqual({ type: 'none' });
  });

  it('键盘导航移动时通过 focusSidebarTreeNode 实际调用目标树节点的 .focus()', () => {
    const focusedNodeIds: string[] = [];
    const nodeButtons = new Map<string, FocusablePaneTarget>([
      [
        'workspace:working_copy',
        { focus: () => focusedNodeIds.push('workspace:working_copy') },
      ],
      ['section:branches', { focus: () => focusedNodeIds.push('section:branches') }],
      [
        'branch:feature/auth/login',
        { focus: () => focusedNodeIds.push('branch:feature/auth/login') },
      ],
    ]);

    const fakeTreeRoot: SidebarTreeDomRoot = {
      querySelector(selector: string): unknown {
        const match = /^\[data-node-id="(.+)"\]$/.exec(selector);
        if (!match) {
          return null;
        }
        const unescaped = match[1].replace(/\\"/g, '"').replace(/\\\\/g, '\\');
        return nodeButtons.get(unescaped) ?? null;
      },
    };

    expect(focusSidebarTreeNode(fakeTreeRoot, 'workspace:working_copy')).toBe(true);
    expect(focusSidebarTreeNode(fakeTreeRoot, 'section:branches')).toBe(true);
    expect(focusSidebarTreeNode(fakeTreeRoot, 'branch:feature/auth/login')).toBe(true);
    expect(focusSidebarTreeNode(fakeTreeRoot, 'nonexistent')).toBe(false);
    expect(focusedNodeIds).toEqual([
      'workspace:working_copy',
      'section:branches',
      'branch:feature/auth/login',
    ]);
  });
});

describe('10B.3 三栏真实 DOM 焦点流转与 actionsStore 焦点同步（P1-23）', () => {
  it('按 sidebar -> file_list -> diff_viewer 循环切换并实际调用注册栏位的 .focus() 方法，注销后不再触发', () => {
    expect(PRIMARY_PANE_ORDER).toEqual(['sidebar', 'file_list', 'diff_viewer']);

    const actions = createActionsStore();
    const focus = createFocusStore({ actions, initialScope: 'sidebar' });

    const focusLog: string[] = [];
    const unregisterSidebar = focus.registerPaneTarget('sidebar', {
      focus: () => focusLog.push('sidebar'),
    });
    const unregisterFileList = focus.registerPaneTarget('file_list', {
      focus: () => focusLog.push('file_list'),
    });
    const unregisterDiff = focus.registerPaneTarget('diff_viewer', {
      focus: () => focusLog.push('diff_viewer'),
    });

    expect(focus.activeScope).toBe('sidebar');
    expect(actions.activeFocusScope).toBe('sidebar');
    expect(actions.isTextInputFocused).toBe(false);

    // 向前循环三栏：每步真实调用目标栏位 .focus()
    expect(focus.focusNextPane()).toBe('file_list');
    expect(actions.activeFocusScope).toBe('file_list');
    expect(focus.focusNextPane()).toBe('diff_viewer');
    expect(actions.activeFocusScope).toBe('diff_viewer');
    expect(focus.focusNextPane()).toBe('sidebar');
    expect(actions.activeFocusScope).toBe('sidebar');

    // 向后循环三栏与显式 focusPane 激活
    expect(focus.focusPrevPane()).toBe('diff_viewer');
    expect(focus.focusPrevPane()).toBe('file_list');
    expect(focus.focusPane('sidebar')).toBe('sidebar');

    expect(focusLog).toEqual([
      'file_list',
      'diff_viewer',
      'sidebar',
      'diff_viewer',
      'file_list',
      'sidebar',
    ]);

    // 从 composer 文本输入态切换栏位自动退出输入态并调用目标栏位 .focus()
    focus.enterTextInput('composer');
    expect(focus.activeScope).toBe('composer');
    expect(focus.isTextInputFocused).toBe(true);
    expect(actions.isTextInputFocused).toBe(true);

    expect(focus.focusNextPane()).toBe('diff_viewer');
    expect(focus.isTextInputFocused).toBe(false);
    expect(actions.activeFocusScope).toBe('diff_viewer');
    expect(actions.isTextInputFocused).toBe(false);
    expect(focusLog.at(-1)).toBe('diff_viewer');

    // 纯 text_input 退出后恢复到上一个非输入作用域
    focus.setScope('sidebar');
    focus.setScope('text_input');
    expect(focus.lastNonInputScope).toBe('sidebar');
    focus.leaveTextInput(undefined, { focusDom: true });
    expect(focus.activeScope).toBe('sidebar');
    expect(focus.isTextInputFocused).toBe(false);
    expect(focusLog.at(-1)).toBe('sidebar');

    // 注销栏位目标后不再调用其 .focus()
    const countBeforeUnregister = focusLog.length;
    unregisterFileList();
    expect(focus.getPaneTarget('file_list')).toBeNull();
    expect(focus.focusPane('file_list')).toBe('file_list');
    expect(focusLog.length).toBe(countBeforeUnregister);

    unregisterSidebar();
    unregisterDiff();
    expect(focus.getPaneTarget('sidebar')).toBeNull();
    expect(focus.getPaneTarget('diff_viewer')).toBeNull();
  });
});

describe('10B.3 统一动作契约（P1-19）：生产默认零契约分裂', () => {
  it('生产默认波次严格等同 CURRENT_DELIVERED_WAVES，绝不提前开放 10C.1，菜单 enabled 与 actionsStore.canExecute 完全一致', async () => {
    expect(DEFAULT_FOCUS_DELIVERED_WAVES).toBe(CURRENT_DELIVERED_WAVES);
    expect(DEFAULT_FOCUS_DELIVERED_WAVES.has('10P')).toBe(true);
    expect(DEFAULT_FOCUS_DELIVERED_WAVES.has('10C.1')).toBe(false);

    // 静态确认 focus.svelte.ts 中已彻底清除独立 localActionHandlers 旁路
    const focusSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/stores/focus.svelte.ts'),
      'utf8',
    );
    expect(focusSource).not.toContain('localActionHandlers');

    const actions = createActionsStore();
    const focus = createFocusStore({ actions });

    focus.syncFromRepoSnapshot(
      makeRepoSnapshot({
        operationKind: 'Merging',
        conflictCount: 1,
        allowedActions: {
          hasStagedChanges: true,
          canCommit: false,
          canStage: true,
          canUnstage: true,
          canContinueOperation: false,
          canSkipOperation: false,
          canAbortOperation: true,
          canCreateBranchAtHead: true,
        },
      }),
    );
    focus.setScope('file_list');
    focus.setSelectedFilePaths(['src/stores/focus.svelte.ts']);

    // 1. 未注册处理器前：43 项动作中无一项处于 enabled，全部与 actionsStore.canExecute 一致
    const ctx = focus.buildActionContext();
    const menuBeforeHandlers = focus.getMenuAvailability();
    expect(menuBeforeHandlers).toHaveLength(ACTION_CATALOG.length);
    for (const item of menuBeforeHandlers) {
      const canExec = actions.canExecute(item.id, ctx);
      expect(item.baselineEnabled).toBe(canExec);
      expect(item.enabled).toBe(false);
      expect(canExec).toBe(false);
    }
    expect(focus.getActionAvailability('view.working_copy')?.reason).toBe('no_handler');

    // 2. 经 focus.registerActionHandler 注册（统一委托至 actionsStore）后，10P 已交付动作立即一致启用
    let workingCopyCalls = 0;
    const unregisterWorkingCopy = focus.registerActionHandler('view.working_copy', () => {
      workingCopyCalls += 1;
    });
    expect(actions.hasHandler('view.working_copy')).toBe(true);

    // 即使在 actionsStore 中提前挂了未来波次处理器，生产默认态也绝不提前开放 10B.3 / 10C.1
    const unregisterStageAll = focus.registerActionHandler('working_copy.stage_all', () => {});
    const unregisterToggle = focus.registerActionHandler(
      'working_copy.toggle_stage_selected',
      () => {},
    );

    const menuAfterHandlers = focus.getMenuAvailability();
    for (const item of menuAfterHandlers) {
      const canExec = actions.canExecute(item.id, ctx);
      expect(item.baselineEnabled).toBe(canExec);
      // 硬不变量：绝不允许出现 menu.enabled === true 但 actionsStore.canExecute === false
      if (item.enabled) {
        expect(canExec).toBe(true);
      }
    }

    expect(focus.getActionAvailability('view.working_copy')?.enabled).toBe(true);
    expect(focus.getActionAvailability('view.working_copy')?.baselineEnabled).toBe(true);

    // 未交付波次动作在生产默认状态下统一禁用，与 actionsStore.canExecute === false 100% 对齐
    for (const futureActionId of [
      'working_copy.stage_all',
      'working_copy.toggle_stage_selected',
      'repo.operation_continue',
      'repo.operation_skip',
      'repo.operation_abort',
    ]) {
      const availability = focus.getActionAvailability(futureActionId);
      expect(availability?.enabled).toBe(false);
      expect(availability?.baselineEnabled).toBe(false);
      expect(actions.canExecute(futureActionId, ctx)).toBe(false);
    }

    // 10P 动作 Cmd+1 通过统一 actionsStore.dispatchAction 派发并更新互斥勾选与 lastDispatchedAction
    const cmd1 = createKeyEvent({ key: '1', code: 'Digit1', metaKey: true });
    const cmd1Res = await focus.handleKeyDown(cmd1.event, { platform: 'macos' });
    expect(cmd1Res.executed).toBe(true);
    expect(cmd1Res.handlerInvoked).toBe(true);
    expect(cmd1.wasPrevented()).toBe(true);
    expect(workingCopyCalls).toBe(1);
    expect(actions.lastDispatchedAction).toBe('view.working_copy');
    expect(actions.isChecked('view.working_copy')).toBe(true);

    // 未来波次快捷键在生产默认状态下绝不绕过波次门禁
    const space = createKeyEvent({ key: ' ', code: 'Space' });
    const spaceRes = await focus.handleKeyDown(space.event, { platform: 'macos' });
    expect(spaceRes.resolution.outcome).toBe('not_implemented');
    expect(spaceRes.executed).toBe(false);
    expect(space.wasPrevented()).toBe(false);

    unregisterWorkingCopy();
    unregisterStageAll();
    unregisterToggle();
  });
});

describe('10B.3 七态流程能力矩阵（P1-20）：逐动作 AllowedActions 精确裁决', () => {
  it('精确匹配 Normal / Empty / Unborn / Merging(冲突与已解决) / Rebasing / CherryPicking / Reverting 能力矩阵', async () => {
    const testWaves = ['10B.3', '10C.1', '10D.2', '11C.1'] as const;
    const actions = createTestActionsStoreWithWaves(testWaves);
    const focus = createFocusStore({
      actions,
      deliveredWaves: [...CURRENT_DELIVERED_WAVES, ...testWaves],
    });

    const testedActionIds = [
      'working_copy.stage_all',
      'working_copy.unstage_all',
      'working_copy.toggle_stage_selected',
      'repo.commit',
      'repo.operation_continue',
      'repo.operation_skip',
      'repo.operation_abort',
      'branch.new',
    ] as const;

    const unregisters = testedActionIds.map((id) =>
      focus.registerActionHandler(id, () => {}),
    );

    const readMatrix = () => {
      const check = (id: string, scope: ActionRuntimeContext['focusScope'] = 'working_copy') =>
        focus.getActionAvailability(id, { context: { focusScope: scope } });
      return {
        stageAll: check('working_copy.stage_all', 'file_list')?.enabled ?? false,
        unstageAll: check('working_copy.unstage_all', 'file_list')?.enabled ?? false,
        commit: check('repo.commit', 'composer')?.enabled ?? false,
        commitReason: check('repo.commit', 'composer')?.reason,
        continueOp: check('repo.operation_continue', 'working_copy')?.enabled ?? false,
        continueReason: check('repo.operation_continue', 'working_copy')?.reason,
        skipOp: check('repo.operation_skip', 'working_copy')?.enabled ?? false,
        skipReason: check('repo.operation_skip', 'working_copy')?.reason,
        abortOp: check('repo.operation_abort', 'working_copy')?.enabled ?? false,
        newBranch: check('branch.new', 'sidebar')?.enabled ?? false,
        newBranchReason: check('branch.new', 'sidebar')?.reason,
      };
    };

    // 1. Normal（含已暂存与未暂存）
    focus.syncFromRepoSnapshot(makeRepoSnapshot({ repoId: 'repo-matrix' }));
    expect(readMatrix()).toMatchObject({
      stageAll: true,
      unstageAll: true,
      commit: true,
      continueOp: false,
      skipOp: false,
      abortOp: false,
      newBranch: true,
    });

    // 2. Empty / Normal 干净工作区（无任何变更）
    focus.syncFromRepoSnapshot(
      makeRepoSnapshot({
        repoId: 'repo-matrix',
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
      }),
    );
    expect(readMatrix()).toMatchObject({
      stageAll: false,
      unstageAll: false,
      commit: false,
      continueOp: false,
      skipOp: false,
      abortOp: false,
      newBranch: true,
    });

    // 3. Unborn（空仓库尚未产生任何提交：允许首提暂存后提交，但禁止基于 HEAD 建分支）
    focus.syncFromRepoSnapshot(
      makeRepoSnapshot({
        repoId: 'repo-matrix',
        headKind: 'Unborn',
        headBranch: 'main',
        headOid: null,
        allowedActions: {
          hasStagedChanges: true,
          canCommit: true,
          canStage: false,
          canUnstage: true,
          canContinueOperation: false,
          canSkipOperation: false,
          canAbortOperation: false,
          canCreateBranchAtHead: false,
        },
      }),
    );
    expect(readMatrix()).toMatchObject({
      stageAll: false,
      unstageAll: true,
      commit: true,
      continueOp: false,
      skipOp: false,
      abortOp: false,
      newBranch: false,
      newBranchReason: 'cannot_create_branch_at_head',
    });

    // 4a. Merging 冲突中：Continue 禁用、Skip 绝对禁用、Commit 禁用，仅 Abort 与 Stage 可用
    focus.syncFromRepoSnapshot(
      makeRepoSnapshot({
        repoId: 'repo-matrix',
        operationKind: 'Merging',
        conflictCount: 2,
        conflictedPaths: ['a.ts', 'b.ts'],
        allowedActions: {
          hasStagedChanges: true,
          canCommit: false,
          canStage: true,
          canUnstage: true,
          canContinueOperation: false,
          canSkipOperation: false,
          canAbortOperation: true,
          canCreateBranchAtHead: true,
        },
      }),
    );
    expect(readMatrix()).toMatchObject({
      stageAll: true,
      commit: false,
      commitReason: 'repo_conflict',
      continueOp: false,
      continueReason: 'repo_conflict',
      skipOp: false,
      skipReason: 'cannot_skip_operation',
      abortOp: true,
      newBranch: true,
    });

    // 键盘裁决在冲突 Merge 下也必须拒绝 Cmd+Enter 提交
    focus.setScope('composer');
    const blockedCommit = await focus.dispatchKeyboardAction('Cmd+Enter', {
      platform: 'macos',
    });
    expect(blockedCommit.resolution.outcome).toBe('disabled');
    expect(blockedCommit.resolution.reason).toBe('repo_conflict');
    expect(blockedCommit.executed).toBe(false);

    // 4b. Merging 冲突已全部解决：Continue 与 Commit 恢复可用，Skip 仍必须禁用！
    focus.syncFromRepoSnapshot(
      makeRepoSnapshot({
        repoId: 'repo-matrix',
        operationKind: 'Merging',
        conflictCount: 0,
        conflictedPaths: [],
        allowedActions: {
          hasStagedChanges: true,
          canCommit: true,
          canStage: false,
          canUnstage: true,
          canContinueOperation: true,
          canSkipOperation: false,
          canAbortOperation: true,
          canCreateBranchAtHead: true,
        },
      }),
    );
    expect(readMatrix()).toMatchObject({
      commit: true,
      continueOp: true,
      skipOp: false,
      skipReason: 'cannot_skip_operation',
      abortOp: true,
    });

    // 5. Rebasing（冲突态 vs 已解决态）
    focus.syncFromRepoSnapshot(
      makeRepoSnapshot({
        repoId: 'repo-matrix',
        headKind: 'Detached',
        headBranch: null,
        operationKind: 'Rebasing',
        operationStep: 2,
        operationTotal: 4,
        conflictCount: 1,
        conflictedPaths: ['src/a.ts'],
        allowedActions: {
          hasStagedChanges: false,
          canCommit: false,
          canStage: true,
          canUnstage: false,
          canContinueOperation: false,
          canSkipOperation: true,
          canAbortOperation: true,
          canCreateBranchAtHead: true,
        },
      }),
    );
    expect(readMatrix()).toMatchObject({
      stageAll: true,
      commit: false,
      continueOp: false,
      continueReason: 'repo_conflict',
      skipOp: true,
      abortOp: true,
    });

    focus.syncFromRepoSnapshot(
      makeRepoSnapshot({
        repoId: 'repo-matrix',
        headKind: 'Detached',
        headBranch: null,
        operationKind: 'Rebasing',
        operationStep: 2,
        operationTotal: 4,
        conflictCount: 0,
        conflictedPaths: [],
        allowedActions: {
          hasStagedChanges: true,
          canCommit: true,
          canStage: false,
          canUnstage: true,
          canContinueOperation: true,
          canSkipOperation: true,
          canAbortOperation: true,
          canCreateBranchAtHead: true,
        },
      }),
    );
    expect(readMatrix()).toMatchObject({
      commit: true,
      continueOp: true,
      skipOp: true,
      abortOp: true,
    });

    // 6. CherryPicking（冲突态与已解决态）
    focus.syncFromRepoSnapshot(
      makeRepoSnapshot({
        repoId: 'repo-matrix',
        operationKind: 'CherryPicking',
        conflictCount: 1,
        conflictedPaths: ['src/c.ts'],
        allowedActions: {
          hasStagedChanges: false,
          canCommit: false,
          canStage: true,
          canUnstage: false,
          canContinueOperation: false,
          canSkipOperation: true,
          canAbortOperation: true,
          canCreateBranchAtHead: true,
        },
      }),
    );
    expect(readMatrix()).toMatchObject({
      continueOp: false,
      skipOp: true,
      abortOp: true,
    });

    focus.syncFromRepoSnapshot(
      makeRepoSnapshot({
        repoId: 'repo-matrix',
        operationKind: 'CherryPicking',
        conflictCount: 0,
        conflictedPaths: [],
        allowedActions: {
          hasStagedChanges: true,
          canCommit: true,
          canStage: false,
          canUnstage: true,
          canContinueOperation: true,
          canSkipOperation: true,
          canAbortOperation: true,
          canCreateBranchAtHead: true,
        },
      }),
    );
    expect(readMatrix()).toMatchObject({
      continueOp: true,
      skipOp: true,
      abortOp: true,
    });

    // 7. Reverting（冲突态与已解决态）
    focus.syncFromRepoSnapshot(
      makeRepoSnapshot({
        repoId: 'repo-matrix',
        operationKind: 'Reverting',
        conflictCount: 1,
        conflictedPaths: ['src/r.ts'],
        allowedActions: {
          hasStagedChanges: false,
          canCommit: false,
          canStage: true,
          canUnstage: false,
          canContinueOperation: false,
          canSkipOperation: true,
          canAbortOperation: true,
          canCreateBranchAtHead: true,
        },
      }),
    );
    expect(readMatrix()).toMatchObject({
      continueOp: false,
      skipOp: true,
      abortOp: true,
    });

    focus.syncFromRepoSnapshot(
      makeRepoSnapshot({
        repoId: 'repo-matrix',
        operationKind: 'Reverting',
        conflictCount: 0,
        conflictedPaths: [],
        allowedActions: {
          hasStagedChanges: true,
          canCommit: true,
          canStage: false,
          canUnstage: true,
          canContinueOperation: true,
          canSkipOperation: true,
          canAbortOperation: true,
          canCreateBranchAtHead: true,
        },
      }),
    );
    expect(readMatrix()).toMatchObject({
      continueOp: true,
      skipOp: true,
      abortOp: true,
    });

    for (const unregister of unregisters) {
      unregister();
    }
  });
});

describe('10B.3 跨仓状态隔离与同仓刷新选择校正（P1-21）', () => {
  it('A→B 切换仓库或关闭仓库时递增选择代际并立即清空旧仓全部选区，同仓刷新校正并保留有效项', () => {
    const actions = createActionsStore();
    const focus = createFocusStore({ actions });

    const initialGen = focus.selectionGeneration;

    // 打开仓库 A 并建立文件列表选中、Diff 选区、Commit 详情选区与侧栏选中
    focus.syncFromRepoSnapshot(
      makeRepoSnapshot({
        repoId: 'repo-A',
        worktreePath: '/tmp/repo-a',
        gitDirPath: '/tmp/repo-a/.git',
        files: [
          {
            repoPath: 'README.md',
            displayPath: 'README.md',
            indexStatus: 'Unmodified',
            worktreeStatus: 'Modified',
            oldPath: null,
            isConflicted: false,
          },
          {
            repoPath: 'src/a.ts',
            displayPath: 'src/a.ts',
            indexStatus: 'Modified',
            worktreeStatus: 'Unmodified',
            oldPath: null,
            isConflicted: false,
          },
        ],
      }),
      { hasUpstream: true },
    );

    const genA = focus.selectionGeneration;
    expect(genA).toBeGreaterThan(initialGen);
    expect(focus.repoId).toBe('repo-A');

    focus.setSelectedFilePaths(['README.md', 'src/a.ts']);
    focus.setSelectedDiffLines(['+line from repo A']);
    focus.setSelectedCommitDetailsText('commit-a-sha');
    focus.setSelectedSidebarItem({
      id: 'branch:feature/a',
      section: 'branches',
      kind: 'branch',
      label: 'a',
      fullName: 'feature/a',
      copyText: 'feature/a',
    });

    // 同仓刷新：src/a.ts 被提交消失，README.md 仍存在 -> 代际不变，仅剔除失效路径，保留有效选中与侧栏项
    focus.syncFromRepoSnapshot(
      makeRepoSnapshot({
        repoId: 'repo-A',
        stateVersion: 4,
        files: [
          {
            repoPath: 'README.md',
            displayPath: 'README.md',
            indexStatus: 'Unmodified',
            worktreeStatus: 'Modified',
            oldPath: null,
            isConflicted: false,
          },
        ],
      }),
    );
    expect(focus.selectionGeneration).toBe(genA);
    expect(focus.selectedFilePaths).toEqual(['README.md']);
    expect(focus.selectedDiffLines).toEqual(['+line from repo A']);
    expect(focus.selectedSidebarItem?.id).toBe('branch:feature/a');

    // 切换至仓库 B（即使仓库 B 也存在同名 README.md，也绝不允许继承 A 仓任何选区或上游标记！）
    focus.syncFromRepoSnapshot(
      makeRepoSnapshot({
        repoId: 'repo-B',
        worktreePath: '/tmp/repo-b',
        gitDirPath: '/tmp/repo-b/.git',
        files: [
          {
            repoPath: 'README.md',
            displayPath: 'README.md',
            indexStatus: 'Unmodified',
            worktreeStatus: 'Modified',
            oldPath: null,
            isConflicted: false,
          },
        ],
      }),
    );

    const genB = focus.selectionGeneration;
    expect(genB).toBeGreaterThan(genA);
    expect(focus.repoId).toBe('repo-B');
    expect(focus.selectedFilePaths).toEqual([]);
    expect(focus.selectedDiffLines).toEqual([]);
    expect(focus.selectedCommitDetailsText).toBe('');
    expect(focus.selectedSidebarItem).toBeNull();
    expect(focus.hasUpstream).toBe(false);

    // 关闭仓库（null）：再次推进代际并清空状态
    focus.setSelectedFilePaths(['README.md']);
    focus.syncFromRepoSnapshot(null);
    expect(focus.selectionGeneration).toBeGreaterThan(genB);
    expect(focus.repoId).toBeNull();
    expect(focus.hasRepo).toBe(false);
    expect(focus.selectedFilePaths).toEqual([]);
    expect(focus.selectedDiffLines).toEqual([]);
    expect(focus.selectedSidebarItem).toBeNull();
  });
});

describe('10B.3 键盘动作裁决：文本撤销保留、Space 防连发与异步并发互斥、双端 Stage All（P1-22 / a06 / a14）', () => {
  it('文本输入框聚焦时 Cmd/Ctrl+Z 与 Cmd/Ctrl+C 走原生文本编辑，绝不触发仓库撤销或写操作', async () => {
    const testWaves = ['10B.3', '10C.1', '20C.3'] as const;
    const actions = createTestActionsStoreWithWaves(testWaves);
    const focus = createFocusStore({
      actions,
      deliveredWaves: [...CURRENT_DELIVERED_WAVES, ...testWaves],
    });
    focus.syncFromRepoSnapshot(makeRepoSnapshot());
    focus.setSelectedFilePaths(['src/stores/focus.svelte.ts']);
    focus.enterTextInput('composer');

    let repoUndoCalls = 0;
    let stageToggleCalls = 0;
    let stageAllCalls = 0;
    focus.registerActionHandler('edit.undo', () => {
      repoUndoCalls += 1;
    });
    focus.registerActionHandler('working_copy.toggle_stage_selected', () => {
      stageToggleCalls += 1;
    });
    focus.registerActionHandler('working_copy.stage_all', () => {
      stageAllCalls += 1;
    });

    // macOS Cmd+Z -> native_text
    const macUndo = createKeyEvent({ key: 'z', code: 'KeyZ', metaKey: true });
    const macUndoRes = await focus.handleKeyDown(macUndo.event, {
      platform: 'macos',
      deliveredWaves: 'all',
    });
    expect(macUndoRes.resolution.outcome).toBe('native_text');
    expect(macUndoRes.resolution.actionId).toBe('edit.undo');
    expect(macUndoRes.resolution.priority).toBe('native_first');
    expect(macUndoRes.executed).toBe(false);
    expect(macUndo.wasPrevented()).toBe(false);

    // Windows Ctrl+Z -> native_text
    const winUndo = createKeyEvent({ key: 'z', code: 'KeyZ', ctrlKey: true });
    const winUndoRes = await focus.handleKeyDown(winUndo.event, {
      platform: 'windows',
      deliveredWaves: 'all',
    });
    expect(winUndoRes.resolution.outcome).toBe('native_text');
    expect(winUndoRes.resolution.actionId).toBe('edit.undo');
    expect(winUndoRes.executed).toBe(false);
    expect(winUndo.wasPrevented()).toBe(false);

    // macOS Cmd+C / Windows Ctrl+C -> native_text
    const macCopy = focus.resolveKeyboardAction(
      { key: 'c', code: 'KeyC', metaKey: true },
      { platform: 'macos' },
    );
    const winCopy = focus.resolveKeyboardAction(
      { key: 'c', code: 'KeyC', ctrlKey: true },
      { platform: 'windows' },
    );
    expect(macCopy.outcome).toBe('native_text');
    expect(macCopy.actionId).toBe('edit.copy');
    expect(winCopy.outcome).toBe('native_text');
    expect(winCopy.actionId).toBe('edit.copy');

    // 文本输入态下 Space 与双端 Stage All 均返回 disabled_in_text_input
    const spaceKey = createKeyEvent({ key: ' ', code: 'Space' });
    const spaceRes = await focus.handleKeyDown(spaceKey.event, { platform: 'macos' });
    expect(spaceRes.resolution.outcome).toBe('disabled_in_text_input');
    expect(spaceRes.resolution.actionId).toBe('working_copy.toggle_stage_selected');
    expect(spaceKey.wasPrevented()).toBe(false);

    const macStageAll = createKeyEvent({
      key: 'e',
      code: 'KeyE',
      metaKey: true,
      shiftKey: true,
    });
    const macStageAllRes = await focus.handleKeyDown(macStageAll.event, {
      platform: 'macos',
    });
    expect(macStageAllRes.resolution.outcome).toBe('disabled_in_text_input');
    expect(macStageAllRes.resolution.actionId).toBe('working_copy.stage_all');
    expect(macStageAll.wasPrevented()).toBe(false);

    const winStageAll = createKeyEvent({
      key: 'a',
      code: 'KeyA',
      ctrlKey: true,
      shiftKey: true,
    });
    const winStageAllRes = await focus.handleKeyDown(winStageAll.event, {
      platform: 'windows',
    });
    expect(winStageAllRes.resolution.outcome).toBe('disabled_in_text_input');
    expect(winStageAllRes.resolution.actionId).toBe('working_copy.stage_all');
    expect(winStageAll.wasPrevented()).toBe(false);

    expect(repoUndoCalls).toBe(0);
    expect(stageToggleCalls).toBe(0);
    expect(stageAllCalls).toBe(0);
  });

  it('修复 P1-22：Space 严格忽略 repeat 与 defaultPrevented，并对异步/同步重入及切仓提供互斥守卫', async () => {
    const testWaves = ['10B.3', '10C.1'] as const;
    const actions = createTestActionsStoreWithWaves(testWaves);
    const focus = createFocusStore({
      actions,
      deliveredWaves: [...CURRENT_DELIVERED_WAVES, ...testWaves],
    });

    focus.syncFromRepoSnapshot(makeRepoSnapshot({ repoId: 'repo-space-A' }));
    focus.setScope('file_list');
    focus.setSelectedFilePaths(['src/stores/focus.svelte.ts']);

    let toggleCalls = 0;
    const pendingResolvers: Array<() => void> = [];
    let stageAllCalls = 0;

    focus.registerActionHandler('working_copy.toggle_stage_selected', async () => {
      toggleCalls += 1;
      await new Promise<void>((resolve) => {
        pendingResolvers.push(resolve);
      });
    });
    focus.registerActionHandler('working_copy.stage_all', () => {
      stageAllCalls += 1;
    });

    // 1. repeat: true 严格忽略，不调用 preventDefault 也不执行处理器
    const repeatSpace = createKeyEvent({ key: ' ', code: 'Space', repeat: true });
    const repeatRes = await focus.handleKeyDown(repeatSpace.event, { platform: 'macos' });
    expect(repeatRes.resolution.outcome).toBe('ignored_repeat');
    expect(repeatRes.executed).toBe(false);
    expect(repeatRes.handlerInvoked).toBe(false);
    expect(repeatSpace.wasPrevented()).toBe(false);
    expect(toggleCalls).toBe(0);

    // 2. defaultPrevented: true 严格忽略，不重复触发处理器
    const preventedSpace = createKeyEvent({
      key: ' ',
      code: 'Space',
      defaultPrevented: true,
    });
    const preventedRes = await focus.handleKeyDown(preventedSpace.event, {
      platform: 'macos',
    });
    expect(preventedRes.resolution.outcome).toBe('ignored_default_prevented');
    expect(preventedRes.executed).toBe(false);
    expect(toggleCalls).toBe(0);

    // 3. 首次合法 Space 进入异步 in-flight 态，未完成前拒绝第二次 Space 与并发 Stage All
    const firstSpace = createKeyEvent({ key: ' ', code: 'Space' });
    const firstPromise = focus.handleKeyDown(firstSpace.event, { platform: 'macos' });
    expect(toggleCalls).toBe(1);
    expect(firstSpace.wasPrevented()).toBe(true);
    expect(
      focus.isActionInFlight(
        'working_copy.toggle_stage_selected',
        'src/stores/focus.svelte.ts',
      ),
    ).toBe(true);

    const concurrentSpace = createKeyEvent({ key: ' ', code: 'Space' });
    const concurrentRes = await focus.handleKeyDown(concurrentSpace.event, {
      platform: 'macos',
    });
    expect(concurrentRes.resolution.outcome).toBe('in_flight');
    expect(concurrentRes.executed).toBe(false);
    expect(concurrentSpace.wasPrevented()).toBe(false);
    expect(toggleCalls).toBe(1);

    const concurrentStageAll = createKeyEvent({
      key: 'e',
      code: 'KeyE',
      metaKey: true,
      shiftKey: true,
    });
    const concurrentStageAllRes = await focus.handleKeyDown(concurrentStageAll.event, {
      platform: 'macos',
    });
    expect(concurrentStageAllRes.resolution.outcome).toBe('in_flight');
    expect(concurrentStageAllRes.executed).toBe(false);
    expect(stageAllCalls).toBe(0);

    // 4. 首次 Promise 完成后自动释放互斥锁，下一次 Space 正常执行
    const firstResolver = pendingResolvers.shift();
    expect(firstResolver).toBeDefined();
    firstResolver?.();
    const firstResult = await firstPromise;
    expect(firstResult.executed).toBe(true);
    expect(focus.isActionInFlight('working_copy.toggle_stage_selected')).toBe(false);

    // 5. 跨仓隔离 + in-flight：A 仓在途时切到 B 仓立即清理在途锁，A 仓旧回调结束不影响 B 仓新锁
    const repoASpace = createKeyEvent({ key: ' ', code: 'Space' });
    const repoAPromise = focus.handleKeyDown(repoASpace.event, { platform: 'macos' });
    const releaseRepoA = pendingResolvers.shift();
    expect(releaseRepoA).toBeDefined();
    expect(toggleCalls).toBe(2);

    focus.syncFromRepoSnapshot(makeRepoSnapshot({ repoId: 'repo-space-B' }));
    expect(focus.inFlightActions).toEqual([]);
    focus.setSelectedFilePaths(['src/stores/focus.svelte.ts']);

    const repoBSpace = createKeyEvent({ key: ' ', code: 'Space' });
    const repoBPromise = focus.handleKeyDown(repoBSpace.event, { platform: 'macos' });
    const releaseRepoB = pendingResolvers.shift();
    expect(releaseRepoB).toBeDefined();
    expect(toggleCalls).toBe(3);
    expect(focus.isActionInFlight('working_copy.toggle_stage_selected')).toBe(true);

    // A 仓旧 Promise 迟到结束，绝不能误删 B 仓的在途锁
    releaseRepoA?.();
    await repoAPromise;
    expect(focus.isActionInFlight('working_copy.toggle_stage_selected')).toBe(true);

    releaseRepoB?.();
    await repoBPromise;
    expect(focus.isActionInFlight('working_copy.toggle_stage_selected')).toBe(false);

    // 6. 同步处理器内部重入防护
    const reentrantPromises: Array<Promise<FocusKeyboardDispatchResult>> = [];
    focus.registerActionHandler('working_copy.toggle_stage_selected', () => {
      toggleCalls += 1;
      reentrantPromises.push(
        focus.handleKeyDown(createKeyEvent({ key: ' ', code: 'Space' }).event, {
          platform: 'macos',
        }),
      );
    });

    const syncSpace = createKeyEvent({ key: ' ', code: 'Space' });
    const syncRes = await focus.handleKeyDown(syncSpace.event, { platform: 'macos' });
    expect(syncRes.executed).toBe(true);
    expect(toggleCalls).toBe(4);
    expect(reentrantPromises).toHaveLength(1);
    const reentrantRes = await reentrantPromises[0];
    expect(reentrantRes.resolution.outcome).toBe('in_flight');
    expect(reentrantRes.executed).toBe(false);
    expect(focus.isActionInFlight('working_copy.toggle_stage_selected')).toBe(false);

    // 7. 异步处理器抛错后必须可靠释放 in-flight 互斥锁并回传结构化 handler_error
    focus.registerActionHandler('working_copy.toggle_stage_selected', async () => {
      toggleCalls += 1;
      throw new Error('simulated stage failure');
    });
    const failingSpace = createKeyEvent({ key: ' ', code: 'Space' });
    const failingRes = await focus.handleKeyDown(failingSpace.event, { platform: 'macos' });
    expect(failingRes.executed).toBe(false);
    expect(failingRes.handlerInvoked).toBe(true);
    expect(failingRes.dispatchResult?.reason).toBe('handler_error');
    expect(focus.isActionInFlight('working_copy.toggle_stage_selected')).toBe(false);
  });

  it('Space 与双端 Stage All（macOS Cmd+Shift+E / Windows Ctrl+Shift+A）遵守作用域、前提条件与平台隔离', async () => {
    const testWaves = ['10B.3', '10C.1'] as const;
    const actions = createTestActionsStoreWithWaves(testWaves);
    const focus = createFocusStore({
      actions,
      deliveredWaves: [...CURRENT_DELIVERED_WAVES, ...testWaves],
    });

    // 无仓时 Space 被禁用
    focus.setScope('file_list');
    focus.setSelectedFilePaths(['src/a.ts']);
    const noRepoRes = await focus.dispatchKeyboardAction('Space', { platform: 'macos' });
    expect(noRepoRes.resolution.outcome).toBe('disabled');
    expect(noRepoRes.resolution.reason).toBe('no_repo');

    // 加载仓库但未选中文件
    focus.syncFromRepoSnapshot(makeRepoSnapshot());
    focus.setSelectedFilePaths([]);
    const noSelRes = await focus.dispatchKeyboardAction('Space', { platform: 'macos' });
    expect(noSelRes.resolution.outcome).toBe('disabled');
    expect(noSelRes.resolution.reason).toBe('no_selection');

    // 忙碌态禁用 Space
    focus.setSelectedFilePaths(['src/stores/focus.svelte.ts']);
    focus.setBusy(true);
    const busyRes = await focus.dispatchKeyboardAction('Space', { platform: 'macos' });
    expect(busyRes.resolution.outcome).toBe('disabled');
    expect(busyRes.resolution.reason).toBe('busy');
    focus.setBusy(false);

    // sidebar / diff_viewer 作用域不触发 Space
    focus.setScope('sidebar');
    expect(
      (await focus.dispatchKeyboardAction('Space', { platform: 'macos' })).resolution.outcome,
    ).toBe('scope_mismatch');
    focus.setScope('diff_viewer');
    expect(
      (await focus.dispatchKeyboardAction('Space', { platform: 'macos' })).resolution.outcome,
    ).toBe('scope_mismatch');

    // 纯函数模式验证 working_copy -> file_list 映射选项
    const mapped = resolveKeyboardAction(
      'Space',
      focus.buildActionContext({ focusScope: 'working_copy', hasSelection: true }),
      {
        platform: 'macos',
        deliveredWaves: ['10P', '10B.3'],
        capabilities: focus.actionCapabilities,
        mapWorkingCopyToFileList: true,
      },
    );
    expect(mapped.outcome).toBe('execute');
    expect(mapped.actionId).toBe('working_copy.toggle_stage_selected');

    // 未注册处理器时，Stage All 绝不调用 preventDefault
    focus.setScope('working_copy');
    const unregisteredEvent = createKeyEvent({
      key: 'e',
      code: 'KeyE',
      metaKey: true,
      shiftKey: true,
    });
    const unregisteredRes = await focus.handleKeyDown(unregisteredEvent.event, {
      platform: 'macos',
    });
    expect(unregisteredRes.resolution.outcome).toBe('execute');
    expect(unregisteredRes.executed).toBe(false);
    expect(unregisteredEvent.wasPrevented()).toBe(false);

    // 注册处理器后，macOS Cmd+Shift+E 与 Windows Ctrl+Shift+A 分别成功触发
    let stageAllExecutions = 0;
    focus.registerActionHandler('working_copy.stage_all', () => {
      stageAllExecutions += 1;
    });

    const macEvent = createKeyEvent({
      key: 'e',
      code: 'KeyE',
      metaKey: true,
      shiftKey: true,
    });
    const macRes = await focus.handleKeyDown(macEvent.event, { platform: 'macos' });
    expect(macRes.executed).toBe(true);
    expect(macEvent.wasPrevented()).toBe(true);

    const winEvent = createKeyEvent({
      key: 'a',
      code: 'KeyA',
      ctrlKey: true,
      shiftKey: true,
    });
    const winRes = await focus.handleKeyDown(winEvent.event, { platform: 'windows' });
    expect(winRes.executed).toBe(true);
    expect(winEvent.wasPrevented()).toBe(true);
    expect(stageAllExecutions).toBe(2);

    // 平台键位隔离：Windows 下 Alt+Shift+A 归属 Quick Actions 而非 Stage All
    const winQuickActions = focus.resolveKeyboardAction(
      { key: 'a', code: 'KeyA', altKey: true, shiftKey: true },
      { platform: 'windows', deliveredWaves: 'all' },
    );
    expect(winQuickActions.actionId).toBe('app.quick_actions');

    // 无未暂存变更时禁用 Stage All
    focus.setRepoState({ hasUnstagedChanges: false });
    const noUnstaged = await focus.dispatchKeyboardAction('Cmd+Shift+E', {
      platform: 'macos',
    });
    expect(noUnstaged.resolution.outcome).toBe('disabled');
    expect(noUnstaged.resolution.reason).toBe('no_unstaged_changes');
  });
});

describe('10B.3 严格 edit.copy 作用域与独立引用/路径复制（P1-25）', () => {
  it('严格对齐 src/lib/actions.ts 的 edit.copy 作用域（仅 text_input / diff_viewer / commit_list），绝不扩大至侧栏或文件列表', () => {
    const actions = createActionsStore();
    const focus = createFocusStore({ actions });

    const branchSelection = {
      id: 'branch:feature/auth/login',
      section: 'branches' as const,
      kind: 'branch' as const,
      label: 'login',
      fullName: 'feature/auth/login',
      copyText: 'feature/auth/login',
    };
    const workingCopySelection = {
      id: 'workspace:working_copy',
      section: 'workspace' as const,
      kind: 'workspace' as const,
      label: 'Working Copy',
      fullName: 'Working Copy',
      copyText: '',
    };

    focus.setSelectedText('feat: align copy scope with frozen actions.ts');
    focus.setSelectedFilePaths(['src/stores/focus.svelte.ts']);
    focus.setSelectedDiffLines(['+export function createFocusStore() {', '-// old line']);
    focus.setSelectedCommitDetailsText('commit 0123456789abcdef\nAuthor: Turret');
    focus.setSelectedSidebarItem(branchSelection);

    // 1. 文本输入态 -> text_selection（nativeFirst: true）
    focus.enterTextInput('composer');
    expect(focus.resolveCopyTarget()).toEqual({
      kind: 'text_selection',
      value: 'feat: align copy scope with frozen actions.ts',
      nativeFirst: true,
    });

    // 2. Diff 检视区 -> diff_lines
    focus.setScope('diff_viewer');
    expect(focus.resolveCopyTarget()).toEqual({
      kind: 'diff_lines',
      value: '+export function createFocusStore() {\n-// old line',
      items: ['+export function createFocusStore() {', '-// old line'],
      nativeFirst: false,
    });
    expect(
      focus.resolveKeyboardAction(
        { key: 'c', code: 'KeyC', metaKey: true },
        { platform: 'macos' },
      ).outcome,
    ).toBe('execute');

    // 3. Commit 列表/详情区 -> commit_details
    focus.setScope('commit_list');
    expect(focus.resolveCopyTarget()).toEqual({
      kind: 'commit_details',
      value: 'commit 0123456789abcdef\nAuthor: Turret',
      nativeFirst: false,
    });
    expect(
      focus.resolveKeyboardAction(
        { key: 'c', code: 'KeyC', ctrlKey: true },
        { platform: 'windows' },
      ).outcome,
    ).toBe('execute');

    // 4. 侧边栏与文件列表绝不越界接管 edit.copy
    focus.setScope('sidebar');
    expect(focus.resolveCopyTarget()).toEqual({
      kind: 'none',
      value: '',
      nativeFirst: false,
    });
    expect(
      focus.resolveKeyboardAction(
        { key: 'c', code: 'KeyC', metaKey: true },
        { platform: 'macos' },
      ).outcome,
    ).toBe('scope_mismatch');

    focus.setScope('file_list');
    expect(focus.resolveCopyTarget()).toEqual({
      kind: 'none',
      value: '',
      nativeFirst: false,
    });
    expect(
      focus.resolveKeyboardAction(
        { key: 'c', code: 'KeyC', metaKey: true },
        { platform: 'macos' },
      ).outcome,
    ).toBe('scope_mismatch');

    focus.setScope('working_copy');
    expect(focus.resolveCopyTarget()).toEqual({
      kind: 'none',
      value: '',
      nativeFirst: false,
    });

    // 5. 独立的显式路径/引用名复制辅助：仅接受真实 Git 引用、拒绝 Working Copy、且绝不篡改当前选中状态
    expect(resolveExplicitFilePathsCopy(['src/a.ts', 'src/b.ts'])).toBe(
      'src/a.ts\nsrc/b.ts',
    );
    expect(focus.getExplicitCopyableFilePaths()).toBe('src/stores/focus.svelte.ts');
    expect(resolveExplicitSidebarRefCopy(workingCopySelection)).toBeNull();
    expect(resolveExplicitSidebarRefCopy(branchSelection)).toBe('feature/auth/login');

    // 显式查询其他分支节点的复制文本时，绝不篡改当前 selectedSidebarItem
    const otherBranch = toSidebarSelectionItem({
      id: 'branch:develop',
      section: 'branches',
      kind: 'branch',
      label: 'develop',
      fullName: 'develop',
      copyText: 'develop',
      depth: 0,
      parentId: 'section:branches',
      expandable: false,
      expanded: false,
      selectable: true,
      disabled: false,
    });
    expect(focus.getExplicitCopyableSidebarRef(otherBranch)).toBe('develop');
    expect(focus.selectedSidebarItem).toEqual(branchSelection);
  });
});
