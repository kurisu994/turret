import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { render } from 'svelte/server';
import type * as SvelteStoreNamespace from 'svelte/store';
import { describe, expect, it, vi } from 'vitest';
import type {
  RefAheadBehind,
  RefEntry,
  RefSelectionIntent,
  RefTreeSnapshot,
} from '$lib/ipc_m11';
import {
  getIpcTransportAdapter,
  setIpcTransportAdapter,
  type IpcTransportAdapter,
} from '$lib/ipc';
import {
  createFocusStore,
  type FocusStore,
  type KeyboardEventLike,
  type SidebarTreeDomRoot,
} from '$stores/focus.svelte';
import RefTree from '../../src/components/sidebar/RefTree.svelte';
import * as RefTreeModule from '../../src/components/sidebar/RefTree.svelte';
import Branches from '../../src/components/sidebar/Branches.svelte';
import * as BranchesModule from '../../src/components/sidebar/Branches.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushSync,
  mount,
  unmount,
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

/** 以兼容 tsc --noEmit 与 svelte-check 的方式读取 .svelte <script module> 导出 */
function readModuleExport<T>(mod: object, exportName: string): T {
  if (!(exportName in mod)) {
    throw new Error(`Expected module export "${exportName}" to exist`);
  }
  const candidate: unknown = Reflect.get(mod, exportName);
  const widened: unknown = candidate;
  return widened as T;
}

// ── 与 RefTree.svelte / Branches.svelte <script module> 对齐的测试契约类型 ──

type RefTreeMode = 'local' | 'remote' | 'tags' | 'all';
type RefTreeGroupKind = 'local' | 'remote' | 'tag';
type RefTreeNodeKind = 'section' | 'remote_group' | 'folder' | 'ref';

interface RefTreeVisibleNode {
  id: string;
  kind: RefTreeNodeKind;
  group: RefTreeGroupKind;
  label: string;
  displayPath: string;
  fullName: string;
  title: string;
  depth: number;
  parentId: string | null;
  expandable: boolean;
  expanded: boolean;
  selectable: boolean;
  refCount?: number;
  hasHead?: boolean;
  remoteName?: string | null;
  entry?: RefEntry;
}

interface RefSyncDeltaView {
  ahead: number;
  behind: number;
  diverged: boolean;
  hasDelta: boolean;
  ariaLabel: string;
}

type RefTreeKeyAction =
  | { type: 'focus'; nodeId: string }
  | { type: 'expand'; nodeId: string }
  | { type: 'collapse'; nodeId: string }
  | { type: 'toggle'; nodeId: string }
  | {
      type: 'select';
      node: RefTreeVisibleNode;
      entry: RefEntry;
      intent: RefSelectionIntent;
    }
  | { type: 'context_menu'; node: RefTreeVisibleNode; entry: RefEntry }
  | { type: 'none' };

interface RefTreeSelectPayload {
  entry: RefEntry;
  node: RefTreeVisibleNode;
  intent: RefSelectionIntent;
  source: 'click' | 'double_click' | 'keyboard';
}

interface RefTreeContextMenuPayload {
  entry: RefEntry;
  node: RefTreeVisibleNode;
  clientX: number;
  clientY: number;
}

type BranchContextMenuActionId =
  | 'checkout'
  | 'create_tracking_branch'
  | 'new_branch_from'
  | 'rename'
  | 'delete'
  | 'merge_into_current'
  | 'rebase_current_onto';

interface BranchContextMenuItem {
  id: BranchContextMenuActionId;
  label: string;
  disabled: boolean;
  disabledReason: string | null;
  destructive: boolean;
}

interface BranchSelectionEvent {
  entry: RefEntry;
  refName: string;
  shortName: string;
  intent: RefSelectionIntent;
  source: 'click' | 'double_click' | 'keyboard' | 'context_menu';
}

interface BranchContextActionEvent {
  action: BranchContextMenuActionId;
  entry: RefEntry;
  refName: string;
  shortName: string;
  intent?: RefSelectionIntent;
}

// 读取 RefTree.svelte 模块导出
const flattenVisibleRefTreeNodes = readModuleExport<
  (input: {
    mode?: RefTreeMode;
    snapshot?: RefTreeSnapshot | null;
    entries?: readonly RefEntry[];
    collapsedIds?: ReadonlySet<string> | readonly string[];
    collapseTagPaths?: boolean;
  }) => RefTreeVisibleNode[]
>(RefTreeModule, 'flattenVisibleRefTreeNodes');

const formatRefAheadBehind = readModuleExport<
  (aheadBehind: RefAheadBehind | null | undefined) => RefSyncDeltaView
>(RefTreeModule, 'formatRefAheadBehind');

const formatRefTreeLastFetchTime = readModuleExport<
  (timestampMs: number | null | undefined, nowMs?: number) => string
>(RefTreeModule, 'formatRefTreeLastFetchTime');

const resolveRefTreeKeyAction = readModuleExport<
  (
    nodes: readonly RefTreeVisibleNode[],
    focusedId: string | null,
    event: KeyboardEventLike,
  ) => RefTreeKeyAction
>(RefTreeModule, 'resolveRefTreeKeyAction');

const focusRefTreeNode = readModuleExport<
  (root: SidebarTreeDomRoot | null, nodeId: string | null) => boolean
>(RefTreeModule, 'focusRefTreeNode');

const resolveRefTreeNodeContextMenuAnchor = readModuleExport<
  (
    root: SidebarTreeDomRoot | null,
    nodeId: string | null,
    fallbackTarget?: unknown,
  ) => { clientX: number; clientY: number }
>(RefTreeModule, 'resolveRefTreeNodeContextMenuAnchor');

// 读取 Branches.svelte 模块导出
const BRANCH_CONTEXT_MENU_ACTION_ORDER = readModuleExport<
  readonly BranchContextMenuActionId[]
>(BranchesModule, 'BRANCH_CONTEXT_MENU_ACTION_ORDER');

const buildBranchContextMenuItems = readModuleExport<
  (
    entry: RefEntry,
    options?: { isBusy?: boolean; disabled?: boolean },
  ) => BranchContextMenuItem[]
>(BranchesModule, 'buildBranchContextMenuItems');

const resolveBranchesTreeAriaLabel = readModuleExport<
  (mode?: RefTreeMode, ariaLabel?: string) => string
>(BranchesModule, 'resolveBranchesTreeAriaLabel');

// ── 隔离测试夹具（遵循冻结 ipc_m11 RefTreeSnapshot / RefEntry 契约） ──

const FIXED_NOW_MS = 1_735_000_600_000;
const FETCH_5_MIN_AGO_MS = FIXED_NOW_MS - 5 * 60_000;

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, '0');
}

function makeSampleSnapshot(
  overrides: Partial<RefTreeSnapshot> = {},
): RefTreeSnapshot {
  const localBranches: RefEntry[] = [
    {
      fullName: 'refs/heads/main',
      shortName: 'main',
      kind: 'LocalBranch',
      targetOid: makeOid(1),
      isHead: true,
      upstreamFullName: 'refs/remotes/origin/main',
      aheadBehind: { ahead: 2, behind: 0, diverged: false },
      remoteName: null,
    },
    {
      fullName: 'refs/heads/develop',
      shortName: 'develop',
      kind: 'LocalBranch',
      targetOid: makeOid(2),
      isHead: false,
      upstreamFullName: 'refs/remotes/origin/develop',
      aheadBehind: { ahead: 0, behind: 3, diverged: false },
      remoteName: null,
    },
    {
      fullName: 'refs/heads/feat/a',
      shortName: 'feat/a',
      kind: 'LocalBranch',
      targetOid: makeOid(3),
      isHead: false,
      upstreamFullName: 'refs/remotes/origin/feat/a',
      aheadBehind: { ahead: 4, behind: 2, diverged: true },
      remoteName: null,
    },
    {
      fullName: 'refs/heads/feat/b',
      shortName: 'feat/b',
      kind: 'LocalBranch',
      targetOid: makeOid(4),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
    },
    {
      fullName: 'refs/heads/feat/ui/tree',
      shortName: 'feat/ui/tree',
      kind: 'LocalBranch',
      targetOid: makeOid(5),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
    },
    {
      fullName:
        'refs/heads/feat/ui/very-long-branch-name-for-ellipsis-and-tooltip-verification',
      shortName:
        'feat/ui/very-long-branch-name-for-ellipsis-and-tooltip-verification',
      kind: 'LocalBranch',
      targetOid: makeOid(6),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: { ahead: 1, behind: 1, diverged: true },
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
      fullName: 'refs/remotes/origin/feat/ui/tree',
      shortName: 'origin/feat/ui/tree',
      kind: 'RemoteBranch',
      targetOid: makeOid(11),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: 'origin',
    },
    {
      fullName: 'refs/remotes/upstream/release/v1.0',
      shortName: 'upstream/release/v1.0',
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
      fullName: 'refs/tags/v0.1.0',
      shortName: 'v0.1.0',
      kind: 'Tag',
      targetOid: makeOid(20),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
    },
    {
      fullName: 'refs/tags/release/2026/v1.0.0',
      shortName: 'release/2026/v1.0.0',
      kind: 'Tag',
      targetOid: makeOid(21),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
    },
    {
      fullName: 'refs/tags/release/2026/v1.0.1',
      shortName: 'release/2026/v1.0.1',
      kind: 'Tag',
      targetOid: makeOid(22),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
    },
  ];

  return {
    repoId: 'repo-11c2',
    stateVersion: 5,
    headRef: 'refs/heads/main',
    headOid: makeOid(1),
    dirty: true,
    lastFetchTimestampMs: FETCH_5_MIN_AGO_MS,
    localBranches,
    remoteBranches,
    tags,
    ...overrides,
  };
}

