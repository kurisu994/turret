// 分支轻量操作对话框（Checkout / Rename / Delete / Merge / Rebase）状态转换、校验与提交业务控制。
import {
  normalizeCommandError,
  type BranchOperationResponse,
  type CommandError,
  type RefEntry,
  type RefTreeSnapshot,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import {
  isRemoteSymbolicHeadEntry,
  suggestLocalBranchNameFromRemote,
} from '../components/sidebar/branches-model';
import type { BranchStartPointKind } from '../components/toolbar/Branch.types';
import {
  isBranchTargetOidChangedError,
  normalizeOptionalCommitOid,
} from './branch-input';
import {
  buildCheckoutDialogOptions,
  classifyCheckoutTargetRef,
  evaluateRenameDialogValidation,
  type BranchOpDialogState,
} from './branch-dialog-model';
import {
  classifyBranchCommandError,
  formatShellNoticePlainText,
  readBranchCommandErrorFeedback,
  type ShellNoticePayload,
} from './branch-operation-feedback';
import { resolveFullRefNameForEntry } from './ref-tree';

/** 分支对话框业务控制器依赖 */
export interface BranchDialogControllerDeps {
  guardBranchRecoveryBlocked: (repoId: string) => boolean;
  isAnyOperationBusy: () => boolean;
  isCanNewBranchNow: () => boolean;
  isCanCreateBranchFromExplicitRefNow: () => boolean;
  isCanCheckoutBranchNow: () => boolean;
  getActiveRepoRefs: () => RefTreeSnapshot | null;
  getActiveLocalBranchNames: () => readonly string[];
  getBranchOpDialog: () => BranchOpDialogState | null;
  setBranchOpDialog: (dialog: BranchOpDialogState | null) => void;
  getBranchCreateOpenToken: () => number;
  resetBranchCreateDialogState: () => void;
  openBranchCreateDialogState: (params: {
    repoId: string;
    generation: number;
    startPoint: string | null;
    startPointKind: BranchStartPointKind;
    defaultName: string | null;
    trackUpstream: boolean;
    upstreamLabel: string | null;
  }) => number;
  setNotice: (notice: string | null) => void;
  setStructuredNotice?: (notice: ShellNoticePayload | null) => void;
  switchToWorkingCopyView: () => void;
  sanitizeToolbarError: (error: CommandError) => CommandError;
  isSameActiveRepoSession: (repoId: string, generation: number) => boolean;
  executeRenameBranch: (oldName: string, newName: string) => Promise<unknown>;
  executeDeleteBranch: (params: {
    fullRefName: string;
    shortName: string;
    expectedOid: string | null;
    force: boolean;
  }) => Promise<unknown>;
  executeMergeOrRebaseBranch: (params: {
    mode: 'merge' | 'rebase';
    refArg: string;
    displayRef: string;
    sourceTargetOid?: string | null;
    noFastForward?: boolean;
  }) => Promise<{ ok: boolean; conflictTakeover: boolean; partialHandled?: boolean }>;
  executeCheckoutRef: (
    ref: string,
    options?: { rethrowError?: boolean; expectedTargetOid?: string | null },
  ) => Promise<BranchOperationResponse | null>;
}

/** 创建分支操作对话框业务控制器 */
export function createBranchDialogController(deps: BranchDialogControllerDeps) {
  function emitDialogNotice(payload: ShellNoticePayload | null): void {
    if (deps.setStructuredNotice) {
      deps.setStructuredNotice(payload);
      return;
    }
    deps.setNotice(payload === null ? null : formatShellNoticePlainText(payload));
  }

  /** 打开新建分支对话框附加预填选项（如 F2a 提交 OID 模式或 F1 远端跟踪分支预填名与上游展示标签） */
  interface OpenNewBranchDialogOptions {
    startPointKind?: BranchStartPointKind;
    defaultName?: string | null;
    trackUpstream?: boolean;
    upstreamLabel?: string | null;
  }

  /** 打开工具栏 Branch.svelte 新建分支对话框（所有入口均显式初始化完整参数，绝不残留旧态，P1-01 / P1-04 / P2-04） */
  function openNewBranchDialog(
    startPoint: string | null = null,
    options?: OpenNewBranchDialogOptions,
  ): void {
    const snap = repoStore.snapshot;
    if (snap === null) {
      return;
    }
    if (deps.guardBranchRecoveryBlocked(snap.repoId)) {
      return;
    }
    // R3-P1-06：严禁在校验前裁剪 startPoint 的首尾空白（含 Unicode 空白），保留原始值送入校验层显式拒绝
    const rawStartPoint =
      startPoint !== null && startPoint.length > 0 ? startPoint : null;
    const hasExplicitStartPoint = rawStartPoint !== null;
    const trackUpstream = options?.trackUpstream === true;
    const canOpen = hasExplicitStartPoint
      ? deps.isCanCreateBranchFromExplicitRefNow()
      : deps.isCanNewBranchNow();
    if (!canOpen) {
      if (
        !hasExplicitStartPoint &&
        snap.headKind === 'Unborn' &&
        !snap.allowedActions.canCreateBranchAtHead
      ) {
        emitDialogNotice({
          level: 'warning',
          category: 'rejected',
          title: '空仓库无法基于 HEAD 建分支',
          message: '空仓库尚无提交，无法基于当前 HEAD 创建新分支。',
          nextStep: '请先暂存并提交首个根提交，或在侧栏右键远端分支选择「创建本地跟踪分支…」。',
        });
      }
      return;
    }
    deps.setBranchOpDialog(null);
    deps.openBranchCreateDialogState({
      repoId: snap.repoId,
      generation: repoStore.selectionGeneration,
      startPoint: rawStartPoint,
      startPointKind:
        options?.startPointKind ?? (trackUpstream ? 'remote_tracking' : 'auto'),
      defaultName: options?.defaultName ?? null,
      trackUpstream,
      upstreamLabel: trackUpstream ? (options?.upstreamLabel ?? null) : null,
    });
  }

  /** 从侧边栏远端分支打开「创建本地跟踪分支」对话框（自动剥离远端前缀作为建议本地名并启用 trackUpstream） */
  function openCreateTrackingBranchDialog(entry: RefEntry): void {
    if (entry.kind !== 'RemoteBranch' || isRemoteSymbolicHeadEntry(entry)) {
      return;
    }
    const suggestion = suggestLocalBranchNameFromRemote(entry);
    if (suggestion === null) {
      return;
    }
    const fullRemoteRef = resolveFullRefNameForEntry(entry);
    openNewBranchDialog(fullRemoteRef, {
      startPointKind: 'remote_tracking',
      defaultName: suggestion.localBranchName,
      trackUpstream: true,
      upstreamLabel: suggestion.upstreamDisplayName,
    });
  }

  /** 受控对话框开关变更处理：普通打开走完整默认初始化（P1-04），关闭校验打开令牌过滤过期回调（P1-05） */
  function handleBranchCreateDialogOpenChange(
    open: boolean,
    expectedToken?: number,
  ): void {
    if (open) {
      openNewBranchDialog(null);
      return;
    }
    if (
      expectedToken !== undefined &&
      expectedToken > 0 &&
      expectedToken !== deps.getBranchCreateOpenToken()
    ) {
      return;
    }
    deps.resetBranchCreateDialogState();
  }

  /** 打开轻量 Checkout... 对话框（供原生菜单 Branch -> Checkout... 与 Cmd/Ctrl+Shift+B 调用） */
  function openCheckoutBranchDialog(): void {
    const snap = repoStore.snapshot;
    if (
      !snap ||
      deps.guardBranchRecoveryBlocked(snap.repoId) ||
      !deps.isCanCheckoutBranchNow()
    ) {
      return;
    }
    deps.resetBranchCreateDialogState();
    const firstNonHead = buildCheckoutDialogOptions(deps.getActiveRepoRefs()).find(
      (opt) => !opt.isHead,
    );
    deps.setBranchOpDialog({
      kind: 'checkout',
      repoId: snap.repoId,
      generation: repoStore.selectionGeneration,
      targetRef: firstNonHead?.value ?? '',
      submitting: false,
      error: null,
    });
  }

  function openRenameBranchDialog(entry: RefEntry): void {
    const snap = repoStore.snapshot;
    if (
      !snap ||
      deps.guardBranchRecoveryBlocked(snap.repoId) ||
      deps.isAnyOperationBusy() ||
      entry.kind !== 'LocalBranch'
    ) {
      return;
    }
    deps.resetBranchCreateDialogState();
    deps.setBranchOpDialog({
      kind: 'rename',
      repoId: snap.repoId,
      generation: repoStore.selectionGeneration,
      entry,
      newName: entry.shortName,
      touched: false,
      submitting: false,
      error: null,
    });
  }

  function openDeleteBranchDialog(entry: RefEntry): void {
    const snap = repoStore.snapshot;
    if (
      !snap ||
      deps.guardBranchRecoveryBlocked(snap.repoId) ||
      deps.isAnyOperationBusy() ||
      entry.kind !== 'LocalBranch'
    ) {
      return;
    }
    if (entry.isHead) {
      emitDialogNotice({
        level: 'warning',
        category: 'rejected',
        title: '无法删除当前检出分支',
        message: '无法删除当前检出的分支（HEAD），请先切换到其他分支。',
        nextStep: '先检出其他本地分支后，再重新执行删除。',
      });
      return;
    }
    deps.resetBranchCreateDialogState();
    // C-R1-P0-02：打开删除对话框时冻结完整本地引用名、目标提交 OID、仓库 ID 与会话代次
    const frozenFullRefName = resolveFullRefNameForEntry(entry);
    const frozenExpectedOid = normalizeOptionalCommitOid(entry.targetOid);
    deps.setBranchOpDialog({
      kind: 'delete',
      repoId: snap.repoId,
      generation: repoStore.selectionGeneration,
      entry,
      fullRefName: frozenFullRefName,
      expectedOid: frozenExpectedOid,
      requiresReconfirmation: false,
      force: false,
      submitting: false,
      error: null,
    });
  }

  function openMergeBranchDialog(entry: RefEntry): void {
    const snap = repoStore.snapshot;
    if (
      !snap ||
      deps.guardBranchRecoveryBlocked(snap.repoId) ||
      deps.isAnyOperationBusy()
    ) {
      return;
    }
    if (entry.isHead) {
      emitDialogNotice({
        level: 'warning',
        category: 'rejected',
        title: '无需合并到自身',
        message: '当前分支即合并目标，无法合并到自身。',
        nextStep: '请选择另一条分支作为合并来源。',
      });
      return;
    }
    if (snap.operationKind !== 'None' || snap.conflictCount > 0) {
      deps.switchToWorkingCopyView();
      emitDialogNotice({
        level: 'warning',
        category: 'conflict',
        title: '当前存在未完成操作或冲突',
        message: `仓库当前处于 ${snap.operationKind} 状态，请先通过状态横幅完成或中止后再执行合并。`,
        nextStep: '请先在 Working Copy 状态横幅解决冲突后点击 Continue，或点击 Abort 中止原操作。',
      });
      return;
    }
    deps.resetBranchCreateDialogState();
    deps.setBranchOpDialog({
      kind: 'merge',
      repoId: snap.repoId,
      generation: repoStore.selectionGeneration,
      entry,
      noFastForward: false,
      submitting: false,
      error: null,
    });
  }

  function openRebaseBranchDialog(entry: RefEntry): void {
    const snap = repoStore.snapshot;
    if (
      !snap ||
      deps.guardBranchRecoveryBlocked(snap.repoId) ||
      deps.isAnyOperationBusy()
    ) {
      return;
    }
    if (entry.isHead) {
      emitDialogNotice({
        level: 'warning',
        category: 'rejected',
        title: '无需变基到自身',
        message: '当前分支即变基目标，无法变基到自身。',
        nextStep: '请选择另一条分支作为变基基准。',
      });
      return;
    }
    if (snap.operationKind !== 'None' || snap.conflictCount > 0) {
      deps.switchToWorkingCopyView();
      emitDialogNotice({
        level: 'warning',
        category: 'conflict',
        title: '当前存在未完成操作或冲突',
        message: `仓库当前处于 ${snap.operationKind} 状态，请先通过状态横幅完成或中止后再执行变基。`,
        nextStep: '请先在 Working Copy 状态横幅解决冲突后点击 Continue，或点击 Abort 中止原操作。',
      });
      return;
    }
    deps.resetBranchCreateDialogState();
    deps.setBranchOpDialog({
      kind: 'rebase',
      repoId: snap.repoId,
      generation: repoStore.selectionGeneration,
      entry,
      submitting: false,
      error: null,
    });
  }

  function closeBranchOpDialog(): void {
    if (deps.getBranchOpDialog()?.submitting) {
      return;
    }
    deps.setBranchOpDialog(null);
  }

  /** 提交轻量分支操作对话框（Rename / Delete / Merge / Rebase / Checkout，每次 await 恢复后重验仓库与代次） */
  async function handleBranchOpDialogSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const dialog = deps.getBranchOpDialog();
    if (dialog === null || dialog.submitting) {
      return;
    }
    if (!deps.isSameActiveRepoSession(dialog.repoId, dialog.generation)) {
      deps.setBranchOpDialog(null);
      return;
    }

    const isSameDialogSession = (): boolean => {
      const current = deps.getBranchOpDialog();
      return (
        current !== null &&
        current.kind === dialog.kind &&
        current.repoId === dialog.repoId &&
        current.generation === dialog.generation &&
        deps.isSameActiveRepoSession(dialog.repoId, dialog.generation)
      );
    };

    const resolveDialogErrorFeedback = (
      kind: BranchOpDialogState['kind'],
      rawError: unknown,
      normalized: CommandError,
    ): ShellNoticePayload => {
      const bound =
        readBranchCommandErrorFeedback(rawError) ??
        readBranchCommandErrorFeedback(normalized);
      if (bound !== null) {
        return bound;
      }
      const activeSnap =
        repoStore.snapshot !== null && repoStore.snapshot.repoId === dialog.repoId
          ? repoStore.snapshot
          : null;
      return classifyBranchCommandError(kind, normalized, undefined, activeSnap);
    };

    if (dialog.kind === 'rename') {
      deps.setBranchOpDialog({
        ...dialog,
        touched: true,
        error: null,
        errorFeedback: null,
      });
      const validation = evaluateRenameDialogValidation(
        dialog,
        deps.getActiveLocalBranchNames(),
      );
      if (!validation.valid) {
        return;
      }
      deps.setBranchOpDialog({
        ...dialog,
        touched: true,
        submitting: true,
        error: null,
        errorFeedback: null,
      });
      try {
        const result = await deps.executeRenameBranch(
          dialog.entry.shortName,
          dialog.newName,
        );
        if (result === null) {
          // P2-1：并发忙碌跳过或后端取消返回 null 时保留弹窗与用户输入（partialOutcome 已由内部关闭）
          const current = deps.getBranchOpDialog();
          if (isSameDialogSession() && current?.kind === 'rename') {
            deps.setBranchOpDialog({ ...current, submitting: false });
          }
        } else if (isSameDialogSession()) {
          deps.setBranchOpDialog(null);
        }
      } catch (err) {
        const normalized = deps.sanitizeToolbarError(normalizeCommandError(err));
        const current = deps.getBranchOpDialog();
        if (isSameDialogSession() && current?.kind === 'rename') {
          deps.setBranchOpDialog({
            ...current,
            submitting: false,
            error: normalized,
            errorFeedback: resolveDialogErrorFeedback('rename', err, normalized),
          });
        }
      }
      return;
    }

    if (dialog.kind === 'delete') {
      if (dialog.requiresReconfirmation) {
        return;
      }
      deps.setBranchOpDialog({
        ...dialog,
        submitting: true,
        error: null,
        errorFeedback: null,
      });
      try {
        const result = await deps.executeDeleteBranch({
          fullRefName: dialog.fullRefName,
          shortName: dialog.entry.shortName,
          expectedOid: dialog.expectedOid,
          force: dialog.force,
        });
        if (result === null) {
          // P2-1：并发忙碌跳过或后端取消返回 null 时保留弹窗与用户选项（partialOutcome 已由内部关闭）
          const current = deps.getBranchOpDialog();
          if (isSameDialogSession() && current?.kind === 'delete') {
            deps.setBranchOpDialog({ ...current, submitting: false });
          }
        } else if (isSameDialogSession()) {
          deps.setBranchOpDialog(null);
        }
      } catch (err) {
        const normalized = deps.sanitizeToolbarError(normalizeCommandError(err));
        const current = deps.getBranchOpDialog();
        if (isSameDialogSession() && current?.kind === 'delete') {
          const needsReconfirm = isBranchTargetOidChangedError(normalized);
          deps.setBranchOpDialog({
            ...current,
            submitting: false,
            requiresReconfirmation: needsReconfirm,
            error: normalized,
            errorFeedback: resolveDialogErrorFeedback('delete', err, normalized),
          });
        }
      }
      return;
    }

    if (dialog.kind === 'merge') {
      deps.setBranchOpDialog({
        ...dialog,
        submitting: true,
        error: null,
        errorFeedback: null,
      });
      // C-R1-P1-02：统一向后端传完整引用（refs/heads/...、refs/remotes/...、refs/tags/...），绝不降为短名
      const refArg = resolveFullRefNameForEntry(dialog.entry);
      try {
        const res = await deps.executeMergeOrRebaseBranch({
          mode: 'merge',
          refArg,
          displayRef: dialog.entry.shortName,
          sourceTargetOid: dialog.entry.targetOid,
          noFastForward: dialog.noFastForward,
        });
        if (
          (res.ok || res.conflictTakeover || res.partialHandled) &&
          isSameDialogSession()
        ) {
          deps.setBranchOpDialog(null);
        } else {
          const current = deps.getBranchOpDialog();
          if (isSameDialogSession() && current?.kind === 'merge') {
            deps.setBranchOpDialog({ ...current, submitting: false });
          }
        }
      } catch (err) {
        const normalized = deps.sanitizeToolbarError(normalizeCommandError(err));
        const current = deps.getBranchOpDialog();
        if (isSameDialogSession() && current?.kind === 'merge') {
          deps.setBranchOpDialog({
            ...current,
            submitting: false,
            error: normalized,
            errorFeedback: resolveDialogErrorFeedback('merge', err, normalized),
          });
        }
      }
      return;
    }

    if (dialog.kind === 'rebase') {
      deps.setBranchOpDialog({
        ...dialog,
        submitting: true,
        error: null,
        errorFeedback: null,
      });
      // C-R1-P1-02：统一向后端传完整引用（refs/heads/...、refs/remotes/...、refs/tags/...），绝不降为短名
      const refArg = resolveFullRefNameForEntry(dialog.entry);
      try {
        const res = await deps.executeMergeOrRebaseBranch({
          mode: 'rebase',
          refArg,
          displayRef: dialog.entry.shortName,
        });
        if (
          (res.ok || res.conflictTakeover || res.partialHandled) &&
          isSameDialogSession()
        ) {
          deps.setBranchOpDialog(null);
        } else {
          const current = deps.getBranchOpDialog();
          if (isSameDialogSession() && current?.kind === 'rebase') {
            deps.setBranchOpDialog({ ...current, submitting: false });
          }
        }
      } catch (err) {
        const normalized = deps.sanitizeToolbarError(normalizeCommandError(err));
        const current = deps.getBranchOpDialog();
        if (isSameDialogSession() && current?.kind === 'rebase') {
          deps.setBranchOpDialog({
            ...current,
            submitting: false,
            error: normalized,
            errorFeedback: resolveDialogErrorFeedback('rebase', err, normalized),
          });
        }
      }
      return;
    }

    // checkout
    const target = dialog.targetRef.trim();
    if (target.length === 0) {
      deps.setBranchOpDialog({
        ...dialog,
        error: {
          code: 'InvalidInput',
          message: '请选择或输入要检出的目标分支、标签或提交。',
          retryable: false,
          details: null,
        },
        errorFeedback: null,
      });
      return;
    }
    // P1-3：同步拦截「已是当前 HEAD」提交（含表单回车），杜绝冗余 repoCheckoutRef 与假成功通知
    const snap = repoStore.snapshot;
    const checkoutClassification = classifyCheckoutTargetRef({
      targetRef: target,
      checkoutOptions: buildCheckoutDialogOptions(deps.getActiveRepoRefs()),
      headBranch: snap?.headBranch ?? null,
      headKind: snap?.headKind ?? null,
      headOid: snap?.headOid ?? null,
    });
    if (checkoutClassification.category === 'already_head') {
      return;
    }

    // W4A-R1-P1-08：弹窗检出标签时必须绑定完整标签引用名（refs/tags/<name>）与快照中的最终解引用 targetOid；
    // 若当前快照缺失该标签或目标提交 OID，拒绝直接发起写入并要求刷新仓库后再确认。
    let checkoutSubmitRef = target;
    let checkoutSubmitExpectedTargetOid: string | undefined;
    if (checkoutClassification.category === 'tag') {
      if (checkoutClassification.targetOid === null) {
        const missingOidError: CommandError = {
          code: 'StaleState',
          message: `当前引用快照中缺少标签 "${checkoutClassification.displayName}" 的确认目标提交 OID，请先刷新仓库引用后再检出。`,
          retryable: true,
          details: {
            reason: 'checkout_tag_target_oid_missing',
            targetRef: checkoutClassification.fullRef,
          },
        };
        deps.setBranchOpDialog({
          ...dialog,
          submitting: false,
          error: missingOidError,
          errorFeedback: resolveDialogErrorFeedback(
            'checkout',
            missingOidError,
            missingOidError,
          ),
        });
        return;
      }
      checkoutSubmitRef = checkoutClassification.fullRef.startsWith('refs/tags/')
        ? checkoutClassification.fullRef
        : `refs/tags/${checkoutClassification.displayName}`;
      checkoutSubmitExpectedTargetOid = checkoutClassification.targetOid;
    }

    deps.setBranchOpDialog({
      ...dialog,
      submitting: true,
      error: null,
      errorFeedback: null,
    });
    try {
      const result = await deps.executeCheckoutRef(
        checkoutSubmitRef,
        checkoutSubmitExpectedTargetOid !== undefined
          ? {
              rethrowError: true,
              expectedTargetOid: checkoutSubmitExpectedTargetOid,
            }
          : { rethrowError: true },
      );
      if (result === null) {
        // P2-1：并发忙碌跳过或后端取消返回 null 时保留弹窗与用户输入（partialOutcome 已由内部关闭）
        const current = deps.getBranchOpDialog();
        if (isSameDialogSession() && current?.kind === 'checkout') {
          deps.setBranchOpDialog({ ...current, submitting: false });
        }
      } else if (isSameDialogSession()) {
        deps.setBranchOpDialog(null);
      }
    } catch (err) {
      const normalized = deps.sanitizeToolbarError(normalizeCommandError(err));
      const current = deps.getBranchOpDialog();
      if (isSameDialogSession() && current?.kind === 'checkout') {
        deps.setBranchOpDialog({
          ...current,
          submitting: false,
          error: normalized,
          errorFeedback: resolveDialogErrorFeedback('checkout', err, normalized),
        });
      }
    }
  }

  return {
    openNewBranchDialog,
    openCreateTrackingBranchDialog,
    handleBranchCreateDialogOpenChange,
    openCheckoutBranchDialog,
    openRenameBranchDialog,
    openDeleteBranchDialog,
    openMergeBranchDialog,
    openRebaseBranchDialog,
    closeBranchOpDialog,
    handleBranchOpDialogSubmit,
  };
}
