// UI-2（侧栏与分支树）专项单元测试
//
// 覆盖：
// 1. 侧栏分组收拢、折叠含 HEAD / 分离头指示、默认不渲染重复 Bookmarks 栏；
// 2. 斜杠层级树（如 feature/auth/login、origin/release/v1）及含 HEAD 文件夹折叠指示（不误触切换、不丢失选中态）；
// 3. 严格区分「当前 HEAD」与「正在浏览 Selected」以及单击 BrowseHistory vs 双击 / 右键 Checkout；
// 4. 本地 main vs 远端 origin/main vs 分离头（Detached HEAD 不显示跟踪差值、不误标本地分支为 HEAD）；
// 5. 上下游差值（ahead/behind）、工作区与 HEAD 脏标记、右键菜单方向文案/跨实例互斥/窗口边界钳位与键盘可达性（roving tabindex / 方向键 / Space / Esc）；
// 6. 深浅主题视觉 Token 与 900px 窄窗防裁切布局样式约束。

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { render } from 'svelte/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { HeadKind } from '$lib/ipc';
import type { RefEntry, RefTreeSnapshot } from '$lib/ipc_m11';
import {
  buildBranchTree,
  createFocusStore,
  flattenVisibleSidebarNodes,
  resolveSidebarKeyAction,
  type FocusStore,
} from '$stores/focus.svelte';
import { buildSidebarBranches } from '../../src/app/shell-projections';
import {
  buildDetachedHeadContextMenuItems,
  resolveSidebarDetachedHeadInfo,
  sanitizeRefEntriesForDisplay,
} from '../../src/components/sidebar/detached-head-model';
import {
  buildBranchContextMenuItems,
  resolveContextMenuRoleBadge,
} from '../../src/components/sidebar/branches-model';
import {
  computeBranchContextMenuPosition,
  computeBranchContextMenuPositionStyle,
  estimateBranchContextMenuSize,
} from '../../src/components/sidebar/branches-menu';
import { flattenVisibleRefTreeNodes } from '../../src/components/sidebar/ref-tree-flatten';
import {
  formatRefAheadBehind,
  formatRefRowAriaLabel,
  resolveEffectiveRefTreeSelectedId,
} from '../../src/components/sidebar/ref-tree-format';
import { resolveRefTreeKeyAction } from '../../src/components/sidebar/ref-tree-navigation';
import { buildSidebarSectionEntries } from '../../src/components/sidebar/sidebar-model';
import type { BranchSelectionEvent } from '../../src/components/sidebar/branches-types';
import Sidebar from '../../src/components/sidebar/Sidebar.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  makeSnapshot,
  mount,
  unmount,
} from '../ui/a-shared';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, '0');
}

