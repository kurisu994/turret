// 提交历史拓扑图纯算法与 SVG 几何路径计算模块
// 严格依据实际 entry.oid 与 entry.parentOids 构造确定性泳道、连线与跨页未加载断点，绝不按列表相邻行猜测父子关系。
import type { CommitSummaryEntry } from '$lib/ipc_m11';
import { normalizeCommitOid } from './commit-list-refs';

/** 提交图泳道语义色盘数量（与 src/app.css 的 --commit-graph-lane-0..7 一一对应） */
export const COMMIT_GRAPH_PALETTE_SIZE = 8;

export {
  COMMIT_GRAPH_LANE_SPACING,
  COMMIT_GRAPH_MIN_LANE_SPACING,
  COMMIT_GRAPH_PADDING_X,
  COMMIT_GRAPH_MAX_NODE_OUTER_RADIUS,
  COMMIT_GRAPH_COMFORT_LANES,
  COMMIT_GRAPH_MAX_COLUMN_WIDTH,
  COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH,
  COMMIT_GRAPH_COMPACT_BREAKPOINT_PX,
  COMMIT_GRAPH_COMPACT_MEDIA_QUERY,
  parseCssPixelWidth,
  resolveCommitGraphMaxColumnWidth,
  resolveEffectiveCommitGraphMaxColumnWidth,
  readDocumentCommitGraphMaxColumnWidth,
  detectCommitGraphMaxColumnWidth,
  subscribeCommitGraphMaxColumnWidth,
  computeCommitGraphGeometry,
  getCommitGraphLaneX,
  buildPassThroughLanePath,
  buildIncomingSegmentPath,
  buildOutgoingSegmentPath,
  getUnresolvedSegmentCapPoint,
  type CommitGraphGeometry,
} from './commit-graph-geometry';

/** 提交图节点视觉类型 */
export type CommitGraphNodeKind = 'head' | 'merge' | 'root' | 'normal';

/** 入边连线形态（行顶到节点中心） */
export type CommitGraphIncomingKind = 'straight' | 'branch-in';

/** 出边连线形态（节点中心到行底） */
export type CommitGraphOutgoingKind = 'straight' | 'merge-out' | 'unresolved';

/** 穿行本行的活跃泳道（从行顶垂直贯通至行底） */
export interface CommitGraphPassThroughLane {
  lane: number;
  colorIndex: number;
  targetOid: string;
}

/** 指向当前节点的入边图元 */
export interface CommitGraphIncomingSegment {
  fromLane: number;
  toLane: number;
  colorIndex: number;
  kind: CommitGraphIncomingKind;
}

/** 从当前节点发出的出边图元（含已加载父连接与跨页未加载虚线断点） */
export interface CommitGraphOutgoingSegment {
  fromLane: number;
  toLane: number;
  colorIndex: number;
  kind: CommitGraphOutgoingKind;
  targetOid: string;
  isUnresolved: boolean;
}

/** 当前提交尚未出现在已加载列表中的跨页父节点记录 */
export interface CommitGraphUnresolvedParent {
  oid: string;
  fromLane: number;
  toLane: number;
  colorIndex: number;
}

/** 单行提交图的完整确定性绘制数据（供虚拟滚动按索引 O(1) 读取） */
export interface CommitGraphRow {
  rowIndex: number;
  oid: string;
  lane: number;
  colorIndex: number;
  nodeKind: CommitGraphNodeKind;
  isHead: boolean;
  isMerge: boolean;
  isRoot: boolean;
  parentOids: readonly string[];
  passThroughLanes: readonly CommitGraphPassThroughLane[];
  incomingSegments: readonly CommitGraphIncomingSegment[];
  outgoingSegments: readonly CommitGraphOutgoingSegment[];
  unresolvedParents: readonly CommitGraphUnresolvedParent[];
  unresolvedParentOids: readonly string[];
  continuesBelow: boolean;
  maxLanes: number;
  rowMaxLane: number;
}

