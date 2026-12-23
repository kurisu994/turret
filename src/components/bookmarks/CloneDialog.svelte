<script module lang="ts">
  // Clone 对话框纯逻辑辅助：仓库名推导、路径自动拼接、凭据脱敏、表单前置校验与焦点恢复（供 CloneDialog.svelte 与单元测试共用）
  import {
    createOperationIpcChannel,
    normalizeCommandError,
    type CommandError,
    type IpcChannelLike,
  } from '$lib/ipc';
  import {
    isCloneStreamFrame,
    isSyncAuthMode,
    repoClone,
    repoCloneCancel,
    validateCloneRequest,
    type BookmarkFolder,
    type CloneCancelRequest,
    type CloneCancelResponse,
    type CloneCleanupStatus,
    type ClonePhase,
    type CloneRepoRequest,
    type CloneRepoResponse,
    type CloneStreamFrame,
    type SyncAuthMode,
  } from '$lib/ipc_m11';

  /**
   * 统一隐藏 URL 完整 userinfo（含 user:pass@、FAKE_TOKEN:x@、token@）、
   * 清理敏感查询参数（如 access_token / token / password / api_key / auth / secret 等）
   * 并脱敏 Bearer / Basic 认证令牌（与 CloneProgress.svelte 保持严格同源一致）。
   */
  export function redactCloneText(input: string): string {
    return input
      .replace(/([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)[^/\s@]+@/g, '$1***@')
      .replace(
        /([?&](?:access_token|private_token|oauth_token|refresh_token|id_token|x-access-token|api_key|apikey|auth|authorization|token|password|passwd|pwd|secret|signature|sig|key|jwt|session|credential)=)[^&#\s]+/gi,
        '$1***',
      )
      .replace(/\b((?:Bearer|Basic)\s+)[A-Za-z0-9._~+/=-]{6,}/gi, '$1***');
  }

  /** Clone 完成后回传给上层的仓库打开结果 */
  export interface CloneDialogResult {
    repoId: string;
    worktreePath: string;
    folderId: string | null;
  }

  /** 原生窗口关闭前等待在途 Clone 取消与终态结算的结构化结果 */
  export interface CloneDialogCloseWaitResult {
    status: CloneDialogStatus;
    cleanupStatus: CloneCleanupStatus | null;
    retainedTempPath: string | null;
  }

  /** 供主壳原生窗口关闭控制器协调在途 Clone 的句柄 */
  export interface CloneDialogCloseCoordinator {
    isActive: () => boolean;
    cancelAndWaitForTerminal: () => Promise<CloneDialogCloseWaitResult>;
  }

  /** 与真实 OperationIpcChannel 及测试注入通道兼容的流式通道契约 */
  export type CloneDialogChannelLike = IpcChannelLike<CloneStreamFrame> & {
    dispose?: () => void;
    close?: () => void;
  };

  /** CloneDialog.svelte 对外 Props 契约（供 App.svelte 与测试对齐） */
  export interface CloneDialogProps {
    open: boolean;
    folderId: string | null;
    suggestedTargetPath: string | null;
    /** 可选书签文件夹列表，用于在 Clone 对话框内明确展示并独立选择归属分组 */
    folders?: readonly BookmarkFolder[];
    onClose: () => void;
    onCloned: (result: CloneDialogResult) => void;
    /** 可选回调：向主壳注册原生窗口关闭协调器，确保关闭窗口前必先取消并等待在途 Clone 终态 */
    onCloseCoordinatorReady?: (coordinator: CloneDialogCloseCoordinator | null) => void;
    cloneRepo?: (
      request: CloneRepoRequest,
      onEvent: IpcChannelLike<CloneStreamFrame>,
    ) => Promise<CloneRepoResponse>;
    cancelClone?: (request: CloneCancelRequest) => Promise<CloneCancelResponse>;
    createChannel?: (
      operationId: string,
      onFrame: (frame: CloneStreamFrame) => void,
    ) => CloneDialogChannelLike | Promise<CloneDialogChannelLike>;
    generateOperationId?: () => string;
    checkTargetPath?: (targetPath: string) => string | null;
  }

  /** Clone 对话框运行期状态机枚举 */
  export type CloneDialogStatus =
    | 'idle'
    | 'running'
    | 'cancelling'
    | 'completed'
    | 'failed'
    | 'cancelled';

  /** 可在关闭对话框后恢复焦点的元素抽象 */
  export interface CloneDialogFocusableTarget {
    focus(): void;
  }

  /** 检查字符串是否包含 NUL、换行符或其他 ASCII 控制字符（0x00..=0x1F 与 0x7F） */
  function containsControlChar(value: string): boolean {
    for (let i = 0; i < value.length; i += 1) {
      const code = value.charCodeAt(i);
      if (code <= 0x1f || code === 0x7f) {
        return true;
      }
    }
    return false;
  }

  /** 脱敏 CommandError 中的敏感信息 */
  export function sanitizeCloneError(error: CommandError): CommandError {
    const redactedMessage = redactCloneText(error.message);
    if (redactedMessage === error.message) {
      return error;
    }
    return {
      ...error,
      message: redactedMessage,
    };
  }

  /**
   * 判定后端错误是否为「目标路径已存在」保护拦截（准确匹配后端真实错误模板，绝不依据路径名中的 "empty" 误判）
   */
  export function isExistingTargetPathError(error: CommandError): boolean {
    const lower = error.message.toLowerCase();
    return (
      lower.includes('already exists; refusing to overwrite') ||
      lower.includes('already exists and is not a directory') ||
      lower.includes('already exists and is not empty') ||
      lower.includes('already exists and is non-empty') ||
      lower.includes('target path already exists') ||
      lower.includes('is already a git repository') ||
      (lower.includes('destination path') &&
        lower.includes('already exists')) ||
      error.message.includes('非空') ||
      (error.message.includes('已存在') &&
        (error.message.includes('目录') || error.message.includes('路径')))
    );
  }

  /** 向后兼容导出别名 */
  export const isExistingNonEmptyDirError = isExistingTargetPathError;

  /** 将克隆结构化错误格式化为易读且已脱敏的中文提示 */
  export function formatCloneError(error: CommandError): string {
    const safe = sanitizeCloneError(error);
    if (isExistingTargetPathError(safe)) {
      if (safe.message.includes('非空') || safe.message.includes('已存在')) {
        return `[${safe.code}] ${safe.message}`;
      }
      const lower = safe.message.toLowerCase();
      if (lower.includes('not empty') || lower.includes('non-empty')) {
        return `[${safe.code}] 目标目录已存在且非空，无法覆盖（${safe.message}）。请选择尚不存在的目标目录后重试。`;
      }
      return `[${safe.code}] 目标路径已存在，Clone 拒绝覆盖既有目录或文件（${safe.message}）。请选择尚不存在的目标目录后重试。`;
    }
    return `[${safe.code}] ${safe.message}`;
  }

  /**
   * 从远程地址（支持 https://、ssh://、git@...、file:// 与本地路径）安全推导默认仓库目录名。
   * 遇到空串、控制字符、前导 `-` 或非法目录名（`.` / `..`）返回 null。
   */
  export function deriveRepoNameFromRemoteUrl(rawUrl: string): string | null {
    const trimmed = rawUrl.trim();
    if (
      trimmed.length === 0 ||
      trimmed.startsWith('-') ||
      containsControlChar(trimmed)
    ) {
      return null;
    }

    // 去除查询参数与片段标识
    const withoutQuery = trimmed.split(/[?#]/, 1)[0] ?? '';
    const withoutTrailingSlash = withoutQuery.replace(/[\\/]+$/, '');
    if (withoutTrailingSlash.length === 0) {
      return null;
    }

    let pathPart = withoutTrailingSlash;
    if (!pathPart.includes('://')) {
      // 处理 SCP 风格地址（如 git@github.com:org/repo.git），排除 Windows 盘符路径（如 C:\repos\demo）
      const isWindowsDrive = /^[A-Za-z]:[\\/]/.test(pathPart);
      if (!isWindowsDrive) {
        const colonIdx = pathPart.lastIndexOf(':');
        if (colonIdx >= 0 && colonIdx < pathPart.length - 1) {
          pathPart = pathPart.slice(colonIdx + 1);
        }
      }
    } else {
      // 剥离 scheme://authority 仅保留路径段，避免将纯域名误判为仓库名
      const schemeEnd = pathPart.indexOf('://') + 3;
      const firstPathSep = pathPart.indexOf('/', schemeEnd);
      if (firstPathSep < 0) {
        return null;
      }
      pathPart = pathPart.slice(firstPathSep + 1);
    }

    const segments = pathPart.split(/[\\/]+/).filter((part) => part.length > 0);
    if (segments.length === 0) {
      return null;
    }

    const lastSegment = segments[segments.length - 1];
    const repoName = lastSegment.replace(/\.git$/i, '').trim();
    if (
      repoName.length === 0 ||
      repoName === '.' ||
      repoName === '..' ||
      repoName.startsWith('-') ||
      containsControlChar(repoName) ||
      repoName.includes(':')
    ) {
      return null;
    }

    return repoName;
  }

  /**
   * 当存在基准目标目录且用户尚未手动改写目标路径时，根据远程地址自动拼接仓库目录名。
   * 若基准目录为空返回空串；若基准目录末段已与仓库名一致则不重复拼接。
   */
  export function buildAutoTargetPath(
    basePath: string | null,
    remoteUrl: string,
  ): string {
    if (basePath === null) {
      return '';
    }
    const trimmedBase = basePath.trim();
    if (trimmedBase.length === 0) {
      return '';
    }

    const repoName = deriveRepoNameFromRemoteUrl(remoteUrl);
    if (repoName === null) {
      return trimmedBase;
    }

    const useBackslash =
      (/^[A-Za-z]:[\\/]/.test(trimmedBase) || trimmedBase.startsWith('\\\\')) &&
      trimmedBase.includes('\\');
    const sep = useBackslash ? '\\' : '/';
    const strippedBase =
      trimmedBase === '/' || /^[A-Za-z]:[\\/]$/.test(trimmedBase)
        ? trimmedBase
        : trimmedBase.replace(/[\\/]+$/, '');

    const existingParts = strippedBase
      .split(/[\\/]+/)
      .filter((part) => part.length > 0);
    if (
      existingParts.length > 0 &&
      existingParts[existingParts.length - 1] === repoName
    ) {
      return strippedBase;
    }

    if (strippedBase.endsWith('/') || strippedBase.endsWith('\\')) {
      return `${strippedBase}${repoName}`;
    }
    return `${strippedBase}${sep}${repoName}`;
  }

  /** 提交前表单校验：覆盖空值、控制字符、前导 `-` 注入、分支格式、冻结 validateCloneRequest 与可选目录预检 */
  export function validateCloneFormInput(input: {
    remoteUrl: string;
    targetPath: string;
    branch: string;
    authMode: SyncAuthMode;
    operationId: string;
    checkTargetPath?: (targetPath: string) => string | null;
  }): string | null {
    const trimmedRemote = input.remoteUrl.trim();
    if (trimmedRemote.length === 0) {
      return '请输入远程仓库地址（支持 HTTPS、SSH 或本地路径）。';
    }
    if (containsControlChar(input.remoteUrl)) {
      return '远程仓库地址不得包含换行符或控制字符。';
    }
    if (trimmedRemote.startsWith('-')) {
      return '远程仓库地址不得以 "-" 开头（防止 Git 参数注入）。';
    }

    // 仅在判空时使用 trim()，实际预检、请求校验与提交全程保留原始目标路径（防止静默裁剪尾随空格绕过后端路径保护）
    if (input.targetPath.trim().length === 0) {
      return '请输入克隆目标目录路径。';
    }
    if (containsControlChar(input.targetPath)) {
      return '目标目录路径不得包含换行符或控制字符。';
    }

    const trimmedBranch = input.branch.trim();
    const normalizedBranch = trimmedBranch.length > 0 ? trimmedBranch : null;
    if (normalizedBranch !== null) {
      if (containsControlChar(input.branch) || /\s/.test(trimmedBranch)) {
        return '分支名称不得包含空白或控制字符。';
      }
      if (trimmedBranch.startsWith('-')) {
        return '分支名称不得以 "-" 开头（防止 Git 参数注入）。';
      }
    }

    if (!isSyncAuthMode(input.authMode)) {
      return '请选择有效的远程认证模式。';
    }

    const validation = validateCloneRequest({
      remoteUrl: trimmedRemote,
      targetPath: input.targetPath,
      branch: normalizedBranch,
      authMode: input.authMode,
      operationId: input.operationId,
    });
    if (!validation.ok) {
      return validation.errors.join('；');
    }

    if (input.checkTargetPath !== undefined) {
      const pathCheckError = input.checkTargetPath(input.targetPath);
      if (typeof pathCheckError === 'string' && pathCheckError.trim().length > 0) {
        return pathCheckError.trim();
      }
    }

    return null;
  }

  /** 安全捕获可在弹窗关闭时归还焦点的当前聚焦元素 */
  export function captureRestoreFocusTarget(
    element: unknown,
  ): CloneDialogFocusableTarget | null {
    if (element === null || element === undefined || typeof element !== 'object') {
      return null;
    }
    const focusFn: unknown = Reflect.get(element, 'focus');
    if (typeof focusFn !== 'function') {
      return null;
    }
    return {
      focus() {
        Reflect.apply(focusFn, element, []);
      },
    };
  }

  let fallbackOperationSeq = 0;

  /** 默认 operationId 生成器：优先使用 crypto.randomUUID() */
  export function defaultGenerateOperationId(): string {
    if (
      typeof globalThis.crypto !== 'undefined' &&
      typeof globalThis.crypto.randomUUID === 'function'
    ) {
      return globalThis.crypto.randomUUID();
    }
    fallbackOperationSeq += 1;
    return `clone-op-${Date.now()}-${fallbackOperationSeq}`;
  }
</script>

<script lang="ts">
  // 仓库克隆对话框：支持远程地址/目标路径自动拼接、前置安全校验、流式进度过滤、幂等取消等待清理终态与严格单次 onCloned 回调
  import { untrack } from 'svelte';
  import CloneProgress from './CloneProgress.svelte';

  let {
    open,
    folderId,
    suggestedTargetPath,
    folders = [],
    onClose,
    onCloned,
    onCloseCoordinatorReady = undefined,
    cloneRepo = undefined,
    cancelClone = undefined,
    createChannel = undefined,
    generateOperationId = undefined,
    checkTargetPath = undefined,
  }: CloneDialogProps = $props();

  let remoteUrl = $state<string>('');
  let targetPath = $state<string>(untrack(() => suggestedTargetPath ?? ''));
  let targetPathEditedByUser = $state<boolean>(false);
  let branch = $state<string>('');
  let authMode = $state<SyncAuthMode>('foregroundInteractive');
  let selectedFolderId = $state<string>(untrack(() => folderId?.trim() ?? ''));

  let status = $state<CloneDialogStatus>('idle');
  let showProgressView = $state<boolean>(false);
  let phase = $state<ClonePhase>('Preparing');
  let percent = $state<number | null>(null);
  let received = $state<number | null>(null);
  let total = $state<number | null>(null);
  let progressMessage = $state<string | null>(null);
  let cancelling = $state<boolean>(false);
  let cancelHint = $state<string | null>(null);
  let cleanupStatus = $state<CloneCleanupStatus | null>(null);
  let retainedTempPath = $state<string | null>(null);
  let errorMessage = $state<string | null>(null);

  let remoteUrlInputEl = $state<HTMLInputElement | null>(null);

  let wasOpen = false;
  let disposed = false;
  let sessionToken = 0;
  let activeOperationId: string | null = null;
  let activeChannel: CloneDialogChannelLike | null = null;
  let lastAppliedSeq = 0;
  let terminalApplied = false;
  let emittedClonedOperationId: string | null = null;
  let capturedFolderId: string | null = null;
  let previousFocusTarget: CloneDialogFocusableTarget | null = null;
  let terminalWaitResolvers: Array<(result: CloneDialogCloseWaitResult) => void> = [];

  const isRunning = $derived<boolean>(
    status === 'running' || status === 'cancelling',
  );
  const redactedRemoteUrl = $derived<string | null>(
    remoteUrl.trim().length > 0 ? redactCloneText(remoteUrl.trim()) : null,
  );
  const sortedFolders = $derived<BookmarkFolder[]>(
    [...folders].sort((a, b) => a.sortOrder - b.sortOrder),
  );
  const showFolderSelector = $derived<boolean>(
    sortedFolders.length > 0 || selectedFolderId.length > 0,
  );

  const titleId = 'clone-dialog-title';
  const descriptionId = 'clone-dialog-description';
  const remoteUrlInputId = 'clone-dialog-remote-url';
  const targetPathInputId = 'clone-dialog-target-path';
  const branchInputId = 'clone-dialog-branch';
  const authModeSelectId = 'clone-dialog-auth-mode';
  const folderSelectId = 'clone-dialog-folder-select';

  /** 唤醒所有等待在途克隆到达终态的协调方（如原生窗口关闭流程） */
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

  /** 构建当前状态快照结果 */
  function snapshotCloseWaitResult(): CloneDialogCloseWaitResult {
    return {
      status,
      cleanupStatus,
      retainedTempPath,
    };
  }

  /** 等待当前在途克隆进入终态（用于原生窗口关闭前确保进程退出与临时目录清理结算完毕） */
  async function cancelAndWaitForTerminal(): Promise<CloneDialogCloseWaitResult> {
    if (!isRunning || terminalApplied) {
      return snapshotCloseWaitResult();
    }
    const waitPromise = new Promise<CloneDialogCloseWaitResult>((resolve) => {
      terminalWaitResolvers.push(resolve);
    });
    if (!cancelling) {
      void handleCancelClone();
    } else {
      cancelHint =
        '窗口即将关闭：已请求取消克隆，正在等待进程退出与临时目录清理完成…';
    }
    return await waitPromise;
  }

  /** 幂等关闭并释放当前持有的流式通道，防止通道计数泄漏 */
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

  /** 关闭当前对话活跃通道并清零引用 */
  function closeActiveChannel(): void {
    const current = activeChannel;
    activeChannel = null;
    closeChannelHandle(current);
  }

  /** 归还打开对话框前的焦点目标 */
  function restorePreviousFocus(): void {
    const target = previousFocusTarget;
    previousFocusTarget = null;
    if (target !== null) {
      target.focus();
    }
  }

  /** 重置一次全新的对话框打开会话状态 */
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
    targetPathEditedByUser = false;
    branch = '';
    authMode = 'foregroundInteractive';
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
  }

  /** 保证对同一次克隆操作至多调用一次 onCloned，仅允许在确认 completed 终态后触发 */
  function emitClonedOnce(
    operationId: string,
    repoId: string,
    worktreePath: string,
  ): void {
    if (disposed || activeOperationId !== operationId) {
      return;
    }
    if (emittedClonedOperationId === operationId) {
      return;
    }
    if (repoId.trim().length === 0 || worktreePath.trim().length === 0) {
      return;
    }
    emittedClonedOperationId = operationId;
    onCloned({
      repoId,
      worktreePath,
      folderId: capturedFolderId,
    });
  }

  /**
   * 严格过滤并应用后端流式 CloneStreamFrame：
   * - 校验帧结构（isCloneStreamFrame）、会话代次、operationId 匹配、seq 严格递增；
   * - 进入终态后立即锁定并释放通道，一切终态后追帧一律丢弃。
   */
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

    if (!isCloneStreamFrame(rawFrame)) {
      return;
    }

    if (rawFrame.operationId !== expectedOperationId) {
      return;
    }

    if (rawFrame.seq <= lastAppliedSeq) {
      return;
    }

    lastAppliedSeq = rawFrame.seq;

    switch (rawFrame.kind) {
      case 'progress': {
        phase = rawFrame.phase;
        percent = rawFrame.percent;
        received = rawFrame.received;
        total = rawFrame.total;
        progressMessage =
          rawFrame.message !== null ? redactCloneText(rawFrame.message) : null;
        break;
      }
      case 'completed': {
        terminalApplied = true;
        status = 'completed';
        cancelling = false;
        cancelHint = null;
        phase = 'Delivering';
        percent = 100;
        cleanupStatus = 'NotNeeded';
        retainedTempPath = null;
        errorMessage = null;
        progressMessage = '克隆完成，正在打开仓库…';
        closeActiveChannel();
        notifyTerminalWaiters(snapshotCloseWaitResult());
        emitClonedOnce(
          expectedOperationId,
          rawFrame.repoId,
          rawFrame.worktreePath,
        );
        break;
      }
      case 'failed': {
        terminalApplied = true;
        status = 'failed';
        cancelling = false;
        cancelHint = null;
        cleanupStatus = rawFrame.cleanupStatus;
        retainedTempPath = rawFrame.retainedTempPath;
        errorMessage = formatCloneError(rawFrame.error);
        progressMessage = null;
        closeActiveChannel();
        notifyTerminalWaiters(snapshotCloseWaitResult());
        break;
      }
      case 'cancelled': {
        terminalApplied = true;
        status = 'cancelled';
        cancelling = false;
        cancelHint = null;
        phase = 'CleaningUp';
        cleanupStatus = rawFrame.cleanupStatus;
        retainedTempPath = rawFrame.retainedTempPath;
        progressMessage = '克隆已取消。';
        closeActiveChannel();
        notifyTerminalWaiters(snapshotCloseWaitResult());
        break;
      }
    }
  }

  /** 校验表单并启动克隆流式任务（进行中禁止重复提交） */
  async function submitClone(): Promise<void> {
    if (disposed || !open || isRunning) {
      return;
    }

    const opIdFactory = generateOperationId ?? defaultGenerateOperationId;
    const operationId = opIdFactory();

    const validationError = validateCloneFormInput({
      remoteUrl,
      targetPath,
      branch,
      authMode,
      operationId,
      checkTargetPath,
    });
    if (validationError !== null) {
      errorMessage = validationError;
      return;
    }

    const trimmedRemoteUrl = remoteUrl.trim();
    const rawTargetPath = targetPath;
    const trimmedBranch = branch.trim();
    const request: CloneRepoRequest = {
      remoteUrl: trimmedRemoteUrl,
      targetPath: rawTargetPath,
      branch: trimmedBranch.length > 0 ? trimmedBranch : null,
      authMode,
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

    let channel: CloneDialogChannelLike | null = null;
    try {
      const channelFactory =
        createChannel ??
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
      const cloneRepoFn = cloneRepo ?? repoClone;
      const response = await cloneRepoFn(request, channel);

      if (
        disposed ||
        capturedSession !== sessionToken ||
        activeOperationId !== operationId
      ) {
        return;
      }

      if (response.operationId !== operationId) {
        return;
      }

      if (!terminalApplied) {
        if (response.terminalKind === 'completed') {
          if (
            response.repoId !== null &&
            response.repoId.trim().length > 0 &&
            response.worktreePath !== null &&
            response.worktreePath.trim().length > 0
          ) {
            terminalApplied = true;
            status = 'completed';
            cancelling = false;
            cancelHint = null;
            phase = 'Delivering';
            percent = 100;
            cleanupStatus = response.cleanupStatus;
            retainedTempPath = response.retainedTempPath;
            errorMessage = null;
            progressMessage = '克隆完成，正在打开仓库…';
            closeActiveChannel();
            notifyTerminalWaiters(snapshotCloseWaitResult());
            emitClonedOnce(
              operationId,
              response.repoId,
              response.worktreePath,
            );
          } else {
            terminalApplied = true;
            status = 'failed';
            cancelling = false;
            cancelHint = null;
            cleanupStatus = response.cleanupStatus;
            retainedTempPath = response.retainedTempPath;
            errorMessage =
              '[Internal] 克隆响应缺少有效的仓库标识或工作区路径，已中止打开。';
            closeActiveChannel();
            notifyTerminalWaiters(snapshotCloseWaitResult());
          }
        } else if (response.terminalKind === 'cancelled') {
          terminalApplied = true;
          status = 'cancelled';
          cancelling = false;
          cancelHint = null;
          phase = 'CleaningUp';
          cleanupStatus = response.cleanupStatus;
          retainedTempPath = response.retainedTempPath;
          progressMessage = '克隆已取消。';
          closeActiveChannel();
          notifyTerminalWaiters(snapshotCloseWaitResult());
        } else {
          terminalApplied = true;
          status = 'failed';
          cancelling = false;
          cancelHint = null;
          cleanupStatus = response.cleanupStatus;
          retainedTempPath = response.retainedTempPath;
          if (errorMessage === null) {
            errorMessage = '克隆失败，请检查远程地址、认证配置或目标目录后重试。';
          }
          progressMessage = null;
          closeActiveChannel();
          notifyTerminalWaiters(snapshotCloseWaitResult());
        }
      }
    } catch (err) {
      if (
        disposed ||
        capturedSession !== sessionToken ||
        activeOperationId !== operationId
      ) {
        return;
      }

      const normalized = sanitizeCloneError(normalizeCommandError(err));
      if (!terminalApplied) {
        terminalApplied = true;
        cancelling = false;
        cancelHint = null;
        if (normalized.code === 'Cancelled') {
          status = 'cancelled';
          phase = 'CleaningUp';
          cleanupStatus = cleanupStatus ?? 'NotNeeded';
          progressMessage = '克隆已取消。';
        } else {
          status = 'failed';
          errorMessage = formatCloneError(normalized);
          progressMessage = null;
          // 若在收到任何流式进度与清理结果前即被入口拒绝（如已有目录），直接回到表单便于修改路径重试
          if (lastAppliedSeq === 0 && cleanupStatus === null) {
            showProgressView = false;
          }
        }
        notifyTerminalWaiters(snapshotCloseWaitResult());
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
  async function handleCancelClone(): Promise<void> {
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

    const cancelCloneFn = cancelClone ?? repoCloneCancel;
    try {
      const resp = await cancelCloneFn({ operationId });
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
    }
  }

  /** 处理关闭请求（按钮 / 遮罩 / Escape）：克隆中拦截关闭并触发取消，非进行中安全关闭并恢复焦点 */
  function handleCloseRequest(): void {
    if (disposed || !open) {
      return;
    }

    if (isRunning) {
      if (!cancelling) {
        void handleCancelClone();
      }
      cancelHint =
        '已请求取消克隆，请等待进程退出与临时目录清理完成后再关闭对话框…';
      return;
    }

    sessionToken += 1;
    closeActiveChannel();
    restorePreviousFocus();
    onClose();
  }

  /** 失败或取消终态下允许返回表单修改参数重试 */
  function handleBackToForm(): void {
    if (isRunning) {
      return;
    }
    showProgressView = false;
    status = 'idle';
    cleanupStatus = null;
    retainedTempPath = null;
    progressMessage = null;
    cancelHint = null;
  }

  function handleFormSubmit(event: SubmitEvent): void {
    event.preventDefault();
    void submitClone();
  }

  function handleSubmitButtonClick(event: MouseEvent): void {
    event.preventDefault();
    void submitClone();
  }

  function handleRemoteUrlInput(nextValue: string): void {
    remoteUrl = nextValue;
    if (
      !targetPathEditedByUser &&
      suggestedTargetPath !== null &&
      suggestedTargetPath.trim().length > 0
    ) {
      targetPath = buildAutoTargetPath(suggestedTargetPath, nextValue);
    }
    if (errorMessage !== null) {
      errorMessage = null;
    }
  }

  function handleTargetPathInput(nextValue: string): void {
    targetPath = nextValue;
    targetPathEditedByUser = true;
    if (errorMessage !== null) {
      errorMessage = null;
    }
  }

  function handleBranchInput(nextValue: string): void {
    branch = nextValue;
    if (errorMessage !== null) {
      errorMessage = null;
    }
  }

  function handleAuthModeChange(nextValue: string): void {
    if (isSyncAuthMode(nextValue)) {
      authMode = nextValue;
      if (errorMessage !== null) {
        errorMessage = null;
      }
    }
  }

  // 组件卸载时彻底释放流式通道、通知关闭协调等待方并作废在途会话
  $effect(() => {
    disposed = false;
    const coordinator: CloneDialogCloseCoordinator = {
      isActive: () => open && isRunning && !terminalApplied,
      cancelAndWaitForTerminal,
    };
    onCloseCoordinatorReady?.(coordinator);
    return () => {
      disposed = true;
      sessionToken += 1;
      closeActiveChannel();
      notifyTerminalWaiters(snapshotCloseWaitResult());
      onCloseCoordinatorReady?.(null);
    };
  });

  // 监测 open 开关切换：打开时捕获原焦点并重置会话，关闭时作废通道并恢复焦点
  $effect(() => {
    const isNowOpen = open;
    if (isNowOpen && !wasOpen) {
      wasOpen = true;
      untrack(() => {
        if (typeof document !== 'undefined' && previousFocusTarget === null) {
          previousFocusTarget = captureRestoreFocusTarget(document.activeElement);
        }
        resetForOpen(suggestedTargetPath, folderId);
      });
    } else if (!isNowOpen && wasOpen) {
      wasOpen = false;
      untrack(() => {
        sessionToken += 1;
        closeActiveChannel();
        notifyTerminalWaiters(snapshotCloseWaitResult());
        restorePreviousFocus();
      });
    }
  });

  // 弹窗打开且处于表单态时聚焦远程地址输入框
  $effect(() => {
    const el = remoteUrlInputEl;
    if (open && !showProgressView && el !== null) {
      untrack(() => {
        el.focus();
      });
    }
  });

  // 打开期间在 window 上监听 Escape，避免在非交互 dialog 容器上挂 onkeydown 产生 a11y 告警
  $effect(() => {
    if (!open || typeof window === 'undefined') {
      return undefined;
    }
    const handleKeyDown = (event: KeyboardEvent): void => {
      if (event.defaultPrevented) {
        return;
      }
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        handleCloseRequest();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => {
      window.removeEventListener('keydown', handleKeyDown);
    };
  });
</script>

{#if open}
  <div class="clone-dialog-layer">
    <button
      type="button"
      class="clone-dialog-backdrop"
      tabindex={-1}
      aria-label="关闭克隆仓库对话框"
      onclick={handleCloseRequest}
    ></button>

    <div
      class="clone-dialog"
      role="dialog"
      aria-modal="true"
      aria-labelledby={titleId}
      aria-describedby={descriptionId}
      data-testid="clone-dialog"
      data-status={status}
      data-focus-scope="global"
    >
      <header class="clone-dialog-header">
        <div class="clone-dialog-heading">
          <h2 id={titleId} class="clone-dialog-title">Clone Repository</h2>
          <p id={descriptionId} class="clone-dialog-subtitle">
            从远程 Git 地址克隆仓库到本地新目录，仅在完整交付后打开。
          </p>
        </div>

        <button
          type="button"
          class="clone-header-close-btn"
          aria-label="关闭克隆对话框"
          onclick={handleCloseRequest}
        >
          Esc
        </button>
      </header>

      <div class="clone-dialog-body">
        {#if errorMessage !== null}
          <div
            class="clone-dialog-error"
            role="alert"
            data-testid="clone-dialog-error"
          >
            {errorMessage}
          </div>
        {/if}

        {#if !showProgressView}
          <form class="clone-dialog-form" onsubmit={handleFormSubmit}>
            <div class="clone-field">
              <label class="clone-label" for={remoteUrlInputId}>
                远程地址
              </label>
              <input
                id={remoteUrlInputId}
                type="text"
                class="clone-input clone-input-mono"
                data-testid="clone-remote-url-input"
                placeholder="https://github.com/org/repo.git、git@host:org/repo.git 或本地路径"
                value={remoteUrl}
                disabled={isRunning}
                {@attach (node) => {
                  remoteUrlInputEl = node;
                  return () => {
                    remoteUrlInputEl = null;
                  };
                }}
                oninput={(event) => handleRemoteUrlInput(event.currentTarget.value)}
              />
            </div>

            <div class="clone-field">
              <label class="clone-label" for={targetPathInputId}>
                目标目录路径
              </label>
              <input
                id={targetPathInputId}
                type="text"
                class="clone-input clone-input-mono"
                data-testid="clone-target-path-input"
                placeholder="/Users/dev/projects/my-repo"
                value={targetPath}
                title={targetPath}
                disabled={isRunning}
                oninput={(event) => handleTargetPathInput(event.currentTarget.value)}
              />
              <span class="clone-field-hint">
                目标目录必须尚不存在；任何已存在的目录或文件（含空目录）都会被安全拒绝且不做任何覆盖。
              </span>
            </div>

            {#if showFolderSelector}
              <div class="clone-field">
                <label class="clone-label" for={folderSelectId}>
                  归属书签分组（可选）
                </label>
                <select
                  id={folderSelectId}
                  class="clone-select"
                  data-testid="clone-folder-select"
                  value={selectedFolderId}
                  disabled={isRunning}
                  onchange={(event) => {
                    selectedFolderId = event.currentTarget.value;
                  }}
                >
                  <option value="">不加入分组（仅记录最近仓库）</option>
                  {#each sortedFolders as folder (folder.id)}
                    <option value={folder.id} selected={selectedFolderId === folder.id}>
                      {folder.name}
                    </option>
                  {/each}
                  {#if selectedFolderId.length > 0 && !sortedFolders.some((f) => f.id === selectedFolderId)}
                    <option value={selectedFolderId} selected={true}>
                      指定分组（{selectedFolderId}）
                    </option>
                  {/if}
                </select>
              </div>
            {/if}

            <div class="clone-field-grid">
              <div class="clone-field">
                <label class="clone-label" for={branchInputId}>
                  分支（可选）
                </label>
                <input
                  id={branchInputId}
                  type="text"
                  class="clone-input clone-input-mono"
                  data-testid="clone-branch-input"
                  placeholder="留空则使用远端默认分支"
                  value={branch}
                  disabled={isRunning}
                  oninput={(event) => handleBranchInput(event.currentTarget.value)}
                />
              </div>

              <div class="clone-field">
                <label class="clone-label" for={authModeSelectId}>
                  认证模式
                </label>
                <select
                  id={authModeSelectId}
                  class="clone-select"
                  data-testid="clone-auth-mode-select"
                  value={authMode}
                  disabled={isRunning}
                  onchange={(event) => handleAuthModeChange(event.currentTarget.value)}
                >
                  <option
                    value="foregroundInteractive"
                    selected={authMode === 'foregroundInteractive'}
                  >
                    前台交互认证（允许凭据与 SSH 提示）
                  </option>
                  <option
                    value="nonInteractive"
                    selected={authMode === 'nonInteractive'}
                  >
                    非交互认证（禁用认证提示）
                  </option>
                </select>
              </div>
            </div>

            <footer class="clone-dialog-footer">
              <button
                type="button"
                class="clone-btn"
                data-testid="clone-close-btn"
                onclick={handleCloseRequest}
              >
                取消
              </button>
              <button
                type="submit"
                class="clone-btn clone-btn-primary"
                data-testid="clone-submit-btn"
                disabled={isRunning}
                onclick={handleSubmitButtonClick}
              >
                开始克隆
              </button>
            </footer>
          </form>
        {:else}
          <CloneProgress
            status={status === 'idle' ? 'running' : status}
            {phase}
            {percent}
            {received}
            {total}
            message={progressMessage}
            targetPath={targetPath}
            remoteUrl={redactedRemoteUrl}
            {cancelling}
            {cancelHint}
            {cleanupStatus}
            {retainedTempPath}
            onCancel={() => void handleCancelClone()}
          />

          <footer class="clone-dialog-footer">
            {#if !isRunning && status !== 'completed'}
              <button
                type="button"
                class="clone-btn"
                onclick={handleBackToForm}
              >
                返回修改
              </button>
            {/if}
            <button
              type="button"
              class="clone-btn"
              data-testid="clone-close-btn"
              onclick={handleCloseRequest}
            >
              {isRunning ? '取消并等待清理…' : '关闭'}
            </button>
          </footer>
        {/if}
      </div>
    </div>
  </div>
{/if}

<style>
  .clone-dialog-layer {
    position: fixed;
    inset: 0;
    z-index: 45;
    display: flex;
    align-items: flex-start;
    justify-content: center;
    padding-top: 8vh;
    padding-inline: var(--space-3);
    box-sizing: border-box;
  }

  .clone-dialog-backdrop {
    position: fixed;
    inset: 0;
    border: none;
    padding: 0;
    margin: 0;
    background: rgba(0, 0, 0, 0.38);
    cursor: default;
  }

  .clone-dialog {
    position: relative;
    z-index: 1;
    width: min(36rem, 100%);
    max-height: 82vh;
    display: flex;
    flex-direction: column;
    background: var(--bg-panel);
    color: var(--text-primary);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    overflow: hidden;
  }

  .clone-dialog-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-3);
    padding: var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .clone-dialog-heading {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
  }

  .clone-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
  }

  .clone-dialog-subtitle {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .clone-header-close-btn {
    flex-shrink: 0;
    padding: var(--space-hairline) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .clone-header-close-btn:hover {
    background: var(--bg-surface-hover);
    color: var(--text-primary);
  }

  .clone-header-close-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .clone-dialog-body {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding: var(--space-3);
    overflow-y: auto;
  }

  .clone-dialog-error {
    padding: var(--space-2) var(--space-3);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
    word-break: break-word;
  }

  .clone-dialog-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
  }

  .clone-field-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(13rem, 1fr));
    gap: var(--space-2);
  }

  .clone-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    min-width: 0;
  }

  .clone-label {
    font-size: var(--font-size-xs);
    font-weight: 500;
    color: var(--text-secondary);
  }

  .clone-field-hint {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .clone-input,
  .clone-select {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
  }

  .clone-input-mono {
    font-family: var(--font-mono);
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .clone-input:focus,
  .clone-select:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .clone-input:disabled,
  .clone-select:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  .clone-dialog-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding-top: var(--space-2);
    border-top: var(--space-hairline) solid var(--border-subtle);
  }

  .clone-btn {
    padding: var(--space-1) var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .clone-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .clone-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .clone-btn:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .clone-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .clone-btn-primary:hover:not(:disabled) {
    background: var(--accent-primary);
    opacity: 0.92;
  }
</style>
