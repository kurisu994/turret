// 提交历史右键菜单纯模型（12C.2）：
// - 仅包含复制 SHA、检出此提交、新建分支、新建标签（计划中禁用）、Revert 提交、Reset 到此提交；
// - 严禁出现任何发起 Cherry-pick 的动作项、文案或入口（推迟至 M2 20B.1）；
// - 提供视口边界防溢出定位、键盘导航与剪贴板复制辅助函数。
import type { HeadKind, RepoOperationKind } from '$lib/ipc';
import type { CommitSummaryEntry } from '$lib/ipc_m11';

/** 提交历史右键菜单动作 ID（严格不含 Cherry-pick 发起动作） */
export type HistoryContextMenuActionId =
  | 'copy_sha'
  | 'checkout_commit'
  | 'new_branch_from_commit'
  | 'new_tag_from_commit'
  | 'revert_commit'
  | 'reset_to_commit';

/** 菜单视觉分组标识 */
export type HistoryContextMenuGroup = 'utility' | 'ref' | 'rewrite';

/** 提交历史右键菜单打开态载荷（绑定打开当次不可变令牌，防止旧监听器跨目标错派） */
export interface HistoryContextMenuState {
  readonly menuToken: string;
  readonly repoId: string | null;
  readonly entry: CommitSummaryEntry;
  readonly rowIndex: number;
  readonly clientX: number;
  readonly clientY: number;
}

/** 菜单动作触发时显式携带的当次打开不可变上下文 */
export interface HistoryMenuInvocationContext {
  readonly menuToken: string;
  readonly contextMenu: HistoryContextMenuState;
}

/** 单条历史右键菜单项视图模型 */
export interface HistoryContextMenuItem {
  readonly id: HistoryContextMenuActionId;
  readonly group: HistoryContextMenuGroup;
  readonly label: string;
  readonly description: string | null;
  readonly disabled: boolean;
  readonly disabledReason: string | null;
  readonly destructive?: boolean;
}

/** 历史右键菜单视口边界钳位配置 */
export interface HistoryMenuPositionOptions {
  readonly items?: readonly HistoryContextMenuItem[];
  readonly measuredWidth?: number | null;
  readonly measuredHeight?: number | null;
  readonly viewportWidth?: number;
  readonly viewportHeight?: number;
  readonly margin?: number;
}

/** 历史右键菜单定位计算结果 */
export interface HistoryMenuPosition {
  readonly left: number;
  readonly top: number;
  readonly width: number;
  readonly height: number;
  readonly flippedX: boolean;
  readonly flippedY: boolean;
}

/** 剪贴板文本写入器签名（便于单测注入） */
export type HistoryClipboardWriter = (text: string) => Promise<void> | void;

const DEFAULT_MENU_WIDTH = 264;
const DEFAULT_MENU_HEIGHT = 280;
const DEFAULT_VIEWPORT_MARGIN = 8;

let historyMenuTokenSeq = 0;

/** 生成唯一历史右键菜单打开令牌 */
export function generateHistoryMenuToken(): string {
  historyMenuTokenSeq += 1;
  return `history-menu-${historyMenuTokenSeq}`;
}

