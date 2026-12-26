// UI-3（基础提交图）专项单元测试
//
// 覆盖：
// 1. 根提交、线性历史、快进无假合并节点、分叉独立泳道与汇合、双父合并、三父（octopus）合并；
// 2. 不相邻/不连通历史严禁按列表相邻行猜测假直连，大小写 OID 规范化与自环/重复/逆序父 OID 安全防御；
// 3. 跨页未加载父 OID 显式标记（unresolvedParentOids / continuesBelow / unresolved 出边），追加下一页后无缝重算衔接且保持确定性；
// 4. 切换分支（refName）与切换仓库后拓扑完全重算无旧泳道残留；
// 5. SVG 几何坐标无缝拼接（0..rowHeight）与大泳道列宽平稳钳制；
// 6. 本地确定性作者头像模型（中英文、多词、空作者名回退、邮箱截断防泄露、零外部 URL）；
// 7. 键盘 PageUp / PageDown 与主题 Token / 样式静态红线合规自检。

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import type { CommitHistoryPage, CommitSummaryEntry } from '$lib/ipc_m11';
import {
  COMMIT_AUTHOR_AVATAR_PALETTE_SIZE,
  buildAuthorAvatarModel,
  extractAuthorInitials,
  hashAuthorNameToPaletteIndex,
} from '../../src/components/commit-list/commit-author-avatar';
import {
  COMMIT_GRAPH_COMFORT_LANES,
  COMMIT_GRAPH_COMPACT_BREAKPOINT_PX,
  COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH,
  COMMIT_GRAPH_LANE_SPACING,
  COMMIT_GRAPH_MAX_COLUMN_WIDTH,
  COMMIT_GRAPH_MAX_NODE_OUTER_RADIUS,
  COMMIT_GRAPH_MIN_LANE_SPACING,
  COMMIT_GRAPH_PALETTE_SIZE,
  buildIncomingSegmentPath,
  buildOutgoingSegmentPath,
  buildPassThroughLanePath,
  computeCommitGraphGeometry,
  computeCommitGraphLayout,
  describeCommitGraphRow,
  detectCommitGraphMaxColumnWidth,
  getCommitGraphLaneX,
  getUnresolvedSegmentCapPoint,
  parseCssPixelWidth,
  resolveCommitGraphMaxColumnWidth,
  sanitizeCommitParentOids,
  subscribeCommitGraphMaxColumnWidth,
} from '../../src/components/commit-list/commit-graph-layout';
import { DEFAULT_COMMIT_ROW_HEIGHT } from '../../src/components/commit-list/commit-list-types';
import {
  formatCommitIsoTimestamp,
  formatCommitTimestamp,
} from '../../src/components/commit-list/commit-list-refs';
import { formatCommitCopySummary } from '../../src/components/commit-list/commit-details-format';
import { createCommitListController } from '../../src/components/commit-list/commit-list-controller';
import { resolveCommitListKeyAction } from '../../src/components/commit-list/commit-list-virtual';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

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