function makeUi2RefTree(overrides: Partial<RefTreeSnapshot> = {}): RefTreeSnapshot {
  const localBranches: RefEntry[] = [
    {
      fullName: 'refs/heads/main',
      shortName: 'main',
      kind: 'LocalBranch',
      targetOid: makeOid(1),
      isHead: true,
      upstreamFullName: 'refs/remotes/origin/main',
      aheadBehind: { ahead: 2, behind: 1, diverged: true },
      remoteName: null,
    },
    {
      fullName: 'refs/heads/feature/auth/login',
      shortName: 'feature/auth/login',
      kind: 'LocalBranch',
      targetOid: makeOid(2),
      isHead: false,
      upstreamFullName: 'refs/remotes/origin/feature/auth/login',
      aheadBehind: { ahead: 3, behind: 0, diverged: false },
      remoteName: null,
    },
    {
      fullName: 'refs/heads/feature/auth/oauth',
      shortName: 'feature/auth/oauth',
      kind: 'LocalBranch',
      targetOid: makeOid(3),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
    },
  ];

  const remoteBranches: RefEntry[] = [
    {
      fullName: 'refs/remotes/origin/main',
      shortName: 'origin/main',
      kind: 'RemoteBranch',
      targetOid: makeOid(10),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: 'origin',
    },
    {
      fullName: 'refs/remotes/origin/release/v1',
      shortName: 'origin/release/v1',
      kind: 'RemoteBranch',
      targetOid: makeOid(11),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: 'origin',
    },
    {
      fullName: 'refs/remotes/upstream/main',
      shortName: 'upstream/main',
      kind: 'RemoteBranch',
      targetOid: makeOid(12),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: 'upstream',
    },
  ];

  const tags: RefEntry[] = [
    {
      fullName: 'refs/tags/v1.0.0',
      shortName: 'v1.0.0',
      kind: 'Tag',
      targetOid: makeOid(20),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
    },
  ];

  return {
    repoId: 'repo-ui2-unit',
    stateVersion: 4,
    headRef: 'refs/heads/main',
    headOid: makeOid(1),
    dirty: true,
    lastFetchTimestampMs: 1_735_000_000_000,
    localBranches,
    remoteBranches,
    tags,
    ...overrides,
  };
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe('UI-2 · 侧栏分组、斜杠层级与含 HEAD 折叠指示', () => {
  it('构建本地与远端多级斜杠树，并向上冒泡 hasHead 以支持折叠态醒目提示', () => {
    const snapWithNestedHead = makeUi2RefTree({
      headRef: 'refs/heads/feature/auth/login',
      headOid: makeOid(2),
      localBranches: makeUi2RefTree().localBranches.map((entry) => ({
        ...entry,
        isHead: entry.shortName === 'feature/auth/login',
      })),
    });

    // 1. RefTree 模式：折叠 feature/auth 与顶层 feature 均携带 hasHead=true 与中文提示 title
    const collapsedAuth = flattenVisibleRefTreeNodes({
      mode: 'local',
      snapshot: snapWithNestedHead,
      collapsedIds: ['folder:local:feature/auth'],
    });
    const authFolder = collapsedAuth.find((n) => n.id === 'folder:local:feature/auth');
    expect(authFolder).toBeDefined();
    expect(authFolder?.expanded).toBe(false);
    expect(authFolder?.hasHead).toBe(true);
    expect(authFolder?.title).toContain('包含当前 HEAD 分支');

    const collapsedFeature = flattenVisibleRefTreeNodes({
      mode: 'local',
      snapshot: snapWithNestedHead,
      collapsedIds: ['folder:local:feature'],
    });
    const featureFolder = collapsedFeature.find((n) => n.id === 'folder:local:feature');
    expect(featureFolder?.expanded).toBe(false);
    expect(featureFolder?.hasHead).toBe(true);
    expect(featureFolder?.title).toContain('包含当前 HEAD 分支');

    // 2. 远端按 remoteName 分组再按斜杠建目录（origin/release/v1）
    const remoteNodes = flattenVisibleRefTreeNodes({
      mode: 'remote',
      snapshot: snapWithNestedHead,
    });
    expect(remoteNodes.map((n) => `${n.kind}:${n.depth}:${n.label}`)).toEqual([
      'remote_group:0:origin',
      'ref:1:main',
      'folder:1:release',
      'ref:2:v1',
      'remote_group:0:upstream',
      'ref:1:main',
    ]);
    const originMainNode = remoteNodes.find((n) => n.id === 'refs/remotes/origin/main');
    expect(originMainNode?.title).toBe('远端分支 · origin/main');

    // 3. 降级 focus/sidebar-tree.ts 同样向上冒泡 hasHead
    const fallbackTree = buildBranchTree([
      { name: 'main', isHead: false },
      { name: 'feature/auth/login', isHead: true },
    ]);
    const fallbackFeature = fallbackTree.find((n) => n.kind === 'folder' && n.name === 'feature');
    expect(fallbackFeature?.kind).toBe('folder');
    if (fallbackFeature?.kind === 'folder') {
      expect(fallbackFeature.hasHead).toBe(true);
    }

    // 4. 分区条目汇总 refTree 真实计数与 HEAD 归属
    const visible = flattenVisibleSidebarNodes({
      workingCopyChangeCount: 2,
      collapsedIds: ['section:branches'],
    });
    const sections = buildSidebarSectionEntries(visible, {
      refTree: snapWithNestedHead,
      isDetachedHead: false,
    });
    const branchesSection = sections.find((s) => s.sectionId === 'branches');
    const remotesSection = sections.find((s) => s.sectionId === 'remotes');
    const tagsSection = sections.find((s) => s.sectionId === 'tags');
    expect(branchesSection?.displayCount).toBe(3);
    expect(branchesSection?.containsHead).toBe(true);
    expect(branchesSection?.containsDetachedHead).toBe(false);
    expect(remotesSection?.displayCount).toBe(2);
    expect(tagsSection?.displayCount).toBe(1);
  });

  it('挂载真实 Sidebar.svelte：默认不渲染重复 Bookmarks 入口；折叠含 HEAD 目录与分支分区展示明确可见指示且不触发切换', async () => {
    const nestedHeadSnap = makeUi2RefTree({
      headRef: 'refs/heads/feature/auth/login',
      headOid: makeOid(2),
      localBranches: makeUi2RefTree().localBranches.map((entry) => ({
        ...entry,
        isHead: entry.shortName === 'feature/auth/login',
      })),
    });

    const onBrowseRef = vi.fn<(event: BranchSelectionEvent) => void>();
    const onCheckoutRef = vi.fn<(event: BranchSelectionEvent) => void>();
    const isolatedFocus = createFocusStore();

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientSidebar = await compileClientSvelteComponent<{
        refTree?: RefTreeSnapshot | null;
        headKind?: HeadKind | null;
        headOid?: string | null;
        headBranch?: string | null;
        selectedRef?: string | null;
        workingCopyChangeCount?: number;
        branchesDirty?: boolean;
        focus?: FocusStore;
        onBrowseRef?: (event: BranchSelectionEvent) => void;
        onCheckoutRef?: (event: BranchSelectionEvent) => void;
      }>('src/components/sidebar/Sidebar.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientSidebar, {
        target: root,
        renderer: host.renderer,
        props: {
          refTree: nestedHeadSnap,
          headKind: 'Normal',
          headOid: makeOid(2),
          headBranch: 'feature/auth/login',
          selectedRef: 'refs/heads/feature/auth/oauth',
          workingCopyChangeCount: 3,
          branchesDirty: true,
          focus: isolatedFocus,
          onBrowseRef,
          onCheckoutRef,
        },
      });
      flushSync();

      // 收拢导航：默认不重复渲染顶部 Bookmarks 栏
      expect(host.findByTestId(root, 'sidebar-bookmarks-bar')).toBeNull();
      expect(host.findByTestId(root, 'sidebar-item-bookmarks')).toBeNull();

      // 工作区脏标记（非颜色依赖）与未提交数量角标同时可见
      const wcRow = host.findByTestId(root, 'sidebar-item-working-copy')!;
      expect(wcRow.getAttribute('data-dirty')).toBe('true');
      expect(host.findByTestId(root, 'working-copy-dirty-indicator')).not.toBeNull();
      expect(host.getTextContent(host.findByTestId(root, 'working-copy-badge')!).trim()).toBe('3');

      // 当前 HEAD（login）与正在浏览（oauth）同时清晰区分
      const loginRow = host.findByTestId(root, 'branches-tree-branch-feature/auth/login')!;
      const oauthRow = host.findByTestId(root, 'branches-tree-branch-feature/auth/oauth')!;
      expect(loginRow.getAttribute('data-head')).toBe('true');
      expect(loginRow.getAttribute('aria-selected')).toBe('false');
      expect(loginRow.getAttribute('data-dirty')).toBe('true');
      expect(oauthRow.getAttribute('aria-selected')).toBe('true');
      expect(oauthRow.getAttribute('data-browsing')).toBe('true');
      expect(oauthRow.getAttribute('data-head')).toBeNull();

      // 折叠 feature/auth 文件夹：不触发 browse 或 checkout，且显示可见 HEAD 指示徽标
      const authFolder = host.findByTestId(root, 'branches-tree-folder-feature/auth')!;
      host.dispatchEvent(authFolder, 'click');
      flushSync();

      expect(onBrowseRef).not.toHaveBeenCalled();
      expect(onCheckoutRef).not.toHaveBeenCalled();
      expect(authFolder.getAttribute('aria-expanded')).toBe('false');
      expect(authFolder.getAttribute('data-contains-head')).toBe('true');
      const folderHeadBadge = host.findByTestId(root, 'branches-tree-folder-head-indicator');
      expect(folderHeadBadge).not.toBeNull();
      expect(host.getTextContent(folderHeadBadge!)).toContain('HEAD');

      // 再次展开 feature/auth：原正在浏览选中态（oauth）与 HEAD（login）完好恢复
      host.dispatchEvent(authFolder, 'click');
      flushSync();
      expect(
        host.findByTestId(root, 'branches-tree-branch-feature/auth/oauth')?.getAttribute(
          'aria-selected',
        ),
      ).toBe('true');
      expect(
        host.findByTestId(root, 'branches-tree-branch-feature/auth/login')?.getAttribute(
          'data-head',
        ),
      ).toBe('true');

      // 折叠整个 BRANCHES 分区：分区标题展示折叠含 HEAD 指示
      const branchesToggle = host.findByTestId(root, 'sidebar-section-toggle-branches')!;
      host.dispatchEvent(branchesToggle, 'click');
      flushSync();
      expect(branchesToggle.getAttribute('aria-expanded')).toBe('false');
      expect(branchesToggle.getAttribute('data-contains-head')).toBe('true');
      const sectionHeadBadge = host.findByTestId(
        root,
        'sidebar-section-head-indicator-branches',
      );
      expect(sectionHeadBadge).not.toBeNull();
      expect(host.getTextContent(sectionHeadBadge!)).toContain('HEAD');
      expect(onCheckoutRef).not.toHaveBeenCalled();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

describe('UI-2 · 本地 main vs 远端 origin/main vs 分离头（Detached HEAD）严格隔离', () => {
  it('裸短名 "main" 绝不误匹配远端 origin/main，且远端/标签绝不渲染虚假跟踪差值或 HEAD', () => {
    const snap = makeUi2RefTree({
      remoteBranches: [
        {
          fullName: 'refs/remotes/origin/main',
          shortName: 'main', // 故意构造未规范化短名与异常脏字段
          kind: 'RemoteBranch',
          targetOid: makeOid(10),
          isHead: true,
          upstreamFullName: null,
          aheadBehind: { ahead: 9, behind: 4, diverged: true },
          remoteName: 'origin',
        },
      ],
    });

    const remoteVisible = flattenVisibleRefTreeNodes({
      mode: 'remote',
      snapshot: snap,
    });

    // 1. 远端条目经消毒后绝不带 isHead 与 aheadBehind
    const originMain = remoteVisible.find((n) => n.id === 'refs/remotes/origin/main')!;
    expect(originMain).toBeDefined();
    expect(originMain.hasHead).toBe(false);
    expect(originMain.entry?.isHead).toBe(false);
    expect(originMain.entry?.aheadBehind).toBeNull();

    // 2. 传入裸本地短名 "main" 时绝不误选中远端 origin/main；仅 "origin/main" 或完整引用可命中
    expect(
      resolveEffectiveRefTreeSelectedId({
        controlledSelectedRef: 'main',
        uncontrolledSelectedRef: null,
        visibleNodes: remoteVisible,
      }),
    ).toBeNull();
    expect(
      resolveEffectiveRefTreeSelectedId({
        controlledSelectedRef: 'origin/main',
        uncontrolledSelectedRef: null,
        visibleNodes: remoteVisible,
      }),
    ).toBe('refs/remotes/origin/main');
    expect(
      resolveEffectiveRefTreeSelectedId({
        controlledSelectedRef: 'refs/remotes/origin/main',
        uncontrolledSelectedRef: null,
        visibleNodes: remoteVisible,
      }),
    ).toBe('refs/remotes/origin/main');

    // 3. 无障碍标签清晰区分本地分支与远端分支
    const localVisible = flattenVisibleRefTreeNodes({ mode: 'local', snapshot: snap });
    const localMain = localVisible.find((n) => n.id === 'refs/heads/main')!;
    const localAria = formatRefRowAriaLabel(localMain, {
      isSelected: false,
      effectiveDirty: true,
      delta: formatRefAheadBehind(localMain.entry?.aheadBehind),
    });
    const remoteAria = formatRefRowAriaLabel(originMain, {
      isSelected: true,
      effectiveDirty: true,
      delta: null,
    });
    expect(localAria).toContain('本地分支 main');
    expect(localAria).toContain('当前检出 HEAD');
    expect(localAria).toContain('工作区有未提交改动');
    expect(localAria).toContain('领先 2 个提交');
    expect(remoteAria).toContain('远端分支 origin/main');
    expect(remoteAria).toContain('正在浏览');
    expect(remoteAria).not.toContain('HEAD');
  });

  it('分离头（Detached HEAD）模型、条目消毒与 SidebarDetachedHead：展示 detached @ shortOid、无上游差值、不误标本地分支', async () => {
    const detachedOid = 'deadbeef1234567890abcdef1234567890abcdef';
    // 故意在本地分支中保留一个陈旧的 isHead: true，验证分离头态前端强行防误标
    const staleDetachedSnap = makeUi2RefTree({
      headRef: null,
      headOid: detachedOid,
      dirty: true,
    });

    const info = resolveSidebarDetachedHeadInfo({
      headKind: 'Detached',
      headOid: detachedOid,
      snapshot: staleDetachedSnap,
      canCreateBranchAtHead: true,
    });
    expect(info).toEqual({
      isDetached: true,
      fullOid: detachedOid,
      shortOid: 'deadbee',
      label: 'HEAD (detached @ deadbee)',
      ariaLabel:
        '当前处于分离头状态（Detached HEAD @ deadbee），未检出任何本地分支，无上游跟踪关系',
      canCreateBranch: true,
    });

    // 消毒后所有本地分支 isHead 全部为 false
    const sanitized = sanitizeRefEntriesForDisplay(staleDetachedSnap.localBranches, true);
    expect(sanitized.every((entry) => entry.isHead === false)).toBe(true);

    // 即使不显式传 headKind，当 snapshot.headRef===null 且 headOid 非空且无本地 isHead 时也能识别分离头
    const cleanDetachedSnap = makeUi2RefTree({
      headRef: null,
      headOid: detachedOid,
      localBranches: staleDetachedSnap.localBranches.map((entry) => ({
        ...entry,
        isHead: false,
      })),
    });
    expect(resolveSidebarDetachedHeadInfo({ snapshot: cleanDetachedSnap })?.shortOid).toBe(
      'deadbee',
    );

    // 分离头专属菜单：允许基于此分离头建分支，其余全部禁用并附中文原因
    const detachedMenuItems = buildDetachedHeadContextMenuItems(info!, {
      hasCreateBranchHandler: true,
    });
    const byId = new Map(detachedMenuItems.map((i) => [i.id, i]));
    expect(byId.get('new_branch_from')?.disabled).toBe(false);
    expect(byId.get('checkout')?.disabled).toBe(true);
    expect(byId.get('rename')?.disabled).toBe(true);
    expect(byId.get('rename')?.disabledReason).toContain('分离头');
    expect(byId.get('delete')?.disabled).toBe(true);
    expect(byId.get('delete')?.disabledReason).toContain('分离头');
    expect(byId.get('merge_into_current')?.disabled).toBe(true);
    expect(byId.get('rebase_current_onto')?.disabled).toBe(true);

    // 真实挂载 Sidebar.svelte 验证分离头呈现、右键菜单、建分支回调与本地分支无 HEAD 误标
    const onCreateBranchAtHead = vi.fn<(headOid: string) => void>();
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientSidebar = await compileClientSvelteComponent<{
        refTree?: RefTreeSnapshot | null;
        headKind?: HeadKind | null;
        headOid?: string | null;
        canCreateBranchAtHead?: boolean;
        onCreateBranchAtHead?: (headOid: string) => void;
      }>('src/components/sidebar/Sidebar.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientSidebar, {
        target: root,
        renderer: host.renderer,
        props: {
          refTree: staleDetachedSnap,
          headKind: 'Detached',
          headOid: detachedOid,
          canCreateBranchAtHead: true,
          onCreateBranchAtHead,
        },
      });
      flushSync();

      const detachedCard = host.findByTestId(root, 'sidebar-detached-head')!;
      expect(detachedCard).not.toBeNull();
      expect(detachedCard.getAttribute('data-detached-head')).toBe('true');
      expect(detachedCard.getAttribute('data-has-upstream')).toBe('false');
      const detachedLabel = host.findByTestId(root, 'sidebar-detached-head-label')!;
      expect(host.getTextContent(detachedLabel).trim()).toBe('deadbee');
      expect(host.getTextContent(detachedCard)).toContain('分离头');
      expect(detachedCard.getAttribute('aria-label')).toContain('Detached HEAD @ deadbee');
      expect(detachedCard.getAttribute('title')).toContain('HEAD (detached @ deadbee)');
      // 分离头卡片内部绝不渲染任何同步差值徽标
      expect(detachedCard.querySelector('[data-testid*="sync-badge"]')).toBeNull();
      expect(detachedCard.querySelector('[data-testid*="ahead-badge"]')).toBeNull();

      // 本地分支区绝不把 main 或任何分支标为 HEAD
      expect(host.findByTestId(root, 'branches-tree-head-indicator')).toBeNull();
      expect(
        host.findByTestId(root, 'branches-tree-branch-main')?.getAttribute('data-head'),
      ).toBeNull();

      // 右键分离头触发器 -> 展示分离头角色菜单 -> 点击「基于当前分离头创建分支…」触发回调
      const triggerBtn = host.findByTestId(root, 'sidebar-detached-head-trigger')!;
      host.dispatchEvent(triggerBtn, 'contextmenu', { clientX: 60, clientY: 90 });
      flushSync();
      const menu = host.findByTestId(root, 'branch-context-menu')!;
      expect(menu).not.toBeNull();
      expect(menu.getAttribute('data-menu-role')).toBe('detached');
      expect(
        host.getTextContent(host.findByTestId(root, 'branch-context-role-badge')!),
      ).toContain('分离头');
      expect(host.findByTestId(root, 'branch-context-action-delete')!.disabled).toBe(true);

      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-new_branch_from')!,
        'click',
      );
      flushSync();
      expect(onCreateBranchAtHead).toHaveBeenCalledTimes(1);
      expect(onCreateBranchAtHead).toHaveBeenCalledWith(detachedOid);

      // 快捷「建分支」按钮同样回传完整 OID
      host.dispatchEvent(
        host.findByTestId(root, 'sidebar-detached-head-create-branch')!,
        'click',
      );
      flushSync();
      expect(onCreateBranchAtHead).toHaveBeenCalledTimes(2);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

describe('UI-2 · 右键菜单方向文案、边缘钳位、键盘 Space/Esc 与主题/900px 样式约束', () => {
  it('右键菜单按当前 HEAD 角色清晰表达合并与变基方向，Unborn 态禁用合并与变基，菜单坐标在 900px 窗口内正确钳位', () => {
    const snap = makeUi2RefTree();
    const featureEntry = snap.localBranches[1]; // feature/auth/login
    const remoteEntry = snap.remoteBranches[0]; // origin/main

    // 1. 正常本地分支 main 上下文
    const normalItems = buildBranchContextMenuItems(featureEntry, {
      currentHeadKind: 'Normal',
      currentHeadBranch: 'main',
    });
    const normalById = new Map(normalItems.map((i) => [i.id, i]));
    expect(normalById.get('merge_into_current')?.description).toBe(
      '将 feature/auth/login 合入当前分支 main',
    );
    expect(normalById.get('rebase_current_onto')?.description).toBe(
      '将当前分支 main 的提交重放到 feature/auth/login 上',
    );

    // 2. 分离头上下文下合并/变基远端分支，明确写清作用于分离头
    const detachedTargetItems = buildBranchContextMenuItems(remoteEntry, {
      currentHeadKind: 'Detached',
      currentHeadOid: 'abcdef1234567890abcdef1234567890abcdef12',
    });
    const detachedById = new Map(detachedTargetItems.map((i) => [i.id, i]));
    expect(detachedById.get('merge_into_current')?.description).toBe(
      '将 origin/main 合入当前分离头（detached @ abcdef1）',
    );
    expect(detachedById.get('rebase_current_onto')?.description).toBe(
      '将当前分离头（detached @ abcdef1）的提交重放到 origin/main 上',
    );

    // 3. Unborn 仓禁用合并与变基并说明原因
    const unbornItems = buildBranchContextMenuItems(remoteEntry, {
      currentHeadKind: 'Unborn',
      currentHeadBranch: 'main',
    });
    const unbornById = new Map(unbornItems.map((i) => [i.id, i]));
    expect(unbornById.get('merge_into_current')?.disabled).toBe(true);
    expect(unbornById.get('merge_into_current')?.disabledReason).toContain('首个提交');
    expect(unbornById.get('rebase_current_onto')?.disabled).toBe(true);
    expect(unbornById.get('rebase_current_onto')?.disabledReason).toContain('首个提交');

    // 4. 菜单头部角色徽标精确区分本地/远端/标签/分离头
    expect(resolveContextMenuRoleBadge(featureEntry, false)).toEqual({
      role: 'local',
      label: '本地',
    });
    expect(resolveContextMenuRoleBadge(remoteEntry, false)).toEqual({
      role: 'remote',
      label: '远端',
    });
    expect(resolveContextMenuRoleBadge(snap.tags[0], false)).toEqual({
      role: 'tag',
      label: '标签',
    });
    expect(resolveContextMenuRoleBadge(featureEntry, true)).toEqual({
      role: 'detached',
      label: '分离头',
    });

    // 5. P1-01：900×600 下半屏与 1280×800 底部触发 7 项多行远端菜单时向上/向左翻转并严格钳位在视口安全边距内
    const remoteMenuItems = buildBranchContextMenuItems(remoteEntry, {
      currentHeadKind: 'Normal',
      currentHeadBranch: 'main',
    });
    expect(remoteMenuItems).toHaveLength(7);

    // 900×600 下半屏（clientY = 480 与 560）+ 靠近右边界（clientX = 880），结合窄窗 7 项实际尺寸 244×375
    const narrowBottom480 = computeBranchContextMenuPosition(
      {
        entry: remoteEntry,
        triggerNodeId: remoteEntry.fullName,
        clientX: 70,
        clientY: 480,
      },
      {
        items: remoteMenuItems,
        measuredWidth: 244,
        measuredHeight: 375,
        viewportWidth: 900,
        viewportHeight: 600,
      },
    )!;
    expect(narrowBottom480.left).toBeGreaterThanOrEqual(8);
    expect(narrowBottom480.top).toBeGreaterThanOrEqual(8);
    expect(narrowBottom480.left + narrowBottom480.width).toBeLessThanOrEqual(900 - 8);
    expect(narrowBottom480.top + narrowBottom480.height).toBeLessThanOrEqual(600 - 8);
    expect(narrowBottom480.flippedY).toBe(true);

    const narrowBottom560 = computeBranchContextMenuPosition(
      {
        entry: remoteEntry,
        triggerNodeId: remoteEntry.fullName,
        clientX: 880,
        clientY: 560,
      },
      {
        items: remoteMenuItems,
        measuredWidth: 244,
        measuredHeight: 375,
        viewportWidth: 900,
        viewportHeight: 600,
      },
    )!;
    expect(narrowBottom560.left).toBeGreaterThanOrEqual(8);
    expect(narrowBottom560.top).toBeGreaterThanOrEqual(8);
    expect(narrowBottom560.left + narrowBottom560.width).toBeLessThanOrEqual(900 - 8);
    expect(narrowBottom560.top + narrowBottom560.height).toBeLessThanOrEqual(600 - 8);
    expect(narrowBottom560.flippedX).toBe(true);
    expect(narrowBottom560.flippedY).toBe(true);

    // 1280×800 底部（clientY = 720）+ 7 项常规宽菜单 280×375
    const regularBottom720 = computeBranchContextMenuPosition(
      {
        entry: remoteEntry,
        triggerNodeId: remoteEntry.fullName,
        clientX: 1180,
        clientY: 720,
      },
      {
        items: remoteMenuItems,
        measuredWidth: 280,
        measuredHeight: 375,
        viewportWidth: 1280,
        viewportHeight: 800,
      },
    )!;
    expect(regularBottom720.left).toBeGreaterThanOrEqual(8);
    expect(regularBottom720.top).toBeGreaterThanOrEqual(8);
    expect(regularBottom720.left + regularBottom720.width).toBeLessThanOrEqual(1280 - 8);
    expect(regularBottom720.top + regularBottom720.height).toBeLessThanOrEqual(800 - 8);

    // 未传入实测宽高时，依据 7 项多行说明的保守估算同样把 900×600 下半屏钳位在视口内
    const estimatedNarrow = estimateBranchContextMenuSize({ items: remoteMenuItems }, 900);
    expect(estimatedNarrow.width).toBe(244);
    expect(estimatedNarrow.height).toBeGreaterThanOrEqual(350);

    const originalWindow = globalThis.window;
    vi.stubGlobal('window', { innerWidth: 900, innerHeight: 600 });
    try {
      const clampedStyle = computeBranchContextMenuPositionStyle(
        {
          entry: remoteEntry,
          triggerNodeId: remoteEntry.fullName,
          clientX: 880,
          clientY: 590,
        },
        { items: remoteMenuItems },
      );
      expect(clampedStyle).toBeDefined();
      const match = /left:\s*(\d+)px;\s*top:\s*(\d+)px;/.exec(clampedStyle ?? '');
      expect(match).not.toBeNull();
      const leftPx = Number(match?.[1]);
      const topPx = Number(match?.[2]);
      expect(leftPx).toBeGreaterThanOrEqual(8);
      expect(topPx).toBeGreaterThanOrEqual(8);
      expect(leftPx + 244).toBeLessThanOrEqual(900 - 8);
      expect(topPx + 375).toBeLessThanOrEqual(600 - 8);
    } finally {
      vi.stubGlobal('window', originalWindow);
    }

    // 6. RefTree 键盘 Space：目录切换折叠、叶子仅触发 BrowseHistory 绝不 Checkout
    const nodes = flattenVisibleRefTreeNodes({ mode: 'local', snapshot: snap });
    expect(
      resolveRefTreeKeyAction(nodes, 'folder:local:feature', { key: ' ', code: 'Space' }),
    ).toEqual({ type: 'toggle', nodeId: 'folder:local:feature' });
    const spaceLeaf = resolveRefTreeKeyAction(nodes, 'refs/heads/feature/auth/login', {
      key: ' ',
      code: 'Space',
    });
    expect(spaceLeaf.type).toBe('select');
    if (spaceLeaf.type === 'select') {
      expect(spaceLeaf.intent).toBe('BrowseHistory');
    }
  });

  it('P1-01：挂载 Sidebar.svelte 验证 BranchContextMenu 在 900×600 下半屏与 1280×800 底部读取实测宽高重钳位，且全部 7 项可达', async () => {
    const snap = makeUi2RefTree();
    const onMergeIntoCurrent = vi.fn<(entry: RefEntry) => void>();
    const onRebaseCurrentOnto = vi.fn<(entry: RefEntry) => void>();

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientSidebar = await compileClientSvelteComponent<{
        refTree?: RefTreeSnapshot | null;
        headKind?: HeadKind | null;
        headOid?: string | null;
        headBranch?: string | null;
        onMergeIntoCurrent?: (entry: RefEntry) => void;
        onRebaseCurrentOnto?: (entry: RefEntry) => void;
      }>('src/components/sidebar/Sidebar.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientSidebar, {
        target: root,
        renderer: host.renderer,
        props: {
          refTree: snap,
          headKind: 'Normal',
          headOid: makeOid(1),
          headBranch: 'main',
          onMergeIntoCurrent,
          onRebaseCurrentOnto,
        },
      });
      flushSync();

      const parsePosition = (styleText: string | null): { left: number; top: number } => {
        const match = /left:\s*(\d+)px;\s*top:\s*(\d+)px;/.exec(styleText ?? '');
        expect(match, `Unexpected menu position style: ${styleText}`).not.toBeNull();
        return { left: Number(match?.[1]), top: Number(match?.[2]) };
      };

      // 场景 A：900×600 下半屏（clientY = 520）右键 7 项远端分支 origin/release/v1
      Object.assign(window, { innerWidth: 900, innerHeight: 600 });
      const remoteRow = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/release/v1',
      )!;
      host.dispatchEvent(remoteRow, 'contextmenu', { clientX: 80, clientY: 520 });
      flushSync();

      const menu900 = host.findByTestId(root, 'branch-context-menu')!;
      expect(menu900).not.toBeNull();
      // 模拟真实渲染尺寸（窄窗 244×375）并触发视口校准
      menu900.clientWidth = 244;
      menu900.clientHeight = 375;
      host.dispatchWindowEvent('resize', {});
      await flushMicrotasks(6);
      flushSync();

      const pos900 = parsePosition(menu900.getAttribute('style'));
      expect(pos900.left).toBeGreaterThanOrEqual(8);
      expect(pos900.top).toBeGreaterThanOrEqual(8);
      expect(pos900.left + 244).toBeLessThanOrEqual(900 - 8);
      expect(pos900.top + 375).toBeLessThanOrEqual(600 - 8);
      expect(host.findByTestId(root, 'branch-context-action-merge_into_current')).not.toBeNull();
      expect(host.findByTestId(root, 'branch-context-action-rebase_current_onto')).not.toBeNull();

      // 点击最底部 Rebase current onto… 完整可达
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-rebase_current_onto')!,
        'click',
      );
      flushSync();
      expect(onRebaseCurrentOnto).toHaveBeenCalledTimes(1);
      expect(onRebaseCurrentOnto.mock.calls[0]?.[0].fullName).toBe(
        'refs/remotes/origin/release/v1',
      );

      // 场景 B：1280×800 底部（clientY = 720）右键 7 项远端分支，结合 280×375 实测尺寸
      Object.assign(window, { innerWidth: 1280, innerHeight: 800 });
      host.dispatchEvent(remoteRow, 'contextmenu', { clientX: 120, clientY: 720 });
      flushSync();

      const menu1280 = host.findByTestId(root, 'branch-context-menu')!;
      menu1280.clientWidth = 280;
      menu1280.clientHeight = 375;
      host.dispatchWindowEvent('resize', {});
      await flushMicrotasks(6);
      flushSync();

      const pos1280 = parsePosition(menu1280.getAttribute('style'));
      expect(pos1280.left).toBeGreaterThanOrEqual(8);
      expect(pos1280.top).toBeGreaterThanOrEqual(8);
      expect(pos1280.left + 280).toBeLessThanOrEqual(1280 - 8);
      expect(pos1280.top + 375).toBeLessThanOrEqual(800 - 8);

      // 点击 Merge into current 完整可达
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-merge_into_current')!,
        'click',
      );
      flushSync();
      expect(onMergeIntoCurrent).toHaveBeenCalledTimes(1);
      expect(onMergeIntoCurrent.mock.calls[0]?.[0].fullName).toBe(
        'refs/remotes/origin/release/v1',
      );
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('P2-01 / P2-02 / P2-03：覆盖 Unborn 空仓折叠不误显 HEAD、分离头单击/Enter/Space 浏览历史、外层树 Space 键与完整 refs/ 防同名碰撞', async () => {
    // 1. P2-01：Unborn 空仓下 buildSidebarBranches 返回 []，且权威 refTree.localBranches 为空时折叠不误显 HEAD
    const unbornSnap = makeSnapshot({
      repoId: 'repo-unborn-unit',
      headKind: 'Unborn',
      headBranch: 'main',
      headOid: null,
    });
    const unbornEmptyRefs: RefTreeSnapshot = {
      repoId: 'repo-unborn-unit',
      stateVersion: 1,
      headRef: 'refs/heads/main',
      headOid: null,
      dirty: false,
      lastFetchTimestampMs: null,
      localBranches: [],
      remoteBranches: [],
      tags: [],
    };
    expect(buildSidebarBranches(null, unbornSnap)).toEqual([]);
    expect(buildSidebarBranches(unbornEmptyRefs, unbornSnap)).toEqual([]);

    const collapsedSidebarNodes = flattenVisibleSidebarNodes({
      workingCopyChangeCount: 0,
      branches: [{ name: 'main', isHead: true }], // 故意传入陈旧回退项验证权威 refTree 不被短路覆盖
      collapsedIds: ['section:branches'],
    });
    const unbornSections = buildSidebarSectionEntries(collapsedSidebarNodes, {
      refTree: unbornEmptyRefs,
      isDetachedHead: false,
      hasLocalHead: true,
    });
    const unbornBranchesSection = unbornSections.find((s) => s.sectionId === 'branches');
    expect(unbornBranchesSection?.displayCount).toBe(0);
    expect(unbornBranchesSection?.containsHead).toBe(false);

    // 2. P2-03a：外层侧栏 resolveSidebarKeyAction 对齐 Space 键（' ' / 'Spacebar' / code:'Space'）
    const outerNodes = flattenVisibleSidebarNodes({
      workingCopyChangeCount: 1,
      branches: [
        { name: 'main', isHead: true },
        { name: 'feature/auth/login', isHead: false },
      ],
    });
    expect(
      resolveSidebarKeyAction(outerNodes, 'section:branches', { key: ' ', code: 'Space' }),
    ).toEqual({ type: 'toggle', nodeId: 'section:branches' });
    expect(
      resolveSidebarKeyAction(outerNodes, 'branch-folder:feature', { key: 'Spacebar' }),
    ).toEqual({ type: 'toggle', nodeId: 'branch-folder:feature' });
    const spaceWc = resolveSidebarKeyAction(outerNodes, 'workspace:working_copy', {
      key: ' ',
      code: 'Space',
    });
    expect(spaceWc.type).toBe('select');
    if (spaceWc.type === 'select') {
      expect(spaceWc.node.id).toBe('workspace:working_copy');
    }
    expect(
      resolveSidebarKeyAction(outerNodes, 'submodules:placeholder', {
        key: ' ',
        code: 'Space',
      }),
    ).toEqual({ type: 'none' });

    // 3. P2-03b：完整 refs/ 引用跳过 byShortName 回退，杜绝同名本地 origin/main 与远端 origin/main 碰撞
    const collidingSnap = makeUi2RefTree({
      localBranches: [
        {
          fullName: 'refs/heads/origin/main',
          shortName: 'origin/main',
          kind: 'LocalBranch',
          targetOid: makeOid(41),
          isHead: true,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
      ],
      remoteBranches: [
        {
          fullName: 'refs/remotes/origin/main',
          shortName: 'origin/main',
          kind: 'RemoteBranch',
          targetOid: makeOid(42),
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
        },
      ],
    });
    const localCollidingNodes = flattenVisibleRefTreeNodes({
      mode: 'local',
      snapshot: collidingSnap,
    });
    const remoteCollidingNodes = flattenVisibleRefTreeNodes({
      mode: 'remote',
      snapshot: collidingSnap,
    });

    // refs/heads/origin/main 仅命中本地树，绝不在远端树误回退匹配 displayPath === 'origin/main'
    expect(
      resolveEffectiveRefTreeSelectedId({
        controlledSelectedRef: 'refs/heads/origin/main',
        uncontrolledSelectedRef: null,
        visibleNodes: localCollidingNodes,
      }),
    ).toBe('refs/heads/origin/main');
    expect(
      resolveEffectiveRefTreeSelectedId({
        controlledSelectedRef: 'refs/heads/origin/main',
        uncontrolledSelectedRef: null,
        visibleNodes: remoteCollidingNodes,
      }),
    ).toBeNull();

    // refs/remotes/origin/main 仅命中远端树，绝不在本地树误回退匹配
    expect(
      resolveEffectiveRefTreeSelectedId({
        controlledSelectedRef: 'refs/remotes/origin/main',
        uncontrolledSelectedRef: null,
        visibleNodes: remoteCollidingNodes,
      }),
    ).toBe('refs/remotes/origin/main');
    expect(
      resolveEffectiveRefTreeSelectedId({
        controlledSelectedRef: 'refs/remotes/origin/main',
        uncontrolledSelectedRef: null,
        visibleNodes: localCollidingNodes,
      }),
    ).toBeNull();

    // 4. 挂载真实 Sidebar.svelte 验证 P2-01（Unborn 折叠无 HEAD）、P2-02（分离头单击/Enter/Space 浏览历史零 checkout）与 P2-03（外层树 Space 折叠防滚动）
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mountedUnborn: Record<string, unknown> | null = null;
    let mountedDetached: Record<string, unknown> | null = null;
    try {
      const ClientSidebar = await compileClientSvelteComponent<{
        refTree?: RefTreeSnapshot | null;
        branches?: readonly { name: string; isHead?: boolean }[];
        headKind?: HeadKind | null;
        headOid?: string | null;
        headBranch?: string | null;
        selectedRef?: string | null;
        canCreateBranchAtHead?: boolean;
        onBrowseRef?: (event: BranchSelectionEvent) => void;
        onCheckoutRef?: (event: BranchSelectionEvent) => void;
        onCreateBranchAtHead?: (headOid: string) => void;
      }>('src/components/sidebar/Sidebar.svelte', host.renderer);

      // 4a. Unborn 空仓展开显示 No local branches，折叠 BRANCHES 分区无虚假 HEAD 徽标；同时验证 Space 键折叠且调用 preventDefault
      const unbornRoot = host.createHostRoot();
      mountedUnborn = mount(ClientSidebar, {
        target: unbornRoot,
        renderer: host.renderer,
        props: {
          refTree: unbornEmptyRefs,
          branches: [],
          headKind: 'Unborn',
          headOid: null,
          headBranch: 'main',
        },
      });
      flushSync();

      expect(host.getTextContent(unbornRoot)).toContain('No local branches');
      const branchesToggle = host.findByTestId(
        unbornRoot,
        'sidebar-section-toggle-branches',
      )!;
      host.dispatchEvent(branchesToggle, 'focus');
      flushSync();

      const outerTree = unbornRoot.querySelector('[role="tree"]')!;
      let spacePrevented = false;
      host.dispatchEvent(outerTree, 'keydown', {
        key: ' ',
        code: 'Space',
        target: branchesToggle,
        preventDefault: () => {
          spacePrevented = true;
        },
        stopPropagation: () => {},
      });
      flushSync();

      expect(spacePrevented).toBe(true);
      expect(branchesToggle.getAttribute('aria-expanded')).toBe('false');
      expect(branchesToggle.getAttribute('data-contains-head')).toBeNull();
      expect(
        host.findByTestId(unbornRoot, 'sidebar-section-head-indicator-branches'),
      ).toBeNull();

      // 4b. 分离头态：先单击 main 浏览其他分支，再对 .detached-head-trigger 分别 click / Enter / Space 切回浏览分离头历史且零 checkout
      const detachedOid = 'deadbeef1234567890abcdef1234567890abcdef';
      const detachedBrowseEvents: BranchSelectionEvent[] = [];
      const onCheckoutRef = vi.fn<(event: BranchSelectionEvent) => void>();
      const onCreateBranchAtHead = vi.fn<(headOid: string) => void>();
      const detachedRoot = host.createHostRoot();
      mountedDetached = mount(ClientSidebar, {
        target: detachedRoot,
        renderer: host.renderer,
        props: {
          refTree: makeUi2RefTree({ headRef: null, headOid: detachedOid }),
          headKind: 'Detached',
          headOid: detachedOid,
          canCreateBranchAtHead: true,
          onBrowseRef: (event) => {
            detachedBrowseEvents.push(event);
          },
          onCheckoutRef,
          onCreateBranchAtHead,
        },
      });
      flushSync();

      const triggerBtn = host.findByTestId(detachedRoot, 'sidebar-detached-head-trigger')!;
      expect(triggerBtn.getAttribute('aria-label')).toContain('提交历史');
      expect(triggerBtn.getAttribute('title')).toContain('提交历史');

      // 先浏览 main
      host.dispatchEvent(
        host.findByTestId(detachedRoot, 'branches-tree-branch-main')!,
        'click',
      );
      flushSync();
      expect(detachedBrowseEvents).toHaveLength(1);
      expect(detachedBrowseEvents[0]?.refName).toBe('refs/heads/main');

      // 单击分离头触发器切回浏览当前分离头历史
      host.dispatchEvent(triggerBtn, 'click');
      flushSync();
      expect(detachedBrowseEvents).toHaveLength(2);
      expect(detachedBrowseEvents[1]).toMatchObject({
        refName: 'HEAD',
        intent: 'BrowseHistory',
        source: 'click',
      });

      // Enter 键激活分离头触发器
      let enterPrevented = false;
      host.dispatchEvent(triggerBtn, 'keydown', {
        key: 'Enter',
        preventDefault: () => {
          enterPrevented = true;
        },
        stopPropagation: () => {},
      });
      flushSync();
      expect(enterPrevented).toBe(true);
      expect(detachedBrowseEvents).toHaveLength(3);
      expect(detachedBrowseEvents[2]).toMatchObject({
        refName: 'HEAD',
        intent: 'BrowseHistory',
        source: 'keyboard',
      });

      // Space 键激活分离头触发器
      let detachedSpacePrevented = false;
      host.dispatchEvent(triggerBtn, 'keydown', {
        key: ' ',
        code: 'Space',
        preventDefault: () => {
          detachedSpacePrevented = true;
        },
        stopPropagation: () => {},
      });
      flushSync();
      expect(detachedSpacePrevented).toBe(true);
      expect(detachedBrowseEvents).toHaveLength(4);
      expect(detachedBrowseEvents[3]).toMatchObject({
        refName: 'HEAD',
        intent: 'BrowseHistory',
        source: 'keyboard',
      });

      // 全程零 checkout，且右键菜单与「建分支」按钮完好
      expect(onCheckoutRef).not.toHaveBeenCalled();
      host.dispatchEvent(triggerBtn, 'keydown', {
        key: 'F10',
        code: 'F10',
        shiftKey: true,
        preventDefault: () => {},
        stopPropagation: () => {},
      });
      flushSync();
      expect(host.findByTestId(detachedRoot, 'branch-context-menu')).not.toBeNull();
      host.dispatchEvent(
        host.findByTestId(detachedRoot, 'sidebar-detached-head-create-branch')!,
        'click',
      );
      flushSync();
      expect(onCreateBranchAtHead).toHaveBeenCalledWith(detachedOid);
    } finally {
      if (mountedUnborn !== null) {
        await unmount(mountedUnborn);
      }
      if (mountedDetached !== null) {
        await unmount(mountedDetached);
      }
      restoreGlobals();
    }
  });

  it('app.css 与全部侧栏组件遵守深浅主题 Token、P2-04 零死 Token、P1-01 防裁切样式与 P1-02 窄窗/深层斜杠宽度预算约束', () => {
    const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');

    const mediaNarrowIdx = appCss.indexOf('@media (max-width: 960px)');
    const mediaDarkIdx = appCss.indexOf('@media (prefers-color-scheme: dark)');
    const forcedDarkIdx = appCss.indexOf(':root[data-theme="dark"]');
    expect(mediaNarrowIdx).toBeGreaterThan(0);
    expect(mediaDarkIdx).toBeGreaterThan(mediaNarrowIdx);
    expect(forcedDarkIdx).toBeGreaterThan(mediaDarkIdx);

    const lightBlock = appCss.slice(0, mediaNarrowIdx);
    const narrowBlock = appCss.slice(mediaNarrowIdx, mediaDarkIdx);
    const systemDarkBlock = appCss.slice(mediaDarkIdx, forcedDarkIdx);
    const forcedDarkBlock = appCss.slice(forcedDarkIdx);

    for (const token of [
      '--sidebar-head-bg:',
      '--sidebar-head-border:',
      '--sidebar-head-text:',
      '--sidebar-head-accent:',
      '--sidebar-selected-border:',
      '--sidebar-remote-accent:',
      '--sidebar-detached-bg:',
      '--sidebar-detached-border:',
      '--sidebar-detached-text:',
    ]) {
      expect(lightBlock).toContain(token);
      expect(systemDarkBlock).toContain(token);
      expect(forcedDarkBlock).toContain(token);
    }

    // 900px 窄窗收紧缩进步长、最小可读标签宽度、徽标间距与菜单宽度上限
    expect(narrowBlock).toContain('--sidebar-indent-step:');
    expect(narrowBlock).toContain('--sidebar-label-min-width:');
    expect(narrowBlock).toContain('--sidebar-main-min-width:');
    expect(narrowBlock).toContain('--sidebar-badge-pad-x:');
    expect(narrowBlock).toContain('--sidebar-badge-gap:');
    expect(narrowBlock).toContain('--sidebar-menu-min-width:');
    expect(narrowBlock).toContain('--sidebar-menu-max-width:');

    // 全部侧栏 Svelte 组件遵守零硬编码 px/em Token 纪律
    const sidebarComponents = [
      'src/components/sidebar/Sidebar.svelte',
      'src/components/sidebar/SidebarSectionHeader.svelte',
      'src/components/sidebar/SidebarNodeRow.svelte',
      'src/components/sidebar/SidebarEmbeddedRefTree.svelte',
      'src/components/sidebar/SidebarDetachedHead.svelte',
      'src/components/sidebar/RefTree.svelte',
      'src/components/sidebar/RefTreeRow.svelte',
      'src/components/sidebar/Branches.svelte',
      'src/components/sidebar/BranchContextMenu.svelte',
    ];
    let combinedSidebarSrc = '';
    for (const relPath of sidebarComponents) {
      const src = fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');
      combinedSidebarSrc += `\n${src}`;
      const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(src);
      expect(styleMatch, `Missing <style> in ${relPath}`).not.toBeNull();
      const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
      expect(styleBody, `Hardcoded px/em found in ${relPath}`).not.toMatch(
        /\b\d+(?:\.\d+)?(?:px|em)\b/,
      );
    }

    // P2-04：全仓所有 --sidebar-* CSS 变量均须被实际消费，杜绝未消费死 Token
    const allSidebarTokens = new Set(
      Array.from(appCss.matchAll(/(--sidebar-[a-z0-9-]+)\s*:/g), (m) => m[1]),
    );
    const appShellSrc = fs.readFileSync(path.join(REPO_ROOT, 'src/App.svelte'), 'utf8');
    const allConsumerSources = `${combinedSidebarSrc}\n${appShellSrc}`;
    for (const tokenName of allSidebarTokens) {
      // --sidebar-width / --sidebar-ratio 为 Rust 布局与 TS/app.css 共用基准变量，其余全部应在组件样式中以 var(...) 消费
      if (tokenName === '--sidebar-width' || tokenName === '--sidebar-ratio') {
        continue;
      }
      expect(
        allConsumerSources,
        `Unused sidebar CSS token detected: ${tokenName}`,
      ).toContain(`var(${tokenName})`);
    }

    // P1-01：BranchContextMenu 具备视口 max-height 与 overflow-y: auto 刚性防裁切兜底
    const contextMenuSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/sidebar/BranchContextMenu.svelte'),
      'utf8',
    );
    expect(appCss).toContain('--sidebar-menu-max-height: calc(100vh - 16px);');
    expect(contextMenuSrc).toContain('max-height: var(--sidebar-menu-max-height);');
    expect(contextMenuSrc).toContain('overflow-y: auto;');

    // P1-02 & P2-04：RefTreeRow 与 SidebarNodeRow 均启用 flex-wrap: wrap、min-height、最小可读宽度与选中态边框
    const refTreeRowSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/sidebar/RefTreeRow.svelte'),
      'utf8',
    );
    const sidebarNodeRowSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/sidebar/SidebarNodeRow.svelte'),
      'utf8',
    );
    for (const [name, src] of [
      ['RefTreeRow.svelte', refTreeRowSrc],
      ['SidebarNodeRow.svelte', sidebarNodeRowSrc],
    ] as const) {
      expect(src, `${name} 缺少 flex-wrap: wrap`).toContain('flex-wrap: wrap;');
      expect(src, `${name} 缺少 min-height`).toContain(
        'min-height: var(--sidebar-row-min-height);',
      );
      expect(src, `${name} 缺少最小可读标签宽度 Token`).toContain(
        'var(--sidebar-label-min-width)',
      );
      expect(src, `${name} 缺少 max-width: 100% 防溢出保护`).toContain('max-width: 100%;');
      expect(src, `${name} 缺少选中边框 Token`).toContain(
        'var(--sidebar-selected-border)',
      );
    }

    // P1-02：基于 src/app.css 真实 Token 数值验证 900px 窄窗（160px 侧栏）与 1280px 常规窗（240px 侧栏）在 depth=2..5 同屏 HEAD + * + ↑m ↓n 时的宽度预算
    const readPxToken = (block: string, token: string): number => {
      const m = new RegExp(`${token}:\\s*(\\d+(?:\\.\\d+)?)px;`).exec(block);
      expect(m, `Missing px token ${token}`).not.toBeNull();
      return Number(m?.[1]);
    };
    const regularBudget = {
      sidebarWidth: readPxToken(lightBlock, '--sidebar-width'),
      indentStep: readPxToken(lightBlock, '--sidebar-indent-step'),
      labelMinWidth: readPxToken(lightBlock, '--sidebar-label-min-width'),
      mainMinWidth: readPxToken(lightBlock, '--sidebar-main-min-width'),
      badgePadX: readPxToken(lightBlock, '--sidebar-badge-pad-x'),
      badgeGap: readPxToken(lightBlock, '--sidebar-badge-gap'),
    };
    const narrowBudget = {
      sidebarWidth: readPxToken(lightBlock, '--sidebar-min-width'),
      indentStep: readPxToken(narrowBlock, '--sidebar-indent-step'),
      labelMinWidth: readPxToken(narrowBlock, '--sidebar-label-min-width'),
      mainMinWidth: readPxToken(narrowBlock, '--sidebar-main-min-width'),
      badgePadX: readPxToken(narrowBlock, '--sidebar-badge-pad-x'),
      badgeGap: readPxToken(narrowBlock, '--sidebar-badge-gap'),
    };

    // 固定前缀宽：chevron(12) + gap(4) + icon(13) + main-gap(4) = 33px；去掉冗余 ⇅ 后 HEAD + * + ↑2 ↓1 组合宽度
    const PREFIX_WITH_GAP = 33;
    const estimateTrailingWidth = (padX: number, gap: number): number => {
      const headWidth = 28 + padX * 2; // 4 chars monospace + padding + border
      const dirtyWidth = 7 + padX * 2; // '*' + padding
      const syncWidth = 28 + padX * 2; // '↑2 ↓1'（无冗余 ⇅）+ padding
      return headWidth + gap + dirtyWidth + gap + syncWidth;
    };

    for (const [label, budget] of [
      ['1280px 常规窗 (240px 侧栏)', regularBudget],
      ['900px 窄窗 (160px 最小侧栏)', narrowBudget],
    ] as const) {
      const trailingWidth = estimateTrailingWidth(budget.badgePadX, budget.badgeGap);
      for (const depth of [2, 3, 4, 5]) {
        const treeInnerWidth = budget.sidebarWidth - 16; // .sidebar-tree 左右 padding 8px * 2
        const rowContentWidth =
          treeInnerWidth - (4 + Math.min(depth, 5) * budget.indentStep) - 8;
        const wrapsToSecondLine = budget.mainMinWidth + 4 + trailingWidth > rowContentWidth;
        const effectiveLabelWidth = wrapsToSecondLine
          ? rowContentWidth - PREFIX_WITH_GAP
          : rowContentWidth - trailingWidth - 4 - PREFIX_WITH_GAP;

        // 分支名始终具备不低于最小可读宽度 Token 的正宽度，绝不塌缩至 0px
        expect(
          effectiveLabelWidth,
          `${label} depth=${depth} 下分支名宽度不足`,
        ).toBeGreaterThanOrEqual(budget.labelMinWidth);
        // 徽标组无论单行或换至次行，宽度均不超过行可用内容宽度，绝不被 overflow-x: hidden 截断
        expect(
          trailingWidth,
          `${label} depth=${depth} 下尾部徽标组超出可用行宽`,
        ).toBeLessThanOrEqual(rowContentWidth);
      }
    }

    // P1-02：同时展示 ↑2 ↓1 时不再渲染冗余 ⇅ 字符，仅 diverged 无双侧数值时兜底显示 ⇅
    const ssrWithDiverged = render(Sidebar, {
      props: {
        refTree: makeUi2RefTree(),
        headKind: 'Normal',
        headOid: makeOid(1),
        headBranch: 'main',
      },
    });
    expect(ssrWithDiverged.body).toContain('↑2');
    expect(ssrWithDiverged.body).toContain('↓1');
    expect(ssrWithDiverged.body).toContain('data-diverged="true"');
    expect(ssrWithDiverged.body).not.toContain('⇅');

    const ssrDivergedOnly = render(Sidebar, {
      props: {
        refTree: makeUi2RefTree({
          localBranches: [
            {
              fullName: 'refs/heads/main',
              shortName: 'main',
              kind: 'LocalBranch',
              targetOid: makeOid(1),
              isHead: true,
              upstreamFullName: 'refs/remotes/origin/main',
              aheadBehind: { ahead: 0, behind: 0, diverged: true },
              remoteName: null,
            },
          ],
        }),
        headKind: 'Normal',
        headOid: makeOid(1),
        headBranch: 'main',
      },
    });
    expect(ssrDivergedOnly.body).toContain('⇅');

    // SSR 渲染降级 Sidebar.svelte 验证分离头时不误标本地 HEAD 且无重复 Bookmarks 条
    const ssrDetached = render(Sidebar, {
      props: {
        workingCopyChangeCount: 2,
        branches: [{ name: 'main', isHead: true }],
        headKind: 'Detached',
        headOid: 'deadbeef1234567890abcdef1234567890abcdef',
      },
    });
    expect(ssrDetached.body).toContain('data-testid="sidebar-detached-head"');
    expect(ssrDetached.body).toContain('HEAD (detached @ deadbee)');
    expect(ssrDetached.body).not.toContain('data-testid="branch-head-indicator"');
    expect(ssrDetached.body).not.toContain('data-testid="sidebar-bookmarks-bar"');
  });

  it('P1-3 & P2-2 & P2-04 & P2-05：900px 窄窗侧栏多位变更计数不截断 Working Copy，分离头直接显示短哈希且「建分支」单行不折行', async () => {
    const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
    const mediaNarrowIdx = appCss.indexOf('@media (max-width: 960px)');
    const mediaDarkIdx = appCss.indexOf('@media (prefers-color-scheme: dark)');
    const narrowBlock = appCss.slice(mediaNarrowIdx, mediaDarkIdx);

    const readPxToken = (block: string, token: string): number => {
      const m = new RegExp(`${token}:\\s*(\\d+(?:\\.\\d+)?)px;`).exec(block);
      expect(m, `缺少像素变量 ${token}`).not.toBeNull();
      return Number(m?.[1]);
    };

    const { formatWorkingCopyBadgeCount } = await import(
      '../../src/components/sidebar/sidebar-model'
    );

    // 1. P1-3 & P2-05：WORKSPACE 顶层扁平项无冗余 chevron-spacer，且大计数（如 12345）紧凑折叠为 999+ 同时保留完整数值
    expect(formatWorkingCopyBadgeCount(4)).toBe('4');
    expect(formatWorkingCopyBadgeCount(999)).toBe('999');
    expect(formatWorkingCopyBadgeCount(12345)).toBe('999+');

    const ssrWorkspace = render(Sidebar, {
      props: {
        workingCopyChangeCount: 4,
        branchesDirty: true,
        branches: [{ name: 'main', isHead: true }],
      },
    });
    const wcButtonMatch = /<button[^>]*data-testid="sidebar-item-working-copy"[^>]*>[\s\S]*?<\/button>/.exec(
      ssrWorkspace.body,
    );
    expect(wcButtonMatch).not.toBeNull();
    expect(wcButtonMatch?.[0]).not.toContain('chevron-spacer');

    // 五位数变更计数回归：徽标展示 999+，title / aria-label / data-change-count 保留完整 12345
    const ssrHugeCount = render(Sidebar, {
      props: {
        workingCopyChangeCount: 12345,
        branchesDirty: true,
        branches: [{ name: 'main', isHead: true }],
      },
    });
    const hugeWcMatch = /<button[^>]*data-testid="sidebar-item-working-copy"[^>]*>[\s\S]*?<\/button>/.exec(
      ssrHugeCount.body,
    );
    expect(hugeWcMatch).not.toBeNull();
    expect(hugeWcMatch?.[0]).toContain('sidebar-row-workspace');
    expect(hugeWcMatch?.[0]).toContain('data-change-count="12345"');
    expect(hugeWcMatch?.[0]).toContain('Working Copy 未提交变更 12345 项');
    expect(hugeWcMatch?.[0]).toContain('>999+</span>');

    // 按 900px 窄窗 160px 最小侧栏真实 Token 核算 Working Copy 宽度预算：
    // - 普通数量单行保有 >= 85px 文本宽度；
    // - 多位数量（999+）因 workspace-main-min-width >= 96px 保护，要么完整单行展示要么自动将尾部徽标换行，Working Copy 绝不被截断
    const treePadX = readPxToken(narrowBlock, '--sidebar-tree-pad-x');
    const rowPadEnd = readPxToken(narrowBlock, '--sidebar-row-pad-end');
    const rowInnerGap = readPxToken(narrowBlock, '--sidebar-row-inner-gap');
    const badgePadX = readPxToken(narrowBlock, '--sidebar-badge-pad-x');
    const badgeGap = readPxToken(narrowBlock, '--sidebar-badge-gap');
    const metaMinWidth = readPxToken(narrowBlock, '--sidebar-meta-min-width');
    const workspaceMainMinWidth = readPxToken(narrowBlock, '--sidebar-workspace-main-min-width');

    const wcRowContentWidth = 160 - treePadX * 2 - 4 - rowPadEnd;
    const wcPrefixWidth = 13 + rowInnerGap; // 仅图标 + gap，无冗余 chevron-spacer
    const wcTrailingSingleDigitWidth = (7 + badgePadX * 2) + badgeGap + (7 + badgePadX * 2) + rowInnerGap;
    const wcLabelAvailableSingle = wcRowContentWidth - wcPrefixWidth - wcTrailingSingleDigitWidth;
    expect(wcLabelAvailableSingle).toBeGreaterThanOrEqual(85);
    // workspace 主区保护宽度减去图标与间距后足以完整容纳 Working Copy（本地测量约 79px）
    expect(workspaceMainMinWidth - wcPrefixWidth).toBeGreaterThanOrEqual(80);
    expect(metaMinWidth).toBeGreaterThanOrEqual(80);

    const nodeRowSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/sidebar/SidebarNodeRow.svelte'),
      'utf8',
    );
    expect(nodeRowSrc).toContain('.sidebar-row-workspace .row-main');
    expect(nodeRowSrc).toContain('var(--sidebar-workspace-main-min-width)');

    // Fetch 元信息栏支持在窄窗下自动把「工作区有改动」换行，保留完整 Fetch 时间不被截断
    const branchesSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/sidebar/Branches.svelte'),
      'utf8',
    );
    expect(branchesSrc).toContain('flex: 1 0 auto;');
    expect(branchesSrc).toContain('min-width: min(100%, var(--sidebar-meta-min-width));');

    // 精确提取单个 CSS 规则块（按大括号配对截取，绝不跨规则误匹配）
    const extractCssRuleBlock = (source: string, selector: string): string => {
      const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/.exec(source);
      const css = styleMatch ? styleMatch[1] : source;
      const escaped = selector
        .replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
        .replace(/\s+/g, '\\s+');
      const pattern = new RegExp(`(?:^|[};*/\\s])${escaped}\\s*\\{`, 'g');
      const match = pattern.exec(css);
      expect(match, `未找到 CSS 规则块：${selector}`).not.toBeNull();
      const openBraceIdx = css.indexOf('{', match!.index);
      let depth = 0;
      for (let i = openBraceIdx; i < css.length; i += 1) {
        const ch = css[i];
        if (ch === '{') {
          depth += 1;
        } else if (ch === '}') {
          depth -= 1;
          if (depth === 0) {
            return css.slice(openBraceIdx + 1, i);
          }
        }
      }
      throw new Error(`CSS 规则块大括号未闭合：${selector}`);
    };

    // 2. P2-2 & P2-04：分离头侧栏卡片通过容器查询在 160px 窄侧栏（含 1280px 宽窗手动拖窄）自动隐藏图标并让「建分支」换行，7 位短哈希禁止收缩绝不截断
    const detachedCardSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/sidebar/SidebarDetachedHead.svelte'),
      'utf8',
    );
    const detachedHostRule = extractCssRuleBlock(detachedCardSrc, '.detached-head-host');
    expect(detachedHostRule).toContain('container-type: inline-size;');
    expect(detachedHostRule).toContain('container-name: sidebar-detached-head;');

    const detachedCardRule = extractCssRuleBlock(detachedCardSrc, '.detached-head-card');
    expect(detachedCardRule).toContain('flex-wrap: var(--sidebar-detached-card-wrap);');
    expect(detachedCardRule).toContain('background: var(--bg-surface);');

    const detachedLabelRule = extractCssRuleBlock(detachedCardSrc, '.detached-head-label');
    expect(detachedLabelRule).toContain('flex-shrink: 0;');
    expect(detachedLabelRule).toContain('white-space: nowrap;');

    const detachedCreateBtnRule = extractCssRuleBlock(detachedCardSrc, '.detached-create-btn');
    expect(detachedCreateBtnRule).toContain('flex-shrink: 0;');
    expect(detachedCreateBtnRule).toContain('white-space: nowrap;');

    // 验证 app.css 基于容器宽度的 @container sidebar-detached-head 规则（覆盖 1280px 宽窗拖窄至 160px 与 900px 窄窗）
    const detachedContainerBlock = extractCssRuleBlock(
      appCss,
      '@container sidebar-detached-head (max-width: 188px)',
    );
    const detachedContainerTarget = extractCssRuleBlock(
      detachedContainerBlock,
      '[data-detached-head="true"]',
    );
    expect(detachedContainerTarget).toContain('--sidebar-detached-icon-display: none;');
    expect(detachedContainerTarget).toContain('--sidebar-detached-card-wrap: wrap;');
    expect(detachedContainerTarget).toContain('--sidebar-detached-trigger-basis: 100%;');

    // 160px 窄侧栏（1280px 宽窗拖窄与 900px 窄窗）静态 CSS 约束检查（基于完整选择器、容器查询与变量继承，P2-04 & P2-R4-04）
    const { checkDetachedHeadStaticCssConstraints } = await import('./layout-css-verifier');
    for (const viewportWidth of [1280, 900]) {
      const detachedCheck = checkDetachedHeadStaticCssConstraints({
        appCss,
        detachedHeadSrc: detachedCardSrc,
        viewportWidth,
        sidebarWidth: 160,
      });
      expect(detachedCheck.violations).toEqual([]);
      expect(detachedCheck.passed).toBe(true);
      expect(detachedCheck.hashVisible).toBe(true);
      expect(detachedCheck.hiddenBySelector).toBeNull();
      expect(detachedCheck.labelFlexShrink).toBe(0);
      expect(detachedCheck.labelNoWrap).toBe(true);
      expect(detachedCheck.labelHasDestructiveWidthClip).toBe(false);
      expect(detachedCheck.iconHidden).toBe(true);
      expect(detachedCheck.createBtnWraps).toBe(true);
      expect(detachedCheck.triggerFlexBasis).toBe('100%');
    }

    // P2-R4-04 故障样本（内存注入）：
    // 1) 第三轮原始故障：.detached-head-label { display: none; } -> 必定失败
    const brokenHiddenHashSrc = detachedCardSrc.replace(
      /(\.detached-head-label\s*\{)/,
      '$1\n    display: none;',
    );
    const brokenHiddenHashCheck = checkDetachedHeadStaticCssConstraints({
      appCss,
      detachedHeadSrc: brokenHiddenHashSrc,
      viewportWidth: 1280,
      sidebarWidth: 160,
    });
    expect(brokenHiddenHashCheck.hashVisible).toBe(false);
    expect(brokenHiddenHashCheck.hiddenBySelector).toBe('.detached-head-label');
    expect(brokenHiddenHashCheck.passed).toBe(false);

    // 2) 第四轮等效后代选择器故障：.detached-head-trigger .detached-head-label { display: none; } -> 必定失败
    const brokenDescendantHiddenHashSrc = detachedCardSrc.replace(
      '</style>',
      '\n  .detached-head-trigger .detached-head-label { display: none; }\n</style>',
    );
    const brokenDescendantCheck = checkDetachedHeadStaticCssConstraints({
      appCss,
      detachedHeadSrc: brokenDescendantHiddenHashSrc,
      viewportWidth: 1280,
      sidebarWidth: 160,
    });
    expect(brokenDescendantCheck.hashVisible).toBe(false);
    expect(brokenDescendantCheck.hiddenBySelector).toBe('.detached-head-label');
    expect(brokenDescendantCheck.passed).toBe(false);

    // 3) 第四轮等效窄宽裁切故障：.detached-head-label { max-width: 1px; overflow: hidden; } -> 必定失败
    const brokenClippedHashSrc = detachedCardSrc.replace(
      '</style>',
      '\n  .detached-head-label { max-width: 1px; overflow: hidden; }\n</style>',
    );
    const brokenClippedCheck = checkDetachedHeadStaticCssConstraints({
      appCss,
      detachedHeadSrc: brokenClippedHashSrc,
      viewportWidth: 1280,
      sidebarWidth: 160,
    });
    expect(brokenClippedCheck.labelHasDestructiveWidthClip).toBe(true);
    expect(brokenClippedCheck.passed).toBe(false);

    // 4) P2-05 扩展故障样本 1（内存注入）：相邻兄弟选择器 .detached-head-badges + .detached-head-label { display: none; } -> 必定失败
    const brokenAdjacentSiblingHiddenHashSrc = detachedCardSrc.replace(
      '</style>',
      '\n  .detached-head-badges + .detached-head-label { display: none; }\n</style>',
    );
    const brokenAdjacentSiblingCheck = checkDetachedHeadStaticCssConstraints({
      appCss,
      detachedHeadSrc: brokenAdjacentSiblingHiddenHashSrc,
      viewportWidth: 1280,
      sidebarWidth: 160,
    });
    expect(brokenAdjacentSiblingCheck.hashVisible).toBe(false);
    expect(brokenAdjacentSiblingCheck.hiddenBySelector).toBe('.detached-head-label');
    expect(brokenAdjacentSiblingCheck.passed).toBe(false);

    // 真实渲染回归：同时传入脏状态（branchesDirty=true）与「建分支」回调（onCreateBranchAtHead），确认 7 位短哈希、脏标记与建分支按钮共存
    const ssrDetachedShort = render(Sidebar, {
      props: {
        headKind: 'Detached',
        headOid: '37f69d51234567890abcdef1234567890abcdef1',
        branchesDirty: true,
        canCreateBranchAtHead: true,
        branches: [{ name: 'main', isHead: true }],
        onCreateBranchAtHead: () => {},
      },
    });
    expect(ssrDetachedShort.body).toContain('detached-head-host');
    expect(ssrDetachedShort.body).toContain('data-dirty="true"');
    expect(ssrDetachedShort.body).toContain('data-testid="sidebar-detached-head-label"');
    expect(ssrDetachedShort.body).toMatch(
      /data-testid="sidebar-detached-head-label"[^>]*>37f69d5<\/span>/,
    );
    expect(ssrDetachedShort.body).toContain('data-testid="sidebar-detached-head-dirty"');
    expect(ssrDetachedShort.body).toContain('data-testid="sidebar-detached-head-create-branch"');
    expect(ssrDetachedShort.body).toContain('HEAD (detached @ 37f69d5)');

    const repoSummarySrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/toolbar/ToolbarRepoSummary.svelte'),
      'utf8',
    );
    expect(
      extractCssRuleBlock(repoSummarySrc, '.repo-head-badge-warning'),
    ).toContain('background: var(--bg-surface);');

    const branchToolbarSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/toolbar/Branch.svelte'),
      'utf8',
    );
    expect(
      extractCssRuleBlock(branchToolbarSrc, '.branch-trigger-btn-detached'),
    ).toContain('background: var(--bg-surface);');
  });
});
