// 单仓身份面板加载、恢复重扫与保存事务生命周期控制器（协调竞态代次防护、写后回读与三项草稿）

import { IPC_COMMANDS, invokeCommand, normalizeCommandError } from '$lib/ipc';
import type { CommandError } from '$lib/ipc';
import { validateRepoIdentityUpdateRequest } from '$lib/ipc_m11';
import type {
  RepoIdentityFieldWriteResult,
  RepoIdentityRequest,
  RepoIdentitySnapshot,
  RepoIdentityUpdateRequest,
  RepoIdentityUpdateResponse,
} from '$lib/ipc_m11';
import { createRepoIdentityDraftState } from './repoIdentityDraft.svelte';
import {
  buildRepoIdentityActiveAlert,
  extractPostWriteErrorPayload,
  extractUncertainFieldKeysFromResponse,
  findRepoIdentityFieldResult,
  formatRepoIdentityValidationMessage,
  hasWorktreeOverrideForGpgSignField,
  hasWorktreeOverrideForStringField,
  type IdentityPostWriteErrorPayload,
  type RepoIdentityActiveAlert,
} from './repoIdentityModel';

/** 单仓身份生命周期控制器所需的最小响应式 getter 与回调依赖 */
export interface RepoIdentityLifecycleDeps {
  getRepoId: () => string | null;
  getIdentityFn: () => (request: RepoIdentityRequest) => Promise<RepoIdentitySnapshot>;
  setIdentityFn: () => (
    request: RepoIdentityUpdateRequest,
  ) => Promise<RepoIdentityUpdateResponse>;
  getGenerateOperationId: () => () => string;
  getRecoverRepo: () => ((repoId: string) => Promise<void>) | undefined;
  getOnClose: () => (() => void) | undefined;
  getOnSaved: () => ((response: RepoIdentityUpdateResponse) => void) | undefined;
}

/**
 * 创建单仓 Git 身份设置面板的加载/恢复/保存生命周期控制器：
 * - 严格隔离单仓三项标准配置（user.name / user.email / commit.gpgSign），绝不混入应用全局偏好；
 * - 通过 sessionGeneration / loadSeq / saveSeq 令牌阻断切仓或卸载后的迟到异步写回；
 * - 遇到写后不确定状态时保持 needsRecovery 阻断，必须完成仓库恢复重扫后才放行后续保存。
 */