describe('UI-3 · 提交图拓扑算法：根提交、线性、快进、分叉、双父与三父合并', () => {
  it('根提交节点下方无任何出边且明确终止，空列表安全返回 maxLanes=1', () => {
    const emptyLayout = computeCommitGraphLayout([]);
    expect(emptyLayout.rows).toEqual([]);
    expect(emptyLayout.maxLanes).toBe(1);
    expect(emptyLayout.unresolvedRowCount).toBe(0);

    const rootOnly = makeCommit(1, {
      parentOids: [],
      isHead: true,
      isRoot: true,
      refBadges: ['HEAD -> main'],
    });
    const layout = computeCommitGraphLayout([rootOnly]);
    expect(layout.rows).toHaveLength(1);
    expect(layout.maxLanes).toBe(1);
    const row = layout.rows[0];
    expect(row.lane).toBe(0);
    expect(row.nodeKind).toBe('head');
    expect(row.isHead).toBe(true);
    expect(row.isRoot).toBe(true);
    expect(row.isMerge).toBe(false);
    expect(row.incomingSegments).toEqual([]);
    expect(row.outgoingSegments).toEqual([]);
    expect(row.unresolvedParentOids).toEqual([]);
    expect(row.continuesBelow).toBe(false);
    expect(describeCommitGraphRow(row)).toContain('HEAD 根提交');

    // 显式 isRoot: true 即使混入冗余 parentOids 也绝不产生向下连线
    const forcedRoot = makeCommit(2, {
      parentOids: [makeOid(99)],
      isRoot: true,
      isHead: false,
    });
    const forcedLayout = computeCommitGraphLayout([forcedRoot]);
    expect(forcedLayout.rows[0].nodeKind).toBe('root');
    expect(forcedLayout.rows[0].outgoingSegments).toEqual([]);
    expect(forcedLayout.rows[0].continuesBelow).toBe(false);
  });

  it('线性历史与快进历史保持单一垂直泳道，单父提交绝不画虚假合并节点或假分叉', () => {
    const c1 = makeCommit(1, { parentOids: [], isRoot: true });
    const c2 = makeCommit(2, { parentOids: [c1.oid], isRoot: false });
    // 刻意给快进单父提交传入误标的 isMerge: true，验证拓扑算法只认真实 parentOids.length >= 2
    const c3 = makeCommit(3, {
      parentOids: [c2.oid],
      isHead: true,
      isMerge: true,
      isRoot: false,
      refBadges: ['HEAD -> main', 'feature/ff'],
    });

    const layout = computeCommitGraphLayout([c3, c2, c1]);
    expect(layout.maxLanes).toBe(1);
    expect(layout.unresolvedRowCount).toBe(0);

    expect(layout.rows.map((r) => r.lane)).toEqual([0, 0, 0]);
    expect(layout.rows.map((r) => r.colorIndex)).toEqual([0, 0, 0]);
    expect(layout.rows.every((r) => r.isMerge === false)).toBe(true);
    expect(layout.rows.every((r) => r.passThroughLanes.length === 0)).toBe(true);

    expect(layout.rows[0].nodeKind).toBe('head');
    expect(layout.rows[0].incomingSegments).toEqual([]);
    expect(layout.rows[0].outgoingSegments).toEqual([
      {
        fromLane: 0,
        toLane: 0,
        colorIndex: 0,
        kind: 'straight',
        targetOid: c2.oid,
        isUnresolved: false,
      },
    ]);

    expect(layout.rows[1].nodeKind).toBe('normal');
    expect(layout.rows[1].incomingSegments).toHaveLength(1);
    expect(layout.rows[1].outgoingSegments).toHaveLength(1);
    expect(layout.rows[1].outgoingSegments[0].targetOid).toBe(c1.oid);

    expect(layout.rows[2].nodeKind).toBe('root');
    expect(layout.rows[2].incomingSegments).toHaveLength(1);
    expect(layout.rows[2].outgoingSegments).toEqual([]);
  });

  it('分叉（Fork）：同一父提交被多个独立分支子提交引用时各自保持独立泳道并在父节点行汇合，绝不串线', () => {
    const base = makeCommit(1, { parentOids: [], isRoot: true });
    const mainCommit = makeCommit(2, {
      parentOids: [base.oid],
      isHead: true,
      refBadges: ['HEAD -> main'],
    });
    const featCommit1 = makeCommit(3, { parentOids: [base.oid] });
    const featCommit2 = makeCommit(4, {
      parentOids: [featCommit1.oid],
      refBadges: ['feature/login'],
    });

    // 列表顺序：mainCommit -> featCommit2 -> featCommit1 -> base
    const layout = computeCommitGraphLayout([mainCommit, featCommit2, featCommit1, base]);
    expect(layout.maxLanes).toBe(2);

    const [rowMain, rowFeat2, rowFeat1, rowBase] = layout.rows;
    // main 在泳道 0
    expect(rowMain.lane).toBe(0);
    expect(rowMain.outgoingSegments[0]).toMatchObject({
      fromLane: 0,
      toLane: 0,
      targetOid: base.oid,
      kind: 'straight',
    });

    // featCommit2 为独立分支头：占泳道 1，无来自 rowMain 的虚假入边，泳道 0 穿行
    expect(rowFeat2.lane).toBe(1);
    expect(rowFeat2.incomingSegments).toEqual([]);
    expect(rowFeat2.passThroughLanes).toEqual([
      { lane: 0, colorIndex: rowMain.colorIndex, targetOid: base.oid },
    ]);
    expect(rowFeat2.colorIndex).not.toBe(rowMain.colorIndex);
    expect(rowFeat2.outgoingSegments).toEqual([
      {
        fromLane: 1,
        toLane: 1,
        colorIndex: rowFeat2.colorIndex,
        kind: 'straight',
        targetOid: featCommit1.oid,
        isUnresolved: false,
      },
    ]);

    // featCommit1 保持泳道 1 延续，泳道 0 继续穿行
    expect(rowFeat1.lane).toBe(1);
    expect(rowFeat1.passThroughLanes).toEqual([
      { lane: 0, colorIndex: rowMain.colorIndex, targetOid: base.oid },
    ]);
    expect(rowFeat1.outgoingSegments[0]).toMatchObject({
      fromLane: 1,
      toLane: 1,
      targetOid: base.oid,
    });

    // base 汇合：泳道 0 直入，泳道 1 以 branch-in 曲线汇入泳道 0
    expect(rowBase.lane).toBe(0);
    expect(rowBase.passThroughLanes).toEqual([]);
    expect(rowBase.incomingSegments).toEqual([
      { fromLane: 0, toLane: 0, colorIndex: rowMain.colorIndex, kind: 'straight' },
      { fromLane: 1, toLane: 0, colorIndex: rowFeat2.colorIndex, kind: 'branch-in' },
    ]);
    expect(rowBase.outgoingSegments).toEqual([]);
  });

  it('双父合并（Diamond Merge）：第一父维持主线泳道，第二父弯出独立泳道并在共同祖先汇合', () => {
    const base = makeCommit(1, { parentOids: [], isRoot: true });
    const mainPrev = makeCommit(2, { parentOids: [base.oid] });
    const featTip = makeCommit(3, { parentOids: [base.oid] });
    const mergeCommit = makeCommit(4, {
      parentOids: [mainPrev.oid, featTip.oid],
      isHead: false,
      isMerge: true,
    });

    const layout = computeCommitGraphLayout([mergeCommit, featTip, mainPrev, base]);
    expect(layout.maxLanes).toBe(2);

    const [rowMerge, rowFeat, rowMain, rowBase] = layout.rows;
    expect(rowMerge.lane).toBe(0);
    expect(rowMerge.nodeKind).toBe('merge');
    expect(rowMerge.isMerge).toBe(true);
    expect(rowMerge.outgoingSegments).toHaveLength(2);
    expect(rowMerge.outgoingSegments[0]).toMatchObject({
      fromLane: 0,
      toLane: 0,
      kind: 'straight',
      targetOid: mainPrev.oid,
      isUnresolved: false,
    });
    expect(rowMerge.outgoingSegments[1]).toMatchObject({
      fromLane: 0,
      toLane: 1,
      kind: 'merge-out',
      targetOid: featTip.oid,
      isUnresolved: false,
    });

    // featTip 在泳道 1，泳道 0 穿行等待 mainPrev
    expect(rowFeat.lane).toBe(1);
    expect(rowFeat.passThroughLanes).toEqual([
      { lane: 0, colorIndex: rowMerge.colorIndex, targetOid: mainPrev.oid },
    ]);

    // mainPrev 在泳道 0，泳道 1 穿行等待 base
    expect(rowMain.lane).toBe(0);
    expect(rowMain.passThroughLanes).toEqual([
      { lane: 1, colorIndex: rowFeat.colorIndex, targetOid: base.oid },
    ]);

    // base 落在主线泳道 0，并同时接收泳道 0 直入和泳道 1 汇合
    expect(rowBase.lane).toBe(0);
    expect(rowBase.incomingSegments).toEqual([
      { fromLane: 0, toLane: 0, colorIndex: rowMerge.colorIndex, kind: 'straight' },
      { fromLane: 1, toLane: 0, colorIndex: rowFeat.colorIndex, kind: 'branch-in' },
    ]);
  });

  it('三父合并（Octopus Merge）：同时追踪 3 个父节点且三条泳道互不冲突、在祖先节点完整汇合', () => {
    const base = makeCommit(1, { parentOids: [], isRoot: true });
    const p1 = makeCommit(2, { parentOids: [base.oid] });
    const p2 = makeCommit(3, { parentOids: [base.oid] });
    const p3 = makeCommit(4, { parentOids: [base.oid] });
    const octo = makeCommit(5, {
      parentOids: [p1.oid, p2.oid, p3.oid],
      isHead: true,
      isMerge: true,
    });

    const layout = computeCommitGraphLayout([octo, p3, p2, p1, base]);
    expect(layout.maxLanes).toBe(3);

    const [rowOcto, rowP3, rowP2, rowP1, rowBase] = layout.rows;
    expect(rowOcto.lane).toBe(0);
    expect(rowOcto.isHead).toBe(true);
    expect(rowOcto.isMerge).toBe(true);
    expect(rowOcto.outgoingSegments.map((s) => [s.fromLane, s.toLane, s.targetOid])).toEqual([
      [0, 0, p1.oid],
      [0, 1, p2.oid],
      [0, 2, p3.oid],
    ]);

    expect(rowP3.lane).toBe(2);
    expect(rowP3.passThroughLanes.map((pt) => pt.lane)).toEqual([0, 1]);

    expect(rowP2.lane).toBe(1);
    expect(rowP2.passThroughLanes.map((pt) => pt.lane)).toEqual([0, 2]);

    expect(rowP1.lane).toBe(0);
    expect(rowP1.passThroughLanes.map((pt) => pt.lane)).toEqual([1, 2]);

    expect(rowBase.lane).toBe(0);
    expect(rowBase.incomingSegments.map((s) => [s.fromLane, s.toLane, s.kind])).toEqual([
      [0, 0, 'straight'],
      [1, 0, 'branch-in'],
      [2, 0, 'branch-in'],
    ]);
    expect(rowBase.outgoingSegments).toEqual([]);
  });
});

