// 新建分支对话框纯逻辑与会话状态模型：负责起点模式归一化、初始草稿构建、客户端联合校验、提交门控与焦点/打开令牌会话管理。
import type { RepoSnapshot } from '$lib/ipc';
import { captureBranchFocusTarget } from './Branch.helpers';
import {
  CUSTOM_START_POINT_SENTINEL,
  type BranchDropdownItem,
  type BranchFocusableTarget,
  type BranchNameValidationResult,
  type BranchStartPointKind,
  type BranchStartPointValidationResult,
} from './Branch.types';
import {
  resolveInitialStartPointDraft,
  validateBranchName,
  validateBranchStartPoint,
  validateUnbornCheckoutConflict,
} from './Branch.validation';

/** 新建分支对话框初始化草稿 */
export interface BranchCreateDialogInitialDraft {
  branchNameInput: string;
  branchNameTouched: boolean;
  checkoutAfterCreate: boolean;
  trackUpstreamMode: boolean;
  trackingUpstreamLabel: string | null;
  startPointSelect: string;
  customStartPoint: string;
}

/** 新建分支对话框联合校验与提交门控结论 */
export interface BranchCreateDialogValidationState {
  nameValidation: BranchNameValidationResult;
  effectiveRawStartPoint: string | null;
  effectiveStartPointKind: BranchStartPointKind;
  startPointValidation: BranchStartPointValidationResult;
  unbornCheckoutConflict: { valid: boolean; error: string | null };
  showNameError: boolean;
  effectiveCanCreate: boolean;
  canSubmitCreate: boolean;
}

/** 提交会话代次快照（用于防切仓或重开后迟到响应误关新对话框） */
export interface BranchCreateSubmitTokenSnapshot {
  localToken: number;
  externalToken: number;
  repoId: string;
  generation: number;
}

/** 将远端起点引用格式化为兜底上游展示标签 */
export function formatFallbackUpstreamLabel(
  startPoint: string | null,
): string | null {
  if (startPoint === null) {
    return null;
  }
  const trimmed = startPoint.trim();
  if (trimmed.length === 0) {
    return null;
  }
  return trimmed.startsWith('refs/remotes/')
    ? trimmed.slice('refs/remotes/'.length)
    : trimmed;
}

/** 解析当前下拉与自定义输入合成的原始起点值（留空默认当前 HEAD 返回 null） */
export function resolveEffectiveRawStartPoint(
  startPointSelect: string,
  customStartPoint: string,
): string | null {
  if (startPointSelect === CUSTOM_START_POINT_SENTINEL) {
    return customStartPoint;
  }
  return startPointSelect.length > 0 ? startPointSelect : null;
}

/**
 * 归一化传给摘要构造器的起点模式（P1-1）：
 * - 远端跟踪模式固定返回 `'remote_tracking'`；
 * - 若用户修改后的有效起点不再等于打开对话框时的初始 `defaultStartPoint`，
 *   自动降级为 `'auto'`，防止静态 `'commit_oid'` 劫持切回 HEAD 或本地分支后的摘要语义。
 */
export function resolveEffectiveStartPointKind(params: {
  trackUpstreamMode: boolean;
  defaultStartPoint: string | null;
  defaultStartPointKind: BranchStartPointKind;
  effectiveRawStartPoint: string | null;
}): BranchStartPointKind {
  if (params.trackUpstreamMode) {
    return 'remote_tracking';
  }
  if (params.effectiveRawStartPoint !== params.defaultStartPoint) {
    return 'auto';
  }
  return params.defaultStartPointKind;
}

/** 校验新建分支对话框起点（远端跟踪模式下纯空格同样视为非法，而非回落 HEAD） */
export function validateCreateDialogStartPoint(
  effectiveRawStartPoint: string | null,
  trackUpstreamMode: boolean,
): BranchStartPointValidationResult {
  if (
    trackUpstreamMode &&
    effectiveRawStartPoint !== null &&
    effectiveRawStartPoint.length > 0 &&
    /^ +$/.test(effectiveRawStartPoint)
  ) {
    return {
      valid: false,
      normalized: null,
      error: '起点引用不能包含空格、Unicode 空白或控制字符。',
    };
  }
  return validateBranchStartPoint(effectiveRawStartPoint);
}

/** 构建新建分支对话框每次打开时的完整初始草稿，彻底消除上次打开的残留状态 */
export function buildCreateDialogInitialDraft(params: {
  prefillStartPoint: string | null;
  prefillStartPointKind: BranchStartPointKind;
  prefillBranchName: string | null;
  prefillTrackUpstream: boolean;
  prefillUpstreamLabel: string | null;
  localBranchItems: readonly BranchDropdownItem[];
}): BranchCreateDialogInitialDraft {
  const trackUpstreamMode = params.prefillTrackUpstream === true;
  const trackingUpstreamLabel = trackUpstreamMode
    ? (params.prefillUpstreamLabel?.trim() ||
        formatFallbackUpstreamLabel(params.prefillStartPoint))
    : null;
  const effectiveKind: BranchStartPointKind = trackUpstreamMode
    ? 'remote_tracking'
    : params.prefillStartPointKind;
  const initialDraft = resolveInitialStartPointDraft(
    params.prefillStartPoint,
    params.localBranchItems,
    effectiveKind,
  );
  return {
    branchNameInput: params.prefillBranchName ?? '',
    branchNameTouched: false,
    checkoutAfterCreate: true,
    trackUpstreamMode,
    trackingUpstreamLabel,
    startPointSelect: initialDraft.startPointSelect,
    customStartPoint: initialDraft.customStartPoint,
  };
}

