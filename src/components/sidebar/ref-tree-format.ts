
// 引用树选中解析、领先/落后摘要、Fetch 相对时间与节点 testid 纯逻辑
import type { RefAheadBehind } from '$lib/ipc_m11';
import type { RefSyncDeltaView, RefTreeVisibleNode } from './ref-tree-types';

/** 解析当前选中引用标识对应的可见节点 ID（同时支持 fullName、shortName 与节点 ID 匹配） */
export function resolveEffectiveRefTreeSelectedId(params: {
  controlledSelectedRef: string | null | undefined;
  uncontrolledSelectedRef: string | null;
  visibleNodes: readonly RefTreeVisibleNode[];
}): string | null {
  const candidate =
    params.controlledSelectedRef !== undefined
      ? params.controlledSelectedRef
      : params.uncontrolledSelectedRef;
  if (candidate === null) {
    return null;
  }
  const trimmed = candidate.trim();
  if (trimmed.length === 0) {
    return null;
  }

  const exact = params.visibleNodes.find(
    (node) =>
      node.selectable &&
      (node.id === trimmed || node.fullName === trimmed),
  );
  if (exact) {
    return exact.id;
  }

  const byShortName = params.visibleNodes.find(
    (node) =>
      node.selectable &&
      (node.displayPath === trimmed || node.entry?.shortName === trimmed),
  );
  return byShortName?.id ?? null;
}
/** 计算单个引用条目的领先/落后/分叉差值展示摘要 */
export function formatRefAheadBehind(
  aheadBehind: RefAheadBehind | null | undefined,
): RefSyncDeltaView {
  if (aheadBehind === null || aheadBehind === undefined) {
    return {
      ahead: 0,
      behind: 0,
      diverged: false,
      hasDelta: false,
      ariaLabel: '与上游已同步',
    };
  }
  const ahead = Math.max(0, Math.floor(aheadBehind.ahead));
  const behind = Math.max(0, Math.floor(aheadBehind.behind));
  const diverged = aheadBehind.diverged || (ahead > 0 && behind > 0);
  const hasDelta = ahead > 0 || behind > 0 || diverged;

  const parts: string[] = [];
  if (diverged) {
    parts.push('与上游已分叉');
  }
  if (ahead > 0) {
    parts.push(`领先 ${ahead} 个提交`);
  }
  if (behind > 0) {
    parts.push(`落后 ${behind} 个提交`);
  }
  return {
    ahead,
    behind,
    diverged,
    hasDelta,
    ariaLabel: parts.length > 0 ? parts.join('，') : '与上游已同步',
  };
}
/** 将上次 Fetch 毫秒时间戳格式化为直观的中文相对时间文案 */
export function formatRefTreeLastFetchTime(
  timestampMs: number | null | undefined,
  nowMs: number = Date.now(),
): string {
  if (
    timestampMs === null ||
    timestampMs === undefined ||
    typeof timestampMs !== 'number' ||
    !Number.isFinite(timestampMs) ||
    timestampMs <= 0
  ) {
    return '尚未 Fetch';
  }
  const diffMs = Math.max(0, nowMs - timestampMs);
  if (diffMs < 60_000) {
    return '刚刚 Fetch';
  }
  const minutes = Math.floor(diffMs / 60_000);
  if (minutes < 60) {
    return `${minutes} 分钟前 Fetch`;
  }
  const hours = Math.floor(minutes / 60);
  if (hours < 24) {
    return `${hours} 小时前 Fetch`;
  }
  const days = Math.floor(hours / 24);
  if (days < 30) {
    return `${days} 天前 Fetch`;
  }
  const date = new Date(timestampMs);
  const yyyy = date.getUTCFullYear();
  const mm = String(date.getUTCMonth() + 1).padStart(2, '0');
  const dd = String(date.getUTCDate()).padStart(2, '0');
  return `上次 Fetch ${yyyy}-${mm}-${dd}`;
}
/** 为引用树节点生成稳定、语义化的 data-testid */
export function getRefTreeNodeTestId(
  node: RefTreeVisibleNode,
  prefix = 'ref-tree',
): string {
  if (node.kind === 'section') {
    return `${prefix}-section-${node.group}`;
  }
  if (node.kind === 'remote_group') {
    return `${prefix}-remote-${node.remoteName ?? node.label}`;
  }
  if (node.kind === 'folder') {
    if (node.group === 'remote') {
      return `${prefix}-remote-folder-${node.displayPath}`;
    }
    if (node.group === 'tag') {
      return `${prefix}-tag-folder-${node.displayPath}`;
    }
    return `${prefix}-folder-${node.displayPath}`;
  }
  if (node.group === 'remote') {
    return `${prefix}-remote-branch-${node.displayPath}`;
  }
  if (node.group === 'tag') {
    return `${prefix}-tag-${node.displayPath}`;
  }
  return `${prefix}-branch-${node.displayPath}`;
}