describe('UI-3 · 不连通历史防假连接、异常 OID 防御与跨页续接', () => {
  it('不相邻、无父子关系的两个独立分支/孤儿历史之间绝不产生虚假直连', () => {
    const orphanRoot = makeCommit(10, { parentOids: [], isRoot: true });
    const orphanTip = makeCommit(11, { parentOids: [orphanRoot.oid] });
    const mainRoot = makeCommit(20, { parentOids: [], isRoot: true });
    const mainTip = makeCommit(21, { parentOids: [mainRoot.oid] });

    // 情形 A：顺序排列两段不连通历史，orphanRoot 与 mainTip 紧邻但绝不能直连
    const sequential = computeCommitGraphLayout([orphanTip, orphanRoot, mainTip, mainRoot]);
    expect(sequential.rows[1].outgoingSegments).toEqual([]);
    expect(sequential.rows[2].incomingSegments).toEqual([]);
    expect(sequential.rows[2].colorIndex).not.toBe(sequential.rows[0].colorIndex);

    // 情形 B：交错排列两段不连通历史，各自占用独立泳道且互不连接
    const interleaved = computeCommitGraphLayout([orphanTip, mainTip, orphanRoot, mainRoot]);
    expect(interleaved.maxLanes).toBe(2);
    expect(interleaved.rows[0].lane).toBe(0);
    expect(interleaved.rows[1].lane).toBe(1);
    expect(interleaved.rows[1].incomingSegments).toEqual([]);
    expect(interleaved.rows[2].lane).toBe(0);
    expect(interleaved.rows[2].outgoingSegments).toEqual([]);
    expect(interleaved.rows[3].lane).toBe(1);
    expect(interleaved.rows[3].outgoingSegments).toEqual([]);
  });

  it('大小写混合 OID 正确匹配，自环/重复/空串/逆序父 OID 安全防御不崩溃不死循环', () => {
    const lowerParent = makeOid(50);
    const upperParent = lowerParent.toUpperCase();
    const childOid = makeOid(51);

    // sanitizeCommitParentOids 去重、滤自环、滤空串并转小写
    expect(
      sanitizeCommitParentOids(childOid, [
        `  ${upperParent} `,
        lowerParent,
        childOid.toUpperCase(),
        '',
        '   ',
      ]),
    ).toEqual([lowerParent]);

    const child = makeCommit(51, {
      oid: childOid.toUpperCase(),
      parentOids: [upperParent, lowerParent, childOid],
    });
    const parent = makeCommit(50, {
      oid: lowerParent,
      parentOids: [childOid], // 故意构造逆序循环引用父指针，验证绝不死循环且标记未解析断链
      isRoot: false,
    });

    const layout = computeCommitGraphLayout([child, parent]);
    expect(layout.rows).toHaveLength(2);
    // 去重后仅 1 个有效父节点，不误标为 Merge
    expect(layout.rows[0].isMerge).toBe(false);
    expect(layout.rows[0].outgoingSegments).toEqual([
      {
        fromLane: 0,
        toLane: 0,
        colorIndex: 0,
        kind: 'straight',
        targetOid: lowerParent,
        isUnresolved: false,
      },
    ]);
    // parent 指向更上方的 child（非下方有效父），不进入死循环，安全标记为未解析
    expect(layout.rows[1].incomingSegments).toHaveLength(1);
    expect(layout.rows[1].unresolvedParentOids).toEqual([childOid]);
    expect(layout.rows[1].continuesBelow).toBe(true);
  });

  it('跨页未加载父 OID 明确标记断点且绝不误连下一行；追加下一页后无缝衔接且保持确定性', () => {
    const base = makeCommit(1, { parentOids: [], isRoot: true });
    const branchCommit = makeCommit(2, { parentOids: [base.oid] });
    const mainCommit = makeCommit(3, { parentOids: [base.oid] });
    const mergeCommit = makeCommit(4, {
      parentOids: [mainCommit.oid, branchCommit.oid],
      isHead: true,
      isMerge: true,
    });

    // 第一页仅加载 [mergeCommit, mainCommit]，其中 branchCommit 与 base 尚未加载
    const page1Layout = computeCommitGraphLayout([mergeCommit, mainCommit]);
    expect(page1Layout.unresolvedRowCount).toBe(2);

    const [p1Merge, p1Main] = page1Layout.rows;
    // mergeCommit：第一父 mainCommit 在第 1 行正常实线连接；第二父 branchCommit 标记为跨页虚线断点
    expect(p1Merge.unresolvedParentOids).toEqual([branchCommit.oid]);
    expect(p1Merge.continuesBelow).toBe(true);
    expect(p1Merge.outgoingSegments).toHaveLength(2);
    expect(p1Merge.outgoingSegments[0]).toMatchObject({
      fromLane: 0,
      toLane: 0,
      kind: 'straight',
      targetOid: mainCommit.oid,
      isUnresolved: false,
    });
    expect(p1Merge.outgoingSegments[1]).toMatchObject({
      fromLane: 0,
      toLane: 1,
      kind: 'unresolved',
      targetOid: branchCommit.oid,
      isUnresolved: true,
    });
    expect(page1Layout.maxLanes).toBe(2);

    // mainCommit：唯一父 base 尚未加载，在泳道 0 向下标记跨页延续断点
    expect(p1Main.lane).toBe(0);
    expect(p1Main.unresolvedParentOids).toEqual([base.oid]);
    expect(p1Main.continuesBelow).toBe(true);
    expect(p1Main.outgoingSegments).toEqual([
      {
        fromLane: 0,
        toLane: 0,
        colorIndex: p1Main.colorIndex,
        kind: 'unresolved',
        targetOid: base.oid,
        isUnresolved: true,
      },
    ]);

    // 追加第二页 [branchCommit, base] 后基于完整列表重算
    const fullEntries = [mergeCommit, mainCommit, branchCommit, base];
    const fullLayoutA = computeCommitGraphLayout(fullEntries);
    const fullLayoutB = computeCommitGraphLayout(fullEntries);
    // 严格确定性：重复计算输出完全一致
    expect(fullLayoutA.rows).toEqual(fullLayoutB.rows);
    expect(fullLayoutA.unresolvedRowCount).toBe(0);
    expect(fullLayoutA.maxLanes).toBe(2);

    // 原先跨页的 merge->branchCommit 与 mainCommit->base 全部转为已解析实线连接
    expect(fullLayoutA.rows[0].unresolvedParentOids).toEqual([]);
    expect(fullLayoutA.rows[0].continuesBelow).toBe(false);
    expect(fullLayoutA.rows[0].outgoingSegments[1]).toMatchObject({
      fromLane: 0,
      toLane: 1,
      kind: 'merge-out',
      targetOid: branchCommit.oid,
      isUnresolved: false,
    });
    expect(fullLayoutA.rows[1].unresolvedParentOids).toEqual([]);
    expect(fullLayoutA.rows[1].outgoingSegments[0]).toMatchObject({
      fromLane: 0,
      toLane: 0,
      kind: 'straight',
      targetOid: base.oid,
      isUnresolved: false,
    });
    expect(fullLayoutA.rows[2].lane).toBe(1);
    expect(fullLayoutA.rows[3].lane).toBe(0);
    expect(fullLayoutA.rows[3].incomingSegments).toHaveLength(2);
  });

  it('控制器切换分支 refName 后列表替换为新分支，拓扑布局彻底重置不残留旧分支泳道', async () => {
    const base = makeCommit(1, { parentOids: [], isRoot: true });
    const a1 = makeCommit(2, { parentOids: [base.oid] });
    const b1 = makeCommit(3, { parentOids: [base.oid] });
    const mergeMain = makeCommit(4, {
      parentOids: [a1.oid, b1.oid],
      isHead: true,
      isMerge: true,
    });

    const soloRoot = makeCommit(100, { parentOids: [], isRoot: true });
    const soloTip = makeCommit(101, {
      parentOids: [soloRoot.oid],
      refBadges: ['feature/linear'],
    });

    const controller = createCommitListController({
      fetcher: async (req): Promise<CommitHistoryPage> => {
        if (req.refName === 'refs/heads/feature/linear') {
          return {
            repoId: req.repoId,
            refName: req.refName,
            requestId: req.requestId,
            stateVersion: 2,
            entries: [soloTip, soloRoot],
            nextCursor: null,
            hasMore: false,
          };
        }
        return {
          repoId: req.repoId,
          refName: req.refName,
          requestId: req.requestId,
          stateVersion: 2,
          entries: [mergeMain, b1, a1, base],
          nextCursor: null,
          hasMore: false,
        };
      },
    });

    await controller.setContext('repo-switch-ref', null);
    const mainGraph = computeCommitGraphLayout(controller.getState().entries);
    expect(mainGraph.maxLanes).toBe(2);
    expect(mainGraph.rows[0].isMerge).toBe(true);

    await controller.setRefName('refs/heads/feature/linear');
    const linearGraph = computeCommitGraphLayout(controller.getState().entries);
    expect(linearGraph.maxLanes).toBe(1);
    expect(linearGraph.rows.map((r) => r.oid)).toEqual([soloTip.oid, soloRoot.oid]);
    expect(linearGraph.rows.every((r) => r.lane === 0 && r.colorIndex === 0)).toBe(true);
    expect(linearGraph.rows[0].isMerge).toBe(false);

    controller.dispose();
  });
});