/** 整份已加载提交历史的拓扑布局结果 */
export interface CommitGraphLayout {
  rows: readonly CommitGraphRow[];
  maxLanes: number;
  unresolvedRowCount: number;
  oidToRowIndex: ReadonlyMap<string, number>;
}

/** 提交图布局计算选项 */
export interface CommitGraphLayoutOptions {
  paletteSize?: number;
}

interface ActiveLaneSlot {
  expectedOid: string;
  colorIndex: number;
}

/**
 * 净化单条提交的父 OID 列表：
 * - 统一小写去空白规范化；
 * - 显式标记为根提交时返回空列表（确保根提交绝不产生向下父连线）；
 * - 过滤空串、非法非字符串、自环及重复父 OID，保留原始父序（第一父为主线）。
 */
export function sanitizeCommitParentOids(
  ownOid: string,
  parentOids: readonly string[] | null | undefined,
  isRoot = false,
): string[] {
  if (isRoot || !Array.isArray(parentOids) || parentOids.length === 0) {
    return [];
  }
  const normalizedOwn = normalizeCommitOid(ownOid);
  const cleaned: string[] = [];
  const seen = new Set<string>();

  for (const rawParent of parentOids) {
    if (typeof rawParent !== 'string') {
      continue;
    }
    const normalized = normalizeCommitOid(rawParent);
    if (
      normalized.length === 0 ||
      normalized === normalizedOwn ||
      seen.has(normalized)
    ) {
      continue;
    }
    seen.add(normalized);
    cleaned.push(normalized);
  }
  return cleaned;
}

/** 规范化色盘数量为至少 1 的正整数 */
function normalizePaletteSize(paletteSize: number | undefined): number {
  if (typeof paletteSize !== 'number' || !Number.isFinite(paletteSize)) {
    return COMMIT_GRAPH_PALETTE_SIZE;
  }
  return Math.max(1, Math.floor(paletteSize));
}

/** 压缩活跃泳道数组尾部空槽位，保持后续扫描紧凑 */
function trimTrailingEmptyLanes(lanes: Array<ActiveLaneSlot | null>): void {
  while (lanes.length > 0 && lanes[lanes.length - 1] === null) {
    lanes.pop();
  }
}

/** 查找最左侧空闲泳道槽位；若全满则返回数组尾部新索引 */
function findFirstEmptyLane(
  lanes: readonly (ActiveLaneSlot | null)[],
  reservedLanes?: ReadonlySet<number>,
): number {
  for (let idx = 0; idx < lanes.length; idx += 1) {
    if (lanes[idx] === null && !reservedLanes?.has(idx)) {
      return idx;
    }
  }
  let candidate = lanes.length;
  while (reservedLanes?.has(candidate)) {
    candidate += 1;
  }
  return candidate;
}

/** 为跨页未加载的非首父提交挑选右侧不冲突的断点目标泳道 */
function findUnresolvedStubLane(
  lanes: readonly (ActiveLaneSlot | null)[],
  nodeLane: number,
  reservedLanes: ReadonlySet<number>,
): number {
  let candidate = nodeLane + 1;
  while (
    (candidate < lanes.length && lanes[candidate] !== null) ||
    reservedLanes.has(candidate)
  ) {
    candidate += 1;
  }
  return candidate;
}

/**
 * 确定性分配新的泳道语义色索引：
 * 优先按递增序列分配，并在色盘大于 1 时尽量避开相邻泳道同色，提升多分支视觉辨识度。
 */
