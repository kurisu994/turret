// Clone 对话框无头任务控制器：管理通道生命周期、会话代次、幂等取消、原生窗口关闭等待与单次 onCloned 回调
import {
  createOperationIpcChannel,
  normalizeCommandError,
  type IpcChannelLike,
} from '$lib/ipc';
import {
  isSyncAuthMode,
  repoClone,
  repoCloneCancel,
  type CloneCancelRequest,
  type CloneCancelResponse,
  type CloneCleanupStatus,
  type ClonePhase,
  type CloneRepoRequest,
  type CloneRepoResponse,
  type CloneStreamFrame,
  type SyncAuthMode,
} from '$lib/ipc_m11';
import {
  buildAutoTargetPath,
  defaultGenerateOperationId,
  formatCloneError,
  sanitizeCloneError,
  validateCloneFormInput,
  type CloneDialogChannelLike,
  type CloneDialogCloseWaitResult,
  type CloneDialogResult,
  type CloneDialogStatus,
} from './CloneDialog.logic';
import {
  reduceCloneRejectedError,
  reduceCloneResponseTerminal,
  reduceCloneStreamFrame,
  type CloneTerminalSettlement,
} from './CloneDialog.stream';

/** Clone 对话框控制器的完整只读状态快照 */
export interface CloneDialogControllerState {
  remoteUrl: string;
  targetPath: string;
  targetPathEditedByUser: boolean;
  branch: string;
  authMode: SyncAuthMode;
  selectedFolderId: string;
  status: CloneDialogStatus;
  showProgressView: boolean;
  phase: ClonePhase;
  percent: number | null;
  received: number | null;
  total: number | null;
  progressMessage: string | null;
  cancelling: boolean;
  cancelHint: string | null;
  cleanupStatus: CloneCleanupStatus | null;
  retainedTempPath: string | null;
  errorMessage: string | null;
}

/** 创建 Clone 对话框控制器所需的外部依赖与动态属性读取器 */
export interface CloneDialogControllerDeps {
  initialSuggestedTargetPath: string | null;
  initialFolderId: string | null;
  isOpen: () => boolean;
  getIsolatedMode?: () => boolean;
  getIsolationStatePending?: () => boolean;
  getIsolationStateFailed?: () => boolean;
  getSuggestedTargetPath: () => string | null;
  getCloneRepo: () =>
    | ((
        request: CloneRepoRequest,
        onEvent: IpcChannelLike<CloneStreamFrame>,
      ) => Promise<CloneRepoResponse>)
    | undefined;
  getCancelClone: () =>
    | ((request: CloneCancelRequest) => Promise<CloneCancelResponse>)
    | undefined;
  getCreateChannel: () =>
    | ((
        operationId: string,
        onFrame: (frame: CloneStreamFrame) => void,
      ) => CloneDialogChannelLike | Promise<CloneDialogChannelLike>)
    | undefined;
  getGenerateOperationId: () => (() => string) | undefined;
  getCheckTargetPath: () => ((targetPath: string) => string | null) | undefined;
  onCloned: (result: CloneDialogResult) => void;
}

/** Clone 对话框控制器公开操作接口 */
export interface CloneDialogController {
  getState(): CloneDialogControllerState;
  subscribe(listener: (state: CloneDialogControllerState) => void): () => void;
  isRunning(): boolean;
  isActive(): boolean;
  resetForOpen(
    nextSuggestedTargetPath: string | null,
    nextFolderId: string | null,
  ): void;
  handleClosed(): void;
  setRemoteUrl(nextValue: string): void;
  setTargetPath(nextValue: string): void;
  /** 设置通过系统目录选择器选定的父目录，自动按当前或后续远程地址拼接不存在的仓库子目录名 */
  setPickedBaseDirectory(baseDir: string): void;
  setBranch(nextValue: string): void;
  setAuthMode(nextValue: string): void;
  /** 同步最新 D0 隔离运行态；启用隔离模式时在空闲态自动切换为非交互认证 */
  setIsolatedMode(nextIsolated: boolean): void;
  setSelectedFolderId(nextValue: string): void;
  submitClone(): Promise<void>;
  cancelClone(): Promise<void>;
  cancelAndWaitForTerminal(): Promise<CloneDialogCloseWaitResult>;
  requestClose(): boolean;
  backToForm(): void;
  markActive(): void;
  dispose(): void;
}