describe('11C.2 RefTree 多层路径折叠、远端分组、标签模式与状态徽标（b02）', () => {
  it('按 "/" 路径自动聚合多级文件夹（feat/a、feat/b、feat/ui/tree），支持折叠/展开与去重', () => {
    const snap = makeSampleSnapshot();
    const expandedNodes = flattenVisibleRefTreeNodes({
      mode: 'local',
      snapshot: snap,
    });

    // 同层叶子在前（develop, main），文件夹在后（feat -> a, b, ui -> tree, very-long...）
    expect(expandedNodes.map((n) => `${n.kind}:${n.depth}:${n.label}`)).toEqual([
      'ref:0:develop',
      'ref:0:main',
      'folder:0:feat',
      'ref:1:a',
      'ref:1:b',
      'folder:1:ui',
      'ref:2:tree',
      'ref:2:very-long-branch-name-for-ellipsis-and-tooltip-verification',
    ]);

    const featFolder = expandedNodes.find((n) => n.id === 'folder:local:feat');
    const uiFolder = expandedNodes.find((n) => n.id === 'folder:local:feat/ui');
    expect(featFolder?.refCount).toBe(4);
    expect(uiFolder?.refCount).toBe(2);
    expect(uiFolder?.parentId).toBe('folder:local:feat');

    // 折叠 feat/ui 后隐藏其子分支，但保留 feat/a 与 feat/b
    const collapsedUi = flattenVisibleRefTreeNodes({
      mode: 'local',
      snapshot: snap,
      collapsedIds: ['folder:local:feat/ui'],
    });
    expect(collapsedUi.some((n) => n.id === 'refs/heads/feat/ui/tree')).toBe(false);
    expect(collapsedUi.some((n) => n.id === 'refs/heads/feat/a')).toBe(true);
    expect(collapsedUi.some((n) => n.id === 'refs/heads/feat/b')).toBe(true);

    // 折叠顶层 feat 后隐藏全部子目录与子分支
    const collapsedFeat = flattenVisibleRefTreeNodes({
      mode: 'local',
      snapshot: snap,
      collapsedIds: ['folder:local:feat'],
    });
    expect(collapsedFeat.map((n) => n.id)).toEqual([
      'refs/heads/develop',
      'refs/heads/main',
      'folder:local:feat',
    ]);
  });

  it('远端分支按 remoteName 分组再按 "/" 多级折叠，标签支持可选路径折叠与平铺模式', () => {
    const snap = makeSampleSnapshot();

    // 远端模式：先按 origin / upstream 分组，再在远端组内按 "/" 多级折叠
    const remoteNodes = flattenVisibleRefTreeNodes({
      mode: 'remote',
      snapshot: snap,
    });
    expect(remoteNodes.map((n) => `${n.kind}:${n.depth}:${n.label}`)).toEqual([
      'remote_group:0:origin',
      'ref:1:main',
      'folder:1:feat',
      'folder:2:ui',
      'ref:3:tree',
      'remote_group:0:upstream',
      'folder:1:release',
      'ref:2:v1.0',
    ]);

    const originTreeLeaf = remoteNodes.find(
      (n) => n.id === 'refs/remotes/origin/feat/ui/tree',
    );
    expect(originTreeLeaf?.parentId).toBe('folder:remote:origin:feat/ui');
    expect(originTreeLeaf?.displayPath).toBe('origin/feat/ui/tree');

    // 折叠远端 origin 组后隐藏其下全部层级
    const collapsedOrigin = flattenVisibleRefTreeNodes({
      mode: 'remote',
      snapshot: snap,
      collapsedIds: ['remote:origin'],
    });
    expect(
      collapsedOrigin.some((n) => n.id === 'refs/remotes/origin/feat/ui/tree'),
    ).toBe(false);
    expect(
      collapsedOrigin.some((n) => n.id === 'refs/remotes/upstream/release/v1.0'),
    ).toBe(true);

    // 标签模式（默认 collapseTagPaths=true）：按 "/" 折叠 release/2026
    const foldedTags = flattenVisibleRefTreeNodes({
      mode: 'tags',
      snapshot: snap,
      collapseTagPaths: true,
    });
    expect(foldedTags.map((n) => `${n.kind}:${n.depth}:${n.label}`)).toEqual([
      'ref:0:v0.1.0',
      'folder:0:release',
      'folder:1:2026',
      'ref:2:v1.0.0',
      'ref:2:v1.0.1',
    ]);

    // 标签模式（collapseTagPaths=false）：平铺展示全部完整标签名
    const flatTags = flattenVisibleRefTreeNodes({
      mode: 'tags',
      snapshot: snap,
      collapseTagPaths: false,
    });
    expect(flatTags.map((n) => `${n.kind}:${n.depth}:${n.label}`)).toEqual([
      'ref:0:release/2026/v1.0.0',
      'ref:0:release/2026/v1.0.1',
      'ref:0:v0.1.0',
    ]);

    // 全量模式：同时包含 local / remote / tag 三分组
    const allNodes = flattenVisibleRefTreeNodes({
      mode: 'all',
      snapshot: snap,
    });
    expect(allNodes.filter((n) => n.kind === 'section').map((n) => n.id)).toEqual([
      'section:local',
      'section:remote',
      'section:tags',
    ]);
  });

  it('正确计算 ahead/behind/分叉差值与上次 Fetch 相对时间，并通过 SSR 验证 HEAD、差值、脏标记、长名 title 与样式 Token 纪律', () => {
    expect(formatRefAheadBehind({ ahead: 2, behind: 0, diverged: false })).toEqual({
      ahead: 2,
      behind: 0,
      diverged: false,
      hasDelta: true,
      ariaLabel: '领先 2 个提交',
    });
    expect(formatRefAheadBehind({ ahead: 0, behind: 3, diverged: false })).toEqual({
      ahead: 0,
      behind: 3,
      diverged: false,
      hasDelta: true,
      ariaLabel: '落后 3 个提交',
    });
    expect(formatRefAheadBehind({ ahead: 4, behind: 2, diverged: true })).toEqual({
      ahead: 4,
      behind: 2,
      diverged: true,
      hasDelta: true,
      ariaLabel: '与上游已分叉，领先 4 个提交，落后 2 个提交',
    });
    expect(formatRefAheadBehind(null).hasDelta).toBe(false);

    expect(formatRefTreeLastFetchTime(null, FIXED_NOW_MS)).toBe('尚未 Fetch');
    expect(formatRefTreeLastFetchTime(FIXED_NOW_MS - 10_000, FIXED_NOW_MS)).toBe(
      '刚刚 Fetch',
    );
    expect(formatRefTreeLastFetchTime(FETCH_5_MIN_AGO_MS, FIXED_NOW_MS)).toBe(
      '5 分钟前 Fetch',
    );
    expect(
      formatRefTreeLastFetchTime(FIXED_NOW_MS - 3 * 3_600_000, FIXED_NOW_MS),
    ).toBe('3 小时前 Fetch');

    const snap = makeSampleSnapshot();
    const { body } = render(RefTree, {
      props: {
        mode: 'local',
        snapshot: snap,
        nowMs: FIXED_NOW_MS,
        selectedRef: 'refs/heads/main',
      },
    });

    // HEAD 指示、工作区脏标记、上次 Fetch 时间
    expect(body).toContain('data-testid="ref-tree-head-indicator"');
    expect(body).toContain('data-head="true"');
    expect(body).toContain('data-testid="ref-tree-dirty-indicator"');
    expect(body).toContain('data-testid="ref-tree-status-dirty"');
    expect(body).toContain('data-testid="ref-tree-last-fetch"');
    expect(body).toContain('5 分钟前 Fetch');

    // ahead / behind / diverged 差值徽标（UI-2 P1-02：同时展示 ↑m ↓n 时不叠加冗余 ⇅，保留分叉样式与中文无障碍说明）
    expect(body).toContain('↑2');
    expect(body).toContain('↓3');
    expect(body).toContain('↑4');
    expect(body).toContain('↓2');
    expect(body).toContain('data-diverged="true"');
    expect(body).toContain('ref-sync-badge-diverged');
    expect(body).toContain('与上游已分叉，领先 4 个提交，落后 2 个提交');
    expect(body).not.toContain('data-testid="ref-tree-diverged-badge"');

    // 长分支名带完整 title 提示与多级深度缩进变量
    expect(body).toContain(
      'title="feat/ui/very-long-branch-name-for-ellipsis-and-tooltip-verification"',
    );
    expect(body).toContain('--tree-depth: 2');

    // 单一 Tab 停靠点（roving tabindex）
    expect(body.match(/tabindex="0"/g) ?? []).toHaveLength(1);

    // 静态规范检查：CSS Token 纪律（零硬编码 px/em）、零越层 Tauri 导入、零直接 Git 写 IPC
    const unsafeDoubleCastRe = new RegExp('\\bas\\s+unknown\\s+as\\b');
    for (const relPath of [
      'src/components/sidebar/RefTree.svelte',
      'src/components/sidebar/Branches.svelte',
    ]) {
      const source = fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');
      const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(source);
      expect(styleMatch).not.toBeNull();
      const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
      expect(styleBody).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em)\b/);
      expect(source).not.toContain('@tauri-apps/api');
      expect(source).not.toContain('repoCheckoutRef');
      expect(source).not.toContain('repoBranchCreate');
      expect(source).not.toContain('repoBranchDelete');
      expect(source).not.toContain('navigator.clipboard');
      expect(source).not.toMatch(unsafeDoubleCastRe);
    }

    // 同步验证 Branches.svelte SSR 渲染包含区块标题、分支计数、上次 Fetch 时间、工作区脏状态与嵌套 RefTree
    const branchesSsr = render(Branches, {
      props: {
        snapshot: snap,
        nowMs: FIXED_NOW_MS,
        selectedRef: 'refs/heads/main',
      },
    });
    expect(branchesSsr.body).toContain('data-testid="branches-section"');
    expect(branchesSsr.body).toContain('data-testid="branches-section-toggle"');
    expect(branchesSsr.body).toContain('BRANCHES');
    expect(branchesSsr.body).toContain('data-testid="branches-last-fetch"');
    expect(branchesSsr.body).toContain('5 分钟前 Fetch');
    expect(branchesSsr.body).toContain('data-testid="branches-dirty-badge"');
    expect(branchesSsr.body).toContain('data-testid="branches-tree-branch-main"');
    expect(branchesSsr.body).toContain('data-testid="branches-tree-folder-feat"');
    expect(branchesSsr.body).toContain('data-testid="branches-tree-head-indicator"');
    expect(branchesSsr.body).toContain('data-diverged="true"');
    expect(branchesSsr.body).toContain('ref-sync-badge-diverged');
    expect(branchesSsr.body).toContain('与上游已分叉，领先 4 个提交，落后 2 个提交');
  });
});