function allocateLaneColor(
  targetLane: number,
  lanes: readonly (ActiveLaneSlot | null)[],
  colorCursor: { next: number },
  paletteSize: number,
): number {
  let color = colorCursor.next % paletteSize;
  colorCursor.next += 1;

  if (paletteSize > 1) {
    const leftColor = targetLane > 0 ? lanes[targetLane - 1]?.colorIndex : undefined;
    const rightColor =
      targetLane + 1 < lanes.length ? lanes[targetLane + 1]?.colorIndex : undefined;
    if (color === leftColor || color === rightColor) {
      for (let offset = 0; offset < paletteSize; offset += 1) {
        const alt = (color + offset) % paletteSize;
        if (alt !== leftColor && alt !== rightColor) {
          color = alt;
          break;
        }
      }
    }
  }
  return color;
}

/**
 * 基于已加载提交列表计算完整拓扑图布局（纯函数、确定性、O(N * L)）：
 * - 严格按 entry.oid 与 entry.parentOids 构建父子连接，绝不猜测相邻行关系；
 * - 支持根提交终止、线性历史、快进无假合并节点、多分支独立泳道与汇合、双父/多父合并、不连通历史及跨页未加载父断点；
 * - 每次基于完整 entries 全量重算，避免虚拟滚动窗口切片或切换分支/仓库导致串线与缓存残留。
 */
