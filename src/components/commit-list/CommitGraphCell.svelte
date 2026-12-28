<script lang="ts">
  // 单行提交图 SVG 单元格：固定高度与行高精确对齐（0..rowHeight），实现虚拟滚动相邻行无缝拼接
  import {
    COMMIT_GRAPH_MAX_COLUMN_WIDTH,
    COMMIT_GRAPH_PALETTE_SIZE,
    buildIncomingSegmentPath,
    buildOutgoingSegmentPath,
    buildPassThroughLanePath,
    computeCommitGraphGeometry,
    describeCommitGraphRow,
    getCommitGraphLaneX,
    getUnresolvedSegmentCapPoint,
    type CommitGraphRow,
  } from './commit-graph-layout';

  let {
    graphRow,
    rowHeight,
    maxLanes,
    maxColumnWidth = COMMIT_GRAPH_MAX_COLUMN_WIDTH,
  }: {
    graphRow: CommitGraphRow;
    rowHeight: number;
    maxLanes: number;
    maxColumnWidth?: number;
  } = $props();

  /** 将泳道颜色索引安全映射到 src/app.css 语义变量 */
  function resolveLaneColorVar(colorIndex: number): string {
    const normalized =
      ((Math.floor(colorIndex) % COMMIT_GRAPH_PALETTE_SIZE) +
        COMMIT_GRAPH_PALETTE_SIZE) %
      COMMIT_GRAPH_PALETTE_SIZE;
    return `var(--commit-graph-lane-${normalized})`;
  }

  const geometry = $derived(
    computeCommitGraphGeometry(maxLanes, rowHeight, maxColumnWidth),
  );
  const nodeX = $derived(getCommitGraphLaneX(graphRow.lane, geometry));
  const nodeY = $derived(geometry.midY);
  const nodeColor = $derived(resolveLaneColorVar(graphRow.colorIndex));
  const graphDescription = $derived(describeCommitGraphRow(graphRow));
  const unresolvedParentCsv = $derived(
    graphRow.unresolvedParentOids.length > 0
      ? graphRow.unresolvedParentOids.join(',')
      : undefined,
  );
  const rootCapY = $derived(Math.min(geometry.height - 3, nodeY + 7.5));
  const outgoingPrimitives = $derived(
    graphRow.outgoingSegments.map((segment) => ({
      segment,
      path: buildOutgoingSegmentPath(segment, geometry),
      cap: segment.isUnresolved
        ? getUnresolvedSegmentCapPoint(segment, geometry)
        : null,
    })),
  );
</script>

<div
  class="commit-graph-cell"
  data-testid="commit-graph-cell"
  data-graph-lane={graphRow.lane}
  data-graph-color-index={graphRow.colorIndex}
  data-graph-node-kind={graphRow.nodeKind}
  data-graph-max-lanes={geometry.maxLanes}
  data-graph-max-column-width={geometry.maxColumnWidth}
  data-graph-dense={geometry.isDenseCompressed ? 'true' : 'false'}
  data-continues-below={graphRow.continuesBelow ? 'true' : 'false'}
  data-unresolved-parent-count={graphRow.unresolvedParentOids.length}
  data-unresolved-parents={unresolvedParentCsv}
  title={graphDescription}
  style={`--commit-graph-effective-max-width: ${geometry.maxColumnWidth}px; width: ${geometry.width}px; max-width: min(var(--commit-graph-col-max-width), ${geometry.maxColumnWidth}px);`}
