// 撤销预览对话框纯展示模型：操作类型/范围/外部二改中文标签、影响分组、时间与关联引用格式化（20C.3）

import type {
  UndoActionKind,
  UndoEntrySummary,
  UndoExternalChangeKind,
  UndoPreviewResponse,
  UndoPreviewScopeItem,
  UndoScopeItemKind,
} from '$lib/ipc_m2';

/** 撤销影响范围分组标识 */
export type UndoScopeCategoryKey = 'refs' | 'index' | 'worktree' | 'stash';

/** 按类别聚合后的撤销影响范围分组 */
export interface UndoScopeGroup {
  readonly key: UndoScopeCategoryKey;
  readonly title: string;
  readonly items: readonly UndoPreviewScopeItem[];
}

const UNDO_ACTION_KIND_LABELS: Readonly<Record<UndoActionKind, string>> = {
  Commit: '提交 (Commit)',
  Amend: '修正提交 (Amend)',
  Merge: '合并分支 (Merge)',
  ResetSoft: '软重置 (Reset --soft)',
  ResetMixed: '混合重置 (Reset --mixed)',
  ResetHard: '硬重置 (Reset --hard)',
  CheckoutBranch: '切换分支 (Checkout)',
  DeleteBranch: '删除分支 (Delete Branch)',
  DropStash: '丢弃贮藏 (Drop Stash)',
  FileDiscard: '丢弃文件更改 (Discard File)',
  HunkDiscard: '丢弃变更块 (Discard Hunk)',
  LineDiscard: '丢弃行更改 (Discard Lines)',
};

const UNDO_SCOPE_ITEM_KIND_LABELS: Readonly<Record<UndoScopeItemKind, string>> = {
  Head: 'HEAD 引用',
  BranchRef: '分支引用',
  BranchConfig: '分支配置',
  Index: '暂存区',
  WorktreeFile: '工作区文件',
  Stash: '贮藏 (Stash)',
};

const UNDO_EXTERNAL_CHANGE_KIND_LABELS: Readonly<
  Record<UndoExternalChangeKind, string>
> = {
  HeadMoved: 'HEAD 指向已变化',
  BranchRefMoved: '分支引用已变化',
  IndexModified: '暂存区已被修改',
  WorktreeFileModified: '工作区文件已被修改',
  WorktreeFileCreated: '工作区新增冲突文件',
  WorktreeFileDeleted: '工作区文件已被删除',
  StashChanged: '贮藏列表已变化',
  RepoOperationActive: '仓库存在进行中操作',
};

const SCOPE_CATEGORY_META: ReadonlyArray<{
  readonly key: UndoScopeCategoryKey;
  readonly title: string;
  readonly kinds: ReadonlySet<UndoScopeItemKind>;
}> = [
  {
    key: 'refs',
    title: '引用与分支',
    kinds: new Set<UndoScopeItemKind>(['Head', 'BranchRef', 'BranchConfig']),
  },
  {
    key: 'index',
    title: '暂存区 (Index)',
    kinds: new Set<UndoScopeItemKind>(['Index']),
  },
  {
    key: 'worktree',
    title: '工作区文件',
    kinds: new Set<UndoScopeItemKind>(['WorktreeFile']),
  },
  {
    key: 'stash',
    title: '贮藏 (Stash)',
    kinds: new Set<UndoScopeItemKind>(['Stash']),
  },
];

/** 获取撤销操作类型的中文展示标签 */
export function getUndoActionKindLabel(kind: UndoActionKind): string {
  return UNDO_ACTION_KIND_LABELS[kind] ?? kind;
}

/** 获取影响范围项类型的中文展示标签 */
export function getUndoScopeItemKindLabel(kind: UndoScopeItemKind): string {
  return UNDO_SCOPE_ITEM_KIND_LABELS[kind] ?? kind;
}

/** 获取外部二次修改类型的中文展示标签 */
export function getUndoExternalChangeKindLabel(
  kind: UndoExternalChangeKind,
): string {
  return UNDO_EXTERNAL_CHANGE_KIND_LABELS[kind] ?? kind;
}

/** 将撤销预览范围项按 引用 / 暂存区 / 工作区 / Stash 顺序分组（自动省略空分组） */
export function groupUndoScopeItems(
  items: readonly UndoPreviewScopeItem[],
): UndoScopeGroup[] {
  const groups: UndoScopeGroup[] = [];
  for (const meta of SCOPE_CATEGORY_META) {
    const matched = items.filter((item) => meta.kinds.has(item.kind));
    if (matched.length > 0) {
      groups.push({
        key: meta.key,
        title: meta.title,
        items: matched,
      });
    }
  }
  return groups;
}