/** 统一计算新建分支对话框的名称、起点、Unborn 冲突校验及最终提交可用态 */
export function evaluateBranchCreateDialogValidation(params: {
  snapshot: RepoSnapshot | null;
  localBranchNames: readonly string[];
  branchNameInput: string;
  branchNameTouched: boolean;
  startPointSelect: string;
  customStartPoint: string;
  defaultStartPoint: string | null;
  defaultStartPointKind: BranchStartPointKind;
  checkoutAfterCreate: boolean;
  trackUpstreamMode: boolean;
  submittingCreate: boolean;
  canCreate: boolean;
  canCreateFromExplicitStartPoint?: boolean;
}): BranchCreateDialogValidationState {
  const nameValidation = validateBranchName(
    params.branchNameInput,
    params.localBranchNames,
  );
  const effectiveRawStartPoint = resolveEffectiveRawStartPoint(
    params.startPointSelect,
    params.customStartPoint,
  );
  const effectiveStartPointKind = resolveEffectiveStartPointKind({
    trackUpstreamMode: params.trackUpstreamMode,
    defaultStartPoint: params.defaultStartPoint,
    defaultStartPointKind: params.defaultStartPointKind,
    effectiveRawStartPoint,
  });
  const startPointValidation = validateCreateDialogStartPoint(
    effectiveRawStartPoint,
    params.trackUpstreamMode,
  );
  // R2-P1-07：Unborn HEAD 下取消检出且分支名与当前未出生 HEAD 同名时，会静默改变 HEAD 状态，须同步拦截
  const unbornCheckoutConflict = validateUnbornCheckoutConflict({
    snapshot: params.snapshot,
    branchName: params.branchNameInput,
    checkoutAfterCreate: params.checkoutAfterCreate,
  });
  const showNameError =
    !nameValidation.valid &&
    (params.branchNameTouched || params.branchNameInput.length > 0);
  // P2-04：显式指定远端/提交起点（或跟踪模式）时不依赖当前 HEAD 是否已出生
  const effectiveCanCreate =
    params.trackUpstreamMode ||
    (startPointValidation.valid && startPointValidation.normalized !== null)
      ? (params.canCreateFromExplicitStartPoint ?? params.canCreate)
      : params.canCreate;
  const canSubmitCreate =
    params.snapshot !== null &&
    !params.submittingCreate &&
    effectiveCanCreate &&
    nameValidation.valid &&
    startPointValidation.valid &&
    unbornCheckoutConflict.valid &&
    (!params.trackUpstreamMode || startPointValidation.normalized !== null);

  return {
    nameValidation,
    effectiveRawStartPoint,
    effectiveStartPointKind,
    startPointValidation,
    unbornCheckoutConflict,
    showNameError,
    effectiveCanCreate,
    canSubmitCreate,
  };
}

/** 创建新建分支对话框打开令牌与焦点恢复会话管理器 */
export function createBranchCreateDialogSession() {
  let previousDialogFocus: BranchFocusableTarget | null = null;
  let wasDialogOpen = false;
  let focusRestoredForClose = false;
  let lastInitializedExternalToken = 0;
  let localOpenToken = 0;
  let destroyed = false;

  return {
    isDestroyed(): boolean {
      return destroyed;
    },

    destroy(): void {
      destroyed = true;
      localOpenToken += 1;
      previousDialogFocus = null;
    },

    bumpLocalToken(): number {
      localOpenToken += 1;
      return localOpenToken;
    },

    shouldInitializeOpen(openNow: boolean, externalTokenNow: number): boolean {
      return (
        openNow &&
        (!wasDialogOpen ||
          (externalTokenNow > 0 &&
            externalTokenNow !== lastInitializedExternalToken))
      );
    },

    shouldHandleClose(openNow: boolean): boolean {
      return !openNow && wasDialogOpen;
    },

    markOpened(externalTokenNow: number, originElement: unknown): void {
      const openingFresh = !wasDialogOpen;
      wasDialogOpen = true;
      localOpenToken += 1;
      lastInitializedExternalToken = externalTokenNow;
      if (openingFresh) {
        focusRestoredForClose = false;
        if (previousDialogFocus === null) {
          const candidate =
            originElement ??
            (typeof document !== 'undefined' ? document.activeElement : null);
          previousDialogFocus = captureBranchFocusTarget(candidate);
        }
      }
    },

    markClosed(): void {
      wasDialogOpen = false;
      localOpenToken += 1;
    },

    restoreFocusOnce(fallbackFocusEl: HTMLButtonElement | null): void {
      if (focusRestoredForClose || destroyed) {
        return;
      }
      focusRestoredForClose = true;
      const captured = previousDialogFocus;
      previousDialogFocus = null;
      if (captured !== null && captured.isAlive()) {
        captured.focus();
        return;
      }
      fallbackFocusEl?.focus();
    },

    suppressFocusRestore(): void {
      focusRestoredForClose = true;
      previousDialogFocus = null;
    },

    captureSubmitToken(params: {
      externalToken: number;
      repoId: string;
      generation: number;
    }): BranchCreateSubmitTokenSnapshot {
      return {
        localToken: localOpenToken,
        externalToken: params.externalToken,
        repoId: params.repoId,
        generation: params.generation,
      };
    },

    isSubmitActive(
      captured: BranchCreateSubmitTokenSnapshot,
      current: {
        open: boolean;
        externalToken: number;
        repoId: string | null;
        generation: number;
      },
    ): boolean {
      return (
        !destroyed &&
        current.open &&
        localOpenToken === captured.localToken &&
        current.externalToken === captured.externalToken &&
        current.repoId === captured.repoId &&
        current.generation === captured.generation
      );
    },
  };
}
