// 分支操作对话框数据模型、选项投影与实时校验纯函数。
import type { CommandError, RefEntry, RefTreeSnapshot } from '$lib/ipc';
import { validatePlainBranchNameInput } from './branch-input';
import type { ShellNoticePayload } from './branch-operation-feedback';

/** 分支操作对话框联合态（严格绑定 repoId + generation，切仓自动清空） */
export type BranchOpDialogState =
  | {
      kind: 'rename';
      repoId: string;
      generation: number;
      entry: RefEntry;
      newName: string;
      touched: boolean;
      submitting: boolean;
      error: CommandError | null;
      /** 已结合权威快照算出的结构化错误反馈，避免弹窗脱离快照二次误判（R3-P2-07） */
      errorFeedback?: ShellNoticePayload | null;
    }
  | {
      kind: 'delete';
      repoId: string;
      generation: number;
      entry: RefEntry;
      /** 打开对话框时冻结的完整本地引用名（refs/heads/...，C-R1-P0-02） */
      fullRefName: string;
      /** 打开对话框时冻结的目标提交 OID（C-R1-P0-02） */
      expectedOid: string | null;
      /** 目标分支在确认后发生变化，要求用户刷新并重新打开对话框确认 */
      requiresReconfirmation: boolean;
      force: boolean;
      submitting: boolean;
      error: CommandError | null;
      errorFeedback?: ShellNoticePayload | null;
    }
  | {
      kind: 'merge';
      repoId: string;
      generation: number;
      entry: RefEntry;
      noFastForward: boolean;
      submitting: boolean;
      error: CommandError | null;
      errorFeedback?: ShellNoticePayload | null;
    }
  | {
      kind: 'rebase';
      repoId: string;
      generation: number;
      entry: RefEntry;
      submitting: boolean;
      error: CommandError | null;
      errorFeedback?: ShellNoticePayload | null;
    }
  | {
      kind: 'checkout';
      repoId: string;
      generation: number;
      targetRef: string;
      submitting: boolean;
      error: CommandError | null;
      errorFeedback?: ShellNoticePayload | null;
    };

/** Checkout 对话框可选引用项 */
export interface CheckoutDialogOption {
  value: string;
  label: string;
  isHead: boolean;
  group: string;
  /** 可选目标提交 OID（标签检出确认时绑定解引用后的最终提交 OID，W4A-R1-P1-08） */
  targetOid?: string | null;
}

/** 重命名对话框实时校验结论 */
export interface RenameDialogValidation {
  valid: boolean;
  error: string | null;
}

/** 构建 Checkout... 对话框可选引用列表（本地分支、远端分支与标签） */
export function buildCheckoutDialogOptions(
  refs: RefTreeSnapshot | null,
): CheckoutDialogOption[] {
  const list: CheckoutDialogOption[] = [];
  if (refs !== null) {
    for (const b of refs.localBranches) {
      list.push({
        value: b.fullName,
        label: b.isHead ? `${b.shortName} (当前 HEAD)` : b.shortName,
        isHead: b.isHead,
        group: '本地分支',
        targetOid: b.targetOid,
      });
    }
    for (const r of refs.remoteBranches) {
      list.push({
        value: r.fullName,
        label: `${r.shortName} [远端]`,
        isHead: false,
        group: '远端分支',
        targetOid: r.targetOid,
      });
    }
    for (const t of refs.tags) {
      list.push({
        value: t.fullName,
        label: `${t.shortName} [标签]`,
        isHead: false,
        group: '标签',
        targetOid: t.targetOid,
      });
    }
  }
  return list;
}

/** 计算重命名对话框实时校验结论 */
export function evaluateRenameDialogValidation(
  dialog: BranchOpDialogState | null,
  activeLocalBranchNames: readonly string[],
): RenameDialogValidation {
  if (dialog === null || dialog.kind !== 'rename') {
    return { valid: true, error: null };
  }
  if (dialog.newName === dialog.entry.shortName) {
    return { valid: false, error: '新分支名称与当前名称相同，请输入不同名称。' };
  }
  const others = activeLocalBranchNames.filter(
    (name) => name !== dialog.entry.shortName,
  );
  return validatePlainBranchNameInput(dialog.newName, others);
}

export {
  buildBranchCreateSummary,
  buildBranchOpSummary,
  classifyCheckoutTargetRef,
  formatHeadIdentityLabel,
  formatReadableRefLabel,
  type BranchCreateSummaryContext,
  type BranchOpRiskLevel,
  type BranchOpStructuredSummary,
  type BranchOpSummaryContext,
  type BranchOpSummaryKind,
} from './branch-dialog-summary';