describe('UI-3 · SVG 几何坐标无缝拼接与性能预算', () => {
  it('穿行/入边/出边 SVG 路径首尾严格对齐 0 与 rowHeight，多泳道列宽受平滑钳制', () => {
    const geom2 = computeCommitGraphGeometry(2, 44);
    expect(geom2.height).toBe(44);
    expect(geom2.midY).toBe(22);
    expect(geom2.width).toBe(40);

    const x0 = getCommitGraphLaneX(0, geom2);
    const x1 = getCommitGraphLaneX(1, geom2);
    expect(x1).toBeGreaterThan(x0);

    expect(
      buildPassThroughLanePath({ lane: 0, colorIndex: 0, targetOid: makeOid(1) }, geom2),
    ).toBe(`M ${x0} 0 L ${x0} 44`);
    expect(
      buildIncomingSegmentPath(
        { fromLane: 0, toLane: 0, colorIndex: 0, kind: 'straight' },
        geom2,
      ),
    ).toBe(`M ${x0} 0 L ${x0} 22`);
    expect(
      buildIncomingSegmentPath(
        { fromLane: 1, toLane: 0, colorIndex: 1, kind: 'branch-in' },
        geom2,
      ),
    ).toMatch(new RegExp(`^M ${x1} 0 C ${x1} .*, ${x0} 22$`));

    expect(
      buildOutgoingSegmentPath(
        {
          fromLane: 0,
          toLane: 0,
          colorIndex: 0,
          kind: 'straight',
          targetOid: makeOid(1),
          isUnresolved: false,
        },
        geom2,
      ),
    ).toBe(`M ${x0} 22 L ${x0} 44`);

    const unresolvedSeg = {
      fromLane: 0,
      toLane: 1,
      colorIndex: 1,
      kind: 'unresolved' as const,
      targetOid: makeOid(99),
      isUnresolved: true,
    };
    const unresolvedPath = buildOutgoingSegmentPath(unresolvedSeg, geom2);
    const cap = getUnresolvedSegmentCapPoint(unresolvedSeg, geom2);
    expect(cap).toEqual({ cx: x1, cy: 40 });
    expect(unresolvedPath).toContain(`${x1} 40`);

    // 超过舒适泳道阈值时列宽钳制在上限内，避免挤占标题区
    const wideGeom = computeCommitGraphGeometry(COMMIT_GRAPH_COMFORT_LANES + 10, 44);
    expect(wideGeom.width).toBeLessThanOrEqual(COMMIT_GRAPH_MAX_COLUMN_WIDTH);
    expect(wideGeom.height).toBe(44);
  });

  it('常规窗（124px）与 900px 窄窗（96px）下 7/8/12/16/48 泳道及跨页右侧 stub 全部不裁切且垂直 1:1 对齐', () => {
    const rowHeight = DEFAULT_COMMIT_ROW_HEIGHT;
    const nodeRadius = COMMIT_GRAPH_MAX_NODE_OUTER_RADIUS;

    // 校验 124px 常规窗与 96px 窄窗下全档位泳道的水平边界与压缩分界
    for (const maxColumnWidth of [
      COMMIT_GRAPH_MAX_COLUMN_WIDTH,
      COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH,
    ]) {
      for (const lanes of [1, 6, 7, 8, 10, 12, 16, 48]) {
        const geom = computeCommitGraphGeometry(lanes, rowHeight, maxColumnWidth);
        expect(geom.width).toBeLessThanOrEqual(maxColumnWidth);
        expect(geom.maxColumnWidth).toBe(maxColumnWidth);
        expect(geom.height).toBe(rowHeight);
        expect(geom.midY).toBe(rowHeight / 2);

        const firstX = getCommitGraphLaneX(0, geom);
        const lastX = getCommitGraphLaneX(lanes - 1, geom);
        expect(firstX - nodeRadius).toBeGreaterThanOrEqual(0);
        expect(lastX + nodeRadius).toBeLessThanOrEqual(geom.width);

        for (let lane = 1; lane < lanes; lane += 1) {
          expect(getCommitGraphLaneX(lane, geom)).toBeGreaterThan(
            getCommitGraphLaneX(lane - 1, geom),
          );
        }
        expect(geom.isDenseCompressed).toBe(geom.laneSpacing < COMMIT_GRAPH_MIN_LANE_SPACING);
      }
    }

    // 96px 窄窗下的关键档位精确核对：6 泳道维持舒适 14px，7/8 泳道压缩但不低于 8px，12/16 泳道进入密集防裁切态
    const compact6 = computeCommitGraphGeometry(6, rowHeight, COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH);
    expect(compact6.width).toBe(96);
    expect(compact6.laneSpacing).toBe(COMMIT_GRAPH_LANE_SPACING);
    expect(compact6.isDenseCompressed).toBe(false);

    const compact7 = computeCommitGraphGeometry(7, rowHeight, COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH);
    expect(compact7.width).toBe(96);
    expect(compact7.laneSpacing).toBe(12);
    expect(compact7.isDenseCompressed).toBe(false);

    const compact8 = computeCommitGraphGeometry(8, rowHeight, COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH);
    expect(compact8.width).toBe(96);
    expect(compact8.laneSpacing).toBe(10.5);
    expect(compact8.isDenseCompressed).toBe(false);

    const compact12 = computeCommitGraphGeometry(12, rowHeight, COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH);
    expect(compact12.width).toBe(96);
    expect(compact12.laneSpacing).toBeLessThan(COMMIT_GRAPH_MIN_LANE_SPACING);
    expect(compact12.isDenseCompressed).toBe(true);

    const standard12 = computeCommitGraphGeometry(12, rowHeight, COMMIT_GRAPH_MAX_COLUMN_WIDTH);
    expect(standard12.width).toBe(124);
    expect(standard12.laneSpacing).toBeGreaterThanOrEqual(COMMIT_GRAPH_MIN_LANE_SPACING);
    expect(standard12.isDenseCompressed).toBe(false);

    // 构造真实 8 泳道 + 跨页未解析父节点右侧 stub 拓扑，确认窄窗 96px 下所有断点圆与最右泳道节点不越界
    const sharedBase = makeCommit(700, { parentOids: [], isRoot: true });
    const branchTips: CommitSummaryEntry[] = [];
    for (let i = 0; i < 6; i += 1) {
      branchTips.push(
        makeCommit(701 + i, {
          parentOids: [sharedBase.oid],
          subject: `branch-${i}`,
        }),
      );
    }
    const missingParentA = makeOid(901);
    const missingParentB = makeOid(902);
    const unresolvedMerge = makeCommit(750, {
      parentOids: [branchTips[0].oid, missingParentA, missingParentB],
      isHead: true,
      isMerge: true,
      subject: 'octopus merge with unresolved cross-page parents',
    });

    const multiLaneEntries = [
      ...branchTips.slice(1),
      unresolvedMerge,
      branchTips[0],
      sharedBase,
    ];
    const multiLayout = computeCommitGraphLayout(multiLaneEntries);
    expect(multiLayout.maxLanes).toBeGreaterThanOrEqual(7);

    const compactGeom = computeCommitGraphGeometry(
      multiLayout.maxLanes,
      rowHeight,
      COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH,
    );
    expect(compactGeom.width).toBeLessThanOrEqual(COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH);
    expect(compactGeom.height).toBe(rowHeight);

    const unresolvedCapOuterRadius = 2.2 + 1.4 / 2;
    for (const row of multiLayout.rows) {
      const nodeX = getCommitGraphLaneX(row.lane, compactGeom);
      expect(nodeX - nodeRadius).toBeGreaterThanOrEqual(0);
      expect(nodeX + nodeRadius).toBeLessThanOrEqual(compactGeom.width);
      for (const seg of row.outgoingSegments) {
        const toX = getCommitGraphLaneX(seg.toLane, compactGeom);
        expect(toX).toBeGreaterThanOrEqual(0);
        expect(toX).toBeLessThanOrEqual(compactGeom.width);
        if (seg.isUnresolved) {
          const cap = getUnresolvedSegmentCapPoint(seg, compactGeom);
          expect(cap.cx - unresolvedCapOuterRadius).toBeGreaterThanOrEqual(0);
          expect(cap.cx + unresolvedCapOuterRadius).toBeLessThanOrEqual(compactGeom.width);
          expect(cap.cy).toBe(40);
        }
      }
    }

    // 校验列宽解析与无 window 的 Node/SSR 安全回退
    expect(parseCssPixelWidth('96px')).toBe(96);
    expect(parseCssPixelWidth(' 124px ')).toBe(124);
    expect(parseCssPixelWidth('')).toBeNull();
    expect(parseCssPixelWidth('auto')).toBeNull();
    expect(resolveCommitGraphMaxColumnWidth({ isCompactViewport: true })).toBe(96);
    expect(
      resolveCommitGraphMaxColumnWidth({ isCompactViewport: true, cssMaxColumnWidth: 124 }),
    ).toBe(96);
    expect(
      resolveCommitGraphMaxColumnWidth({ explicitMaxColumnWidth: 108, isCompactViewport: true }),
    ).toBe(108);
    expect(resolveCommitGraphMaxColumnWidth({ cssMaxColumnWidth: 112 })).toBe(112);
    expect(detectCommitGraphMaxColumnWidth()).toBe(COMMIT_GRAPH_MAX_COLUMN_WIDTH);

    const observedWidths: number[] = [];
    const unsubscribe = subscribeCommitGraphMaxColumnWidth((w) => {
      observedWidths.push(w);
    });
    expect(observedWidths).toEqual([COMMIT_GRAPH_MAX_COLUMN_WIDTH]);
    unsubscribe();
  });

  it('2,000 条含周期性分支合并的历史可快速完成确定性拓扑计算', () => {
    const entries: CommitSummaryEntry[] = [];
    for (let i = 2000; i >= 1; i -= 1) {
      const parentOids =
        i === 1
          ? []
          : i % 20 === 0 && i > 3
            ? [makeOid(i - 1), makeOid(i - 2)]
            : i % 20 === 19 && i > 2
              ? [makeOid(i - 2)]
              : [makeOid(i - 1)];
      entries.push(
        makeCommit(i, {
          parentOids,
          isHead: i === 2000,
          isRoot: i === 1,
          isMerge: parentOids.length >= 2,
        }),
      );
    }

    const layout = computeCommitGraphLayout(entries);
    expect(layout.rows).toHaveLength(2000);
    expect(layout.maxLanes).toBeGreaterThanOrEqual(2);
    expect(layout.maxLanes).toBeLessThanOrEqual(4);
    expect(layout.unresolvedRowCount).toBe(0);
    expect(layout.rows[0].nodeKind).toBe('head');
    expect(layout.rows[1999].nodeKind).toBe('root');
    expect(layout.rows.every((r) => r.colorIndex >= 0 && r.colorIndex < COMMIT_GRAPH_PALETTE_SIZE)).toBe(
      true,
    );
  });
});