describe('11C.2 RefTree 完整键盘导航与真实 DOM 交互（b02）', () => {
  it('resolveRefTreeKeyAction 完整覆盖 ArrowDown/Up/Right/Left、Home/End、Enter 与不劫持 Cmd/Ctrl+C', () => {
    const snap = makeSampleSnapshot();
    const nodes = flattenVisibleRefTreeNodes({
      mode: 'local',
      snapshot: snap,
    });

    // ArrowDown / ArrowUp 顺序移动与边界钳位
    expect(
      resolveRefTreeKeyAction(nodes, 'refs/heads/develop', { key: 'ArrowDown' }),
    ).toEqual({ type: 'focus', nodeId: 'refs/heads/main' });
    expect(
      resolveRefTreeKeyAction(nodes, 'refs/heads/develop', { key: 'ArrowUp' }),
    ).toEqual({ type: 'focus', nodeId: 'refs/heads/develop' });
    expect(
      resolveRefTreeKeyAction(nodes, 'refs/heads/main', { key: 'ArrowDown' }),
    ).toEqual({ type: 'focus', nodeId: 'folder:local:feat' });

    // Home / End
    expect(
      resolveRefTreeKeyAction(nodes, 'folder:local:feat', { key: 'Home' }),
    ).toEqual({ type: 'focus', nodeId: 'refs/heads/develop' });
    expect(
      resolveRefTreeKeyAction(nodes, 'refs/heads/develop', { key: 'End' }),
    ).toEqual({
      type: 'focus',
      nodeId:
        'refs/heads/feat/ui/very-long-branch-name-for-ellipsis-and-tooltip-verification',
    });

    // ArrowRight 在已展开文件夹进入首子项
    expect(
      resolveRefTreeKeyAction(nodes, 'folder:local:feat', { key: 'ArrowRight' }),
    ).toEqual({ type: 'focus', nodeId: 'refs/heads/feat/a' });

    // ArrowLeft 在子项回跳父文件夹；在已展开文件夹执行折叠
    expect(
      resolveRefTreeKeyAction(nodes, 'refs/heads/feat/ui/tree', {
        key: 'ArrowLeft',
      }),
    ).toEqual({ type: 'focus', nodeId: 'folder:local:feat/ui' });
    expect(
      resolveRefTreeKeyAction(nodes, 'folder:local:feat/ui', {
        key: 'ArrowLeft',
      }),
    ).toEqual({ type: 'collapse', nodeId: 'folder:local:feat/ui' });

    // ArrowRight 在已折叠文件夹执行展开
    const collapsedNodes = flattenVisibleRefTreeNodes({
      mode: 'local',
      snapshot: snap,
      collapsedIds: ['folder:local:feat/ui'],
    });
    expect(
      resolveRefTreeKeyAction(collapsedNodes, 'folder:local:feat/ui', {
        key: 'ArrowRight',
      }),
    ).toEqual({ type: 'expand', nodeId: 'folder:local:feat/ui' });

    // Enter 在叶子引用节点触发 BrowseHistory，在文件夹节点切换折叠
    const enterLeaf = resolveRefTreeKeyAction(
      nodes,
      'refs/heads/feat/ui/tree',
      { key: 'Enter' },
    );
    expect(enterLeaf.type).toBe('select');
    if (enterLeaf.type === 'select') {
      expect(enterLeaf.intent).toBe('BrowseHistory');
      expect(enterLeaf.entry.fullName).toBe('refs/heads/feat/ui/tree');
    }
    expect(
      resolveRefTreeKeyAction(nodes, 'folder:local:feat', { key: 'Enter' }),
    ).toEqual({ type: 'toggle', nodeId: 'folder:local:feat' });

    // 绝不拦截 Cmd+C / Ctrl+C
    expect(
      resolveRefTreeKeyAction(nodes, 'refs/heads/main', {
        key: 'c',
        metaKey: true,
      }),
    ).toEqual({ type: 'none' });
    expect(
      resolveRefTreeKeyAction(nodes, 'refs/heads/main', {
        key: 'c',
        ctrlKey: true,
      }),
    ).toEqual({ type: 'none' });

    // focusRefTreeNode 真实调用目标节点 .focus()
    const focused: string[] = [];
    const fakeRoot: SidebarTreeDomRoot = {
      querySelector(selector: string) {
        if (selector === '[data-node-id="refs/heads/feat/ui/tree"]') {
          return { focus: () => focused.push('refs/heads/feat/ui/tree') };
        }
        return null;
      },
    };
    expect(focusRefTreeNode(fakeRoot, 'refs/heads/feat/ui/tree')).toBe(true);
    expect(focusRefTreeNode(fakeRoot, 'nonexistent')).toBe(false);
    expect(focused).toEqual(['refs/heads/feat/ui/tree']);
  });

  it('挂载真实 RefTree.svelte：点击折叠/展开多层目录、键盘上下左右与 Enter 导航，严格区分单击 BrowseHistory 与双击 Checkout', async () => {
    const snap = makeSampleSnapshot();
    const browseSpy = vi.fn<(payload: RefTreeSelectPayload) => void>();
    const checkoutSpy = vi.fn<(payload: RefTreeSelectPayload) => void>();
    const selectSpy = vi.fn<(payload: RefTreeSelectPayload) => void>();
    const toggleSpy = vi.fn<(nodeId: string, collapsed: boolean) => void>();

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientRefTree = await compileClientSvelteComponent<{
        mode?: RefTreeMode;
        snapshot?: RefTreeSnapshot | null;
        nowMs?: number;
        onBrowseRef?: (payload: RefTreeSelectPayload) => void;
        onCheckoutRef?: (payload: RefTreeSelectPayload) => void;
        onSelect?: (payload: RefTreeSelectPayload) => void;
        onToggleCollapse?: (nodeId: string, collapsed: boolean) => void;
      }>('src/components/sidebar/RefTree.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientRefTree, {
        target: root,
        renderer: host.renderer,
        props: {
          mode: 'local',
          snapshot: snap,
          nowMs: FIXED_NOW_MS,
          onBrowseRef: browseSpy,
          onCheckoutRef: checkoutSpy,
          onSelect: selectSpy,
          onToggleCollapse: toggleSpy,
        },
      });
      flushSync();

      // 初始多级目录全部展开可见
      const featFolder = host.findByTestId(root, 'ref-tree-folder-feat');
      const uiFolder = host.findByTestId(root, 'ref-tree-folder-feat/ui');
      const treeLeaf = host.findByTestId(root, 'ref-tree-branch-feat/ui/tree');
      expect(featFolder).not.toBeNull();
      expect(uiFolder).not.toBeNull();
      expect(treeLeaf).not.toBeNull();

      // 单击分支：只触发 BrowseHistory，绝不触发 Checkout
      host.dispatchEvent(treeLeaf!, 'click');
      flushSync();
      expect(browseSpy).toHaveBeenCalledTimes(1);
      expect(browseSpy.mock.calls[0]?.[0].intent).toBe('BrowseHistory');
      expect(browseSpy.mock.calls[0]?.[0].entry.fullName).toBe(
        'refs/heads/feat/ui/tree',
      );
      expect(checkoutSpy).not.toHaveBeenCalled();

      // 双击分支：触发 Checkout（intent: 'Checkout'）
      host.dispatchEvent(treeLeaf!, 'dblclick');
      flushSync();
      expect(checkoutSpy).toHaveBeenCalledTimes(1);
      expect(checkoutSpy.mock.calls[0]?.[0].intent).toBe('Checkout');
      expect(checkoutSpy.mock.calls[0]?.[0].entry.fullName).toBe(
        'refs/heads/feat/ui/tree',
      );

      // 键盘导航：当前聚焦在 feat/ui/tree -> ArrowLeft 回跳到 feat/ui 文件夹
      const treeEl = host.findByTestId(root, 'ref-tree-tree');
      expect(treeEl).not.toBeNull();
      host.dispatchEvent(treeEl!, 'keydown', { key: 'ArrowLeft' });
      flushSync();
      expect(document.activeElement).toBe(
        host.findByTestId(root, 'ref-tree-folder-feat/ui'),
      );

      // 在已展开的 feat/ui 文件夹按 ArrowLeft -> 折叠文件夹并隐藏 feat/ui/tree
      host.dispatchEvent(treeEl!, 'keydown', { key: 'ArrowLeft' });
      flushSync();
      expect(toggleSpy).toHaveBeenCalledWith('folder:local:feat/ui', true);
      expect(host.findByTestId(root, 'ref-tree-branch-feat/ui/tree')).toBeNull();

      // 按 ArrowRight -> 展开 feat/ui 文件夹
      host.dispatchEvent(treeEl!, 'keydown', { key: 'ArrowRight' });
      flushSync();
      expect(toggleSpy).toHaveBeenCalledWith('folder:local:feat/ui', false);
      expect(
        host.findByTestId(root, 'ref-tree-branch-feat/ui/tree'),
      ).not.toBeNull();

      // 再按 ArrowRight -> 进入首子项 feat/ui/tree 并实际移动焦点
      host.dispatchEvent(treeEl!, 'keydown', { key: 'ArrowRight' });
      flushSync();
      expect(document.activeElement).toBe(
        host.findByTestId(root, 'ref-tree-branch-feat/ui/tree'),
      );

      // 按 Enter -> 触发 BrowseHistory（绝不触发 Checkout）
      const checkoutCountBeforeEnter = checkoutSpy.mock.calls.length;
      host.dispatchEvent(treeEl!, 'keydown', { key: 'Enter' });
      flushSync();
      expect(browseSpy).toHaveBeenCalledTimes(2);
      expect(browseSpy.mock.calls[1]?.[0].intent).toBe('BrowseHistory');
      expect(browseSpy.mock.calls[1]?.[0].source).toBe('keyboard');
      expect(checkoutSpy).toHaveBeenCalledTimes(checkoutCountBeforeEnter);
      expect(selectSpy.mock.calls.map((c) => c[0].intent)).toEqual([
        'BrowseHistory',
        'Checkout',
        'BrowseHistory',
      ]);

      // ArrowUp / ArrowDown 移动焦点验证
      host.dispatchEvent(treeEl!, 'keydown', { key: 'ArrowUp' });
      flushSync();
      expect(document.activeElement).toBe(
        host.findByTestId(root, 'ref-tree-folder-feat/ui'),
      );
      host.dispatchEvent(treeEl!, 'keydown', { key: 'ArrowDown' });
      flushSync();
      expect(document.activeElement).toBe(
        host.findByTestId(root, 'ref-tree-branch-feat/ui/tree'),
      );

      // 点击顶层 feat 文件夹折叠 -> 隐藏整个子树，再次点击恢复
      host.dispatchEvent(featFolder!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'ref-tree-folder-feat/ui')).toBeNull();
      expect(host.findByTestId(root, 'ref-tree-branch-feat/a')).toBeNull();
      host.dispatchEvent(featFolder!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'ref-tree-branch-feat/a')).not.toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

describe('11C.2 Branches 区块、BrowseHistory vs Checkout 意图与 6 项右键菜单（b02 / b07）', () => {
  it('buildBranchContextMenuItems 严格按序生成 6 项，并精确区分当前 HEAD 分支与非 HEAD 分支的禁用条件与中文原因', () => {
    expect(BRANCH_CONTEXT_MENU_ACTION_ORDER).toEqual([
      'checkout',
      'new_branch_from',
      'rename',
      'delete',
      'merge_into_current',
      'rebase_current_onto',
    ]);

    const snap = makeSampleSnapshot();
    const headBranch = snap.localBranches[0];
    const otherBranch = snap.localBranches[2]; // feat/a

    // 非 HEAD 本地分支：全部 6 项启用
    const otherItems = buildBranchContextMenuItems(otherBranch);
    expect(otherItems.map((i) => i.label)).toEqual([
      'Checkout',
      'New Branch from…',
      'Rename…',
      'Delete…',
      'Merge into current',
      'Rebase current onto…',
    ]);
    expect(otherItems.every((i) => !i.disabled && i.disabledReason === null)).toBe(
      true,
    );

    // 当前 HEAD 分支：Checkout 与 Delete…（及自指向 Merge/Rebase）必须禁用并附带中文原因；New Branch from… 与 Rename… 保持启用
    const headItems = buildBranchContextMenuItems(headBranch);
    const byId = new Map(headItems.map((item) => [item.id, item]));

    expect(byId.get('checkout')?.disabled).toBe(true);
    expect(byId.get('checkout')?.disabledReason).toContain('当前已检出');

    expect(byId.get('delete')?.disabled).toBe(true);
    expect(byId.get('delete')?.disabledReason).toContain('无法删除当前检出的分支');

    expect(byId.get('merge_into_current')?.disabled).toBe(true);
    expect(byId.get('merge_into_current')?.disabledReason).toContain('自身');

    expect(byId.get('rebase_current_onto')?.disabled).toBe(true);
    expect(byId.get('rebase_current_onto')?.disabledReason).toContain('自身');

    expect(byId.get('new_branch_from')?.disabled).toBe(false);
    expect(byId.get('rename')?.disabled).toBe(false);

    // 仓库忙碌态下全部写操作菜单项禁用
    const busyItems = buildBranchContextMenuItems(otherBranch, { isBusy: true });
    expect(busyItems.every((i) => i.disabled && i.disabledReason !== null)).toBe(
      true,
    );
  });

  it('挂载真实 Branches.svelte：验证单击仅 BrowseHistory、双击 Checkout、右键菜单全部 6 项回调、当前 HEAD 禁用态及 Escape/外部点击/切仓关闭', async () => {
    const snapStore = writable<RefTreeSnapshot>(makeSampleSnapshot());
    const snapSignal = fromStore(snapStore);

    const onSelectRef = vi.fn<(event: BranchSelectionEvent) => void>();
    const onBrowseRef = vi.fn<(event: BranchSelectionEvent) => void>();
    const onCheckoutRef = vi.fn<(event: BranchSelectionEvent) => void>();
    const onContextAction = vi.fn<(event: BranchContextActionEvent) => void>();
    const onNewBranchFrom = vi.fn<(entry: RefEntry) => void>();
    const onRenameBranch = vi.fn<(entry: RefEntry) => void>();
    const onDeleteBranch = vi.fn<(entry: RefEntry) => void>();
    const onMergeIntoCurrent = vi.fn<(entry: RefEntry) => void>();
    const onRebaseCurrentOnto = vi.fn<(entry: RefEntry) => void>();

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientBranches = await compileClientSvelteComponent<{
        snapshot?: RefTreeSnapshot | null;
        nowMs?: number;
        onSelectRef?: (event: BranchSelectionEvent) => void;
        onBrowseRef?: (event: BranchSelectionEvent) => void;
        onCheckoutRef?: (event: BranchSelectionEvent) => void;
        onContextAction?: (event: BranchContextActionEvent) => void;
        onNewBranchFrom?: (entry: RefEntry) => void;
        onRenameBranch?: (entry: RefEntry) => void;
        onDeleteBranch?: (entry: RefEntry) => void;
        onMergeIntoCurrent?: (entry: RefEntry) => void;
        onRebaseCurrentOnto?: (entry: RefEntry) => void;
      }>('src/components/sidebar/Branches.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientBranches, {
        target: root,
        renderer: host.renderer,
        props: {
          get snapshot() {
            return snapSignal.current;
          },
          nowMs: FIXED_NOW_MS,
          onSelectRef,
          onBrowseRef,
          onCheckoutRef,
          onContextAction,
          onNewBranchFrom,
          onRenameBranch,
          onDeleteBranch,
          onMergeIntoCurrent,
          onRebaseCurrentOnto,
        },
      });
      flushSync();

      // 区块标题、计数、上次 Fetch 时间与工作区脏状态展示
      expect(host.findByTestId(root, 'branches-section')).not.toBeNull();
      expect(host.getTextContent(host.findByTestId(root, 'branches-section-count')!)).toContain('6');
      expect(host.getTextContent(host.findByTestId(root, 'branches-last-fetch')!)).toContain(
        '5 分钟前 Fetch',
      );
      expect(host.findByTestId(root, 'branches-dirty-badge')).not.toBeNull();

      const mainBtn = host.findByTestId(root, 'branches-tree-branch-main');
      const featABtn = host.findByTestId(root, 'branches-tree-branch-feat/a');
      expect(mainBtn).not.toBeNull();
      expect(featABtn).not.toBeNull();

      // 1. 单击非 HEAD 分支 feat/a：仅触发 BrowseHistory，绝不触发 Checkout
      host.dispatchEvent(featABtn!, 'click');
      flushSync();
      expect(onBrowseRef).toHaveBeenCalledTimes(1);
      expect(onBrowseRef.mock.calls[0]?.[0]).toMatchObject({
        refName: 'refs/heads/feat/a',
        shortName: 'feat/a',
        intent: 'BrowseHistory',
        source: 'click',
      });
      expect(onSelectRef).toHaveBeenCalledTimes(1);
      expect(onSelectRef.mock.calls[0]?.[0].intent).toBe('BrowseHistory');
      expect(onCheckoutRef).not.toHaveBeenCalled();

      // 2. 双击非 HEAD 分支 feat/a：触发 Checkout（intent: 'Checkout'）
      host.dispatchEvent(featABtn!, 'dblclick');
      flushSync();
      expect(onCheckoutRef).toHaveBeenCalledTimes(1);
      expect(onCheckoutRef.mock.calls[0]?.[0]).toMatchObject({
        refName: 'refs/heads/feat/a',
        shortName: 'feat/a',
        intent: 'Checkout',
        source: 'double_click',
      });

      // 3. 双击当前 HEAD 分支 main：不触发多余 Checkout
      host.dispatchEvent(mainBtn!, 'dblclick');
      flushSync();
      expect(onCheckoutRef).toHaveBeenCalledTimes(1);

      // 4. 右键非 HEAD 分支 feat/a，依次验证全部 6 项菜单回调
      const openMenuOnFeatA = () => {
        host.dispatchEvent(featABtn!, 'contextmenu', {
          clientX: 120,
          clientY: 160,
        });
        flushSync();
        expect(host.findByTestId(root, 'branch-context-menu')).not.toBeNull();
      };

      // (1) Checkout
      openMenuOnFeatA();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-checkout')!,
        'click',
      );
      flushSync();
      expect(host.findByTestId(root, 'branch-context-menu')).toBeNull();
      expect(onCheckoutRef).toHaveBeenCalledTimes(2);
      expect(onCheckoutRef.mock.calls[1]?.[0]).toMatchObject({
        refName: 'refs/heads/feat/a',
        intent: 'Checkout',
        source: 'context_menu',
      });
      expect(onContextAction).toHaveBeenLastCalledWith(
        expect.objectContaining({
          action: 'checkout',
          refName: 'refs/heads/feat/a',
          intent: 'Checkout',
        }),
      );

      // (2) New Branch from…
      openMenuOnFeatA();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-new_branch_from')!,
        'click',
      );
      flushSync();
      expect(onNewBranchFrom).toHaveBeenCalledTimes(1);
      expect(onNewBranchFrom.mock.calls[0]?.[0].fullName).toBe('refs/heads/feat/a');
      expect(onContextAction).toHaveBeenLastCalledWith(
        expect.objectContaining({
          action: 'new_branch_from',
          refName: 'refs/heads/feat/a',
        }),
      );

      // (3) Rename…
      openMenuOnFeatA();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-rename')!,
        'click',
      );
      flushSync();
      expect(onRenameBranch).toHaveBeenCalledTimes(1);
      expect(onRenameBranch.mock.calls[0]?.[0].fullName).toBe('refs/heads/feat/a');
      expect(onContextAction).toHaveBeenLastCalledWith(
        expect.objectContaining({ action: 'rename', refName: 'refs/heads/feat/a' }),
      );

      // (4) Delete…
      openMenuOnFeatA();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-delete')!,
        'click',
      );
      flushSync();
      expect(onDeleteBranch).toHaveBeenCalledTimes(1);
      expect(onDeleteBranch.mock.calls[0]?.[0].fullName).toBe('refs/heads/feat/a');
      expect(onContextAction).toHaveBeenLastCalledWith(
        expect.objectContaining({ action: 'delete', refName: 'refs/heads/feat/a' }),
      );

      // (5) Merge into current
      openMenuOnFeatA();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-merge_into_current')!,
        'click',
      );
      flushSync();
      expect(onMergeIntoCurrent).toHaveBeenCalledTimes(1);
      expect(onMergeIntoCurrent.mock.calls[0]?.[0].fullName).toBe(
        'refs/heads/feat/a',
      );
      expect(onContextAction).toHaveBeenLastCalledWith(
        expect.objectContaining({
          action: 'merge_into_current',
          refName: 'refs/heads/feat/a',
        }),
      );

      // (6) Rebase current onto…
      openMenuOnFeatA();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-rebase_current_onto')!,
        'click',
      );
      flushSync();
      expect(onRebaseCurrentOnto).toHaveBeenCalledTimes(1);
      expect(onRebaseCurrentOnto.mock.calls[0]?.[0].fullName).toBe(
        'refs/heads/feat/a',
      );
      expect(onContextAction).toHaveBeenLastCalledWith(
        expect.objectContaining({
          action: 'rebase_current_onto',
          refName: 'refs/heads/feat/a',
        }),
      );

      // 5. 右键当前 HEAD 分支 main：验证 Checkout 与 Delete… 禁用、aria-disabled、title、可见中文原因，且强行点击不触发回调
      host.dispatchEvent(mainBtn!, 'contextmenu', { clientX: 80, clientY: 90 });
      flushSync();
      const headCheckoutBtn = host.findByTestId(
        root,
        'branch-context-action-checkout',
      )!;
      const headDeleteBtn = host.findByTestId(
        root,
        'branch-context-action-delete',
      )!;
      const headNewBtn = host.findByTestId(
        root,
        'branch-context-action-new_branch_from',
      )!;
      const headRenameBtn = host.findByTestId(
        root,
        'branch-context-action-rename',
      )!;

      expect(headCheckoutBtn.disabled).toBe(true);
      expect(headCheckoutBtn.getAttribute('aria-disabled')).toBe('true');
      expect(headCheckoutBtn.getAttribute('title')).toContain('当前已检出');
      expect(
        host.getTextContent(
          host.findByTestId(root, 'branch-context-reason-checkout')!,
        ),
      ).toContain('当前已检出');

      expect(headDeleteBtn.disabled).toBe(true);
      expect(headDeleteBtn.getAttribute('aria-disabled')).toBe('true');
      expect(headDeleteBtn.getAttribute('title')).toContain('无法删除当前检出的分支');
      expect(
        host.getTextContent(
          host.findByTestId(root, 'branch-context-reason-delete')!,
        ),
      ).toContain('无法删除当前检出的分支');

      // 当前分支的 New Branch from… 与 Rename… 仍启用
      expect(headNewBtn.disabled).toBe(false);
      expect(headRenameBtn.disabled).toBe(false);

      // 对禁用按钮派发 click 绝不触发任何回调且菜单不错误提交
      const checkoutCountBefore = onCheckoutRef.mock.calls.length;
      const deleteCountBefore = onDeleteBranch.mock.calls.length;
      host.dispatchEvent(headCheckoutBtn, 'click');
      host.dispatchEvent(headDeleteBtn, 'click');
      flushSync();
      expect(onCheckoutRef).toHaveBeenCalledTimes(checkoutCountBefore);
      expect(onDeleteBranch).toHaveBeenCalledTimes(deleteCountBefore);

      // 6. Escape 键关闭菜单并将焦点安全归还到原分支节点 main
      host.dispatchWindowEvent('keydown', {
        key: 'Escape',
        preventDefault: () => {},
      });
      flushSync();
      expect(host.findByTestId(root, 'branch-context-menu')).toBeNull();
      expect(document.activeElement).toBe(mainBtn);

      // 7. 点击菜单内部不关闭，点击外部区域立即关闭
      host.dispatchEvent(featABtn!, 'contextmenu', { clientX: 60, clientY: 60 });
      flushSync();
      const menuHeader = host.findByTestId(root, 'branch-context-menu-header')!;
      host.dispatchWindowEvent('mousedown', { target: menuHeader });
      flushSync();
      expect(host.findByTestId(root, 'branch-context-menu')).not.toBeNull();

      const outsideTarget = host.createHostRoot();
      host.dispatchWindowEvent('mousedown', { target: outsideTarget });
      flushSync();
      expect(host.findByTestId(root, 'branch-context-menu')).toBeNull();

      // 8. 切换仓库时自动关闭旧仓右键菜单并刷新 Fetch 时间与脏状态
      host.dispatchEvent(featABtn!, 'contextmenu', { clientX: 60, clientY: 60 });
      flushSync();
      expect(host.findByTestId(root, 'branch-context-menu')).not.toBeNull();

      snapSignal.current = makeSampleSnapshot({
        repoId: 'repo-other',
        dirty: false,
        lastFetchTimestampMs: FIXED_NOW_MS - 15_000,
      });
      flushSync();
      expect(host.findByTestId(root, 'branch-context-menu')).toBeNull();
      expect(host.findByTestId(root, 'branches-dirty-badge')).toBeNull();
      expect(host.getTextContent(host.findByTestId(root, 'branches-last-fetch')!)).toContain(
        '刚刚 Fetch',
      );
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('标签模式下单击仅触发 BrowseHistory，双击触发 Checkout（b02）', async () => {
    const snap = makeSampleSnapshot();
    const onBrowseRef = vi.fn<(event: BranchSelectionEvent) => void>();
    const onCheckoutRef = vi.fn<(event: BranchSelectionEvent) => void>();

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientBranches = await compileClientSvelteComponent<{
        snapshot?: RefTreeSnapshot | null;
        mode?: RefTreeMode;
        title?: string;
        showStatusMeta?: boolean;
        onBrowseRef?: (event: BranchSelectionEvent) => void;
        onCheckoutRef?: (event: BranchSelectionEvent) => void;
      }>('src/components/sidebar/Branches.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientBranches, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: snap,
          mode: 'tags',
          title: 'TAGS',
          showStatusMeta: false,
          onBrowseRef,
          onCheckoutRef,
        },
      });
      flushSync();

      const tagBtn = host.findByTestId(
        root,
        'branches-tree-tag-release/2026/v1.0.0',
      );
      expect(tagBtn).not.toBeNull();

      // 单击标签仅浏览历史，不检出
      host.dispatchEvent(tagBtn!, 'click');
      flushSync();
      expect(onBrowseRef).toHaveBeenCalledTimes(1);
      expect(onBrowseRef.mock.calls[0]?.[0]).toMatchObject({
        refName: 'refs/tags/release/2026/v1.0.0',
        intent: 'BrowseHistory',
        source: 'click',
      });
      expect(onCheckoutRef).not.toHaveBeenCalled();

      // 双击标签触发 Checkout
      host.dispatchEvent(tagBtn!, 'dblclick');
      flushSync();
      expect(onCheckoutRef).toHaveBeenCalledTimes(1);
      expect(onCheckoutRef.mock.calls[0]?.[0]).toMatchObject({
        refName: 'refs/tags/release/2026/v1.0.0',
        intent: 'Checkout',
        source: 'double_click',
      });
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

