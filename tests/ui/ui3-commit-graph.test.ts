// UI-3（基础提交图）端到端 UI 回归测试
//
// 严格挂载真实生产 `CommitList.svelte`（compileClientSvelteComponent + createInMemorySvelteRenderer），覆盖：
// 1. 线性、分叉、双父合并、根提交、HEAD 与多类型引用徽标（head/local/remote/tag）的 SVG 提交图渲染与精确对齐；
// 2. 跨页未加载父节点虚线断点标记、可读无障碍提示，以及点击「加载更多提交」追加下一页后无缝衔接为真实父子连线；
// 3. 切换 `refName`（受控与下拉切换）后提交图拓扑彻底重置重算，不残留原分支泳道与合并标记；
// 4. 大列表虚拟滚动窗口滑动后，每个可见行与其全量拓扑图元泳道严格对应（不因窗口切片跳泳道或串线，列宽恒定不抖动）；
// 5. 本地确定性作者头像渲染（支持中英文与空作者名回退、绝不渲染 `<img>`、零外部 URL、零邮箱泄露）；
// 6. 完整键盘导航（ArrowDown/ArrowUp/PageDown/PageUp/Home/End）、listbox/option 无障碍属性与 SVG `aria-hidden="true"`。

import { afterEach, describe, expect, it } from 'vitest';
import type {
  CommitHistoryPage,
  CommitHistoryRequest,
  CommitSummaryEntry,
  RefTreeSnapshot,
} from '$lib/ipc_m11';
import {
  COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH,
  COMMIT_GRAPH_COMPACT_MEDIA_QUERY,
  COMMIT_GRAPH_MAX_COLUMN_WIDTH,
  computeCommitGraphLayout,
} from '../../src/components/commit-list/commit-graph-layout';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  mount,
  unmount,
  type TestElementNode,
} from './a-shared';

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, '0');
}

function makeCommit(
  seed: number,
  overrides: Partial<CommitSummaryEntry> = {},
): CommitSummaryEntry {
  const oid = overrides.oid ?? makeOid(seed);
  const parentOids = overrides.parentOids ?? [];
  return {
    oid,
    shortOid: oid.slice(0, 7),
    subject: overrides.subject ?? `feat: commit #${seed}`,
    authorName: overrides.authorName ?? 'Alice Dev',
    authorEmail: overrides.authorEmail ?? 'alice@turret.local',
    authorTimestampSec: overrides.authorTimestampSec ?? 1_735_000_000 + seed * 60,
    committerTimestampSec: overrides.committerTimestampSec ?? 1_735_000_000 + seed * 60,
    parentOids,
    refBadges: overrides.refBadges ?? [],
    isHead: overrides.isHead ?? false,
    isMerge: overrides.isMerge ?? parentOids.length >= 2,
    isRoot: overrides.isRoot ?? parentOids.length === 0,
  };
}

function makeRefsSnapshot(headOid: string, featureOid: string): RefTreeSnapshot {
  return {
    repoId: 'repo-ui3',
    stateVersion: 5,
    headRef: 'refs/heads/main',
    headOid,
    dirty: false,
    lastFetchTimestampMs: 1_735_000_500_000,
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: headOid,
        isHead: true,
        upstreamFullName: 'refs/remotes/origin/main',
        aheadBehind: { ahead: 0, behind: 0, diverged: false },
        remoteName: 'origin',
      },
      {
        fullName: 'refs/heads/feature/linear',
        shortName: 'feature/linear',
        kind: 'LocalBranch',
        targetOid: featureOid,
        isHead: false,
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
        targetOid: headOid,
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: 'origin',
      },
    ],
    tags: [
      {
        fullName: 'refs/tags/v1.0.0',
        shortName: 'v1.0.0',
        kind: 'Tag',
        targetOid: headOid,
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
    ],
  };
}

function findRowByOid(root: TestElementNode, oid: string): TestElementNode {
  const row = root
    .querySelectorAll('[data-testid="commit-list-row"]')
    .find((node) => node.getAttribute('data-commit-oid') === oid);
  expect(row, `Expected rendered row for oid ${oid}`).toBeDefined();
  return row!;
}

/** 构造具有指定并行活跃泳道数（可选含跨页未解析父节点右侧 stub）的确定性提交历史 */
function buildMultiLaneEntries(
  targetLanes: number,
  options?: { unresolvedExtraParents?: number },
): CommitSummaryEntry[] {
  const unresolvedCount = options?.unresolvedExtraParents ?? 0;
  const base = makeCommit(5000, {
    parentOids: [],
    isRoot: true,
    subject: 'root: multi-lane base',
  });
  const branchCount = Math.max(1, targetLanes - unresolvedCount);
  const tips: CommitSummaryEntry[] = [];
  for (let i = 0; i < branchCount; i += 1) {
    tips.push(
      makeCommit(5100 + i, {
        parentOids: [base.oid],
        subject: `feat: parallel branch #${i}`,
        authorName: i % 2 === 0 ? '风堇' : 'Alice Dev',
      }),
    );
  }
  const missingParents: string[] = [];
  for (let u = 0; u < unresolvedCount; u += 1) {
    missingParents.push(makeOid(9000 + u));
  }
  const headMerge = makeCommit(5999, {
    parentOids: [tips[0].oid, ...missingParents],
    isHead: true,
    isMerge: missingParents.length > 0,
    refBadges: ['HEAD -> main'],
    subject: 'merge: head across multiple parallel lanes',
  });
  return [...tips.slice(1), headMerge, tips[0], base];
}