describe('UI-3 · 本地确定性作者头像占位（零外链、零邮箱泄露）', () => {
  it('支持英文全名、英文单词、连字符名、中文姓名与空作者名回退，结果完全确定性', () => {
    expect(extractAuthorInitials('Alice Dev')).toBe('AD');
    expect(extractAuthorInitials('Alice Middle Dev')).toBe('AD');
    expect(extractAuthorInitials('jane-doe')).toBe('JD');
    expect(extractAuthorInitials('kurisu')).toBe('KU');
    expect(extractAuthorInitials('A')).toBe('A');
    expect(extractAuthorInitials('风堇')).toBe('风堇');
    expect(extractAuthorInitials('诸葛亮')).toBe('诸葛');
    expect(extractAuthorInitials('李')).toBe('李');
    expect(extractAuthorInitials('')).toBe('?');
    expect(extractAuthorInitials('   ')).toBe('?');
    expect(extractAuthorInitials('---')).toBe('?');
    expect(extractAuthorInitials(null)).toBe('?');
    expect(extractAuthorInitials(undefined)).toBe('?');

    // 同一作者名多次调用（含不同大小写/首尾空白）映射为完全相同的语义色索引
    const p1 = hashAuthorNameToPaletteIndex('Alice Dev');
    const p2 = hashAuthorNameToPaletteIndex('  alice dev  ');
    expect(p1).toBe(p2);
    expect(p1).toBeGreaterThanOrEqual(0);
    expect(p1).toBeLessThan(COMMIT_AUTHOR_AVATAR_PALETTE_SIZE);

    const model = buildAuthorAvatarModel('风堇');
    expect(model.initials).toBe('风堇');
    expect(model.isFallback).toBe(false);
    expect(model.paletteIndex).toBeGreaterThanOrEqual(0);
    expect(model.paletteIndex).toBeLessThan(COMMIT_AUTHOR_AVATAR_PALETTE_SIZE);

    const fallbackModel = buildAuthorAvatarModel('');
    expect(fallbackModel).toEqual({
      initials: '?',
      paletteIndex: 0,
      isFallback: true,
      displayName: '',
    });
  });

  it('绝不泄露邮箱域名，也绝不生成任何外部图片或 Gravatar URL', () => {
    // 若作者名字段意外包含邮箱，仅截取本地前缀且绝不保留域名
    const fromEmail = buildAuthorAvatarModel('secret.user@private-corp.example');
    expect(fromEmail.displayName).toBe('secret.user');
    expect(fromEmail.displayName).not.toContain('@');
    expect(fromEmail.displayName).not.toContain('private-corp.example');
    expect(fromEmail.initials).toBe('SU');

    // 纯域名邮箱无本地段时回退 '?'
    const emptyLocal = buildAuthorAvatarModel('@corp.example');
    expect(emptyLocal.isFallback).toBe(true);
    expect(emptyLocal.initials).toBe('?');

    // 源码审计：头像纯函数与组件均不含 gravatar / http(s) / <img / authorEmail
    const avatarTs = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/commit-list/commit-author-avatar.ts'),
      'utf8',
    );
    const avatarSvelte = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/commit-list/CommitAuthorAvatar.svelte'),
      'utf8',
    );
    for (const source of [avatarTs, avatarSvelte]) {
      expect(source).not.toMatch(/gravatar/i);
      expect(source).not.toMatch(/https?:\/\//i);
      expect(source).not.toMatch(/<img\b/i);
      expect(source).not.toMatch(/authorEmail/);
    }
  });
});