describe('11C.2 R2 远端/标签上下文菜单、键盘定位、多实例互斥与真实 Sidebar 宿主零直调 IPC（C-R1-P1-07 / §七）', () => {
  it('resolveRefTreeNodeContextMenuAnchor 优先使用节点 DOM getBoundingClientRect() 附近坐标，不可用或零尺寸时兜底 (0, 0)', () => {
    const validRoot: SidebarTreeDomRoot = {
      querySelector(selector: string) {
        if (selector === '[data-node-id="refs/remotes/origin/main"]') {
          return {
            getBoundingClientRect: () => ({
              left: 24,
              top: 140,
              right: 224,
              bottom: 168,
              width: 200,
              height: 28,
            }),
          };
        }
        if (selector === '[data-node-id="refs/tags/v0.1.0"]') {
          return {
            getBoundingClientRect: () => ({
              left: 12,
              top: 80,
              width: 40,
              height: 24,
            }),
          };
        }
        if (selector === '[data-node-id="refs/heads/zero"]') {
          return {
            getBoundingClientRect: () => ({
              left: 0,
              top: 0,
              right: 0,
              bottom: 0,
              width: 0,
              height: 0,
            }),
          };
        }
        if (selector === '[data-node-id="refs/heads/broken"]') {
          return {
            getBoundingClientRect: () => {
              throw new Error('detached');
            },
          };
        }
        return null;
      },
    };

    expect(
      resolveRefTreeNodeContextMenuAnchor(validRoot, 'refs/remotes/origin/main'),
    ).toEqual({ clientX: 72, clientY: 168 });
    expect(
      resolveRefTreeNodeContextMenuAnchor(validRoot, 'refs/tags/v0.1.0'),
    ).toEqual({ clientX: 32, clientY: 104 });
    expect(
      resolveRefTreeNodeContextMenuAnchor(validRoot, 'refs/heads/zero'),
    ).toEqual({ clientX: 0, clientY: 0 });
    expect(
      resolveRefTreeNodeContextMenuAnchor(validRoot, 'refs/heads/broken'),
    ).toEqual({ clientX: 0, clientY: 0 });
    expect(resolveRefTreeNodeContextMenuAnchor(null, 'refs/heads/main')).toEqual({
      clientX: 0,
      clientY: 0,
    });
  });

  it('独立 RefTree.svelte 在 local / remote / tags / all 四种模式下均完整触发右键与键盘（ContextMenu / Shift+F10）上下文菜单及坐标定位，且零直接 IPC 调用', async () => {
    const snap = makeSampleSnapshot();
    const ipcInvokeSpy = vi.fn<
      (command: string, args?: Record<string, unknown>) => void
    >();
    const spyTransport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        ipcInvokeSpy(command, args);
        throw new Error('RefTree must never invoke IPC directly');
      },
    };
    const previousTransport = getIpcTransportAdapter();
    setIpcTransportAdapter(spyTransport);

    const cases: readonly {
      mode: RefTreeMode;
      prefix: string;
      leafTestId: string;
      expectedFullName: string;
      nonLeafTestId: string;
    }[] = [
      {
        mode: 'local',
        prefix: 'branches-tree',
        leafTestId: 'branches-tree-branch-feat/a',
        expectedFullName: 'refs/heads/feat/a',
        nonLeafTestId: 'branches-tree-folder-feat',
      },
      {
        mode: 'remote',
        prefix: 'remotes-tree',
        leafTestId: 'remotes-tree-remote-branch-origin/feat/ui/tree',
        expectedFullName: 'refs/remotes/origin/feat/ui/tree',
        nonLeafTestId: 'remotes-tree-remote-origin',
      },
      {
        mode: 'tags',
        prefix: 'tags-tree',
        leafTestId: 'tags-tree-tag-release/2026/v1.0.0',
        expectedFullName: 'refs/tags/release/2026/v1.0.0',
        nonLeafTestId: 'tags-tree-tag-folder-release',
      },
      {
        mode: 'all',
        prefix: 'all-refs-tree',
        leafTestId: 'all-refs-tree-remote-branch-upstream/release/v1.0',
        expectedFullName: 'refs/remotes/upstream/release/v1.0',
        nonLeafTestId: 'all-refs-tree-section-remote',
      },
    ];

    try {
      for (const tc of cases) {
        const contextMenuSpy = vi.fn<(payload: RefTreeContextMenuPayload) => void>();
        const host = createInMemorySvelteRenderer();
        const restoreGlobals = host.installDomGlobals();
        let mounted: Record<string, unknown> | null = null;
        try {
          const ClientRefTree = await compileClientSvelteComponent<{
            mode?: RefTreeMode;
            snapshot?: RefTreeSnapshot | null;
            testIdPrefix?: string;
            onContextMenu?: (payload: RefTreeContextMenuPayload) => void;
          }>('src/components/sidebar/RefTree.svelte', host.renderer);

          const root = host.createHostRoot();
          mounted = mount(ClientRefTree, {
            target: root,
            renderer: host.renderer,
            props: {
              mode: tc.mode,
              snapshot: snap,
              testIdPrefix: tc.prefix,
              onContextMenu: contextMenuSpy,
            },
          });
          flushSync();

          const leafBtn = host.findByTestId(root, tc.leafTestId);
          const nonLeafBtn = host.findByTestId(root, tc.nonLeafTestId);
          expect(leafBtn).not.toBeNull();
          expect(nonLeafBtn).not.toBeNull();

          // 1. 鼠标右键触发叶子节点上下文菜单
          host.dispatchEvent(leafBtn!, 'contextmenu', {
            clientX: 135,
            clientY: 245,
          });
          flushSync();
          expect(contextMenuSpy).toHaveBeenCalledTimes(1);
          expect(contextMenuSpy.mock.calls[0]?.[0]).toMatchObject({
            clientX: 135,
            clientY: 245,
            entry: { fullName: tc.expectedFullName },
            node: { id: tc.expectedFullName, kind: 'ref' },
          });

          // 2. 键盘 ContextMenu 使用节点 DOM getBoundingClientRect() 计算节点附近坐标
          leafBtn!.getBoundingClientRect = () => ({
            left: 30,
            top: 150,
            right: 230,
            bottom: 178,
            width: 200,
            height: 28,
          });
          host.dispatchEvent(leafBtn!, 'keydown', { key: 'ContextMenu' });
          flushSync();
          expect(contextMenuSpy).toHaveBeenCalledTimes(2);
          expect(contextMenuSpy.mock.calls[1]?.[0]).toMatchObject({
            clientX: 78,
            clientY: 178,
            entry: { fullName: tc.expectedFullName },
          });

          // 3. 键盘 Shift+F10 在零尺寸节点上安全兜底 (0, 0)
          leafBtn!.getBoundingClientRect = () => ({
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
            width: 0,
            height: 0,
          });
          host.dispatchEvent(leafBtn!, 'keydown', {
            key: 'F10',
            shiftKey: true,
          });
          flushSync();
          expect(contextMenuSpy).toHaveBeenCalledTimes(3);
          expect(contextMenuSpy.mock.calls[2]?.[0]).toMatchObject({
            clientX: 0,
            clientY: 0,
            entry: { fullName: tc.expectedFullName },
          });

          // 4. 非叶子节点（文件夹 / 远端分组 / 分区）绝不误触发上下文菜单
          host.dispatchEvent(nonLeafBtn!, 'contextmenu', {
            clientX: 40,
            clientY: 40,
          });
          host.dispatchEvent(nonLeafBtn!, 'keydown', { key: 'ContextMenu' });
          host.dispatchEvent(nonLeafBtn!, 'keydown', {
            key: 'F10',
            shiftKey: true,
          });
          flushSync();
          expect(contextMenuSpy).toHaveBeenCalledTimes(3);
        } finally {
          if (mounted !== null) {
            await unmount(mounted);
          }
          restoreGlobals();
        }
      }

      // 行为级证明：独立 RefTree 绝不直接触发任何 IPC 命令
      expect(ipcInvokeSpy).not.toHaveBeenCalled();
    } finally {
      setIpcTransportAdapter(previousTransport);
    }
  });

  it('Branches.svelte 在 mode="remote" 与 mode="tags"（showSectionHeader=false, showStatusMeta=false）下展示 6 项菜单、正确禁用 Rename/Delete 并回调完整 fullName', async () => {
    const snap = makeSampleSnapshot();
    const remoteEntry = snap.remoteBranches[1]; // refs/remotes/origin/feat/ui/tree
    const tagEntry = snap.tags[1]; // refs/tags/release/2026/v1.0.0

    // 纯函数校验：ariaLabel 按 mode 区分且支持显式覆盖
    expect(resolveBranchesTreeAriaLabel('local')).toBe('本地分支引用树');
    expect(resolveBranchesTreeAriaLabel('remote')).toBe('远端分支引用树');
    expect(resolveBranchesTreeAriaLabel('tags')).toBe('标签引用树');
    expect(resolveBranchesTreeAriaLabel('tags', '自定义标签树')).toBe('自定义标签树');

    // 纯函数校验：普通远端分支为 7 项（含「创建本地跟踪分支…」且 Checkout 标注「检出（分离头）」），
    // 标签与 origin/HEAD 符号引用为标准 6 项（绝不误现「创建本地跟踪分支…」）
    const remoteHeadEntry: RefEntry = {
      fullName: 'refs/remotes/origin/HEAD',
      shortName: 'origin/HEAD',
      kind: 'RemoteBranch',
      targetOid: remoteEntry.targetOid,
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: 'origin',
    };

    const remoteItems = buildBranchContextMenuItems(remoteEntry);
    expect(remoteItems.map((i) => i.id)).toEqual([
      'checkout',
      'create_tracking_branch',
      'new_branch_from',
      'rename',
      'delete',
      'merge_into_current',
      'rebase_current_onto',
    ]);
    const remoteById = new Map(remoteItems.map((item) => [item.id, item]));
    expect(remoteById.get('checkout')?.label).toBe('检出（分离头）');
    expect(remoteById.get('create_tracking_branch')?.label).toContain('创建本地跟踪分支');
    expect(remoteById.get('create_tracking_branch')?.disabled).toBe(false);

    for (const nonTrackingEntry of [tagEntry, remoteHeadEntry]) {
      const nonTrackItems = buildBranchContextMenuItems(nonTrackingEntry);
      expect(nonTrackItems.map((i) => i.id)).toEqual([
        'checkout',
        'new_branch_from',
        'rename',
        'delete',
        'merge_into_current',
        'rebase_current_onto',
      ]);
    }

    for (const targetEntry of [remoteEntry, tagEntry]) {
      const items = buildBranchContextMenuItems(targetEntry);
      const byId = new Map(items.map((item) => [item.id, item]));
      expect(byId.get('checkout')?.disabled).toBe(false);
      expect(byId.get('new_branch_from')?.disabled).toBe(false);
      expect(byId.get('merge_into_current')?.disabled).toBe(false);
      expect(byId.get('rebase_current_onto')?.disabled).toBe(false);
      expect(byId.get('rename')?.disabled).toBe(true);
      expect(byId.get('rename')?.disabledReason).toContain('本地分支');
      expect(byId.get('delete')?.disabled).toBe(true);
      expect(byId.get('delete')?.disabledReason).toContain('本地分支');

      const busyItems = buildBranchContextMenuItems(targetEntry, { isBusy: true });
      expect(busyItems.every((i) => i.disabled && i.disabledReason !== null)).toBe(
        true,
      );
      const disabledItems = buildBranchContextMenuItems(targetEntry, {
        disabled: true,
      });
      expect(
        disabledItems.every((i) => i.disabled && i.disabledReason !== null),
      ).toBe(true);
    }

    const ipcInvokeSpy = vi.fn<
      (command: string, args?: Record<string, unknown>) => void
    >();
    const spyTransport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        ipcInvokeSpy(command, args);
        throw new Error('Branches must never invoke IPC directly');
      },
    };
    const previousTransport = getIpcTransportAdapter();
    setIpcTransportAdapter(spyTransport);

    try {
      // ── 1) mode="remote" 真实组件挂载交互 ──
      {
        const onSelectRef = vi.fn<(event: BranchSelectionEvent) => void>();
        const onBrowseRef = vi.fn<(event: BranchSelectionEvent) => void>();
        const onCheckoutRef = vi.fn<(event: BranchSelectionEvent) => void>();
        const onContextAction = vi.fn<(event: BranchContextActionEvent) => void>();
        const onNewBranchFrom = vi.fn<(entry: RefEntry) => void>();
        const onRenameBranch = vi.fn<(entry: RefEntry) => void>();
        const onDeleteBranch = vi.fn<(entry: RefEntry) => void>();
        const onMergeIntoCurrent = vi.fn<(entry: RefEntry) => void>();
        const onRebaseCurrentOnto = vi.fn<(entry: RefEntry) => void>();

        const host = createInMemorySvelteRenderer();
        const restoreGlobals = host.installDomGlobals();
        let mounted: Record<string, unknown> | null = null;
        try {
          const ClientBranches = await compileClientSvelteComponent<{
            snapshot?: RefTreeSnapshot | null;
            mode?: RefTreeMode;
            showSectionHeader?: boolean;
            showStatusMeta?: boolean;
            treeTestIdPrefix?: string;
            onSelectRef?: (event: BranchSelectionEvent) => void;
            onBrowseRef?: (event: BranchSelectionEvent) => void;
            onCheckoutRef?: (event: BranchSelectionEvent) => void;
            onContextAction?: (event: BranchContextActionEvent) => void;
            onNewBranchFrom?: (entry: RefEntry) => void;
            onRenameBranch?: (entry: RefEntry) => void;
            onDeleteBranch?: (entry: RefEntry) => void;
            onMergeIntoCurrent?: (entry: RefEntry) => void;
            onRebaseCurrentOnto?: (entry: RefEntry) => void;
          }>('src/components/sidebar/Branches.svelte', host.renderer);

          const root = host.createHostRoot();
          mounted = mount(ClientBranches, {
            target: root,
            renderer: host.renderer,
            props: {
              snapshot: snap,
              mode: 'remote',
              showSectionHeader: false,
              showStatusMeta: false,
              treeTestIdPrefix: 'remotes-tree',
              onSelectRef,
              onBrowseRef,
              onCheckoutRef,
              onContextAction,
              onNewBranchFrom,
              onRenameBranch,
              onDeleteBranch,
              onMergeIntoCurrent,
              onRebaseCurrentOnto,
            },
          });
          flushSync();

          expect(host.findByTestId(root, 'branches-section-toggle')).toBeNull();
          expect(host.findByTestId(root, 'branches-status-meta')).toBeNull();
          expect(
            host.findByTestId(root, 'remotes-tree-tree')?.getAttribute('aria-label'),
          ).toBe('远端分支引用树');

          const remoteLeaf = host.findByTestId(
            root,
            'remotes-tree-remote-branch-origin/feat/ui/tree',
          )!;
          expect(remoteLeaf).not.toBeNull();

          // 鼠标右键打开菜单并检查模式属性、目标完整引用、Rename/Delete 禁用与中文原因
          host.dispatchEvent(remoteLeaf, 'contextmenu', {
            clientX: 110,
            clientY: 180,
          });
          flushSync();
          const menu = host.findByTestId(root, 'branch-context-menu')!;
          expect(menu).not.toBeNull();
          expect(menu.getAttribute('data-menu-mode')).toBe('remote');
          expect(menu.getAttribute('data-target-ref')).toBe(
            'refs/remotes/origin/feat/ui/tree',
          );

          const renameBtn = host.findByTestId(root, 'branch-context-action-rename')!;
          const deleteBtn = host.findByTestId(root, 'branch-context-action-delete')!;
          expect(renameBtn.disabled).toBe(true);
          expect(renameBtn.getAttribute('aria-disabled')).toBe('true');
          expect(
            host.getTextContent(
              host.findByTestId(root, 'branch-context-reason-rename')!,
            ),
          ).toContain('本地分支');
          expect(deleteBtn.disabled).toBe(true);
          expect(deleteBtn.getAttribute('aria-disabled')).toBe('true');
          expect(
            host.getTextContent(
              host.findByTestId(root, 'branch-context-reason-delete')!,
            ),
          ).toContain('本地分支');

          // 强行点击禁用项绝不触发回调
          host.dispatchEvent(renameBtn, 'click');
          host.dispatchEvent(deleteBtn, 'click');
          flushSync();
          expect(onRenameBranch).not.toHaveBeenCalled();
          expect(onDeleteBranch).not.toHaveBeenCalled();
          expect(onContextAction).not.toHaveBeenCalled();

          // 点击 Checkout 触发完整引用与 Checkout 意图
          const checkoutBtn = host.findByTestId(
            root,
            'branch-context-action-checkout',
          )!;
          expect(checkoutBtn.disabled).toBe(false);
          host.dispatchEvent(checkoutBtn, 'click');
          flushSync();
          expect(host.findByTestId(root, 'branch-context-menu')).toBeNull();
          expect(onCheckoutRef).toHaveBeenCalledTimes(1);
          expect(onCheckoutRef.mock.calls[0]?.[0]).toMatchObject({
            refName: 'refs/remotes/origin/feat/ui/tree',
            shortName: 'origin/feat/ui/tree',
            intent: 'Checkout',
            source: 'context_menu',
          });
          expect(onSelectRef).toHaveBeenLastCalledWith(
            expect.objectContaining({
              refName: 'refs/remotes/origin/feat/ui/tree',
              intent: 'Checkout',
              source: 'context_menu',
            }),
          );
          expect(onContextAction).toHaveBeenLastCalledWith(
            expect.objectContaining({
              action: 'checkout',
              refName: 'refs/remotes/origin/feat/ui/tree',
              intent: 'Checkout',
            }),
          );

          // 依次验证 New Branch from… / Merge into current / Rebase current onto…
          const triggerRemoteAction = (
            actionId:
              | 'new_branch_from'
              | 'merge_into_current'
              | 'rebase_current_onto',
          ) => {
            host.dispatchEvent(remoteLeaf, 'contextmenu', {
              clientX: 110,
              clientY: 180,
            });
            flushSync();
            host.dispatchEvent(
              host.findByTestId(root, `branch-context-action-${actionId}`)!,
              'click',
            );
            flushSync();
          };

          triggerRemoteAction('new_branch_from');
          expect(onNewBranchFrom).toHaveBeenCalledTimes(1);
          expect(onNewBranchFrom.mock.calls[0]?.[0].fullName).toBe(
            'refs/remotes/origin/feat/ui/tree',
          );
          expect(onContextAction).toHaveBeenLastCalledWith(
            expect.objectContaining({
              action: 'new_branch_from',
              refName: 'refs/remotes/origin/feat/ui/tree',
            }),
          );

          triggerRemoteAction('merge_into_current');
          expect(onMergeIntoCurrent).toHaveBeenCalledTimes(1);
          expect(onMergeIntoCurrent.mock.calls[0]?.[0].fullName).toBe(
            'refs/remotes/origin/feat/ui/tree',
          );
          expect(onContextAction).toHaveBeenLastCalledWith(
            expect.objectContaining({
              action: 'merge_into_current',
              refName: 'refs/remotes/origin/feat/ui/tree',
            }),
          );

          triggerRemoteAction('rebase_current_onto');
          expect(onRebaseCurrentOnto).toHaveBeenCalledTimes(1);
          expect(onRebaseCurrentOnto.mock.calls[0]?.[0].fullName).toBe(
            'refs/remotes/origin/feat/ui/tree',
          );
          expect(onContextAction).toHaveBeenLastCalledWith(
            expect.objectContaining({
              action: 'rebase_current_onto',
              refName: 'refs/remotes/origin/feat/ui/tree',
            }),
          );

          // 键盘 Shift+F10 打开远端分支菜单后自动聚焦 Checkout，按 Enter 直接触发 Checkout
          host.dispatchEvent(remoteLeaf, 'keydown', {
            key: 'F10',
            shiftKey: true,
          });
          flushSync();
          const keyboardMenu = host.findByTestId(root, 'branch-context-menu')!;
          expect(keyboardMenu).not.toBeNull();
          expect(document.activeElement).toBe(
            host.findByTestId(root, 'branch-context-action-checkout'),
          );
          host.dispatchEvent(keyboardMenu, 'keydown', { key: 'Enter' });
          flushSync();
          expect(host.findByTestId(root, 'branch-context-menu')).toBeNull();
          expect(onCheckoutRef).toHaveBeenCalledTimes(2);
          expect(onCheckoutRef.mock.calls[1]?.[0]).toMatchObject({
            refName: 'refs/remotes/origin/feat/ui/tree',
            intent: 'Checkout',
            source: 'context_menu',
          });

          // 键盘 ContextMenu 打开后按一次 ArrowDown 聚焦「创建本地跟踪分支…」，再按一次聚焦 New Branch from… 后 Enter 触发
          host.dispatchEvent(remoteLeaf, 'keydown', { key: 'ContextMenu' });
          flushSync();
          const secondMenu = host.findByTestId(root, 'branch-context-menu')!;
          host.dispatchEvent(secondMenu, 'keydown', { key: 'ArrowDown' });
          flushSync();
          expect(document.activeElement).toBe(
            host.findByTestId(root, 'branch-context-action-create_tracking_branch'),
          );
          host.dispatchEvent(secondMenu, 'keydown', { key: 'ArrowDown' });
          flushSync();
          expect(document.activeElement).toBe(
            host.findByTestId(root, 'branch-context-action-new_branch_from'),
          );
          host.dispatchEvent(secondMenu, 'keydown', { key: 'Enter' });
          flushSync();
          expect(onNewBranchFrom).toHaveBeenCalledTimes(2);
          expect(onBrowseRef).not.toHaveBeenCalled();
        } finally {
          if (mounted !== null) {
            await unmount(mounted);
          }
          restoreGlobals();
        }
      }

      // ── 2) mode="tags" 真实组件挂载交互（含 isBusy / disabled 全禁用校验） ──
      {
        const busyStore = writable<boolean>(false);
        const busySignal = fromStore(busyStore);
        const onSelectRef = vi.fn<(event: BranchSelectionEvent) => void>();
        const onCheckoutRef = vi.fn<(event: BranchSelectionEvent) => void>();
        const onContextAction = vi.fn<(event: BranchContextActionEvent) => void>();
        const onNewBranchFrom = vi.fn<(entry: RefEntry) => void>();
        const onRenameBranch = vi.fn<(entry: RefEntry) => void>();
        const onDeleteBranch = vi.fn<(entry: RefEntry) => void>();
        const onMergeIntoCurrent = vi.fn<(entry: RefEntry) => void>();
        const onRebaseCurrentOnto = vi.fn<(entry: RefEntry) => void>();

        const host = createInMemorySvelteRenderer();
        const restoreGlobals = host.installDomGlobals();
        let mounted: Record<string, unknown> | null = null;
        try {
          const ClientBranches = await compileClientSvelteComponent<{
            snapshot?: RefTreeSnapshot | null;
            mode?: RefTreeMode;
            showSectionHeader?: boolean;
            showStatusMeta?: boolean;
            isBusy?: boolean;
            treeTestIdPrefix?: string;
            onSelectRef?: (event: BranchSelectionEvent) => void;
            onCheckoutRef?: (event: BranchSelectionEvent) => void;
            onContextAction?: (event: BranchContextActionEvent) => void;
            onNewBranchFrom?: (entry: RefEntry) => void;
            onRenameBranch?: (entry: RefEntry) => void;
            onDeleteBranch?: (entry: RefEntry) => void;
            onMergeIntoCurrent?: (entry: RefEntry) => void;
            onRebaseCurrentOnto?: (entry: RefEntry) => void;
          }>('src/components/sidebar/Branches.svelte', host.renderer);

          const root = host.createHostRoot();
          mounted = mount(ClientBranches, {
            target: root,
            renderer: host.renderer,
            props: {
              snapshot: snap,
              mode: 'tags',
              showSectionHeader: false,
              showStatusMeta: false,
              get isBusy() {
                return busySignal.current;
              },
              treeTestIdPrefix: 'tags-tree',
              onSelectRef,
              onCheckoutRef,
              onContextAction,
              onNewBranchFrom,
              onRenameBranch,
              onDeleteBranch,
              onMergeIntoCurrent,
              onRebaseCurrentOnto,
            },
          });
          flushSync();

          expect(
            host.findByTestId(root, 'tags-tree-tree')?.getAttribute('aria-label'),
          ).toBe('标签引用树');

          const tagLeaf = host.findByTestId(
            root,
            'tags-tree-tag-release/2026/v1.0.0',
          )!;
          expect(tagLeaf).not.toBeNull();

          // 键盘 ContextMenu 打开标签菜单并验证完整引用与禁用项
          host.dispatchEvent(tagLeaf, 'keydown', { key: 'ContextMenu' });
          flushSync();
          const tagMenu = host.findByTestId(root, 'branch-context-menu')!;
          expect(tagMenu).not.toBeNull();
          expect(tagMenu.getAttribute('data-menu-mode')).toBe('tags');
          expect(tagMenu.getAttribute('data-target-ref')).toBe(
            'refs/tags/release/2026/v1.0.0',
          );
          expect(
            host.findByTestId(root, 'branch-context-action-rename')!.disabled,
          ).toBe(true);
          expect(
            host.findByTestId(root, 'branch-context-action-delete')!.disabled,
          ).toBe(true);

          // 键盘 Enter 触发标签 Checkout
          host.dispatchEvent(tagMenu, 'keydown', { key: 'Enter' });
          flushSync();
          expect(onCheckoutRef).toHaveBeenCalledTimes(1);
          expect(onCheckoutRef.mock.calls[0]?.[0]).toMatchObject({
            refName: 'refs/tags/release/2026/v1.0.0',
            shortName: 'release/2026/v1.0.0',
            intent: 'Checkout',
            source: 'context_menu',
          });
          expect(onSelectRef).toHaveBeenCalledTimes(1);
          expect(onContextAction).toHaveBeenLastCalledWith(
            expect.objectContaining({
              action: 'checkout',
              refName: 'refs/tags/release/2026/v1.0.0',
              intent: 'Checkout',
            }),
          );

          // 验证标签右键菜单的 New Branch from… / Merge into current / Rebase current onto…
          for (const actionId of [
            'new_branch_from',
            'merge_into_current',
            'rebase_current_onto',
          ] as const) {
            host.dispatchEvent(tagLeaf, 'contextmenu', {
              clientX: 90,
              clientY: 220,
            });
            flushSync();
            host.dispatchEvent(
              host.findByTestId(root, `branch-context-action-${actionId}`)!,
              'click',
            );
            flushSync();
            expect(onContextAction).toHaveBeenLastCalledWith(
              expect.objectContaining({
                action: actionId,
                refName: 'refs/tags/release/2026/v1.0.0',
              }),
            );
          }
          expect(onNewBranchFrom).toHaveBeenCalledTimes(1);
          expect(onMergeIntoCurrent).toHaveBeenCalledTimes(1);
          expect(onRebaseCurrentOnto).toHaveBeenCalledTimes(1);
          expect(onRenameBranch).not.toHaveBeenCalled();
          expect(onDeleteBranch).not.toHaveBeenCalled();

          // 忙碌态下全部 6 项禁用且双击标签不触发 Checkout
          busySignal.current = true;
          flushSync();
          host.dispatchEvent(tagLeaf, 'dblclick');
          flushSync();
          expect(onCheckoutRef).toHaveBeenCalledTimes(1);

          host.dispatchEvent(tagLeaf, 'contextmenu', {
            clientX: 90,
            clientY: 220,
          });
          flushSync();
          for (const actionId of BRANCH_CONTEXT_MENU_ACTION_ORDER) {
            const btn = host.findByTestId(
              root,
              `branch-context-action-${actionId}`,
            )!;
            expect(btn.disabled).toBe(true);
            expect(
              host.findByTestId(root, `branch-context-reason-${actionId}`),
            ).not.toBeNull();
          }
        } finally {
          if (mounted !== null) {
            await unmount(mounted);
          }
          restoreGlobals();
        }
      }

      // 行为级证明：Branches 绝不直接调用任何 IPC 命令
      expect(ipcInvokeSpy).not.toHaveBeenCalled();
    } finally {
      setIpcTransportAdapter(previousTransport);
    }
  });

  it('在真实 Sidebar.svelte 宿主中同时渲染 local / remote / tags：验证多实例菜单互斥、远端与标签右键/键盘 Checkout 回调及零直接 IPC 调用', async () => {
    const snap = makeSampleSnapshot();
    const isolatedFocus = createFocusStore();
    const ipcInvokeSpy = vi.fn<
      (command: string, args?: Record<string, unknown>) => void
    >();
    const spyTransport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        ipcInvokeSpy(command, args);
        throw new Error('Sidebar must never invoke Git IPC directly');
      },
    };
    const previousTransport = getIpcTransportAdapter();
    setIpcTransportAdapter(spyTransport);

    const onBrowseRef = vi.fn<(event: BranchSelectionEvent) => void>();
    const onCheckoutRef = vi.fn<(event: BranchSelectionEvent) => void>();
    const onBranchContextAction = vi.fn<
      (event: BranchContextActionEvent) => void
    >();
    const onNewBranchFrom = vi.fn<(entry: RefEntry) => void>();
    const onRenameBranch = vi.fn<(entry: RefEntry) => void>();
    const onDeleteBranch = vi.fn<(entry: RefEntry) => void>();
    const onMergeIntoCurrent = vi.fn<(entry: RefEntry) => void>();
    const onRebaseCurrentOnto = vi.fn<(entry: RefEntry) => void>();

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientSidebar = await compileClientSvelteComponent<{
        refTree?: RefTreeSnapshot | null;
        focus?: FocusStore;
        onBrowseRef?: (event: BranchSelectionEvent) => void;
        onCheckoutRef?: (event: BranchSelectionEvent) => void;
        onBranchContextAction?: (event: BranchContextActionEvent) => void;
        onNewBranchFrom?: (entry: RefEntry) => void;
        onRenameBranch?: (entry: RefEntry) => void;
        onDeleteBranch?: (entry: RefEntry) => void;
        onMergeIntoCurrent?: (entry: RefEntry) => void;
        onRebaseCurrentOnto?: (entry: RefEntry) => void;
      }>('src/components/sidebar/Sidebar.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientSidebar, {
        target: root,
        renderer: host.renderer,
        props: {
          refTree: snap,
          focus: isolatedFocus,
          onBrowseRef,
          onCheckoutRef,
          onBranchContextAction,
          onNewBranchFrom,
          onRenameBranch,
          onDeleteBranch,
          onMergeIntoCurrent,
          onRebaseCurrentOnto,
        },
      });
      flushSync();

      // 确认三大引用树槽位与目标叶子节点全部在真实 Sidebar 宿主内渲染
      expect(host.findByTestId(root, 'sidebar-branches-ref-tree')).not.toBeNull();
      expect(host.findByTestId(root, 'sidebar-remotes-ref-tree')).not.toBeNull();
      expect(host.findByTestId(root, 'sidebar-tags-ref-tree')).not.toBeNull();

      const localFeatBtn = host.findByTestId(root, 'branches-tree-branch-feat/a')!;
      const remoteOriginBtn = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/feat/ui/tree',
      )!;
      const tagReleaseBtn = host.findByTestId(
        root,
        'tags-tree-tag-release/2026/v1.0.0',
      )!;
      expect(localFeatBtn).not.toBeNull();
      expect(remoteOriginBtn).not.toBeNull();
      expect(tagReleaseBtn).not.toBeNull();

      // 1. 单击远端分支仅 BrowseHistory，绝不触发 Checkout 或 IPC
      host.dispatchEvent(remoteOriginBtn, 'click');
      flushSync();
      expect(onBrowseRef).toHaveBeenCalledTimes(1);
      expect(onBrowseRef.mock.calls[0]?.[0]).toMatchObject({
        refName: 'refs/remotes/origin/feat/ui/tree',
        intent: 'BrowseHistory',
        source: 'click',
      });
      expect(onCheckoutRef).not.toHaveBeenCalled();

      // 2. 先在本地分支打开右键菜单 -> 确认全页仅 1 个菜单且为 local 模式
      host.dispatchEvent(localFeatBtn, 'contextmenu', {
        clientX: 70,
        clientY: 110,
      });
      flushSync();
      let openMenus = host.findAllByTestId(root, 'branch-context-menu');
      expect(openMenus).toHaveLength(1);
      expect(openMenus[0]?.getAttribute('data-menu-mode')).toBe('local');
      expect(openMenus[0]?.getAttribute('data-target-ref')).toBe(
        'refs/heads/feat/a',
      );

      // 3. 不关闭旧菜单，直接右键远端分支 -> 自动关闭本地菜单，全页严格最多 1 个菜单且切换为 remote
      host.dispatchEvent(remoteOriginBtn, 'contextmenu', {
        clientX: 85,
        clientY: 210,
      });
      flushSync();
      openMenus = host.findAllByTestId(root, 'branch-context-menu');
      expect(openMenus).toHaveLength(1);
      expect(openMenus[0]?.getAttribute('data-menu-mode')).toBe('remote');
      expect(openMenus[0]?.getAttribute('data-target-ref')).toBe(
        'refs/remotes/origin/feat/ui/tree',
      );

      // 4. 点击远端分支菜单「Checkout」-> 经 Sidebar 回调给父级，传入完整引用名
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-checkout')!,
        'click',
      );
      flushSync();
      expect(host.findAllByTestId(root, 'branch-context-menu')).toHaveLength(0);
      expect(onCheckoutRef).toHaveBeenCalledTimes(1);
      expect(onCheckoutRef.mock.calls[0]?.[0]).toMatchObject({
        refName: 'refs/remotes/origin/feat/ui/tree',
        shortName: 'origin/feat/ui/tree',
        intent: 'Checkout',
        source: 'context_menu',
      });
      expect(onBranchContextAction).toHaveBeenLastCalledWith(
        expect.objectContaining({
          action: 'checkout',
          refName: 'refs/remotes/origin/feat/ui/tree',
          intent: 'Checkout',
        }),
      );

      // 5. 先右键远端分支再对标签触发键盘 Shift+F10 -> 自动关闭远端菜单，仅保留标签菜单并校验 Rename/Delete 禁用
      host.dispatchEvent(remoteOriginBtn, 'contextmenu', {
        clientX: 85,
        clientY: 210,
      });
      flushSync();
      host.dispatchEvent(tagReleaseBtn, 'keydown', {
        key: 'F10',
        shiftKey: true,
      });
      flushSync();
      openMenus = host.findAllByTestId(root, 'branch-context-menu');
      expect(openMenus).toHaveLength(1);
      expect(openMenus[0]?.getAttribute('data-menu-mode')).toBe('tags');
      expect(openMenus[0]?.getAttribute('data-target-ref')).toBe(
        'refs/tags/release/2026/v1.0.0',
      );
      expect(
        host.findByTestId(root, 'branch-context-action-rename')!.disabled,
      ).toBe(true);
      expect(
        host.findByTestId(root, 'branch-context-action-delete')!.disabled,
      ).toBe(true);

      // 6. 在标签菜单直接按 Enter 选择「Checkout」-> 经 Sidebar 回调完整标签引用
      host.dispatchEvent(openMenus[0]!, 'keydown', { key: 'Enter' });
      flushSync();
      expect(host.findAllByTestId(root, 'branch-context-menu')).toHaveLength(0);
      expect(onCheckoutRef).toHaveBeenCalledTimes(2);
      expect(onCheckoutRef.mock.calls[1]?.[0]).toMatchObject({
        refName: 'refs/tags/release/2026/v1.0.0',
        shortName: 'release/2026/v1.0.0',
        intent: 'Checkout',
        source: 'context_menu',
      });
      expect(onBranchContextAction).toHaveBeenLastCalledWith(
        expect.objectContaining({
          action: 'checkout',
          refName: 'refs/tags/release/2026/v1.0.0',
          intent: 'Checkout',
        }),
      );

      // 7. 验证外部 contextmenu 与 pointerdown 自动关闭 Sidebar 内的上下文菜单
      host.dispatchEvent(remoteOriginBtn, 'contextmenu', {
        clientX: 85,
        clientY: 210,
      });
      flushSync();
      expect(host.findAllByTestId(root, 'branch-context-menu')).toHaveLength(1);
      host.dispatchWindowEvent('contextmenu', { target: host.createHostRoot() });
      flushSync();
      expect(host.findAllByTestId(root, 'branch-context-menu')).toHaveLength(0);

      host.dispatchEvent(tagReleaseBtn, 'keydown', { key: 'ContextMenu' });
      flushSync();
      expect(host.findAllByTestId(root, 'branch-context-menu')).toHaveLength(1);
      host.dispatchWindowEvent('pointerdown', { target: host.createHostRoot() });
      flushSync();
      expect(host.findAllByTestId(root, 'branch-context-menu')).toHaveLength(0);

      // 8. 验证远端与标签右键菜单的其他可用写操作动作经 Sidebar 完整回调，不触发 Rename/Delete
      host.dispatchEvent(remoteOriginBtn, 'contextmenu', {
        clientX: 80,
        clientY: 180,
      });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-merge_into_current')!,
        'click',
      );
      flushSync();
      expect(onMergeIntoCurrent).toHaveBeenCalledTimes(1);
      expect(onMergeIntoCurrent.mock.calls[0]?.[0].fullName).toBe(
        'refs/remotes/origin/feat/ui/tree',
      );

      host.dispatchEvent(tagReleaseBtn, 'contextmenu', {
        clientX: 80,
        clientY: 260,
      });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-rebase_current_onto')!,
        'click',
      );
      flushSync();
      expect(onRebaseCurrentOnto).toHaveBeenCalledTimes(1);
      expect(onRebaseCurrentOnto.mock.calls[0]?.[0].fullName).toBe(
        'refs/tags/release/2026/v1.0.0',
      );

      host.dispatchEvent(tagReleaseBtn, 'contextmenu', {
        clientX: 80,
        clientY: 260,
      });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-new_branch_from')!,
        'click',
      );
      flushSync();
      expect(onNewBranchFrom).toHaveBeenCalledTimes(1);
      expect(onNewBranchFrom.mock.calls[0]?.[0].fullName).toBe(
        'refs/tags/release/2026/v1.0.0',
      );
      expect(onRenameBranch).not.toHaveBeenCalled();
      expect(onDeleteBranch).not.toHaveBeenCalled();

      // 行为级证明：真实 Sidebar + Branches + RefTree 全程交互零直接 IPC 调用
      expect(ipcInvokeSpy).not.toHaveBeenCalled();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
      setIpcTransportAdapter(previousTransport);
    }
  });
});