export function computeCommitGraphLayout(
  entries: readonly CommitSummaryEntry[],
  options: CommitGraphLayoutOptions = {},
): CommitGraphLayout {
  const paletteSize = normalizePaletteSize(options.paletteSize);
  const oidToRowIndex = new Map<string, number>();

  for (let i = 0; i < entries.length; i += 1) {
    const normalized = normalizeCommitOid(entries[i].oid);
    if (normalized.length > 0 && !oidToRowIndex.has(normalized)) {
      oidToRowIndex.set(normalized, i);
    }
  }

  if (entries.length === 0) {
    return {
      rows: [],
      maxLanes: 1,
      unresolvedRowCount: 0,
      oidToRowIndex,
    };
  }

  const activeLanes: Array<ActiveLaneSlot | null> = [];
  const colorCursor = { next: 0 };
  const draftRows: CommitGraphRow[] = [];
  let globalMaxLaneIndex = 0;
  let unresolvedRowCount = 0;

  for (let rowIndex = 0; rowIndex < entries.length; rowIndex += 1) {
    const entry = entries[rowIndex];
    const oid = normalizeCommitOid(entry.oid);
    const parentOids = sanitizeCommitParentOids(oid, entry.parentOids, entry.isRoot);
    const isHead = entry.isHead === true;
    const isRoot = entry.isRoot === true || parentOids.length === 0;
    // 严格按真实有效父提交数判定合并节点，杜绝快进单父提交出现虚假合并节点或假分叉
    const isMerge = !isRoot && parentOids.length >= 2;
    const nodeKind: CommitGraphNodeKind = isHead
      ? 'head'
      : isMerge
        ? 'merge'
        : isRoot
          ? 'root'
          : 'normal';

    // Step 1: 收集指向当前提交的所有活跃泳道，确定当前节点所在泳道及入边
    const matchingLanes: number[] = [];
    if (oid.length > 0) {
      for (let laneIdx = 0; laneIdx < activeLanes.length; laneIdx += 1) {
        const slot = activeLanes[laneIdx];
        if (slot !== null && slot.expectedOid === oid) {
          matchingLanes.push(laneIdx);
        }
      }
    }

    const incomingSegments: CommitGraphIncomingSegment[] = [];
    let nodeLane: number;
    let nodeColorIndex: number;

    if (matchingLanes.length > 0) {
      nodeLane = matchingLanes[0];
      nodeColorIndex = activeLanes[nodeLane]!.colorIndex;
      for (const srcLane of matchingLanes) {
        const slot = activeLanes[srcLane]!;
        incomingSegments.push({
          fromLane: srcLane,
          toLane: nodeLane,
          colorIndex: slot.colorIndex,
          kind: srcLane === nodeLane ? 'straight' : 'branch-in',
        });
        activeLanes[srcLane] = null;
      }
    } else {
      nodeLane = findFirstEmptyLane(activeLanes);
      nodeColorIndex = allocateLaneColor(nodeLane, activeLanes, colorCursor, paletteSize);
      while (activeLanes.length <= nodeLane) {
        activeLanes.push(null);
      }
    }

    // Step 2: 收集穿行本行的其他活跃泳道（与当前节点无父子关系，垂直贯通上下行）
    const passThroughLanes: CommitGraphPassThroughLane[] = [];
    for (let laneIdx = 0; laneIdx < activeLanes.length; laneIdx += 1) {
      const slot = activeLanes[laneIdx];
      if (slot !== null) {
        passThroughLanes.push({
          lane: laneIdx,
          colorIndex: slot.colorIndex,
          targetOid: slot.expectedOid,
        });
      }
    }

    // Step 3: 依据真实 parentOids 生成出边与跨页未加载断点
    const outgoingSegments: CommitGraphOutgoingSegment[] = [];
    const unresolvedParents: CommitGraphUnresolvedParent[] = [];
    const unresolvedParentOids: string[] = [];
    const usedOutgoingTargetLanes = new Set<number>();

    for (let pIdx = 0; pIdx < parentOids.length; pIdx += 1) {
      const parentOid = parentOids[pIdx];
      const targetRow = oidToRowIndex.get(parentOid);
      const isResolvedBelow = targetRow !== undefined && targetRow > rowIndex;

      if (!isResolvedBelow) {
        // 父提交未出现在当前已加载页的下方：绝不连向列表下一行，标记跨页虚线断点
        const stubLane =
          pIdx === 0 && !usedOutgoingTargetLanes.has(nodeLane)
            ? nodeLane
            : findUnresolvedStubLane(activeLanes, nodeLane, usedOutgoingTargetLanes);
        const stubColor =
          pIdx === 0
            ? nodeColorIndex
            : allocateLaneColor(stubLane, activeLanes, colorCursor, paletteSize);
        usedOutgoingTargetLanes.add(stubLane);
        outgoingSegments.push({
          fromLane: nodeLane,
          toLane: stubLane,
          colorIndex: stubColor,
          kind: 'unresolved',
          targetOid: parentOid,
          isUnresolved: true,
        });
        unresolvedParents.push({
          oid: parentOid,
          fromLane: nodeLane,
          toLane: stubLane,
          colorIndex: stubColor,
        });
        unresolvedParentOids.push(parentOid);
        continue;
      }

      if (pIdx === 0) {
        // 第一父提交延续当前泳道，保证主线与独立分叉泳道在汇合前各自笔直、互不串线
        while (activeLanes.length <= nodeLane) {
          activeLanes.push(null);
        }
        activeLanes[nodeLane] = {
          expectedOid: parentOid,
          colorIndex: nodeColorIndex,
        };
        usedOutgoingTargetLanes.add(nodeLane);
        outgoingSegments.push({
          fromLane: nodeLane,
          toLane: nodeLane,
          colorIndex: nodeColorIndex,
          kind: 'straight',
          targetOid: parentOid,
          isUnresolved: false,
        });
        continue;
      }

      // 合并提交的第 2+ 父提交：若已有泳道正在追踪同一父提交则直接汇合，否则开新独立泳道
      let existingTargetLane = -1;
      for (let laneIdx = 0; laneIdx < activeLanes.length; laneIdx += 1) {
        const slot = activeLanes[laneIdx];
        if (slot !== null && slot.expectedOid === parentOid) {
          existingTargetLane = laneIdx;
          break;
        }
      }

      if (existingTargetLane >= 0) {
        const existingSlot = activeLanes[existingTargetLane]!;
        usedOutgoingTargetLanes.add(existingTargetLane);
        outgoingSegments.push({
          fromLane: nodeLane,
          toLane: existingTargetLane,
          colorIndex: existingSlot.colorIndex,
          kind: existingTargetLane === nodeLane ? 'straight' : 'merge-out',
          targetOid: parentOid,
          isUnresolved: false,
        });
      } else {
        const branchLane = findFirstEmptyLane(activeLanes, usedOutgoingTargetLanes);
        const branchColor = allocateLaneColor(
          branchLane,
          activeLanes,
          colorCursor,
          paletteSize,
        );
        while (activeLanes.length <= branchLane) {
          activeLanes.push(null);
        }
        activeLanes[branchLane] = {
          expectedOid: parentOid,
          colorIndex: branchColor,
        };
        usedOutgoingTargetLanes.add(branchLane);
        outgoingSegments.push({
          fromLane: nodeLane,
          toLane: branchLane,
          colorIndex: branchColor,
          kind: branchLane === nodeLane ? 'straight' : 'merge-out',
          targetOid: parentOid,
          isUnresolved: false,
        });
      }
    }

    trimTrailingEmptyLanes(activeLanes);

    // 统计本行涉及的最大泳道索引，确保跨页断点与曲线完整落在 SVG 画布内
    let rowMaxLane = nodeLane;
    for (const pt of passThroughLanes) {
      if (pt.lane > rowMaxLane) {
        rowMaxLane = pt.lane;
      }
    }
    for (const seg of incomingSegments) {
      if (seg.fromLane > rowMaxLane) {
        rowMaxLane = seg.fromLane;
      }
      if (seg.toLane > rowMaxLane) {
        rowMaxLane = seg.toLane;
      }
    }
    for (const seg of outgoingSegments) {
      if (seg.fromLane > rowMaxLane) {
        rowMaxLane = seg.fromLane;
      }
      if (seg.toLane > rowMaxLane) {
        rowMaxLane = seg.toLane;
      }
    }
    if (rowMaxLane > globalMaxLaneIndex) {
      globalMaxLaneIndex = rowMaxLane;
    }

    const continuesBelow = unresolvedParentOids.length > 0;
    if (continuesBelow) {
      unresolvedRowCount += 1;
    }

    draftRows.push({
      rowIndex,
      oid,
      lane: nodeLane,
      colorIndex: nodeColorIndex,
      nodeKind,
      isHead,
      isMerge,
      isRoot,
      parentOids,
      passThroughLanes,
      incomingSegments,
      outgoingSegments,
      unresolvedParents,
      unresolvedParentOids,
      continuesBelow,
      maxLanes: 1,
      rowMaxLane,
    });
  }

  const maxLanes = Math.max(1, globalMaxLaneIndex + 1);
  const rows: CommitGraphRow[] = draftRows.map((row) => ({
    ...row,
    maxLanes,
  }));

  return {
    rows,
    maxLanes,
    unresolvedRowCount,
    oidToRowIndex,
  };
}

/** 生成单行提交图的可读中文摘要（供工具提示与屏幕阅读器使用） */
export function describeCommitGraphRow(row: CommitGraphRow): string {
  const laneNumber = row.lane + 1;
  const parts: string[] = [];

  if (row.isHead && row.isMerge) {
    parts.push(`当前 HEAD 合并提交（${row.parentOids.length} 个父节点，泳道 ${laneNumber}）`);
  } else if (row.isHead && row.isRoot) {
    parts.push(`当前 HEAD 根提交（历史起点，泳道 ${laneNumber}）`);
  } else if (row.isHead) {
    parts.push(`当前 HEAD 提交（泳道 ${laneNumber}）`);
  } else if (row.isMerge) {
    parts.push(`合并提交（${row.parentOids.length} 个父节点，泳道 ${laneNumber}）`);
  } else if (row.isRoot) {
    parts.push(`根提交（无父节点，历史起点，泳道 ${laneNumber}）`);
  } else {
    parts.push(`普通提交（泳道 ${laneNumber}）`);
  }

  if (row.unresolvedParentOids.length > 0) {
    parts.push(
      `另有 ${row.unresolvedParentOids.length} 个父提交尚未加载（跨页延续）`,
    );
  }

  return parts.join('；');
}