/** 创建 Clone 对话框无头任务控制器，统一治理流式通道释放、单调序号校验与取消等待 */
export function createCloneDialogController(
  deps: CloneDialogControllerDeps,
): CloneDialogController {
  const isIsolatedMode = (): boolean => deps.getIsolatedMode?.() === true;
  const isIsolationStatePending = (): boolean =>
    deps.getIsolationStatePending?.() === true;
  const isIsolationStateFailed = (): boolean =>
    deps.getIsolationStateFailed?.() === true;
  const isIsolationProtectionBlocked = (): boolean =>
    isIsolationStatePending() || isIsolationStateFailed();

  let remoteUrl = '';
  let targetPath = deps.initialSuggestedTargetPath ?? '';
  let pickedBasePath: string | null = null;
  let targetPathEditedByUser = false;
  let branch = '';
  let authMode: SyncAuthMode = isIsolatedMode()
    ? 'nonInteractive'
    : 'foregroundInteractive';
  let selectedFolderId = deps.initialFolderId?.trim() ?? '';

  let status: CloneDialogStatus = 'idle';
  let showProgressView = false;
  let phase: ClonePhase = 'Preparing';
  let percent: number | null = null;
  let received: number | null = null;
  let total: number | null = null;
  let progressMessage: string | null = null;
  let cancelling = false;
  let cancelHint: string | null = null;
  let cleanupStatus: CloneCleanupStatus | null = null;
  let retainedTempPath: string | null = null;
  let errorMessage: string | null = null;

  let disposed = false;
  let sessionToken = 0;
  let activeOperationId: string | null = null;
  let activeChannel: CloneDialogChannelLike | null = null;
  let lastAppliedSeq = 0;
  let terminalApplied = false;
  let emittedClonedOperationId: string | null = null;
  let capturedFolderId: string | null = null;
  let terminalWaitResolvers: Array<(result: CloneDialogCloseWaitResult) => void> =
    [];
  const listeners = new Set<(state: CloneDialogControllerState) => void>();

  const isRunning = (): boolean =>
    status === 'running' || status === 'cancelling';
  const isActive = (): boolean =>
    deps.isOpen() && isRunning() && !terminalApplied;

  function getState(): CloneDialogControllerState {
    return {
      remoteUrl,
      targetPath,
      targetPathEditedByUser,
      branch,
      authMode,
      selectedFolderId,
      status,
      showProgressView,
      phase,
      percent,
      received,
      total,
      progressMessage,
      cancelling,
      cancelHint,
      cleanupStatus,
      retainedTempPath,
      errorMessage,
    };
  }

  function emit(): void {
    if (disposed) {
      return;
    }
    const snapshot = getState();
    for (const listener of listeners) {
      listener(snapshot);
    }
  }

  function subscribe(
    listener: (state: CloneDialogControllerState) => void,
  ): () => void {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  }

  function snapshotCloseWaitResult(): CloneDialogCloseWaitResult {
    return { status, cleanupStatus, retainedTempPath };
  }

  function notifyTerminalWaiters(result: CloneDialogCloseWaitResult): void {
    if (terminalWaitResolvers.length === 0) {
      return;
    }
    const pending = terminalWaitResolvers;
    terminalWaitResolvers = [];
    for (const resolve of pending) {
      resolve(result);
    }
  }

  function closeChannelHandle(channel: CloneDialogChannelLike | null): void {
    if (channel === null) {
      return;
    }
    if (typeof channel.close === 'function') {
      channel.close();
    } else if (typeof channel.dispose === 'function') {
      channel.dispose();
    }
  }

  function closeActiveChannel(): void {
    const current = activeChannel;
    activeChannel = null;
    closeChannelHandle(current);
  }

  /** 保证对同一次克隆操作至多调用一次 onCloned，仅允许在确认 completed 终态后触发 */
  function emitClonedOnce(
    operationId: string,
    repoId: string,
    worktreePath: string,
  ): void {
    if (
      disposed ||
      activeOperationId !== operationId ||
      emittedClonedOperationId === operationId
    ) {
      return;
    }
    if (repoId.trim().length === 0 || worktreePath.trim().length === 0) {
      return;
    }
    emittedClonedOperationId = operationId;
    deps.onCloned({ repoId, worktreePath, folderId: capturedFolderId });
  }

  /** 统一落定终态并释放通道、唤醒关闭等待者及单次触发 onCloned */
  function applyTerminalSettlement(
    operationId: string,
    settlement: CloneTerminalSettlement,
  ): void {
    terminalApplied = true;
    status = settlement.status;
    cancelling = false;
    cancelHint = null;
    if (settlement.phase !== undefined) {
      phase = settlement.phase;
    }
    if (settlement.percent !== undefined) {
      percent = settlement.percent;
    }
    cleanupStatus = settlement.cleanupStatus;
    retainedTempPath = settlement.retainedTempPath;
    if (settlement.errorMessage !== undefined) {
      errorMessage = settlement.errorMessage;
    }
    if (settlement.progressMessage !== undefined) {
      progressMessage = settlement.progressMessage;
    }
    if (settlement.returnToForm === true) {
      showProgressView = false;
    }
    closeActiveChannel();
    emit();
    notifyTerminalWaiters(snapshotCloseWaitResult());
    if (settlement.clonedPayload !== undefined) {
      emitClonedOnce(
        operationId,
        settlement.clonedPayload.repoId,
        settlement.clonedPayload.worktreePath,
      );
    }
  }

  function applyStreamFrame(
    capturedSession: number,
    expectedOperationId: string,
    rawFrame: unknown,
  ): void {
    if (
      disposed ||
      capturedSession !== sessionToken ||
      activeOperationId !== expectedOperationId ||
      terminalApplied
    ) {
      return;
    }

    const reduction = reduceCloneStreamFrame(
      expectedOperationId,
      lastAppliedSeq,
      rawFrame,
    );
    if (reduction.kind === 'ignore') {
      return;
    }

    lastAppliedSeq = reduction.seq;
    if (reduction.kind === 'progress') {
      phase = reduction.phase;
      percent = reduction.percent;
      received = reduction.received;
      total = reduction.total;
      progressMessage = reduction.progressMessage;
      emit();
      return;
    }

    applyTerminalSettlement(expectedOperationId, reduction);
  }

  function resetForOpen(
    nextSuggestedTargetPath: string | null,
    nextFolderId: string | null,
  ): void {
    sessionToken += 1;
    closeActiveChannel();
    notifyTerminalWaiters(snapshotCloseWaitResult());
    activeOperationId = null;
    lastAppliedSeq = 0;
    terminalApplied = false;
    emittedClonedOperationId = null;
    capturedFolderId = null;

    remoteUrl = '';
    targetPath = nextSuggestedTargetPath ?? '';
    pickedBasePath = null;
    targetPathEditedByUser = false;
    branch = '';
    authMode = isIsolatedMode() ? 'nonInteractive' : 'foregroundInteractive';
    selectedFolderId = nextFolderId?.trim() ?? '';

    status = 'idle';
    showProgressView = false;
    phase = 'Preparing';
    percent = null;
    received = null;
    total = null;
    progressMessage = null;
    cancelling = false;
    cancelHint = null;
    cleanupStatus = null;
    retainedTempPath = null;
    errorMessage = null;
    emit();
  }

  function handleClosed(): void {
    sessionToken += 1;
    closeActiveChannel();
    notifyTerminalWaiters(snapshotCloseWaitResult());
  }

  function setRemoteUrl(nextValue: string): void {
    remoteUrl = nextValue;
    const baseForAuto = pickedBasePath ?? deps.getSuggestedTargetPath();
    if (
      !targetPathEditedByUser &&
      baseForAuto !== null &&
      baseForAuto.trim().length > 0
    ) {
      targetPath = buildAutoTargetPath(baseForAuto, nextValue);
    }
    if (errorMessage !== null) {
      errorMessage = null;
    }
    emit();
  }

  function setTargetPath(nextValue: string): void {
    targetPath = nextValue;
    targetPathEditedByUser = true;
    if (errorMessage !== null) {
      errorMessage = null;
    }
    emit();
  }

  function setPickedBaseDirectory(baseDir: string): void {
    pickedBasePath = baseDir;
    targetPathEditedByUser = false;
    targetPath = buildAutoTargetPath(baseDir, remoteUrl);
    if (errorMessage !== null) {
      errorMessage = null;
    }
    emit();
  }

  function setBranch(nextValue: string): void {
    branch = nextValue;
    if (errorMessage !== null) {
      errorMessage = null;
    }
    emit();
  }

  function setAuthMode(nextValue: string): void {
    if (isIsolationProtectionBlocked()) {
      return;
    }
    if (!isSyncAuthMode(nextValue)) {
      return;
    }
    if (isIsolatedMode() && nextValue === 'foregroundInteractive') {
      if (authMode !== 'nonInteractive') {
        authMode = 'nonInteractive';
        emit();
      }
      return;
    }
    authMode = nextValue;
    if (errorMessage !== null) {
      errorMessage = null;
    }
    emit();
  }

  function setIsolatedMode(nextIsolated: boolean): void {
    if (nextIsolated && !isRunning() && authMode !== 'nonInteractive') {
      authMode = 'nonInteractive';
      emit();
    }
  }

  function setSelectedFolderId(nextValue: string): void {
    selectedFolderId = nextValue;
    emit();
  }

  /** 校验表单并启动克隆流式任务（进行中、冷启动隔离态未就绪或引导失败时禁止提交） */
  async function submitClone(): Promise<void> {
    if (
      disposed ||
      !deps.isOpen() ||
      isRunning() ||
      isIsolationProtectionBlocked()
    ) {
      return;
    }

    const opIdFactory = deps.getGenerateOperationId() ?? defaultGenerateOperationId;
    const operationId = opIdFactory();

    const effectiveAuthMode: SyncAuthMode = isIsolatedMode()
      ? 'nonInteractive'
      : authMode;
    if (effectiveAuthMode !== authMode) {
      authMode = effectiveAuthMode;
    }

    const validationError = validateCloneFormInput({
      remoteUrl,
      targetPath,
      branch,
      authMode: effectiveAuthMode,
      operationId,
      checkTargetPath: deps.getCheckTargetPath(),
    });
    if (validationError !== null) {
      errorMessage = validationError;
      emit();
      return;
    }

    const trimmedBranch = branch.trim();
    const request: CloneRepoRequest = {
      remoteUrl: remoteUrl.trim(),
      targetPath,
      branch: trimmedBranch.length > 0 ? trimmedBranch : null,
      authMode: effectiveAuthMode,
      operationId,
    };

    const capturedSession = sessionToken;
    capturedFolderId =
      selectedFolderId.trim().length > 0 ? selectedFolderId.trim() : null;
    activeOperationId = operationId;
    lastAppliedSeq = 0;
    terminalApplied = false;
    emittedClonedOperationId = null;

    status = 'running';
    showProgressView = true;
    phase = 'Preparing';
    percent = null;
    received = null;
    total = null;
    progressMessage = '正在准备克隆工作区…';
    cancelling = false;
    cancelHint = null;
    cleanupStatus = null;
    retainedTempPath = null;
    errorMessage = null;
    emit();

    let channel: CloneDialogChannelLike | null = null;
    try {
      const channelFactory =
        deps.getCreateChannel() ??
        ((opId: string, onFrame: (frame: CloneStreamFrame) => void) =>
          createOperationIpcChannel<CloneStreamFrame>(opId, onFrame));

      channel = await channelFactory(operationId, (frame) => {
        applyStreamFrame(capturedSession, operationId, frame);
      });

      if (
        disposed ||
        capturedSession !== sessionToken ||
        activeOperationId !== operationId
      ) {
        closeChannelHandle(channel);
        return;
      }

      activeChannel = channel;
      const response = await (deps.getCloneRepo() ?? repoClone)(request, channel);

      if (
        disposed ||
        capturedSession !== sessionToken ||
        activeOperationId !== operationId ||
        response.operationId !== operationId
      ) {
        return;
      }

      if (!terminalApplied) {
        applyTerminalSettlement(
          operationId,
          reduceCloneResponseTerminal(response, errorMessage),
        );
      }
    } catch (err) {
      if (
        disposed ||
        capturedSession !== sessionToken ||
        activeOperationId !== operationId
      ) {
        return;
      }
      if (!terminalApplied) {
        const sanitized = sanitizeCloneError(normalizeCommandError(err));
        applyTerminalSettlement(
          operationId,
          reduceCloneRejectedError(
            sanitized,
            lastAppliedSeq,
            cleanupStatus,
            retainedTempPath,
          ),
        );
      }
    } finally {
      if (channel !== null && activeChannel === channel) {
        closeActiveChannel();
      } else {
        closeChannelHandle(channel);
      }
    }
  }

  /** 请求取消进行中的克隆（重复点击严格幂等；必须等待流式或响应终态才结束） */
  async function cancelClone(): Promise<void> {
    const operationId = activeOperationId;
    if (
      disposed ||
      operationId === null ||
      terminalApplied ||
      status !== 'running' ||
      cancelling
    ) {
      return;
    }

    const capturedSession = sessionToken;
    cancelling = true;
    status = 'cancelling';
    cancelHint = '正在取消，等待进程退出与临时目录清理…';
    errorMessage = null;
    emit();

    try {
      const resp = await (deps.getCancelClone() ?? repoCloneCancel)({
        operationId,
      });
      if (
        disposed ||
        capturedSession !== sessionToken ||
        activeOperationId !== operationId ||
        terminalApplied
      ) {
        return;
      }
      if (resp.accepted) {
        cancelHint = '正在取消，等待进程退出与临时目录清理…';
      } else if (resp.alreadyTerminal) {
        cancelHint = '克隆已进入最终交付或即将结束，正在等待终态结果…';
      } else {
        cancelling = false;
        status = 'running';
        cancelHint = null;
        errorMessage = '未能提交取消请求，请稍后重试。';
      }
      emit();
    } catch (err) {
      if (
        disposed ||
        capturedSession !== sessionToken ||
        activeOperationId !== operationId ||
        terminalApplied
      ) {
        return;
      }
      const normalized = sanitizeCloneError(normalizeCommandError(err));
      cancelling = false;
      status = 'running';
      cancelHint = null;
      errorMessage = `取消克隆请求失败：${formatCloneError(normalized)}`;
      emit();
    }
  }

  /** 等待当前在途克隆进入终态（用于原生窗口关闭前确保进程退出与临时目录清理结算完毕） */
  async function cancelAndWaitForTerminal(): Promise<CloneDialogCloseWaitResult> {
    if (!isRunning() || terminalApplied) {
      return snapshotCloseWaitResult();
    }
    const waitPromise = new Promise<CloneDialogCloseWaitResult>((resolve) => {
      terminalWaitResolvers.push(resolve);
    });
    if (!cancelling) {
      void cancelClone();
    } else {
      cancelHint =
        '窗口即将关闭：已请求取消克隆，正在等待进程退出与临时目录清理完成…';
      emit();
    }
    return await waitPromise;
  }

  function requestClose(): boolean {
    if (disposed || !deps.isOpen()) {
      return false;
    }
    if (isRunning()) {
      if (!cancelling) {
        void cancelClone();
      }
      cancelHint =
        '已请求取消克隆，请等待进程退出与临时目录清理完成后再关闭对话框…';
      emit();
      return false;
    }
    sessionToken += 1;
    closeActiveChannel();
    return true;
  }

  function backToForm(): void {
    if (isRunning()) {
      return;
    }
    showProgressView = false;
    status = 'idle';
    cleanupStatus = null;
    retainedTempPath = null;
    progressMessage = null;
    cancelHint = null;
    emit();
  }

  return {
    getState,
    subscribe,
    isRunning,
    isActive,
    resetForOpen,
    handleClosed,
    setRemoteUrl,
    setTargetPath,
    setPickedBaseDirectory,
    setBranch,
    setAuthMode,
    setIsolatedMode,
    setSelectedFolderId,
    submitClone,
    cancelClone,
    cancelAndWaitForTerminal,
    requestClose,
    backToForm,
    markActive: () => {
      disposed = false;
    },
    dispose: () => {
      disposed = true;
      sessionToken += 1;
      closeActiveChannel();
      notifyTerminalWaiters(snapshotCloseWaitResult());
    },
  };
}