export function createRepoIdentityLifecycleController(
  deps: RepoIdentityLifecycleDeps,
) {
  let snapshot = $state<RepoIdentitySnapshot | null>(null);
  let isLoading = $state<boolean>(false);
  let isSaving = $state<boolean>(false);
  let loadError = $state<CommandError | null>(null);
  let saveError = $state<CommandError | null>(null);
  let validationError = $state<string | null>(null);
  let isStale = $state<boolean>(false);
  let staleMessage = $state<string | null>(null);
  let lastResponse = $state<RepoIdentityUpdateResponse | null>(null);
  let errorFieldResults = $state<RepoIdentityFieldWriteResult[]>([]);
  let postWriteRecoveryHint = $state<string | null>(null);
  let needsRecovery = $state<boolean>(false);
  let uncertainFieldKeys = $state<string[]>([]);

  // 非响应式竞态防护令牌：切仓或卸载时立即递增，确保迟到的旧仓读/写响应与错误一律丢弃
  let sessionGeneration = 0;
  let loadSeq = 0;
  let saveSeq = 0;
  let mounted = true;

  const draft = createRepoIdentityDraftState({
    getSnapshot: () => snapshot,
    getValidationError: () => validationError,
    onUserEdit: () => {
      validationError = null;
      saveError = null;
    },
  });

  const normalizedRepoId = $derived.by<string | null>(() => {
    const raw = deps.getRepoId();
    return typeof raw === 'string' && raw.trim().length > 0 ? raw : null;
  });

  const canSave = $derived<boolean>(
    normalizedRepoId !== null &&
      snapshot !== null &&
      !isLoading &&
      !isSaving &&
      !isStale &&
      !needsRecovery &&
      draft.hasPendingChanges,
  );

  const controlsDisabled = $derived<boolean>(
    snapshot === null || isLoading || isSaving,
  );

  const activeResults = $derived<readonly RepoIdentityFieldWriteResult[]>(
    lastResponse !== null ? lastResponse.results : errorFieldResults,
  );

  const userNameResult = $derived<RepoIdentityFieldWriteResult | null>(
    findRepoIdentityFieldResult(activeResults, 'userName'),
  );
  const userEmailResult = $derived<RepoIdentityFieldWriteResult | null>(
    findRepoIdentityFieldResult(activeResults, 'userEmail'),
  );
  const gpgSignResult = $derived<RepoIdentityFieldWriteResult | null>(
    findRepoIdentityFieldResult(activeResults, 'gpgSign'),
  );

  const isMainWorktreeSharingConfig = $derived<boolean>(
    snapshot !== null &&
      snapshot.sharesGitDir &&
      snapshot.gitDirPath === snapshot.commonGitDirPath,
  );
  const userNameHasWorktreeOverride = $derived<boolean>(
    snapshot !== null && hasWorktreeOverrideForStringField(snapshot.userName),
  );
  const userEmailHasWorktreeOverride = $derived<boolean>(
    snapshot !== null && hasWorktreeOverrideForStringField(snapshot.userEmail),
  );
  const gpgSignHasWorktreeOverride = $derived<boolean>(
    snapshot !== null && hasWorktreeOverrideForGpgSignField(snapshot.gpgSign),
  );

  const activeAlert = $derived.by<RepoIdentityActiveAlert | null>(() =>
    buildRepoIdentityActiveAlert({
      validationError,
      loadError,
      saveError,
      lastResponse,
    }),
  );

  /** 校验当前异步读响应是否仍归属于当前活跃仓与最新请求代次 */
  function isCurrentLoadActive(
    targetRepoId: string,
    myGeneration: number,
    myLoadSeq: number,
  ): boolean {
    return (
      mounted &&
      myGeneration === sessionGeneration &&
      myLoadSeq === loadSeq &&
      normalizedRepoId === targetRepoId
    );
  }

  /** 校验当前异步写响应是否仍归属于当前活跃仓与最新请求代次 */
  function isCurrentSaveActive(
    targetRepoId: string,
    myGeneration: number,
    mySaveSeq: number,
  ): boolean {
    return (
      mounted &&
      myGeneration === sessionGeneration &&
      mySaveSeq === saveSeq &&
      normalizedRepoId === targetRepoId
    );
  }

  /** 将写后异常提取的逐项结果与恢复状态写回界面 */
  function applyExtractedPostWriteError(
    extracted: IdentityPostWriteErrorPayload,
    currentRepoId: string,
  ): void {
    errorFieldResults = extracted.results;
    postWriteRecoveryHint = extracted.recoveryHint;
    needsRecovery = extracted.needsRecovery || extracted.writeOutcomeUncertain;
    uncertainFieldKeys = extracted.uncertainFields;
    if (extracted.snapshot !== null && extracted.snapshot.repoId === currentRepoId) {
      snapshot = extracted.snapshot;
    }
  }

  /** 按当前代次拉取指定仓库的单仓身份快照 */
  async function fetchIdentity(
    targetRepoId: string,
    myGeneration: number,
  ): Promise<void> {
    const myLoadSeq = ++loadSeq;
    isLoading = true;
    loadError = null;

    try {
      const result = await deps.getIdentityFn()({ repoId: targetRepoId });
      if (!isCurrentLoadActive(targetRepoId, myGeneration, myLoadSeq)) {
        return;
      }
      // 防御跨仓错配快照：响应 repoId 与请求不一致时一律拒收
      if (result.repoId !== targetRepoId) {
        return;
      }

      snapshot = result;
      isLoading = false;
      loadError = null;
      saveError = null;
      validationError = null;
      isStale = false;
      staleMessage = null;
      needsRecovery = false;
      uncertainFieldKeys = [];
      errorFieldResults = [];
      postWriteRecoveryHint = null;
      draft.resetToSnapshot(result);
    } catch (err) {
      if (!isCurrentLoadActive(targetRepoId, myGeneration, myLoadSeq)) {
        return;
      }
      isLoading = false;
      loadError = normalizeCommandError(err);
    }
  }

  /** 标记控制器处于挂载活跃态 */
  function activate(): void {
    mounted = true;
  }

  /** 卸载清理：递增全部代次令牌以阻断迟到异步响应写回 */
  function dispose(): void {
    mounted = false;
    sessionGeneration += 1;
    loadSeq += 1;
    saveSeq += 1;
  }

  /** 响应活跃 repoId 切换：立即递增代次、丢弃旧仓未保存编辑与结果，并重新拉取新仓身份 */
  function syncRepoId(currentRepoId: string | null): void {
    sessionGeneration += 1;
    loadSeq += 1;
    saveSeq += 1;

    snapshot = null;
    isSaving = false;
    loadError = null;
    saveError = null;
    validationError = null;
    isStale = false;
    staleMessage = null;
    needsRecovery = false;
    uncertainFieldKeys = [];
    lastResponse = null;
    errorFieldResults = [];
    postWriteRecoveryHint = null;
    draft.resetToSnapshot(null);

    if (currentRepoId === null) {
      isLoading = false;
      return;
    }

    void fetchIdentity(currentRepoId, sessionGeneration);
  }

  /** 显式重新加载（当处于 needsRecovery 或写后异常状态时，先调用后端仓库恢复重扫再重新拉取身份配置，RES-R1-P1-01） */
  async function handleReload(): Promise<void> {
    const currentRepoId = normalizedRepoId;
    if (currentRepoId === null || isSaving || isLoading) {
      return;
    }
    const myGeneration = sessionGeneration;
    const mustRunRepoRecovery =
      needsRecovery || postWriteRecoveryHint !== null || saveError !== null;

    // 显式重载推进保存序号，但仅在恢复重扫与 fetchIdentity 全部成功后才解除 isStale / needsRecovery
    saveSeq += 1;
    loadError = null;
    validationError = null;

    if (mustRunRepoRecovery) {
      const myLoadSeq = ++loadSeq;
      isLoading = true;
      try {
        const recoverRepo = deps.getRecoverRepo();
        if (recoverRepo) {
          await recoverRepo(currentRepoId);
        } else {
          await invokeCommand(IPC_COMMANDS.REPO_GET_SNAPSHOT, {
            repoId: currentRepoId,
          });
        }
      } catch (err) {
        if (!isCurrentLoadActive(currentRepoId, myGeneration, myLoadSeq)) {
          return;
        }
        isLoading = false;
        loadError = normalizeCommandError(err);
        // 恢复重扫失败时保持 needsRecovery = true，绝不放行后续写入
        return;
      }
      if (!isCurrentLoadActive(currentRepoId, myGeneration, myLoadSeq)) {
        return;
      }
    }

    saveError = null;
    lastResponse = null;
    errorFieldResults = [];
    postWriteRecoveryHint = null;
    await fetchIdentity(currentRepoId, myGeneration);
  }

  /** 放弃未保存编辑草稿，或在无草稿时触发关闭回调 */
  function handleCancel(): void {
    if (isSaving) {
      return;
    }
    if (draft.hasAnyUnsavedDraft) {
      draft.resetToSnapshot(snapshot);
      validationError = null;
      saveError = null;
      return;
    }
    deps.getOnClose()?.();
  }

  /** 按严格 7 键白名单提交单仓身份局部补丁，并处理权威回读、部分失败、过期与写后不确定恢复态 */
  async function handleSave(): Promise<void> {
    const currentRepoId = normalizedRepoId;
    const activeSnapshot = snapshot;
    if (
      currentRepoId === null ||
      activeSnapshot === null ||
      isLoading ||
      isSaving ||
      isStale ||
      needsRecovery ||
      !draft.hasPendingChanges
    ) {
      return;
    }
    if (activeSnapshot.repoId !== currentRepoId) {
      void handleReload();
      return;
    }

    const request = draft.buildUpdateRequest({
      repoId: currentRepoId,
      operationId: deps.getGenerateOperationId()(),
      expectedConfigVersion: activeSnapshot.configVersion,
      expectedCommonGitDirPath: activeSnapshot.commonGitDirPath,
    });

    const validation = validateRepoIdentityUpdateRequest(request);
    if (!validation.ok) {
      validationError = formatRepoIdentityValidationMessage(validation.errors);
      saveError = null;
      return;
    }

    const myGeneration = sessionGeneration;
    const mySaveSeq = ++saveSeq;
    isSaving = true;
    validationError = null;
    saveError = null;
    isStale = false;
    staleMessage = null;
    lastResponse = null;
    errorFieldResults = [];
    postWriteRecoveryHint = null;

    try {
      const response = await deps.setIdentityFn()(request);
      if (!isCurrentSaveActive(currentRepoId, myGeneration, mySaveSeq)) {
        return;
      }
      if (
        response.repoId !== currentRepoId ||
        response.snapshot.repoId !== currentRepoId
      ) {
        return;
      }

      isSaving = false;
      snapshot = response.snapshot;
      lastResponse = response;

      // RES-R1-P1-01：若响应明细中存在不确定写入结果字段，保持待恢复态并禁用直接重复保存
      const responseUncertain = extractUncertainFieldKeysFromResponse(response);
      if (responseUncertain.length > 0) {
        needsRecovery = true;
        uncertainFieldKeys = responseUncertain;
        postWriteRecoveryHint =
          '部分身份配置字段写入结果不确定，请先点击“恢复并重新加载”执行仓库恢复重扫，再核对实际盘面值。';
      } else {
        needsRecovery = false;
        uncertainFieldKeys = [];
      }

      draft.reconcileAfterSaveResponse(response);
      deps.getOnSaved()?.(response);
    } catch (err) {
      if (!isCurrentSaveActive(currentRepoId, myGeneration, mySaveSeq)) {
        return;
      }
      isSaving = false;
      const normalized = normalizeCommandError(err);
      const extracted = extractPostWriteErrorPayload(normalized);
      if (normalized.code === 'StaleState') {
        if (extracted !== null) {
          applyExtractedPostWriteError(extracted, currentRepoId);
          saveError = normalized;
          isStale = false;
          staleMessage = null;
        } else {
          isStale = true;
          staleMessage =
            normalized.message.trim().length > 0
              ? normalized.message
              : '当前仓库的本地 Git 配置已在外部变更，请重新加载最新配置后再提交更改。';
          saveError = null;
        }
      } else {
        if (extracted !== null) {
          applyExtractedPostWriteError(extracted, currentRepoId);
        }
        saveError = normalized;
      }
    }
  }

  return {
    get snapshot() {
      return snapshot;
    },
    get isLoading() {
      return isLoading;
    },
    get isSaving() {
      return isSaving;
    },
    get saveError() {
      return saveError;
    },
    get isStale() {
      return isStale;
    },
    get staleMessage() {
      return staleMessage;
    },
    get lastResponse() {
      return lastResponse;
    },
    get postWriteRecoveryHint() {
      return postWriteRecoveryHint;
    },
    get needsRecovery() {
      return needsRecovery;
    },
    get uncertainFieldKeys() {
      return uncertainFieldKeys;
    },
    draft,
    get normalizedRepoId() {
      return normalizedRepoId;
    },
    get canSave() {
      return canSave;
    },
    get controlsDisabled() {
      return controlsDisabled;
    },
    get userNameResult() {
      return userNameResult;
    },
    get userEmailResult() {
      return userEmailResult;
    },
    get gpgSignResult() {
      return gpgSignResult;
    },
    get isMainWorktreeSharingConfig() {
      return isMainWorktreeSharingConfig;
    },
    get userNameHasWorktreeOverride() {
      return userNameHasWorktreeOverride;
    },
    get userEmailHasWorktreeOverride() {
      return userEmailHasWorktreeOverride;
    },
    get gpgSignHasWorktreeOverride() {
      return gpgSignHasWorktreeOverride;
    },
    get activeAlert() {
      return activeAlert;
    },
    activate,
    dispose,
    syncRepoId,
    handleReload,
    handleCancel,
    handleSave,
  };
}

export type RepoIdentityLifecycleController = ReturnType<
  typeof createRepoIdentityLifecycleController
>;