function padTwo(num: number): string {
  return String(num).padStart(2, '0');
}

/** 将毫秒时间戳格式化为紧凑本地时间文本（YYYY-MM-DD HH:mm:ss） */
export function formatUndoCreatedAt(createdAtMs: number): string {
  if (!Number.isFinite(createdAtMs) || createdAtMs <= 0) {
    return '未知时间';
  }
  const date = new Date(createdAtMs);
  if (Number.isNaN(date.getTime())) {
    return '未知时间';
  }
  const year = date.getFullYear();
  const month = padTwo(date.getMonth() + 1);
  const day = padTwo(date.getDate());
  const hours = padTwo(date.getHours());
  const minutes = padTwo(date.getMinutes());
  const seconds = padTwo(date.getSeconds());
  return `${year}-${month}-${day} ${hours}:${minutes}:${seconds}`;
}

/** 汇总与本次撤销关联的分支、提交或引用标签列表（去重保序；空引用列表绝不自动补入当前分支，避免纯工作区恢复误显分支改动，W1B-R1-P1-05） */
export function collectUndoRelatedRefs(
  preview: UndoPreviewResponse | null,
  topEntry: UndoEntrySummary | null,
  _headBranch?: string | null,
): string[] {
  const refs: string[] = [];
  const pushUnique = (raw: string | null | undefined): void => {
    if (typeof raw !== 'string') {
      return;
    }
    const trimmed = raw.trim();
    if (trimmed.length > 0 && !refs.includes(trimmed)) {
      refs.push(trimmed);
    }
  };

  if (
    topEntry !== null &&
    (preview === null || topEntry.entryId === preview.entryId)
  ) {
    for (const refName of topEntry.affectedRefs) {
      pushUnique(refName);
    }
  }

  if (preview !== null) {
    for (const item of preview.scopeItems) {
      if (
        item.kind === 'Head' ||
        item.kind === 'BranchRef' ||
        item.kind === 'BranchConfig'
      ) {
        pushUnique(item.target);
      }
    }
  }

  return refs;
}

/**
 * 格式化撤销预览中的路径/目标展示文本（W1B-R1-P2-05）：
 * - 原样保留所有连续空格与前导/尾随空格（配合 CSS `white-space: pre-wrap` 防折叠）；
 * - 对换行、回车、制表符、NUL 及其他控制字符做明确可辨识转义，并转义反斜杠避免与字面序列混淆。
 */
export function formatUndoTargetDisplay(rawTarget: string): string {
  if (rawTarget.length === 0) {
    return rawTarget;
  }
  let hasSpecial = false;
  for (let i = 0; i < rawTarget.length; i += 1) {
    const code = rawTarget.charCodeAt(i);
    if (code === 0x5c || code < 0x20 || code === 0x7f) {
      hasSpecial = true;
      break;
    }
  }
  if (!hasSpecial) {
    return rawTarget;
  }
  let out = '';
  for (let i = 0; i < rawTarget.length; i += 1) {
    const ch = rawTarget[i];
    const code = rawTarget.charCodeAt(i);
    if (ch === '\\') {
      out += '\\\\';
    } else if (ch === '\n') {
      out += '\\n';
    } else if (ch === '\r') {
      out += '\\r';
    } else if (ch === '\t') {
      out += '\\t';
    } else if (code === 0) {
      out += '\\0';
    } else if (code < 0x20 || code === 0x7f) {
      out += `\\x${code.toString(16).padStart(2, '0')}`;
    } else {
      out += ch;
    }
  }
  return out;
}

/** 生成主确认按钮中文文案，明确区分加载、硬阻断、覆盖外部修改与常规执行态 */
export function formatUndoConfirmButtonLabel(params: {
  readonly executing: boolean;
  readonly preview: UndoPreviewResponse | null;
  readonly requiresOverwriteConfirmation: boolean;
}): string {
  if (params.executing) {
    return '正在执行撤销…';
  }
  if (params.preview === null) {
    return '确认撤销';
  }
  if (!params.preview.canExecute) {
    return '无法执行撤销';
  }
  if (params.requiresOverwriteConfirmation) {
    return '确认覆盖并撤销';
  }
  return '确认撤销';
}

/** 判断某条字符串值是否存在非空展示内容 */
export function hasNonEmptyDisplayValue(value: string | null | undefined): boolean {
  return typeof value === 'string' && value.trim().length > 0;
}