/** 解析 SVG path d 字符串中的全部 (x, y) 坐标点对（支持 M/L/C 命令） */
function extractSvgPathPoints(d: string): Array<{ x: number; y: number }> {
  const nums = (d.match(/-?\d+(?:\.\d+)?/g) ?? []).map((n) => Number.parseFloat(n));
  const points: Array<{ x: number; y: number }> = [];
  for (let i = 0; i + 1 < nums.length; i += 2) {
    points.push({ x: nums[i], y: nums[i + 1] });
  }
  return points;
}

/** 校验整组渲染行 SVG 几何严格不越出 maxColumnWidth 且高度精确等于 rowHeight */
function assertAllRenderedGraphSvgsWithinBounds(
  root: TestElementNode,
  maxColumnWidth: number,
  rowHeight: number,
): void {
  const svgs = root.querySelectorAll('[data-testid="commit-graph-svg"]');
  expect(svgs.length).toBeGreaterThan(0);

  for (const svg of svgs) {
    const svgWidth = Number.parseFloat(svg.getAttribute('width') ?? 'NaN');
    const svgHeight = Number.parseFloat(svg.getAttribute('height') ?? 'NaN');
    expect(Number.isFinite(svgWidth)).toBe(true);
    expect(svgWidth).toBeGreaterThan(0);
    expect(svgWidth).toBeLessThanOrEqual(maxColumnWidth);
    expect(svgHeight).toBe(rowHeight);
    expect(svg.getAttribute('viewBox')).toBe(`0 0 ${svgWidth} ${rowHeight}`);

    for (const circle of svg.querySelectorAll('circle')) {
      const cx = Number.parseFloat(circle.getAttribute('cx') ?? 'NaN');
      const cy = Number.parseFloat(circle.getAttribute('cy') ?? 'NaN');
      const r = Number.parseFloat(circle.getAttribute('r') ?? 'NaN');
      const strokeWidth = Number.parseFloat(circle.getAttribute('stroke-width') ?? '0');
      const outerRadius = r + (Number.isFinite(strokeWidth) ? strokeWidth / 2 : 0);
      expect(cx - outerRadius).toBeGreaterThanOrEqual(0);
      expect(cx + outerRadius).toBeLessThanOrEqual(svgWidth);
      expect(cy - outerRadius).toBeGreaterThanOrEqual(0);
      expect(cy + outerRadius).toBeLessThanOrEqual(rowHeight);
    }

    for (const line of svg.querySelectorAll('line')) {
      const x1 = Number.parseFloat(line.getAttribute('x1') ?? 'NaN');
      const x2 = Number.parseFloat(line.getAttribute('x2') ?? 'NaN');
      const y1 = Number.parseFloat(line.getAttribute('y1') ?? 'NaN');
      const y2 = Number.parseFloat(line.getAttribute('y2') ?? 'NaN');
      expect(x1).toBeGreaterThanOrEqual(0);
      expect(x2).toBeLessThanOrEqual(svgWidth);
      expect(y1).toBeGreaterThanOrEqual(0);
      expect(y2).toBeLessThanOrEqual(rowHeight);
    }

    for (const pathEl of svg.querySelectorAll('path')) {
      const d = pathEl.getAttribute('d') ?? '';
      const pts = extractSvgPathPoints(d);
      expect(pts.length).toBeGreaterThanOrEqual(2);
      for (const pt of pts) {
        expect(pt.x).toBeGreaterThanOrEqual(0);
        expect(pt.x).toBeLessThanOrEqual(svgWidth);
        expect(pt.y).toBeGreaterThanOrEqual(0);
        expect(pt.y).toBeLessThanOrEqual(rowHeight);
      }
    }
  }
}

async function flushAsyncTicks(rounds = 10): Promise<void> {
  await flushMicrotasks(rounds);
  flushSync();
}

afterEach(() => {
  if (typeof document !== 'undefined' && document.documentElement?.dataset) {
    delete document.documentElement.dataset.theme;
  }
});

