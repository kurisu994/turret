// 单仓身份三项字段编辑草稿状态控制器（管理 user.name / user.email / commit.gpgSign 补丁模式、输入值与保存后局部回填）

import type {
  GpgSignSetting,
  RepoIdentityField,
  RepoIdentityPatchOp,
  RepoIdentitySnapshot,
  RepoIdentityUpdateRequest,
  RepoIdentityUpdateResponse,
} from '$lib/ipc_m11';
import {
  buildGpgSignFieldPatch,
  buildStringFieldPatch,
  isGpgSignSettingValue,
  isRepoIdentityPatchOpValue,
} from './repoIdentityModel';

/** 单仓身份草稿子控制器所需的最小外部依赖 */
export interface RepoIdentityDraftDeps {
  getSnapshot: () => RepoIdentitySnapshot | null;
  getValidationError: () => string | null;
  /** 用户编辑字段或切换变更方式时通知外层清理瞬时校验/保存错误 */
  onUserEdit: () => void;
}

/** 构造单仓身份保存请求所需的上下文元信息 */
export interface RepoIdentityRequestMeta {
  repoId: string;
  operationId: string;
  expectedConfigVersion: string;
  expectedCommonGitDirPath: string;
}

/**
 * 创建单仓身份三项字段草稿控制器：
 * - 独立管理 user.name、user.email 与 commit.gpgSign 的 keep/set/clear 模式与编辑值；
 * - 构造严格符合 Q11 7 键白名单的局部补丁请求；
 * - 保存后仅重置未失败字段，保留失败字段输入便于用户修正。
 */