>
  <svg
    class="commit-graph-svg"
    data-testid="commit-graph-svg"
    width={geometry.width}
    height={geometry.height}
    viewBox={`0 0 ${geometry.width} ${geometry.height}`}
    fill="none"
    aria-hidden="true"
    focusable="false"
  >
    <!-- 1. 穿行本行的其他活跃分支泳道（y: 0 -> rowHeight 全高垂直贯通） -->
    {#each graphRow.passThroughLanes as pt (`pt:${pt.lane}:${pt.targetOid}`)}
      <path
        class="graph-edge graph-edge-passthrough"
        data-graph-element="pass-through"
        data-lane={pt.lane}
        data-color-index={pt.colorIndex}
        data-target-oid={pt.targetOid}
        d={buildPassThroughLanePath(pt, geometry)}
        stroke={resolveLaneColorVar(pt.colorIndex)}
        stroke-width="2"
        stroke-linecap="butt"
      />
    {/each}

    <!-- 2. 指向当前提交的入边（含主线直入与分叉分支汇合曲线） -->
    {#each graphRow.incomingSegments as seg (`in:${seg.fromLane}:${seg.toLane}:${seg.kind}`)}
      <path
        class="graph-edge graph-edge-incoming"
        data-graph-element="incoming"
        data-segment-kind={seg.kind}
        data-from-lane={seg.fromLane}
        data-to-lane={seg.toLane}
        data-color-index={seg.colorIndex}
        d={buildIncomingSegmentPath(seg, geometry)}
        stroke={resolveLaneColorVar(seg.colorIndex)}
        stroke-width="2"
        stroke-linecap="butt"
      />
    {/each}

    <!-- 3. 当前提交指向父节点的出边（含已加载实线与跨页未加载虚线断点） -->
    {#each outgoingPrimitives as item (`out:${item.segment.fromLane}:${item.segment.toLane}:${item.segment.targetOid}`)}
      <path
        class={[
          'graph-edge',
          item.segment.isUnresolved ? 'graph-edge-unresolved' : 'graph-edge-outgoing',
        ]}
        data-graph-element="outgoing"
        data-segment-kind={item.segment.kind}
        data-from-lane={item.segment.fromLane}
        data-to-lane={item.segment.toLane}
        data-color-index={item.segment.colorIndex}
        data-target-oid={item.segment.targetOid}
        data-unresolved={item.segment.isUnresolved ? 'true' : 'false'}
        d={item.path}
        stroke={item.segment.isUnresolved
          ? 'var(--commit-graph-unresolved-stroke)'
          : resolveLaneColorVar(item.segment.colorIndex)}
        stroke-width="2"
        stroke-dasharray={item.segment.isUnresolved ? '3 2.5' : undefined}
        stroke-linecap={item.segment.isUnresolved ? 'round' : 'butt'}
      />
      {#if item.cap !== null}
        <circle
          class="graph-unresolved-cap"
          data-graph-element="unresolved-cap"
          data-target-oid={item.segment.targetOid}
          data-to-lane={item.segment.toLane}
          cx={item.cap.cx}
          cy={item.cap.cy}
          r="2.2"
          fill="var(--commit-row-bg, var(--bg-panel))"
          stroke="var(--commit-graph-unresolved-stroke)"
          stroke-width="1.4"
        />
      {/if}
    {/each}

    <!-- 4. 当前提交节点（置于所有连线之上，清晰区分 HEAD / Merge / Root / Normal） -->
    <g
      class="graph-node-group"
      data-graph-element="node"
      data-node-kind={graphRow.nodeKind}
      data-lane={graphRow.lane}
      data-color-index={graphRow.colorIndex}
    >
      {#if graphRow.isRoot}
        <line
          class="graph-root-cap"
          data-graph-element="root-cap"
          x1={nodeX - 4.2}
          y1={rootCapY}
          x2={nodeX + 4.2}
          y2={rootCapY}
          stroke="var(--commit-graph-root-cap)"
          stroke-width="1.6"
          stroke-linecap="round"
        />
      {/if}

      {#if graphRow.isHead}
        <circle
          class="graph-head-halo"
          data-graph-element="head-halo"
          cx={nodeX}
          cy={nodeY}
          r="6.2"
          fill="var(--commit-graph-head-ring)"
          stroke={nodeColor}
          stroke-width="1.6"
        />
        {#if graphRow.isMerge}
          <circle
            class="graph-node-head-merge-outer"
            cx={nodeX}
            cy={nodeY}
            r="3.8"
            fill="var(--commit-row-bg, var(--bg-panel))"
            stroke={nodeColor}
            stroke-width="1.8"
          />
          <circle
            class="graph-node-merge-core"
            cx={nodeX}
            cy={nodeY}
            r="1.4"
            fill={nodeColor}
          />
        {:else}
          <circle
            class="graph-node-head-core"
            cx={nodeX}
            cy={nodeY}
            r="3.4"
            fill={nodeColor}
            stroke="var(--commit-row-bg, var(--bg-panel))"
            stroke-width="1.2"
          />
        {/if}
      {:else if graphRow.isMerge}
        <circle
          class="graph-node-merge-outer"
          data-graph-element="merge-ring"
          cx={nodeX}
          cy={nodeY}
          r="4.8"
          fill="var(--commit-row-bg, var(--bg-panel))"
          stroke={nodeColor}
          stroke-width="2"
        />
        <circle
          class="graph-node-merge-core"
          cx={nodeX}
          cy={nodeY}
          r="1.6"
          fill={nodeColor}
        />
      {:else if graphRow.isRoot}
        <circle
          class="graph-node-root"
          data-graph-element="root-dot"
          cx={nodeX}
          cy={nodeY}
          r="4.2"
          fill={nodeColor}
          stroke="var(--commit-row-bg, var(--bg-panel))"
          stroke-width="1.5"
        />
      {:else}
        <circle
          class="graph-node-normal"
          data-graph-element="normal-dot"
          cx={nodeX}
          cy={nodeY}
          r="3.8"
          fill={nodeColor}
          stroke="var(--commit-row-bg, var(--bg-panel))"
          stroke-width="1.5"
        />
      {/if}
    </g>
  </svg>

  {#if graphRow.continuesBelow}
    <span class="sr-only" data-testid="commit-graph-unresolved-sr">
      另有 {graphRow.unresolvedParentOids.length} 个父提交位于未加载历史页中
    </span>
  {/if}
</div>

<style>
  .commit-graph-cell {
    position: relative;
    display: flex;
    align-items: stretch;
    align-self: stretch;
    height: 100%;
    flex-shrink: 0;
    max-width: min(
      var(--commit-graph-col-max-width),
      var(--commit-graph-effective-max-width, var(--commit-graph-col-max-width))
    );
    overflow: hidden;
  }

  .commit-graph-svg {
    display: block;
    flex-shrink: 0;
  }

  .graph-edge,
  .graph-node-merge-outer {
    stroke-width: var(--commit-graph-stroke-width);
  }

  .graph-node-root,
  .graph-node-normal {
    stroke-width: var(--commit-graph-node-stroke-width);
  }

  .sr-only {
    position: absolute;
    width: var(--space-hairline);
    height: var(--space-hairline);
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
</style>