/** 构造提交历史右键菜单项列表（严格不包含 Cherry-pick 发起项） */
export function buildHistoryContextMenuItems(params: {
  readonly entry: CommitSummaryEntry;
  readonly hasActiveRepo: boolean;
  readonly headKind?: HeadKind;
  readonly operationKind?: RepoOperationKind;
  readonly isWriteBlocked?: boolean;
  readonly writeBlockedReason?: string | null;
  readonly needsRecovery?: boolean;
  readonly recoveryReason?: string | null;
  readonly hasCheckoutHandler?: boolean;
  readonly hasNewBranchHandler?: boolean;
  readonly hasNewTagHandler?: boolean;
  readonly hasRevertHandler?: boolean;
  readonly hasResetHandler?: boolean;
}): readonly HistoryContextMenuItem[] {
  const { entry, hasActiveRepo } = params;
  const recoveryBlocked = params.needsRecovery === true;
  const recoveryMsg =
    typeof params.recoveryReason === 'string' &&
    params.recoveryReason.trim().length > 0
      ? params.recoveryReason.trim()
      : '仓库状态待刷新恢复，请先点击「刷新恢复」核对后再执行写操作';
  const writeBlocked = params.isWriteBlocked === true;
  const writeBlockedMsg =
    typeof params.writeBlockedReason === 'string' &&
    params.writeBlockedReason.trim().length > 0
      ? params.writeBlockedReason.trim()
      : '当前仓库正在执行其他操作或存在弹窗，请稍后再试';
  const activeOp = params.operationKind ?? 'None';
  const hasActiveOperation = activeOp !== 'None';
  const isUnborn = params.headKind === 'Unborn';
  const isMerge = entry.parentOids.length > 1;

  function resolveCommonWriteBlock(
    hasHandler: boolean | undefined,
    missingHandlerReason: string,
    options?: { readonly allowDuringOperation?: boolean },
  ): { readonly disabled: boolean; readonly disabledReason: string | null } {
    if (!hasActiveRepo) {
      return { disabled: true, disabledReason: '当前无活动仓库' };
    }
    if (recoveryBlocked) {
      return { disabled: true, disabledReason: recoveryMsg };
    }
    if (writeBlocked) {
      return { disabled: true, disabledReason: writeBlockedMsg };
    }
    if (isUnborn) {
      return { disabled: true, disabledReason: '当前仓库尚无有效 HEAD 提交' };
    }
    if (!options?.allowDuringOperation && hasActiveOperation) {
      return {
        disabled: true,
        disabledReason: `仓库当前存在进行中的 ${activeOp} 操作，请先完成或中止后再继续`,
      };
    }
    if (!hasHandler) {
      return { disabled: true, disabledReason: missingHandlerReason };
    }
    return { disabled: false, disabledReason: null };
  }

  const checkoutGate = resolveCommonWriteBlock(
    params.hasCheckoutHandler,
    '未绑定检出提交处理器',
  );
  const newBranchGate = resolveCommonWriteBlock(
    params.hasNewBranchHandler,
    '未绑定新建分支处理器',
    { allowDuringOperation: true },
  );
  const newTagGate = resolveCommonWriteBlock(
    params.hasNewTagHandler,
    '未绑定新建标签处理器',
    { allowDuringOperation: true },
  );
  const revertGate = resolveCommonWriteBlock(
    params.hasRevertHandler,
    '未绑定 Revert 处理器',
  );
  const resetGate = resolveCommonWriteBlock(
    params.hasResetHandler,
    '未绑定 Reset 处理器',
  );

  return [
    {
      id: 'copy_sha',
      group: 'utility',
      label: '复制完整提交哈希',
      description: entry.shortOid,
      disabled: entry.oid.trim().length === 0,
      disabledReason:
        entry.oid.trim().length === 0 ? '当前提交缺少有效 OID' : null,
    },
    {
      id: 'checkout_commit',
      group: 'ref',
      label: '检出此提交（分离头指针）…',
      description: checkoutGate.disabled ? null : `将 HEAD 检出至 ${entry.shortOid}`,
      disabled: checkoutGate.disabled,
      disabledReason: checkoutGate.disabledReason,
    },
    {
      id: 'new_branch_from_commit',
      group: 'ref',
      label: '从此提交新建分支…',
      description: newBranchGate.disabled ? null : `以 ${entry.shortOid} 为起点创建本地分支`,
      disabled: newBranchGate.disabled,
      disabledReason: newBranchGate.disabledReason,
    },
    {
      id: 'new_tag_from_commit',
      group: 'ref',
      label: '从此提交新建标签…',
      description: newTagGate.disabled
        ? null
        : `基于 ${entry.shortOid} 创建轻量或附注标签`,
      disabled: newTagGate.disabled,
      disabledReason: newTagGate.disabledReason,
    },
    {
      id: 'revert_commit',
      group: 'rewrite',
      label: 'Revert 此提交…',
      description: revertGate.disabled
        ? null
        : isMerge
          ? `撤销合并提交（需选择主线父提交 1..${entry.parentOids.length}）`
          : `创建反向更改以撤销 ${entry.shortOid}`,
      disabled: revertGate.disabled,
      disabledReason: revertGate.disabledReason,
    },
    {
      id: 'reset_to_commit',
      group: 'rewrite',
      label: 'Reset 到此提交…',
      description: resetGate.disabled
        ? null
        : '支持 Soft / Mixed / Hard 三种重置模式',
      disabled: resetGate.disabled,
      disabledReason: resetGate.disabledReason,
      destructive: true,
    },
  ];
}