export function createRepoIdentityDraftState(deps: RepoIdentityDraftDeps) {
  let userNameMode = $state<RepoIdentityPatchOp>('keep');
  let userNameInput = $state<string>('');
  let userEmailMode = $state<RepoIdentityPatchOp>('keep');
  let userEmailInput = $state<string>('');
  let gpgSignMode = $state<RepoIdentityPatchOp>('keep');
  let gpgSignInput = $state<GpgSignSetting>('Inherit');

  const pendingChangeCount = $derived<number>(
    (userNameMode !== 'keep' ? 1 : 0) +
      (userEmailMode !== 'keep' ? 1 : 0) +
      (gpgSignMode !== 'keep' ? 1 : 0),
  );

  const hasPendingChanges = $derived<boolean>(pendingChangeCount > 0);

  const hasAnyUnsavedDraft = $derived.by<boolean>(() => {
    const snap = deps.getSnapshot();
    return (
      hasPendingChanges ||
      deps.getValidationError() !== null ||
      userNameInput !== (snap?.userName.localValue ?? '') ||
      userEmailInput !== (snap?.userEmail.localValue ?? '') ||
      gpgSignInput !== (snap?.gpgSign.localSetting ?? 'Inherit')
    );
  });

  /** 将全部三项草稿重置为指定快照的本地覆盖基线，并恢复为 keep 模式 */
  function resetToSnapshot(snap: RepoIdentitySnapshot | null): void {
    userNameMode = 'keep';
    userNameInput = snap?.userName.localValue ?? '';
    userEmailMode = 'keep';
    userEmailInput = snap?.userEmail.localValue ?? '';
    gpgSignMode = 'keep';
    gpgSignInput = snap?.gpgSign.localSetting ?? 'Inherit';
  }

  function handleUserNameModeChange(rawMode: string): void {
    if (!isRepoIdentityPatchOpValue(rawMode)) {
      return;
    }
    userNameMode = rawMode;
    if (rawMode === 'keep') {
      userNameInput = deps.getSnapshot()?.userName.localValue ?? '';
    }
    deps.onUserEdit();
  }

  function handleUserNameInput(nextValue: string): void {
    userNameInput = nextValue;
    if (userNameMode !== 'set') {
      userNameMode = 'set';
    }
    deps.onUserEdit();
  }

  function handleUserEmailModeChange(rawMode: string): void {
    if (!isRepoIdentityPatchOpValue(rawMode)) {
      return;
    }
    userEmailMode = rawMode;
    if (rawMode === 'keep') {
      userEmailInput = deps.getSnapshot()?.userEmail.localValue ?? '';
    }
    deps.onUserEdit();
  }

  function handleUserEmailInput(nextValue: string): void {
    userEmailInput = nextValue;
    if (userEmailMode !== 'set') {
      userEmailMode = 'set';
    }
    deps.onUserEdit();
  }

  function handleGpgSignModeChange(rawMode: string): void {
    if (!isRepoIdentityPatchOpValue(rawMode)) {
      return;
    }
    gpgSignMode = rawMode;
    if (rawMode === 'keep') {
      gpgSignInput = deps.getSnapshot()?.gpgSign.localSetting ?? 'Inherit';
    }
    deps.onUserEdit();
  }

  function handleGpgSignSelectChange(rawSetting: string): void {
    if (!isGpgSignSettingValue(rawSetting)) {
      return;
    }
    gpgSignInput = rawSetting;
    if (gpgSignMode !== 'set') {
      gpgSignMode = 'set';
    }
    deps.onUserEdit();
  }

  /** 构造严格仅含冻结 7 键白名单的单仓身份更新请求（Q11 红线） */
  function buildUpdateRequest(
    meta: RepoIdentityRequestMeta,
  ): RepoIdentityUpdateRequest {
    return {
      repoId: meta.repoId,
      operationId: meta.operationId,
      expectedConfigVersion: meta.expectedConfigVersion,
      expectedCommonGitDirPath: meta.expectedCommonGitDirPath,
      userName: buildStringFieldPatch(userNameMode, userNameInput),
      userEmail: buildStringFieldPatch(userEmailMode, userEmailInput),
      gpgSign: buildGpgSignFieldPatch(gpgSignMode, gpgSignInput),
    };
  }

  /**
   * 按保存响应的权威回读刷新三项草稿：
   * 未失败字段重置回 keep 与回读真实值，失败字段保留输入方便用户核查与修正。
   */
  function reconcileAfterSaveResponse(response: RepoIdentityUpdateResponse): void {
    const failedFields = new Set<RepoIdentityField>(
      response.results
        .filter((item) => !item.succeeded)
        .map((item) => item.field),
    );

    if (!failedFields.has('userName')) {
      userNameMode = 'keep';
      userNameInput = response.snapshot.userName.localValue ?? '';
    }
    if (!failedFields.has('userEmail')) {
      userEmailMode = 'keep';
      userEmailInput = response.snapshot.userEmail.localValue ?? '';
    }
    if (!failedFields.has('gpgSign')) {
      gpgSignMode = 'keep';
      gpgSignInput = response.snapshot.gpgSign.localSetting;
    }
  }

  return {
    get userNameMode() {
      return userNameMode;
    },
    get userNameInput() {
      return userNameInput;
    },
    get userEmailMode() {
      return userEmailMode;
    },
    get userEmailInput() {
      return userEmailInput;
    },
    get gpgSignMode() {
      return gpgSignMode;
    },
    get gpgSignInput() {
      return gpgSignInput;
    },
    get pendingChangeCount() {
      return pendingChangeCount;
    },
    get hasPendingChanges() {
      return hasPendingChanges;
    },
    get hasAnyUnsavedDraft() {
      return hasAnyUnsavedDraft;
    },
    resetToSnapshot,
    handleUserNameModeChange,
    handleUserNameInput,
    handleUserEmailModeChange,
    handleUserEmailInput,
    handleGpgSignModeChange,
    handleGpgSignSelectChange,
    buildUpdateRequest,
    reconcileAfterSaveResponse,
  };
}

export type RepoIdentityDraftState = ReturnType<
  typeof createRepoIdentityDraftState
>;