describe('UI-3 · 键盘 PageUp/PageDown 与样式 Token 红线自检', () => {
  it('resolveCommitListKeyAction 支持 PageDown / PageUp 步进并严格尊重边界与修饰键', () => {
    const entries = Array.from({ length: 25 }, (_, i) => makeCommit(100 - i));

    const pgDown = resolveCommitListKeyAction(entries, entries[0].oid, { key: 'PageDown' }, { pageStep: 8 });
    expect(pgDown.type).toBe('select');
    if (pgDown.type === 'select') {
      expect(pgDown.index).toBe(8);
    }

    const pgDownClamp = resolveCommitListKeyAction(entries, entries[20].oid, { key: 'PageDown' }, { pageStep: 8 });
    expect(pgDownClamp.type).toBe('select');
    if (pgDownClamp.type === 'select') {
      expect(pgDownClamp.index).toBe(24);
    }

    const pgUp = resolveCommitListKeyAction(entries, entries[12].oid, { key: 'PageUp' }, { pageStep: 8 });
    expect(pgUp.type).toBe('select');
    if (pgUp.type === 'select') {
      expect(pgUp.index).toBe(4);
    }

    const pgUpClamp = resolveCommitListKeyAction(entries, entries[3].oid, { key: 'PageUp' }, { pageStep: 8 });
    expect(pgUpClamp.type).toBe('select');
    if (pgUpClamp.type === 'select') {
      expect(pgUpClamp.index).toBe(0);
    }

    expect(
      resolveCommitListKeyAction(entries, entries[0].oid, { key: 'PageDown', metaKey: true }),
    ).toEqual({ type: 'none' });
  });

  it('新增与修改的 UI-3 组件样式全用语义 Token（零硬编码十六进制色值、零裸 px/em）且 app.css 完整定义深浅主题与窄窗 Token', () => {
    const componentFiles = [
      'src/components/commit-list/CommitList.svelte',
      'src/components/commit-list/CommitListRow.svelte',
      'src/components/commit-list/CommitGraphCell.svelte',
      'src/components/commit-list/CommitAuthorAvatar.svelte',
    ];

    for (const relPath of componentFiles) {
      const source = fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');
      expect(source).not.toMatch(/\bas\s+unknown\s+as\b/);
      expect(source).not.toMatch(/\bconsole\.(?:log|debug)\s*\(/);
      expect(source).not.toMatch(/@ts-(?:ignore|expect-error|nocheck)\b/);

      const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(source);
      expect(styleMatch, `Expected <style> block in ${relPath}`).not.toBeNull();
      const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
      expect(styleBody, `Hardcoded hex color in ${relPath}`).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
      expect(styleBody, `Hardcoded px/em in ${relPath}`).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em)\b/);
    }

    const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
    for (let i = 0; i < COMMIT_GRAPH_PALETTE_SIZE; i += 1) {
      expect(appCss).toContain(`--commit-graph-lane-${i}:`);
    }
    for (let i = 0; i < COMMIT_AUTHOR_AVATAR_PALETTE_SIZE; i += 1) {
      expect(appCss).toContain(`--commit-avatar-bg-${i}:`);
      expect(appCss).toContain(`--commit-avatar-text-${i}:`);
    }
    expect(appCss).toContain('--commit-graph-head-ring:');
    expect(appCss).toContain('--commit-graph-unresolved-stroke:');
    expect(appCss).toContain('--commit-graph-col-max-width:');

    // 提取指定 CSS 规则块内部的 --commit-* Token 键值对，校验 :root、系统深色、显式深色 1:1 对称性
    const extractRuleBlock = (css: string, anchor: string): string => {
      const start = css.indexOf(anchor);
      expect(start, `Missing CSS block anchor: ${anchor}`).toBeGreaterThanOrEqual(0);
      const openBrace = css.indexOf('{', start);
      expect(openBrace).toBeGreaterThan(start);
      let depth = 0;
      for (let i = openBrace; i < css.length; i += 1) {
        if (css[i] === '{') {
          depth += 1;
        } else if (css[i] === '}') {
          depth -= 1;
          if (depth === 0) {
            return css.slice(openBrace + 1, i);
          }
        }
      }
      throw new Error(`Unclosed CSS block for anchor: ${anchor}`);
    };

    const parseCommitTokens = (block: string): Map<string, string> => {
      const tokens = new Map<string, string>();
      for (const match of block.matchAll(/(--commit-[a-z0-9-]+)\s*:\s*([^;]+);/gi)) {
        tokens.set(match[1], match[2].trim());
      }
      return tokens;
    };

    const rootBlock = extractRuleBlock(appCss, ':root {');
    const compactMediaBlock = extractRuleBlock(
      appCss,
      `@media (max-width: ${COMMIT_GRAPH_COMPACT_BREAKPOINT_PX}px)`,
    );
    const systemDarkMediaBlock = extractRuleBlock(appCss, '@media (prefers-color-scheme: dark)');
    const explicitDarkBlock = extractRuleBlock(appCss, ':root[data-theme="dark"]');

    const rootCommitTokens = parseCommitTokens(rootBlock);
    const compactCommitTokens = parseCommitTokens(compactMediaBlock);
    const systemDarkCommitTokens = parseCommitTokens(systemDarkMediaBlock);
    const explicitDarkCommitTokens = parseCommitTokens(explicitDarkBlock);

    // 常规与窄窗列宽 Token 必须与 TS 几何常量保持单一真相源
    expect(parseCssPixelWidth(rootCommitTokens.get('--commit-graph-col-max-width'))).toBe(
      COMMIT_GRAPH_MAX_COLUMN_WIDTH,
    );
    expect(parseCssPixelWidth(compactCommitTokens.get('--commit-graph-col-max-width'))).toBe(
      COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH,
    );

    // 系统深色与显式深色两处的 UI-3 Token 键集合及取值必须严格 1:1 对称
    const systemDarkKeys = [...systemDarkCommitTokens.keys()].sort();
    const explicitDarkKeys = [...explicitDarkCommitTokens.keys()].sort();
    expect(systemDarkKeys).toEqual(explicitDarkKeys);
    for (const key of systemDarkKeys) {
      expect(systemDarkCommitTokens.get(key), `Dark token value mismatch for ${key}`).toBe(
        explicitDarkCommitTokens.get(key),
      );
    }

    // :root 中全部 UI-3 色彩类 Token 必须与深色块键集合严格 1:1 对称
    const rootColorCommitKeys = [...rootCommitTokens.keys()]
      .filter((key) =>
        /^--commit-(?:graph-(?:lane-\d+|head-ring|unresolved-stroke|root-cap)|avatar-(?:fallback|bg|text|border)-)/.test(
          key,
        ),
      )
      .sort();
    expect(rootColorCommitKeys).toEqual(systemDarkKeys);
    expect(rootColorCommitKeys).toHaveLength(
      COMMIT_GRAPH_PALETTE_SIZE + 3 + 3 + COMMIT_AUTHOR_AVATAR_PALETTE_SIZE * 3,
    );

    // 校验 src/app.css 中所有新增 UI-3 Token 均在 commit-list 源码中被实际消费，零孤儿定义
    const commitListDir = path.join(REPO_ROOT, 'src/components/commit-list');
    const commitListCombinedSource = fs
      .readdirSync(commitListDir)
      .filter((name) => name.endsWith('.svelte') || name.endsWith('.ts'))
      .map((name) => fs.readFileSync(path.join(commitListDir, name), 'utf8'))
      .join('\n');

    const allDefinedUi3Tokens = new Set<string>([
      ...rootCommitTokens.keys(),
      ...compactCommitTokens.keys(),
      ...systemDarkCommitTokens.keys(),
      ...explicitDarkCommitTokens.keys(),
    ]);
    expect(commitListCombinedSource).toContain('var(--commit-graph-lane-');
    expect(commitListCombinedSource).toContain('var(--commit-graph-stroke-width)');
    expect(commitListCombinedSource).toContain('var(--commit-graph-node-stroke-width)');

    for (const token of allDefinedUi3Tokens) {
      if (/^--commit-graph-lane-\d+$/.test(token)) {
        const idx = Number.parseInt(token.replace('--commit-graph-lane-', ''), 10);
        expect(idx).toBeGreaterThanOrEqual(0);
        expect(idx).toBeLessThan(COMMIT_GRAPH_PALETTE_SIZE);
        continue;
      }
      expect(
        commitListCombinedSource,
        `Orphan UI-3 CSS token defined in src/app.css but unused in commit-list: ${token}`,
      ).toContain(token);
    }
  });

  it('44px 固定虚拟行高下 .commit-row-main 垂直空间预算足以完整容纳标题行 + 18px 圆形头像且 .commit-meta-line 不被压缩裁切', () => {
    const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
    const rowSvelte = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/commit-list/CommitListRow.svelte'),
      'utf8',
    );
    const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(rowSvelte);
    expect(styleMatch).not.toBeNull();
    const styleBody = styleMatch?.[1] ?? '';

    const extractSelectorBlock = (css: string, selector: string): string => {
      const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
      const match = new RegExp(`${escaped}\\s*\\{([\\s\\S]*?)\\}`, 'm').exec(css);
      expect(match, `Expected CSS rule for ${selector}`).not.toBeNull();
      return match?.[1] ?? '';
    };

    const readCssNumber = (css: string, tokenName: string): number => {
      const match = new RegExp(`${tokenName}\\s*:\\s*([0-9.]+)(?:px)?;`).exec(css);
      expect(match, `Expected CSS token ${tokenName}`).not.toBeNull();
      return Number.parseFloat(match![1]);
    };

    const rowMainRule = extractSelectorBlock(styleBody, '.commit-row-main');
    const subjectLineRule = extractSelectorBlock(styleBody, '.commit-subject-line');
    const metaLineRule = extractSelectorBlock(styleBody, '.commit-meta-line');
    const unresolvedPillRule = extractSelectorBlock(styleBody, '.commit-unresolved-pill');

    // 验证垂直盒模型关键样式约束，杜绝 44px 行高下头像上下描边被 flex 挤压裁切
    expect(rowMainRule).toMatch(/padding:\s*var\(--space-half\)\s+0;/);
    expect(rowMainRule).toMatch(/gap:\s*var\(--space-half\);/);
    expect(rowMainRule).toMatch(/border-bottom:\s*var\(--space-hairline\)/);
    expect(subjectLineRule).toMatch(/flex-shrink:\s*0;/);
    expect(metaLineRule).toMatch(/flex-shrink:\s*0;/);
    expect(metaLineRule).toMatch(/min-height:\s*var\(--commit-avatar-size\);/);

    // 计算真实像素级垂直空间预算（常规窗 18px 头像与 900px 窄窗 16px 头像均须有充裕余量）
    const spaceHalf = readCssNumber(appCss, '--space-half');
    const hairline = readCssNumber(appCss, '--space-hairline');
    const fontSizeSm = readCssNumber(appCss, '--font-size-sm');
    const fontSizeXs = readCssNumber(appCss, '--font-size-xs');
    const lineHeightBase = readCssNumber(appCss, '--line-height-base');
    const regularAvatarSize = readCssNumber(appCss, '--commit-avatar-size');
    const compactMediaSection = appCss.slice(
      appCss.indexOf(`@media (max-width: ${COMMIT_GRAPH_COMPACT_BREAKPOINT_PX}px)`),
    );
    const compactAvatarSize = readCssNumber(compactMediaSection, '--commit-avatar-size');

    const pillLineHeightMatch = /line-height:\s*([0-9.]+);/.exec(unresolvedPillRule);
    expect(pillLineHeightMatch).not.toBeNull();
    const pillHeight = fontSizeXs * Number.parseFloat(pillLineHeightMatch![1]) + hairline * 2;

    const netAvailableHeight =
      DEFAULT_COMMIT_ROW_HEIGHT - spaceHalf * 2 - hairline - spaceHalf;
    const subjectLineHeight = fontSizeSm * lineHeightBase;
    const regularNeededHeight = subjectLineHeight + Math.max(regularAvatarSize, pillHeight);
    const compactNeededHeight = subjectLineHeight + Math.max(compactAvatarSize, pillHeight);

    expect(netAvailableHeight).toBe(37);
    expect(regularAvatarSize).toBe(18);
    expect(compactAvatarSize).toBe(16);
    expect(pillHeight).toBeLessThanOrEqual(compactAvatarSize);
    expect(regularNeededHeight).toBeLessThanOrEqual(netAvailableHeight);
    expect(compactNeededHeight).toBeLessThanOrEqual(netAvailableHeight);
  });

  it('P2-1：formatCommitTimestamp 与 formatCommitCopySummary 按宿主本地时区展示并支持注入固定偏移/IANA 时区确定性验证', () => {
    // 2026-12-26T01:33:00Z -> UTC+8 本地时间应显示为 2026-12-26 09:33
    const tsUtc0133 = Math.floor(Date.UTC(2026, 11, 26, 1, 33, 0) / 1000);
    expect(formatCommitTimestamp(tsUtc0133, { timezoneOffsetMinutes: 480 })).toBe(
      '2026-12-26 09:33',
    );
    expect(formatCommitTimestamp(tsUtc0133, { timezoneOffsetMinutes: 0 })).toBe(
      '2026-12-26 01:33',
    );
    // 跨前一日（UTC-5）：2026-12-26T01:33:00Z -> 2026-12-25 20:33
    expect(formatCommitTimestamp(tsUtc0133, { timezoneOffsetMinutes: -300 })).toBe(
      '2026-12-25 20:33',
    );
    // 跨次日（UTC+8）：2026-12-26T20:15:00Z -> 2026-12-27 04:15
    const tsUtc2015 = Math.floor(Date.UTC(2026, 11, 26, 20, 15, 0) / 1000);
    expect(formatCommitTimestamp(tsUtc2015, { timezoneOffsetMinutes: 480 })).toBe(
      '2026-12-27 04:15',
    );

    // IANA 时区转换与非法时区安全回退
    expect(formatCommitTimestamp(tsUtc0133, { timeZone: 'Asia/Shanghai' })).toBe(
      '2026-12-26 09:33',
    );
    expect(formatCommitTimestamp(tsUtc0133, { timeZone: 'UTC' })).toBe('2026-12-26 01:33');

    // 默认调用严格等于宿主本地时区（与运行机器本地 Date.getHours/getFullYear 一致，不因 CI 时区漂移失败）
    const hostLocal = new Date(tsUtc0133 * 1000);
    const expectedHostLocal = `${hostLocal.getFullYear()}-${String(hostLocal.getMonth() + 1).padStart(2, '0')}-${String(hostLocal.getDate()).padStart(2, '0')} ${String(hostLocal.getHours()).padStart(2, '0')}:${String(hostLocal.getMinutes()).padStart(2, '0')}`;
    expect(formatCommitTimestamp(tsUtc0133)).toBe(expectedHostLocal);
    expect(formatCommitTimestamp(tsUtc0133, { timeZone: 'Invalid/Zone_Name' })).toBe(
      expectedHostLocal,
    );

    // ISO 机器时间戳继续保持标准 UTC ISO 8601；非法值安全回退
    expect(formatCommitIsoTimestamp(tsUtc0133)).toBe('2026-12-26T01:33:00.000Z');
    expect(formatCommitTimestamp(Number.NaN)).toBe('—');
    expect(formatCommitTimestamp(Number.POSITIVE_INFINITY)).toBe('—');
    expect(formatCommitIsoTimestamp(Number.NaN)).toBeUndefined();

    // 提交详情复制摘要同样使用本地时间并支持注入确定性时区选项
    const summaryUtc8 = formatCommitCopySummary(
      {
        repoId: 'repo-tz',
        requestId: 'req-tz-1',
        commitOid: makeOid(99),
        subject: 'feat(time): localize commit timestamp',
        body: '',
        authorName: 'Tao Hu',
        authorEmail: 'taohu@turret.local',
        authorTimestampSec: tsUtc0133,
        committerName: 'Tao Hu',
        committerEmail: 'taohu@turret.local',
        committerTimestampSec: tsUtc0133,
        parentOids: [],
        parents: [],
        selectedParentOid: null,
        refBadges: [],
        files: [],
      },
      { timezoneOffsetMinutes: 480 },
    );
    expect(summaryUtc8).toContain('Date:   2026-12-26 09:33');
  });
});
