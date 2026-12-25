
// 引用树选中解析、领先/落后摘要、Fetch 相对时间与节点 testid 纯逻辑
import type { RefAheadBehind } from '$lib/ipc_m11';
import type { RefSyncDeltaView, RefTreeVisibleNode } from './ref-tree-types';

/** 解析当前选中引用标识对应的可见节点 ID（同时支持 fullName、shortName 与节点 ID 匹配；完整 refs/ 引用跳过 shortName 回退防同名碰撞） */
export function resolveEffectiveRefTreeSelectedId(params: {
  controlledSelectedRef: string | null | undefined;
  uncontrolledSelectedRef: string | null;
  visibleNodes: readonly RefTreeVisibleNode[];
}): string | null {
  const rawCandidate =
    params.controlledSelectedRef !== undefined
      ? params.controlledSelectedRef
      : params.uncontrolledSelectedRef;
  if (rawCandidate === null) {
    return null;
  }
  const candidate = rawCandidate.trim();
  if (candidate.length === 0) {
    return null;
  }

  const exact = params.visibleNodes.find(
    (node) =>
      node.selectable &&
      (node.id === candidate || node.fullName === candidate),
  );
  if (exact) {
    return exact.id;
  }

  // 规范化后的完整引用（refs/...）若未命中精确索引，直接返回 null，杜绝同名本地/远端分支（如 origin/main）回退碰撞
  if (candidate.startsWith('refs/')) {
    return null;
  }

  const byShortName = params.visibleNodes.find((node) => {
    if (!node.selectable) {
      return false;
    }
    if (node.displayPath === candidate) {
      return true;
    }
    // 远端分支禁止以未带远端前缀的裸分支短名（如 "main"）误命中，防止与本地 main 混淆
    if (node.group === 'remote') {
      return false;
    }
    return node.entry?.shortName === candidate;
  });
  return byShortName?.id ?? null;
}

/** 为引用树单行节点生成清晰、非颜色依赖的中文无障碍标签 */
export function formatRefRowAriaLabel(
  node: RefTreeVisibleNode,
  options: {
    isSelected: boolean;
    effectiveDirty: boolean;
    delta: RefSyncDeltaView | null;
  },
): string {
  if (node.kind === 'remote_group') {
    return `远端仓库 ${node.label}，${node.refCount ?? 0} 个分支，${node.expanded ? '已展开' : '已折叠'}`;
  }
  if (node.kind === 'folder') {
    const parts = [
      node.group === 'remote'
        ? `远端分支目录 ${node.displayPath}`
        : node.group === 'tag'
          ? `标签目录 ${node.displayPath}`
          : `本地分支目录 ${node.displayPath}`,
      `${node.refCount ?? 0} 项`,
      node.expanded ? '已展开' : '已折叠',
    ];
    if (!node.expanded && node.hasHead) {
      parts.push('包含当前 HEAD 分支');
    }
    return parts.join('，');
  }
  if (node.kind === 'section') {
    return `${node.label} 分区，${node.refCount ?? 0} 项，${node.expanded ? '已展开' : '已折叠'}`;
  }

  const rolePrefix =
    node.group === 'remote'
      ? '远端分支'
      : node.group === 'tag'
        ? '标签'
        : '本地分支';
  const parts = [`${rolePrefix} ${node.displayPath}`];
  if (node.group === 'local' && node.entry?.isHead) {
    parts.push('当前检出 HEAD');
    if (options.effectiveDirty) {
      parts.push('工作区有未提交改动');
    }
  }
  if (options.isSelected) {
    parts.push('正在浏览');
  }
  if (node.group === 'local' && options.delta?.hasDelta) {
    parts.push(options.delta.ariaLabel);
  }
  return parts.join('，');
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