/** 估算历史右键菜单宽高 */
export function estimateHistoryMenuSize(
  options: HistoryMenuPositionOptions = {},
): { readonly width: number; readonly height: number } {
  const width =
    typeof options.measuredWidth === 'number' &&
    Number.isFinite(options.measuredWidth) &&
    options.measuredWidth > 0
      ? Math.ceil(options.measuredWidth)
      : DEFAULT_MENU_WIDTH;

  if (
    typeof options.measuredHeight === 'number' &&
    Number.isFinite(options.measuredHeight) &&
    options.measuredHeight > 0
  ) {
    return { width, height: Math.ceil(options.measuredHeight) };
  }

  const items = options.items;
  if (!items || items.length === 0) {
    return { width, height: DEFAULT_MENU_HEIGHT };
  }

  let height = 42;
  let lastGroup: HistoryContextMenuGroup | null = null;
  for (const item of items) {
    if (lastGroup !== null && lastGroup !== item.group) {
      height += 7;
    }
    lastGroup = item.group;
    height += 28;
    const sub = item.disabled ? item.disabledReason : item.description;
    if (sub && sub.trim().length > 0) {
      height += 18;
    }
  }
  return { width, height };
}

/** 计算历史右键菜单视口边界防溢出坐标 */
export function computeHistoryMenuPosition(
  menu: Pick<HistoryContextMenuState, 'clientX' | 'clientY'> | null,
  options: HistoryMenuPositionOptions = {},
): HistoryMenuPosition | null {
  if (menu === null || (menu.clientX <= 0 && menu.clientY <= 0)) {
    return null;
  }

  const margin =
    typeof options.margin === 'number' &&
    Number.isFinite(options.margin) &&
    options.margin >= 0
      ? Math.round(options.margin)
      : DEFAULT_VIEWPORT_MARGIN;

  const viewportWidth =
    typeof options.viewportWidth === 'number' &&
    Number.isFinite(options.viewportWidth) &&
    options.viewportWidth > 0
      ? options.viewportWidth
      : typeof window !== 'undefined' &&
          Number.isFinite(window.innerWidth) &&
          window.innerWidth > 0
        ? window.innerWidth
        : null;

  const viewportHeight =
    typeof options.viewportHeight === 'number' &&
    Number.isFinite(options.viewportHeight) &&
    options.viewportHeight > 0
      ? options.viewportHeight
      : typeof window !== 'undefined' &&
          Number.isFinite(window.innerHeight) &&
          window.innerHeight > 0
        ? window.innerHeight
        : null;

  const estimated = estimateHistoryMenuSize(options);
  const effectiveWidth =
    viewportWidth !== null
      ? Math.min(estimated.width, Math.max(0, viewportWidth - margin * 2))
      : estimated.width;
  const effectiveHeight =
    viewportHeight !== null
      ? Math.min(estimated.height, Math.max(0, viewportHeight - margin * 2))
      : estimated.height;

  let left = menu.clientX;
  let flippedX = false;
  if (viewportWidth !== null) {
    const maxLeft = Math.max(margin, viewportWidth - margin - effectiveWidth);
    if (menu.clientX + effectiveWidth > viewportWidth - margin) {
      flippedX = true;
      const flippedLeft = menu.clientX - effectiveWidth;
      left = flippedLeft >= margin ? Math.min(flippedLeft, maxLeft) : maxLeft;
    }
    left = Math.max(margin, Math.min(left, maxLeft));
  } else {
    left = Math.max(margin, left);
  }

  let top = menu.clientY;
  let flippedY = false;
  if (viewportHeight !== null) {
    const maxTop = Math.max(margin, viewportHeight - margin - effectiveHeight);
    if (menu.clientY + effectiveHeight > viewportHeight - margin) {
      flippedY = true;
      const flippedTop = menu.clientY - effectiveHeight;
      top = flippedTop >= margin ? Math.min(flippedTop, maxTop) : maxTop;
    }
    top = Math.max(margin, Math.min(top, maxTop));
  } else {
    top = Math.max(margin, top);
  }

  return {
    left: Math.round(left),
    top: Math.round(top),
    width: Math.round(effectiveWidth),
    height: Math.round(effectiveHeight),
    flippedX,
    flippedY,
  };
}

/** 计算历史右键菜单固定定位样式 */
export function computeHistoryMenuPositionStyle(
  menu: Pick<HistoryContextMenuState, 'clientX' | 'clientY'> | null,
  options: HistoryMenuPositionOptions = {},
): string | undefined {
  const pos = computeHistoryMenuPosition(menu, options);
  if (pos === null) {
    return undefined;
  }
  return `left: ${pos.left}px; top: ${pos.top}px;`;
}