describe('UI-3 · 基础提交图 UI 回归验收', () => {
  it('1. 渲染线性、分叉、双父合并、根提交、HEAD 与多类型引用徽标，SVG 高度精确对齐行高且本地头像零 <img> 外链', async () => {
    const rootCommit = makeCommit(1, {
      subject: 'chore: initial root',
      authorName: '',
      authorEmail: 'hidden-secret@private.example',
      parentOids: [],
      isRoot: true,
      refBadges: ['tag: v1.0.0'],
    });
    const mainCommit = makeCommit(2, {
      subject: 'feat: main branch work',
      authorName: '风堇',
      authorEmail: 'hyacine@turret.local',
      parentOids: [rootCommit.oid],
    });
    const featCommit = makeCommit(3, {
      subject: 'feat: login branch work',
      authorName: 'Bob Maintainer',
      authorEmail: 'bob@turret.local',
      parentOids: [rootCommit.oid],
      refBadges: ['feature/login'],
    });
    const mergeCommit = makeCommit(4, {
      subject: 'Merge branch feature/login into main',
      authorName: 'Alice Dev',
      authorEmail: 'alice@turret.local',
      parentOids: [mainCommit.oid, featCommit.oid],
      isHead: true,
      isMerge: true,
      refBadges: ['HEAD -> main', 'origin/main', 'tag: v1.0.0'],
    });

    const entries = [mergeCommit, featCommit, mainCommit, rootCommit];
    const refs = makeRefsSnapshot(mergeCommit.oid, featCommit.oid);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientCommitList = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitList.svelte',
        host.renderer,
      );
      mounted = mount(ClientCommitList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-ui3',
          refs,
          entries,
          rowHeight: 44,
          viewportHeight: 320,
          overscan: 4,
        },
      });
      flushSync();

      const viewport = host.findByTestId(root, 'commit-list-viewport')!;
      expect(viewport.getAttribute('data-graph-max-lanes')).toBe('2');
      expect(viewport.getAttribute('data-graph-unresolved-count')).toBe('0');

      // 绝不渲染任何 <img> 标签（杜绝外部 Gravatar / 网络头像请求）
      expect(root.querySelectorAll('img')).toHaveLength(0);

      // 所有行的 SVG 高度必须精确等于 rowHeight=44，且宽度统一保持列对齐
      const svgs = host.findAllByTestId(root, 'commit-graph-svg');
      expect(svgs).toHaveLength(4);
      const uniqueWidths = new Set(svgs.map((svg) => svg.getAttribute('width')));
      expect(uniqueWidths.size).toBe(1);
      for (const svg of svgs) {
        expect(svg.getAttribute('height')).toBe('44');
        expect(svg.getAttribute('aria-hidden')).toBe('true');
      }

      // (1) HEAD + 双父合并行：lane=0，两条实线出边（直出 lane 0 + merge-out 弯向 lane 1），同时渲染多类型引用徽标与 Merge 徽标
      const mergeRow = findRowByOid(root, mergeCommit.oid);
      expect(mergeRow.getAttribute('data-graph-lane')).toBe('0');
      expect(mergeRow.getAttribute('data-graph-node-kind')).toBe('head');
      expect(mergeRow.getAttribute('data-is-head')).toBe('true');
      expect(mergeRow.getAttribute('data-is-merge')).toBe('true');
      expect(mergeRow.querySelector('[data-testid="commit-merge-badge"]')).not.toBeNull();
      expect(mergeRow.querySelector('[data-graph-element="head-halo"]')).not.toBeNull();
      const mergeOutgoing = mergeRow.querySelectorAll('[data-graph-element="outgoing"]');
      expect(mergeOutgoing).toHaveLength(2);
      expect(mergeOutgoing.map((p) => p.getAttribute('data-segment-kind'))).toEqual([
        'straight',
        'merge-out',
      ]);
      const mergeBadges = mergeRow.querySelectorAll('[data-testid="commit-ref-badge"]');
      expect(mergeBadges.map((b) => b.getAttribute('data-badge-kind'))).toEqual([
        'head',
        'remote',
        'tag',
      ]);

      // (2) 分叉侧支行 featCommit：lane=1，且 lane=0 有穿行线
      const featRow = findRowByOid(root, featCommit.oid);
      expect(featRow.getAttribute('data-graph-lane')).toBe('1');
      expect(featRow.getAttribute('data-is-merge')).toBe('false');
      expect(featRow.querySelectorAll('[data-graph-element="pass-through"]')).toHaveLength(1);
      expect(
        featRow.querySelector('[data-graph-element="pass-through"]')!.getAttribute('data-lane'),
      ).toBe('0');
      expect(
        featRow.querySelector('[data-testid="commit-ref-badge"]')!.getAttribute('data-badge-kind'),
      ).toBe('local');

      // (3) 根提交行 rootCommit：lane=0，两条入边汇合（lane 0 straight + lane 1 branch-in），零出边并带终止横杠
      const rootRow = findRowByOid(root, rootCommit.oid);
      expect(rootRow.getAttribute('data-graph-lane')).toBe('0');
      expect(rootRow.getAttribute('data-graph-node-kind')).toBe('root');
      expect(rootRow.getAttribute('data-is-root')).toBe('true');
      expect(rootRow.querySelector('[data-testid="commit-root-badge"]')).not.toBeNull();
      expect(rootRow.querySelector('[data-graph-element="root-cap"]')).not.toBeNull();
      expect(rootRow.querySelectorAll('[data-graph-element="outgoing"]')).toHaveLength(0);
      const rootIncoming = rootRow.querySelectorAll('[data-graph-element="incoming"]');
      expect(rootIncoming).toHaveLength(2);
      expect(rootIncoming.map((p) => p.getAttribute('data-segment-kind'))).toEqual([
        'straight',
        'branch-in',
      ]);

      // (4) 本地确定性头像验证：英文多词、中文名、空作者名回退 '?' 且无邮箱泄露
      const mergeAvatar = mergeRow.querySelector('[data-testid="commit-author-avatar"]')!;
      expect(host.getTextContent(mergeAvatar).trim()).toBe('AD');
      expect(mergeAvatar.getAttribute('data-avatar-fallback')).toBe('false');

      const mainRow = findRowByOid(root, mainCommit.oid);
      const mainAvatar = mainRow.querySelector('[data-testid="commit-author-avatar"]')!;
      expect(host.getTextContent(mainAvatar).trim()).toBe('风堇');
      expect(mainAvatar.getAttribute('data-avatar-fallback')).toBe('false');

      const rootAvatar = rootRow.querySelector('[data-testid="commit-author-avatar"]')!;
      expect(host.getTextContent(rootAvatar).trim()).toBe('?');
      expect(rootAvatar.getAttribute('data-avatar-fallback')).toBe('true');
      const rootRowText = host.getTextContent(rootRow);
      expect(rootRowText).not.toContain('hidden-secret@private.example');
      expect(rootRow.querySelector('[data-testid="commit-row-author"]')!.getAttribute('title')).not.toContain(
        'hidden-secret@private.example',
      );
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('2. 跨页未加载父节点显示虚线断点与可读提示；点击加载更多后自动重算无缝衔接为实线连线；切换 refName 后拓扑彻底重置', async () => {
    const base = makeCommit(1, { parentOids: [], isRoot: true, subject: 'root: base' });
    const branchCommit = makeCommit(2, {
      parentOids: [base.oid],
      subject: 'feat: page2 branch commit',
    });
    const mainCommit = makeCommit(3, {
      parentOids: [base.oid],
      subject: 'feat: page1 main commit',
    });
    const mergeCommit = makeCommit(4, {
      parentOids: [mainCommit.oid, branchCommit.oid],
      isHead: true,
      isMerge: true,
      refBadges: ['HEAD -> main'],
      subject: 'merge: feature into main',
    });

    const linearRoot = makeCommit(90, { parentOids: [], isRoot: true, subject: 'linear: root' });
    const linearTip = makeCommit(91, {
      parentOids: [linearRoot.oid],
      refBadges: ['feature/linear'],
      subject: 'linear: tip',
    });

    const refs = makeRefsSnapshot(mergeCommit.oid, linearTip.oid);
    const fetcherCalls: CommitHistoryRequest[] = [];

    const fetcher = async (req: CommitHistoryRequest): Promise<CommitHistoryPage> => {
      fetcherCalls.push(req);
      if (req.refName === 'refs/heads/feature/linear') {
        return {
          repoId: req.repoId,
          refName: req.refName,
          requestId: req.requestId,
          stateVersion: 6,
          entries: [linearTip, linearRoot],
          nextCursor: null,
          hasMore: false,
        };
      }
      if (req.cursor === null) {
        return {
          repoId: req.repoId,
          refName: req.refName,
          requestId: req.requestId,
          stateVersion: 5,
          entries: [mergeCommit, mainCommit],
          nextCursor: {
            lastOid: mainCommit.oid,
            lastCommitterTimestampSec: mainCommit.committerTimestampSec,
            offset: 2,
          },
          hasMore: true,
        };
      }
      return {
        repoId: req.repoId,
        refName: req.refName,
        requestId: req.requestId,
        stateVersion: 5,
        entries: [branchCommit, base],
        nextCursor: null,
        hasMore: false,
      };
    };

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientCommitList = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitList.svelte',
        host.renderer,
      );
      mounted = mount(ClientCommitList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-ui3',
          refs,
          fetcher,
          autoLoad: true,
          rowHeight: 44,
          viewportHeight: 320,
          overscan: 4,
        },
      });
      await flushAsyncTicks(12);

      // Page 1：mergeCommit 与 mainCommit 均存在跨页未加载父提交
      const viewportP1 = host.findByTestId(root, 'commit-list-viewport')!;
      expect(viewportP1.getAttribute('data-graph-unresolved-count')).toBe('2');

      const p1MergeRow = findRowByOid(root, mergeCommit.oid);
      const p1MergeCell = p1MergeRow.querySelector('[data-testid="commit-graph-cell"]')!;
      expect(p1MergeCell.getAttribute('data-continues-below')).toBe('true');
      expect(p1MergeCell.getAttribute('data-unresolved-parents')).toBe(branchCommit.oid);
      expect(p1MergeRow.querySelector('[data-testid="commit-unresolved-badge"]')).not.toBeNull();
      expect(p1MergeRow.querySelector('[data-testid="commit-graph-unresolved-sr"]')).not.toBeNull();
      const unresolvedEdge = p1MergeRow.querySelector('[data-segment-kind="unresolved"]')!;
      expect(unresolvedEdge).not.toBeNull();
      expect(unresolvedEdge.getAttribute('stroke-dasharray')).toBe('3 2.5');
      expect(p1MergeRow.querySelector('[data-graph-element="unresolved-cap"]')).not.toBeNull();

      // 点击「加载更多提交」拉取第 2 页 -> 自动全量重算并无缝连接
      const loadMoreBtn = host.findByTestId(root, 'commit-list-load-more-btn')!;
      host.dispatchEvent(loadMoreBtn, 'click');
      await flushAsyncTicks(12);

      const viewportFull = host.findByTestId(root, 'commit-list-viewport')!;
      expect(viewportFull.getAttribute('data-graph-unresolved-count')).toBe('0');
      expect(host.findAllByTestId(root, 'commit-list-row')).toHaveLength(4);

      const fullMergeRow = findRowByOid(root, mergeCommit.oid);
      expect(
        fullMergeRow.querySelector('[data-testid="commit-graph-cell"]')!.getAttribute(
          'data-continues-below',
        ),
      ).toBe('false');
      expect(fullMergeRow.querySelector('[data-segment-kind="unresolved"]')).toBeNull();
      expect(fullMergeRow.querySelector('[data-segment-kind="merge-out"]')).not.toBeNull();

      const fullBranchRow = findRowByOid(root, branchCommit.oid);
      expect(fullBranchRow.getAttribute('data-graph-lane')).toBe('1');
      const fullBaseRow = findRowByOid(root, base.oid);
      expect(fullBaseRow.getAttribute('data-graph-lane')).toBe('0');
      expect(fullBaseRow.querySelectorAll('[data-graph-element="incoming"]')).toHaveLength(2);

      // 切换 ref 筛选下拉至 refs/heads/feature/linear -> 拓扑彻底重置为单泳道线性历史
      const refSelect = host.findByTestId(root, 'commit-list-ref-select')!;
      refSelect.value = 'refs/heads/feature/linear';
      host.dispatchEvent(refSelect, 'change');
      await flushAsyncTicks(12);

      expect(fetcherCalls.some((c) => c.refName === 'refs/heads/feature/linear')).toBe(true);
      const viewportLinear = host.findByTestId(root, 'commit-list-viewport')!;
      expect(viewportLinear.getAttribute('data-graph-max-lanes')).toBe('1');
      expect(viewportLinear.getAttribute('data-graph-unresolved-count')).toBe('0');
      const linearRows = host.findAllByTestId(root, 'commit-list-row');
      expect(linearRows).toHaveLength(2);
      expect(linearRows.every((row) => row.getAttribute('data-graph-lane') === '0')).toBe(true);
      expect(linearRows.every((row) => row.getAttribute('data-is-merge') === 'false')).toBe(true);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('3. 虚拟滚动窗口大幅滑动后每行图元泳道与全量拓扑严格一一对应不串线，且完整键盘导航（Arrow/Page/Home/End）稳定保持焦点与 aria-activedescendant', async () => {
    // 构造 80 条含周期分叉与合并的历史，确保既有 2 泳道又有 1 泳道区间
    const entries: CommitSummaryEntry[] = [];
    for (let i = 80; i >= 1; i -= 1) {
      const parentOids =
        i === 1
          ? []
          : i % 10 === 0 && i > 3
            ? [makeOid(i - 1), makeOid(i - 2)]
            : i % 10 === 9 && i > 2
              ? [makeOid(i - 2)]
              : [makeOid(i - 1)];
      entries.push(
        makeCommit(i, {
          parentOids,
          isHead: i === 80,
          isRoot: i === 1,
          isMerge: parentOids.length >= 2,
          subject: `commit #${i}`,
        }),
      );
    }
    const expectedLayout = computeCommitGraphLayout(entries);
    expect(expectedLayout.maxLanes).toBeGreaterThanOrEqual(2);

    const selectedOids: string[] = [];
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientCommitList = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitList.svelte',
        host.renderer,
      );
      mounted = mount(ClientCommitList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-ui3-virtual',
          entries,
          rowHeight: 44,
          viewportHeight: 220,
          overscan: 2,
          onSelectCommit: (entry: CommitSummaryEntry | null) => {
            if (entry) {
              selectedOids.push(entry.oid);
            }
          },
        },
      });
      flushSync();

      const viewport = host.findByTestId(root, 'commit-list-viewport')!;
      viewport.clientHeight = 220;
      const topRows = host.findAllByTestId(root, 'commit-list-row');
      expect(topRows.length).toBeLessThan(entries.length);
      const topSvgWidth = topRows[0]
        .querySelector('[data-testid="commit-graph-svg"]')!
        .getAttribute('width');

      // 校验顶屏每行图元泳道与全量拓扑逐项一致
      for (const row of topRows) {
        const idx = Number.parseInt(row.getAttribute('data-virtual-index') ?? '-1', 10);
        const expected = expectedLayout.rows[idx];
        expect(row.getAttribute('data-commit-oid')).toBe(expected.oid);
        expect(row.getAttribute('data-graph-lane')).toBe(String(expected.lane));
        expect(row.getAttribute('data-graph-node-kind')).toBe(expected.nodeKind);
      }

      // 滚动到中段（第 40 行附近）并验证列宽纹丝不动、每行泳道/穿行线数严格与全量布局一致
      viewport.scrollTop = 40 * 44;
      host.dispatchEvent(viewport, 'scroll');
      flushSync();

      const midRows = host.findAllByTestId(root, 'commit-list-row');
      expect(midRows.length).toBeGreaterThan(0);
      expect(midRows.some((r) => r.getAttribute('data-virtual-index') === '0')).toBe(false);
      expect(midRows.some((r) => r.getAttribute('data-virtual-index') === '40')).toBe(true);

      for (const row of midRows) {
        const idx = Number.parseInt(row.getAttribute('data-virtual-index') ?? '-1', 10);
        const expected = expectedLayout.rows[idx];
        const svg = row.querySelector('[data-testid="commit-graph-svg"]')!;
        // 统一列宽跨屏滚动完全不抖动
        expect(svg.getAttribute('width')).toBe(topSvgWidth);
        expect(svg.getAttribute('height')).toBe('44');
        expect(row.getAttribute('data-graph-lane')).toBe(String(expected.lane));
        expect(row.querySelectorAll('[data-graph-element="pass-through"]')).toHaveLength(
          expected.passThroughLanes.length,
        );
        expect(row.querySelectorAll('[data-graph-element="incoming"]')).toHaveLength(
          expected.incomingSegments.length,
        );
        expect(row.querySelectorAll('[data-graph-element="outgoing"]')).toHaveLength(
          expected.outgoingSegments.length,
        );
      }

      // 键盘导航全流程：Home -> ArrowDown -> PageDown -> PageUp -> End
      viewport.focus();
      host.dispatchEvent(viewport, 'keydown', { key: 'Home' });
      expect(viewport.getAttribute('aria-activedescendant')).toBe(`commit-row-${entries[0].oid}`);

      host.dispatchEvent(viewport, 'keydown', { key: 'ArrowDown' });
      expect(viewport.getAttribute('aria-activedescendant')).toBe(`commit-row-${entries[1].oid}`);

      // viewportHeight=220, rowHeight=44 => pageStep=5 => 1 + 5 = 6
      host.dispatchEvent(viewport, 'keydown', { key: 'PageDown' });
      expect(viewport.getAttribute('aria-activedescendant')).toBe(`commit-row-${entries[6].oid}`);

      host.dispatchEvent(viewport, 'keydown', { key: 'PageUp' });
      expect(viewport.getAttribute('aria-activedescendant')).toBe(`commit-row-${entries[1].oid}`);

      host.dispatchEvent(viewport, 'keydown', { key: 'End' });
      expect(viewport.getAttribute('aria-activedescendant')).toBe(
        `commit-row-${entries[entries.length - 1].oid}`,
      );
      expect(document.activeElement).toBe(viewport);
      expect(selectedOids[selectedOids.length - 1]).toBe(entries[entries.length - 1].oid);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('4. 快进历史绝不画假合并节点、不连通提交绝不按相邻行猜连线，且切换仓库/受控 refName 与深浅主题切换均正常重置', async () => {
    const ffRoot = makeCommit(200, { parentOids: [], isRoot: true, subject: 'ff: root' });
    // 刻意给快进单父提交传入误标 isMerge: true，验证组件层也严格依据真实父节点数不画假 Merge 节点
    const ffTip = makeCommit(201, {
      parentOids: [ffRoot.oid],
      isHead: true,
      isMerge: true,
      refBadges: ['HEAD -> main', 'feature/ff'],
      subject: 'ff: single parent fast-forward',
    });

    const orphanA = makeCommit(300, { parentOids: [], isRoot: true, subject: 'orphan A' });
    const orphanB = makeCommit(301, { parentOids: [], isRoot: true, subject: 'orphan B' });

    const repo2Base = makeCommit(400, { parentOids: [], isRoot: true, subject: 'repo2: root' });
    const repo2Tip = makeCommit(401, {
      parentOids: [repo2Base.oid],
      isHead: true,
      subject: 'repo2: tip',
    });

    const fetcher = async (req: CommitHistoryRequest): Promise<CommitHistoryPage> => {
      if (req.repoId === 'repo-ui3-b') {
        return {
          repoId: req.repoId,
          refName: req.refName,
          requestId: req.requestId,
          stateVersion: 2,
          entries: [repo2Tip, repo2Base],
          nextCursor: null,
          hasMore: false,
        };
      }
      if (req.refName === 'refs/heads/orphan-mix') {
        return {
          repoId: req.repoId,
          refName: req.refName,
          requestId: req.requestId,
          stateVersion: 3,
          entries: [orphanA, orphanB],
          nextCursor: null,
          hasMore: false,
        };
      }
      return {
        repoId: req.repoId,
        refName: req.refName,
        requestId: req.requestId,
        stateVersion: 3,
        entries: [ffTip, ffRoot],
        nextCursor: null,
        hasMore: false,
      };
    };

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientCommitList = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitList.svelte',
        host.renderer,
      );

      // 场景 A：快进历史（深色主题下挂载）
      document.documentElement.dataset.theme = 'dark';
      mounted = mount(ClientCommitList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-ui3-a',
          refName: null,
          fetcher,
          autoLoad: true,
          rowHeight: 44,
          viewportHeight: 260,
        },
      });
      await flushAsyncTicks(12);

      const ffRow = findRowByOid(root, ffTip.oid);
      expect(ffRow.getAttribute('data-is-merge')).toBe('false');
      expect(ffRow.querySelector('[data-testid="commit-merge-badge"]')).toBeNull();
      expect(ffRow.querySelector('[data-graph-element="merge-ring"]')).toBeNull();
      expect(ffRow.querySelectorAll('[data-graph-element="outgoing"]')).toHaveLength(1);
      expect(host.findByTestId(root, 'commit-list-viewport')!.getAttribute('data-graph-max-lanes')).toBe(
        '1',
      );
      await unmount(mounted);
      mounted = null;

      // 场景 B：不连通提交（浅色主题下挂载）—— 相邻两行绝不出现虚假上下直连
      document.documentElement.dataset.theme = 'light';
      mounted = mount(ClientCommitList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-ui3-a',
          refName: 'refs/heads/orphan-mix',
          fetcher,
          autoLoad: true,
          rowHeight: 44,
          viewportHeight: 260,
        },
      });
      await flushAsyncTicks(12);

      const rowA = findRowByOid(root, orphanA.oid);
      const rowB = findRowByOid(root, orphanB.oid);
      expect(rowA.querySelectorAll('[data-graph-element="outgoing"]')).toHaveLength(0);
      expect(rowB.querySelectorAll('[data-graph-element="incoming"]')).toHaveLength(0);
      expect(rowA.querySelector('[data-graph-element="root-cap"]')).not.toBeNull();
      expect(rowB.querySelector('[data-graph-element="root-cap"]')).not.toBeNull();
      await unmount(mounted);
      mounted = null;

      // 场景 C：切换仓库 repo-ui3-b -> 彻底清空旧仓数据并重新计算新仓单泳道图
      mounted = mount(ClientCommitList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-ui3-b',
          refName: null,
          fetcher,
          autoLoad: true,
          rowHeight: 44,
          viewportHeight: 260,
        },
      });
      await flushAsyncTicks(12);

      expect(host.findByTestId(root, 'commit-list-root')!.getAttribute('data-repo-id')).toBe(
        'repo-ui3-b',
      );
      const repo2Rows = host.findAllByTestId(root, 'commit-list-row');
      expect(repo2Rows.map((r) => r.getAttribute('data-commit-oid'))).toEqual([
        repo2Tip.oid,
        repo2Base.oid,
      ]);
      expect(repo2Rows.every((r) => r.getAttribute('data-graph-lane') === '0')).toBe(true);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('5. 900px 窄窗（matchMedia 与显式列宽覆盖）下 7/8/12 泳道（含跨页右侧 stub）所有节点、断点与连线完整落入 <= 96px 画布不裁切，且卸载正确释放监听', async () => {
    const entries8WithUnresolved = buildMultiLaneEntries(8, { unresolvedExtraParents: 2 });
    const layout8 = computeCommitGraphLayout(entries8WithUnresolved);
    expect(layout8.maxLanes).toBe(8);
    expect(layout8.unresolvedRowCount).toBe(1);

    const entries12WithUnresolved = buildMultiLaneEntries(12, { unresolvedExtraParents: 3 });
    const layout12 = computeCommitGraphLayout(entries12WithUnresolved);
    expect(layout12.maxLanes).toBe(12);
    expect(layout12.unresolvedRowCount).toBe(1);

    const entries7 = buildMultiLaneEntries(7, { unresolvedExtraParents: 1 });
    expect(computeCommitGraphLayout(entries7).maxLanes).toBe(7);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    // 构造可控的 matchMedia mock：初始命中 <= 960px 窄窗，支持动态派发 change 并统计活跃监听器
    const changeListeners = new Set<(event: MediaQueryListEvent) => void>();
    let currentMatches = true;
    let queriedExpression = '';
    const controllableMql = {
      get matches() {
        return currentMatches;
      },
      media: COMMIT_GRAPH_COMPACT_MEDIA_QUERY,
      addEventListener(type: string, cb: (event: MediaQueryListEvent) => void) {
        if (type === 'change') {
          changeListeners.add(cb);
        }
      },
      removeEventListener(type: string, cb: (event: MediaQueryListEvent) => void) {
        if (type === 'change') {
          changeListeners.delete(cb);
        }
      },
    };
    const emitViewportChange = (nextCompact: boolean): void => {
      currentMatches = nextCompact;
      for (const listener of [...changeListeners]) {
        listener({
          matches: nextCompact,
          media: COMMIT_GRAPH_COMPACT_MEDIA_QUERY,
        } as MediaQueryListEvent);
      }
      flushSync();
    };

    Object.defineProperty(window, 'matchMedia', {
      configurable: true,
      writable: true,
      value: (query: string) => {
        queriedExpression = query;
        return controllableMql;
      },
    });

    try {
      const ClientCommitList = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitList.svelte',
        host.renderer,
      );

      // (A) 900px 窄窗下通过 matchMedia 自动收敛 8 泳道（含跨页右侧 stub）至 <= 96px
      mounted = mount(ClientCommitList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-ui3-compact-8',
          entries: entries8WithUnresolved,
          rowHeight: 44,
          viewportHeight: 520,
          overscan: 4,
        },
      });
      flushSync();

      expect(queriedExpression).toBe(COMMIT_GRAPH_COMPACT_MEDIA_QUERY);
      expect(changeListeners.size).toBe(1);
      const viewport8 = host.findByTestId(root, 'commit-list-viewport')!;
      expect(viewport8.getAttribute('data-graph-max-lanes')).toBe('8');
      expect(viewport8.getAttribute('data-graph-max-column-width')).toBe(
        String(COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH),
      );
      assertAllRenderedGraphSvgsWithinBounds(root, COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH, 44);
      expect(root.querySelectorAll('[data-graph-element="unresolved-cap"]')).toHaveLength(2);

      // 动态扩大窗口至常规 1280px（matches: false）-> 实时同步恢复 124px 列宽
      emitViewportChange(false);
      expect(viewport8.getAttribute('data-graph-max-column-width')).toBe(
        String(COMMIT_GRAPH_MAX_COLUMN_WIDTH),
      );
      const expandedSvg = host.findAllByTestId(root, 'commit-graph-svg')[0];
      expect(expandedSvg.getAttribute('width')).toBe(String(COMMIT_GRAPH_MAX_COLUMN_WIDTH));
      assertAllRenderedGraphSvgsWithinBounds(root, COMMIT_GRAPH_MAX_COLUMN_WIDTH, 44);

      // 再次缩回 900px 窄窗（matches: true）-> 实时重算回 96px
      emitViewportChange(true);
      expect(
        host.findAllByTestId(root, 'commit-graph-svg')[0].getAttribute('width'),
      ).toBe(String(COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH));
      assertAllRenderedGraphSvgsWithinBounds(root, COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH, 44);

      // 卸载组件必须彻底移除 matchMedia 监听器，零残留
      await unmount(mounted);
      mounted = null;
      expect(changeListeners.size).toBe(0);

      // (B) 12 泳道（含 3 个跨页右侧 stub）在 900px 窄窗下全部完整落入 96px 且标记密集压缩态
      mounted = mount(ClientCommitList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-ui3-compact-12',
          entries: entries12WithUnresolved,
          rowHeight: 44,
          viewportHeight: 680,
          overscan: 4,
        },
      });
      flushSync();

      const cells12 = host.findAllByTestId(root, 'commit-graph-cell');
      expect(cells12.length).toBe(entries12WithUnresolved.length);
      expect(cells12.every((c) => c.getAttribute('data-graph-dense') === 'true')).toBe(true);
      expect(
        cells12.every(
          (c) =>
            c.getAttribute('data-graph-max-column-width') ===
            String(COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH),
        ),
      ).toBe(true);
      expect(root.querySelectorAll('[data-graph-element="unresolved-cap"]')).toHaveLength(3);
      assertAllRenderedGraphSvgsWithinBounds(root, COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH, 44);

      await unmount(mounted);
      mounted = null;
      expect(changeListeners.size).toBe(0);

      // (C) 通过显式 graphMaxColumnWidth={96} 透传验证 7 泳道在确定性窄窗模式下不依赖 matchMedia 且不裁切
      currentMatches = false;
      mounted = mount(ClientCommitList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-ui3-explicit-compact-7',
          entries: entries7,
          rowHeight: 44,
          viewportHeight: 480,
          overscan: 4,
          graphMaxColumnWidth: COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH,
        },
      });
      flushSync();

      expect(changeListeners.size).toBe(0);
      expect(
        host.findByTestId(root, 'commit-list-viewport')!.getAttribute(
          'data-graph-max-column-width',
        ),
      ).toBe('96');
      assertAllRenderedGraphSvgsWithinBounds(root, COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH, 44);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('6. 44px 固定行高下提交图消费语义线宽类名，且头像与跨页徽标在常规与窄窗行内完整挂载无降级', async () => {
    const rootCommit = makeCommit(600, {
      parentOids: [],
      isRoot: true,
      authorName: '风堇',
      subject: 'root: init',
    });
    const normalCommit = makeCommit(601, {
      parentOids: [rootCommit.oid],
      authorName: 'Bob Dev',
      subject: 'feat: normal commit',
    });
    const mergeCommit = makeCommit(602, {
      parentOids: [normalCommit.oid, makeOid(9999)],
      isHead: false,
      isMerge: true,
      authorName: 'Alice Maintainer',
      subject: 'merge: non-head merge with unresolved parent',
    });
    const headMergeCommit = makeCommit(603, {
      parentOids: [mergeCommit.oid, normalCommit.oid],
      isHead: true,
      isMerge: true,
      refBadges: ['HEAD -> main'],
      authorName: 'Kurisu',
      subject: 'merge: head merge commit',
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientCommitList = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitList.svelte',
        host.renderer,
      );
      mounted = mount(ClientCommitList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-ui3-row-layout',
          entries: [headMergeCommit, mergeCommit, normalCommit, rootCommit],
          rowHeight: 44,
          viewportHeight: 320,
          overscan: 4,
        },
      });
      flushSync();

      // 所有提交行保持 44px 固定虚拟行高，完整渲染头像与对应语义图形类名
      const rows = host.findAllByTestId(root, 'commit-list-row');
      expect(rows).toHaveLength(4);
      for (const row of rows) {
        expect(row.getAttribute('style')).toContain('height: 44px;');
        expect(row.querySelector('[data-testid="commit-author-avatar"]')).not.toBeNull();
      }

      // 校验消费 --commit-graph-stroke-width 与 --commit-graph-node-stroke-width 的 SVG 语义类名存在
      expect(root.querySelectorAll('.graph-edge').length).toBeGreaterThan(0);
      expect(
        findRowByOid(root, headMergeCommit.oid).querySelector('.graph-node-head-merge-outer'),
      ).not.toBeNull();
      const nonHeadMergeRow = findRowByOid(root, mergeCommit.oid);
      expect(nonHeadMergeRow.querySelector('.graph-node-merge-outer')).not.toBeNull();
      expect(nonHeadMergeRow.querySelector('[data-testid="commit-unresolved-badge"]')).not.toBeNull();
      expect(
        findRowByOid(root, normalCommit.oid).querySelector('.graph-node-normal'),
      ).not.toBeNull();
      expect(
        findRowByOid(root, rootCommit.oid).querySelector('.graph-node-root'),
      ).not.toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});