/** 判断事件目标是否位于历史右键菜单容器内部 */
export function isEventInsideHistoryMenu(
  event: unknown,
  currentMenuEl: HTMLElement | null,
): boolean {
  if (!currentMenuEl || event === null || typeof event !== 'object') {
    return false;
  }
  const target: unknown = Reflect.get(event, 'target');
  if (target === null || target === undefined || typeof target !== 'object') {
    return false;
  }
  if (target === currentMenuEl) {
    return true;
  }
  if (
    typeof Node !== 'undefined' &&
    target instanceof Node &&
    typeof currentMenuEl.contains === 'function'
  ) {
    return currentMenuEl.contains(target);
  }
  let cursor: unknown =
    Reflect.get(target, 'parent') ?? Reflect.get(target, 'parentNode');
  while (cursor !== null && cursor !== undefined && typeof cursor === 'object') {
    if (cursor === currentMenuEl) {
      return true;
    }
    cursor = Reflect.get(cursor, 'parent') ?? Reflect.get(cursor, 'parentNode');
  }
  return false;
}

function readActionAttr(element: unknown): string | null {
  if (
    element !== null &&
    element !== undefined &&
    typeof element === 'object' &&
    typeof Reflect.get(element, 'getAttribute') === 'function'
  ) {
    return (
      Reflect.get(element, 'getAttribute') as (name: string) => string | null
    ).call(element, 'data-action');
  }
  return null;
}

/** 处理历史右键菜单键盘事件：Escape 关闭、ArrowDown/Up/Home/End 导航、Enter/Space 触发 */
export function handleHistoryMenuKeyDown(params: {
  readonly event: KeyboardEvent;
  readonly items: readonly HistoryContextMenuItem[];
  readonly menuElement: HTMLDivElement | null;
  readonly onClose: (restoreFocus: boolean) => void;
  readonly onDispatch: (item: HistoryContextMenuItem) => void;
}): void {
  const { event, items, menuElement, onClose, onDispatch } = params;
  if (event.defaultPrevented === true) {
    return;
  }
  if (event.key === 'Escape') {
    event.preventDefault?.();
    event.stopPropagation?.();
    onClose(true);
    return;
  }
  if (event.key === 'Enter' || event.key === ' ') {
    const activeEl =
      typeof document !== 'undefined' ? document.activeElement : null;
    const actionId =
      readActionAttr(event.target) ?? readActionAttr(activeEl);
    if (actionId !== null) {
      const matched = items.find(
        (item) => item.id === actionId && !item.disabled,
      );
      if (matched) {
        event.preventDefault?.();
        event.stopPropagation?.();
        onDispatch(matched);
      }
    }
    return;
  }

  if (
    !menuElement ||
    (event.key !== 'ArrowDown' &&
      event.key !== 'ArrowUp' &&
      event.key !== 'Home' &&
      event.key !== 'End')
  ) {
    return;
  }

  const enabledItems = items.filter((item) => !item.disabled);
  if (enabledItems.length === 0) {
    return;
  }

  event.preventDefault?.();
  event.stopPropagation?.();

  const activeEl =
    typeof document !== 'undefined' ? document.activeElement : null;
  const activeAction =
    readActionAttr(activeEl) ?? readActionAttr(event.target);
  const currentIdx =
    activeAction !== null
      ? enabledItems.findIndex((item) => item.id === activeAction)
      : -1;

  let nextIdx = 0;
  if (event.key === 'Home') {
    nextIdx = 0;
  } else if (event.key === 'End') {
    nextIdx = enabledItems.length - 1;
  } else if (event.key === 'ArrowDown') {
    nextIdx = currentIdx < 0 ? 0 : (currentIdx + 1) % enabledItems.length;
  } else {
    nextIdx =
      currentIdx < 0
        ? enabledItems.length - 1
        : (currentIdx - 1 + enabledItems.length) % enabledItems.length;
  }

  const nextItem = enabledItems[nextIdx];
  const targetBtn: unknown = menuElement.querySelector(
    `[data-action="${nextItem.id}"]`,
  );
  if (
    targetBtn !== null &&
    typeof targetBtn === 'object' &&
    typeof Reflect.get(targetBtn, 'focus') === 'function'
  ) {
    (Reflect.get(targetBtn, 'focus') as () => void).call(targetBtn);
  }
}

/** 复制提交完整 SHA 到系统剪贴板 */
export async function copyCommitShaToClipboard(
  oid: string,
  writeText?: HistoryClipboardWriter,
): Promise<boolean> {
  const normalized = oid.trim();
  if (normalized.length === 0) {
    return false;
  }
  try {
    if (writeText) {
      await writeText(normalized);
      return true;
    }
    if (
      typeof navigator !== 'undefined' &&
      navigator.clipboard &&
      typeof navigator.clipboard.writeText === 'function'
    ) {
      await navigator.clipboard.writeText(normalized);
      return true;
    }
    return false;
  } catch {
    return false;
  }
}
