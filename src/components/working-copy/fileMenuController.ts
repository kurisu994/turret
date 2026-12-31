// Working Copy 文件右键菜单异步操作编排与全局关闭监听辅助（Discard 两步流、.gitignore 追加、路径复制、外部编辑器与视口外部交互收口）
import {
  normalizeCommandError,
  repoAppendGitignore,
  repoDiscardFiles,
  repoOpenInEditor,
  repoPrepareDiscardFiles,
  type AppendGitignoreRequest,
  type AppendGitignoreResponse,
  type CommandError,
  type DiscardFilesRequest,
  type DiscardFilesResponse,
  type FileStatusEntry,
  type IgnoreRuleMode,
  type PathValidationPlatform,
  type PrepareDiscardFilesRequest,
  type PrepareDiscardFilesResponse,
  type RepoSnapshot,
} from '$lib/ipc';
import {
  buildFileEntryDiscardFingerprints,
  copyFilePathToClipboard,
  formatAppendGitignoreResponseFeedback,
  formatDiscardFilesResponseFeedback,
  generateFileMenuOperationId,
  isEventInsideFileMenu,
  type ClipboardTextWriter,
  type FileMenuFeedback,
  type PendingFileDiscardConfirm,
} from './fileMenuModel';
import {
  buildAppendGitignoreRequestForEntry,
  type IgnoreTargetKind,
} from './gitignoreRuleModel';

/** 从结构化 CommandError.details 提取写后恢复/重扫失败上下文（与 Rust handle_write_core.rs 契约对齐） */
export function extractFileMenuErrorRecoveryDetails(error: CommandError): {
  readonly needsRecovery: boolean;
  readonly writeSucceeded: boolean;
  readonly refreshFailed: boolean;
  readonly rescanError: string | null;
} {
  if (error.details === null || typeof error.details !== 'object') {
    return {
      needsRecovery: false,
      writeSucceeded: false,
      refreshFailed: false,
      rescanError: null,
    };
  }
  const rawRescanError: unknown = Reflect.get(error.details, 'rescanError');
  const rescanError =
    typeof rawRescanError === 'string' && rawRescanError.trim().length > 0
      ? rawRescanError.trim()
      : null;
  const refreshFailed = Reflect.get(error.details, 'refreshFailed') === true;
  const needsRecovery =
    Reflect.get(error.details, 'needsRecovery') === true ||
    rescanError !== null ||
    refreshFailed;
  const writeSucceeded = Reflect.get(error.details, 'writeSucceeded') === true;
  return {
    needsRecovery,
    writeSucceeded,
    refreshFailed,
    rescanError,
  };
}

/**
 * 将右键菜单或文件列表的 Stage / Unstage 错误转化为结构化中文反馈（R2-P1-04）：
 * - 优先识别后端结构化恢复字段（needsRecovery / writeSucceeded / rescanError / refreshFailed）；
 * - 绝不把“已写成功但重扫失败”误报为普通未写入失败，强制标记 needsRecovery + needsRefresh 触发补偿刷新与恢复锁。
 */
export function formatStageOrUnstageErrorFeedback(
  intent: 'stage' | 'unstage',
  targetLabel: string,
  error: CommandError,
): FileMenuFeedback {
  const actionLabel = intent === 'stage' ? '暂存' : '取消暂存';
  const recovery = extractFileMenuErrorRecoveryDetails(error);

  if (recovery.needsRecovery) {
    if (recovery.writeSucceeded || recovery.refreshFailed) {
      return {
        level: 'warning',
        title: `${actionLabel}已完成，但仓库状态刷新失败`,
        message: `对「${targetLabel}」的${actionLabel}已执行，但写后重扫刷新仓库状态失败：${recovery.rescanError ?? error.message}。`,
        nextStep:
          '正在尝试补偿刷新，恢复完成前已暂停后续写操作，请勿重复提交。',
        needsRefresh: true,
        needsRecovery: true,
        outcomeKind: 'write_succeeded_refresh_failed',
        errorCode: error.code,
      };
    }
    return {
      level: 'error',
      title: `${actionLabel}结果不确定（需刷新恢复）`,
      message: `对「${targetLabel}」执行${actionLabel}后仓库重扫失败，无法确认本次写入是否已落盘：${error.message}${recovery.rescanError ? `（重扫错误：${recovery.rescanError}）` : ''}。`,
      nextStep:
        '请先刷新核对仓库状态，恢复完成前已暂停后续写操作，请勿盲目重复提交。',
      needsRefresh: true,
      needsRecovery: true,
      outcomeKind: 'uncertain_needs_recovery',
      errorCode: error.code,
    };
  }

  if (error.code === 'Cancelled') {
    return {
      level: 'warning',
      title: `${actionLabel}已取消`,
      message: `已取消对「${targetLabel}」的${actionLabel}操作。`,
      nextStep: null,
      needsRefresh: false,
      needsRecovery: false,
      outcomeKind: 'cancelled',
      errorCode: error.code,
    };
  }

  if (error.code === 'ExternalLock') {
    return {
      level: 'error',
      title: '检测到外部 Git 锁文件',
      message: `无法对「${targetLabel}」执行${actionLabel}：${error.message}。请等待外部 Git 进程结束后重试。`,
      nextStep: null,
      needsRefresh: false,
      needsRecovery: false,
      outcomeKind: 'error',
      errorCode: error.code,
    };
  }

  return {
    level: 'error',
    title: intent === 'stage' ? '暂存文件失败' : '取消暂存失败',
    message: `${targetLabel}：${error.message}`,
    nextStep: null,
    needsRefresh: false,
    needsRecovery: false,
    outcomeKind: 'error',
    errorCode: error.code,
  };
}

/** 检查返回体中的版本号是否较请求预期版本发生推进（仅表明本地旧选区可能已过时需刷新，绝不单独作为明确拒写证据，R2-P1-05） */
export function hasCommandErrorVersionAdvancement(
  error: CommandError,
  expectedVersions?: {
    readonly expectedStateVersion: number;
    readonly expectedIndexVersion: number;
  },
): boolean {
  if (expectedVersions === undefined) {
    return false;
  }
  return (
    (typeof error.latestStateVersion === 'number' &&
      error.latestStateVersion > expectedVersions.expectedStateVersion) ||
    (typeof error.latestIndexVersion === 'number' &&
      error.latestIndexVersion > expectedVersions.expectedIndexVersion)
  );
}

/** 识别原子交换校验失败、反向回滚失败或部分替换等写入结果不确定的 I/O 异常（R2-P1-05） */
export function isUncertainPartialReplaceOrRollbackError(
  error: CommandError,
): boolean {
  const msg = error.message ?? '';
  if (
    /SWAP_VERIFY_IO_ERROR|ROLLBACK_FAILED|REPLACE_PARTIAL_FAILURE|SWAP_CONCURRENT_TARGET_CHANGED/.test(
      msg,
    ) ||
    /反向原子换回失败|原子交换已完成但读取校验发生|部分替换异常|已停止回滚并保留双方文件/.test(
      msg,
    )
  ) {
    return true;
  }
  if (error.details !== null && typeof error.details === 'object') {
    if (
      Reflect.get(error.details, 'uncertainOutcome') === true ||
      Reflect.get(error.details, 'rollbackFailed') === true ||
      Reflect.get(error.details, 'partialReplace') === true
    ) {
      return true;
    }
    const rawReason = Reflect.get(error.details, 'reason');
    if (
      typeof rawReason === 'string' &&
      /SWAP_VERIFY_IO_ERROR|ROLLBACK_FAILED|REPLACE_PARTIAL_FAILURE|SWAP_CONCURRENT_TARGET_CHANGED|UncertainOutcome/i.test(
        rawReason,
      )
    ) {
      return true;
    }
  }
  return false;
}

/** 识别单文件移入系统废纸篓失败但已确认原文件未移动的真实业务错误（ConfirmedNotMoved，R2-P1-05） */
export function isTrashConfirmedNotMovedError(error: CommandError): boolean {
  const msg = error.message ?? '';
  if (
    /ConfirmedNotMoved|移入废纸篓失败|原文件未被移动/.test(msg)
  ) {
    return true;
  }
  if (error.details !== null && typeof error.details === 'object') {
    const rawDisposition = Reflect.get(error.details, 'disposition');
    const rawReason = Reflect.get(error.details, 'reason');
    if (
      rawDisposition === 'ConfirmedNotMoved' ||
      rawReason === 'ConfirmedNotMoved'
    ) {
      return true;
    }
  }
  return false;
}

/** 检测结构化 details 中是否存在明确的拒写/版本或凭据过期标记（不以版本推进替代明确拒写证据，R2-P1-05） */
function hasExplicitStructuredStaleTokenOrVersionMismatch(
  error: CommandError,
): boolean {
  if (error.details === null || typeof error.details !== 'object') {
    return false;
  }
  const fields = [
    Reflect.get(error.details, 'reason'),
    Reflect.get(error.details, 'code'),
    Reflect.get(error.details, 'errorKind'),
    Reflect.get(error.details, 'rejectionReason'),
  ];
  return fields.some(
    (value) =>
      typeof value === 'string' &&
      /^(?:VersionMismatch|StaleToken|StaleState|PreparationExpired|TokenExpired|version_mismatch|stale_token|stale_state|preparation_expired)$/i.test(
        value.trim(),
      ),
  );
}

/**
 * 判断 Discard 错误是否具有明确的准备凭据/状态版本过期拒写证据（R2-P1-05）：
 * - 彻底解耦“版本推进”与“明确拒写证据”：绝不因后端强制重扫附带最新版本号就把 ConfirmedNotMoved、GitCliFailed 或不确定 IoError 误报为凭据/版本过期；
 * - 仅凭明确错误码（StaleState）、结构化过期/版本失配字段或 InvalidInput 的明确过期语义判定。
 */
export function isDiscardStaleOrExpiredError(
  error: CommandError,
  expectedVersions?: {
    readonly expectedStateVersion: number;
    readonly expectedIndexVersion: number;
  },
): boolean {
  if (
    isUncertainPartialReplaceOrRollbackError(error) ||
    isTrashConfirmedNotMovedError(error) ||
    error.code === 'GitCliFailed'
  ) {
    return false;
  }
  if (
    error.code === 'StaleState' ||
    hasExplicitStructuredStaleTokenOrVersionMismatch(error)
  ) {
    return true;
  }
  const lower = (error.message ?? '').toLowerCase();
  const matchesExplicitStaleMessage =
    /stale|preparation|凭据|token|version mismatch|版本不匹配|版本已变化|版本已过期|已过期|不再存在/.test(
      lower,
    );
  if (error.code === 'InvalidInput') {
    return (
      hasCommandErrorVersionAdvancement(error, expectedVersions) ||
      matchesExplicitStaleMessage
    );
  }
  return false;
}

/** 将 Discard 准备阶段或执行阶段抛出的异常转化为清晰中文提示（解耦需刷新、明确拒写与写入结果不确定三维度，R2-P1-05） */
export function formatDiscardCommandErrorFeedback(
  stage: 'prepare' | 'execute',
  error: CommandError,
  expectedVersions?: {
    readonly expectedStateVersion: number;
    readonly expectedIndexVersion: number;
  },
): FileMenuFeedback {
  const recovery = extractFileMenuErrorRecoveryDetails(error);
  const versionAdvanced = hasCommandErrorVersionAdvancement(
    error,
    expectedVersions,
  );
  const uncertainIo = isUncertainPartialReplaceOrRollbackError(error);
  const trashConfirmedNotMoved = isTrashConfirmedNotMovedError(error);
  const stale = isDiscardStaleOrExpiredError(error, expectedVersions);
  const stageLabel = stage === 'prepare' ? '准备丢弃更改' : '丢弃本地更改';

  if (recovery.needsRecovery) {
    if (recovery.writeSucceeded || recovery.refreshFailed) {
      return {
        level: 'warning',
        title: '写入已完成，但仓库状态刷新失败',
        message: `${stageLabel}已执行，但写后重扫刷新仓库状态失败：${recovery.rescanError ?? error.message}。`,
        nextStep:
          '需先完成刷新恢复再继续操作，恢复完成前请勿重复提交。',
        needsRefresh: true,
        needsRecovery: true,
        outcomeKind: 'write_succeeded_refresh_failed',
        errorCode: error.code,
      };
    }
    return {
      level: 'error',
      title: `${stageLabel}结果不确定（需刷新恢复）`,
      message: `${stageLabel}发生错误且写后重扫失败，无法确认原操作是否已修改工作区或系统废纸篓：${error.message}${recovery.rescanError ? `（重扫错误：${recovery.rescanError}）` : ''}。`,
      nextStep:
        '请先刷新核对仓库与废纸篓状态，在恢复完成前请勿盲目重复提交。',
      needsRefresh: true,
      needsRecovery: true,
      outcomeKind: 'uncertain_needs_recovery',
      errorCode: error.code,
    };
  }

  if (uncertainIo) {
    return {
      level: 'error',
      title: `${stageLabel}结果不确定（需人工核对）`,
      message: `${stageLabel}期间发生部分替换或回滚异常，无法确认文件最终状态，已保留以下诊断与恢复路径：${error.message}`,
      nextStep:
        '请先依据保留路径人工核对工作区文件并刷新仓库状态，核对完成前请勿直接重试。',
      needsRefresh: true,
      needsRecovery: true,
      outcomeKind: 'uncertain_needs_recovery',
      errorCode: error.code,
    };
  }

  if (error.code === 'Cancelled') {
    return {
      level: 'warning',
      title: `${stageLabel}已取消`,
      message: `已取消${stageLabel}，未对工作区或系统废纸篓做进一步修改。`,
      nextStep: null,
      needsRefresh: stage === 'execute' || versionAdvanced,
      needsRecovery: false,
      outcomeKind: 'cancelled',
      errorCode: error.code,
    };
  }

  if (trashConfirmedNotMoved) {
    return {
      level: 'error',
      title: '移入系统废纸篓失败（原文件已保留）',
      message: `${error.message}`,
      nextStep:
        '已确认原文件未被移动且未永久删除，请检查文件权限或系统废纸篓状态后再决定是否重试。',
      needsRefresh: versionAdvanced,
      needsRecovery: false,
      outcomeKind: 'error',
      errorCode: error.code,
    };
  }

  if (stale) {
    return {
      level: 'warning',
      title:
        stage === 'prepare'
          ? '仓库状态已变化，无法准备丢弃确认'
          : '丢弃确认凭据或仓库版本已过期（已拒绝写入）',
      message: `${error.message}。需要刷新仓库快照后核对最新文件状态。`,
      nextStep: '请待仓库状态刷新完成后，重新右键目标文件执行两步确认。',
      needsRefresh: true,
      needsRecovery: false,
      outcomeKind: 'rejected',
      errorCode: error.code,
    };
  }

  if (error.code === 'ExternalLock') {
    return {
      level: 'error',
      title: '检测到外部 Git 锁文件',
      message: `${stageLabel}失败：${error.message}。请等待外部 Git 进程结束后重试。`,
      nextStep: null,
      needsRefresh: false,
      needsRecovery: false,
      outcomeKind: 'error',
      errorCode: error.code,
    };
  }

  return {
    level: 'error',
    title: `${stageLabel}失败`,
    message: `${stageLabel}失败 [${error.code}]：${error.message}`,
    nextStep:
      stage === 'execute'
        ? '操作未能完成，请先核对错误信息与工作区状态后再决定是否重试。'
        : null,
    needsRefresh: versionAdvanced,
    needsRecovery: false,
    outcomeKind: 'error',
    errorCode: error.code,
  };
}

/** 将追加 `.gitignore` 抛出的异常转化为清晰中文提示（解耦需刷新、明确拒写与部分替换/回滚不确定三维度，R2-P1-05） */
export function formatIgnoreCommandErrorFeedback(
  error: CommandError,
  displayPath: string,
  expectedVersions?: {
    readonly expectedStateVersion: number;
    readonly expectedIndexVersion: number;
  },
): FileMenuFeedback {
  const recovery = extractFileMenuErrorRecoveryDetails(error);
  const versionAdvanced = hasCommandErrorVersionAdvancement(
    error,
    expectedVersions,
  );
  const uncertainIo = isUncertainPartialReplaceOrRollbackError(error);

  if (recovery.needsRecovery) {
    if (recovery.writeSucceeded || recovery.refreshFailed) {
      return {
        level: 'warning',
        title: '已追加 .gitignore，但仓库状态刷新失败',
        message: `为「${displayPath}」写入 .gitignore 已完成，但写后重扫刷新仓库状态失败：${recovery.rescanError ?? error.message}。`,
        nextStep:
          '需先刷新恢复仓库状态，恢复完成前已暂停后续写操作以防重复提交。',
        needsRefresh: true,
        needsRecovery: true,
        outcomeKind: 'write_succeeded_refresh_failed',
        errorCode: error.code,
      };
    }
    return {
      level: 'error',
      title: '添加到 .gitignore 结果不确定（需刷新恢复）',
      message: `为「${displayPath}」追加忽略规则后重扫失败，当前无法确认 .gitignore 是否已写入：${error.message}${recovery.rescanError ? `（重扫错误：${recovery.rescanError}）` : ''}。`,
      nextStep:
        '请先刷新核对仓库状态与 .gitignore 内容，在恢复完成前请勿重复提交。',
      needsRefresh: true,
      needsRecovery: true,
      outcomeKind: 'uncertain_needs_recovery',
      errorCode: error.code,
    };
  }

  // R2-P1-05：SWAP_VERIFY_IO_ERROR / ROLLBACK_FAILED / 部分替换等 IoError 属于写入结果不确定，必须保留恢复路径并进入恢复保护，绝不误判为已安全拒绝并引导重试
  if (uncertainIo) {
    return {
      level: 'error',
      title: '添加到 .gitignore 结果不确定（需人工核对）',
      message: `为「${displayPath}」更新 .gitignore 时发生原子交换校验失败或回滚异常，文件可能已被替换且已保留恢复路径：${error.message}`,
      nextStep:
        '请先按上述保留路径人工核对 .gitignore 文件内容并刷新仓库状态，核对恢复前已暂停后续写操作，请勿直接重试。',
      needsRefresh: true,
      needsRecovery: true,
      outcomeKind: 'uncertain_needs_recovery',
      errorCode: error.code,
    };
  }

  const lower = (error.message ?? '').toLowerCase();
  const isTrackedReject = /已跟踪|已追踪|tracked|移除追踪/.test(lower);
  const isExplicitStale =
    error.code !== 'GitCliFailed' &&
    (error.code === 'StaleState' ||
      hasExplicitStructuredStaleTokenOrVersionMismatch(error) ||
      (error.code === 'InvalidInput' &&
        (versionAdvanced || /过期|stale|已不存在|发生变化|version mismatch|版本不匹配/.test(lower))));

  if (isTrackedReject) {
    return {
      level: 'warning',
      title: '已追踪文件保护（未修改 .gitignore）',
      message: `文件「${displayPath}」已被 Git 追踪，追加 .gitignore 规则不会自动取消追踪，客户端绝不擅自执行 untrack。如需忽略请先手动移除追踪（例如 git rm --cached）。详情：${error.message}`,
      nextStep: '请先手动移除追踪后再添加到 .gitignore。',
      needsRefresh: versionAdvanced,
      needsRecovery: false,
      outcomeKind: 'rejected',
      errorCode: error.code,
    };
  }

  if (isExplicitStale) {
    return {
      level: 'warning',
      title: '文件状态或仓库版本已过期（已拒绝写入）',
      message: `无法将「${displayPath}」添加到 .gitignore：${error.message}。需要刷新仓库快照后重试。`,
      nextStep: null,
      needsRefresh: true,
      needsRecovery: false,
      outcomeKind: 'rejected',
      errorCode: error.code,
    };
  }

  return {
    level: 'error',
    title: '添加到 .gitignore 失败',
    message: `为「${displayPath}」追加忽略规则失败 [${error.code}]：${error.message}`,
    nextStep: null,
    needsRefresh: versionAdvanced,
    needsRecovery: false,
    outcomeKind: 'error',
    errorCode: error.code,
  };
}

/** 执行 Discard 第一步：调用 repoPrepareDiscardFiles（或外部注入处理器）获取确认锚点与绑定版本号 */
export async function runPrepareDiscardStep(params: {
  readonly repoId: string;
  readonly entries: readonly FileStatusEntry[];
  readonly sessionKey?: string;
  readonly capturedStateVersion?: number;
  readonly capturedIndexVersion?: number;
  readonly prepareExecutor?: (
    request: PrepareDiscardFilesRequest,
  ) => Promise<PrepareDiscardFilesResponse>;
}): Promise<
  | { readonly ok: true; readonly pending: PendingFileDiscardConfirm }
  | { readonly ok: false; readonly feedback: FileMenuFeedback }
> {
  const paths = params.entries.map((entry) => entry.repoPath);
  const executor = params.prepareExecutor ?? repoPrepareDiscardFiles;
  try {
    const prepared = await executor({
      repoId: params.repoId,
      paths,
    });
    return {
      ok: true,
      pending: {
        repoId: params.repoId,
        sessionKey: params.sessionKey,
        capturedStateVersion:
          params.capturedStateVersion ?? prepared.stateVersion,
        capturedIndexVersion:
          params.capturedIndexVersion ?? prepared.indexVersion,
        paths,
        entries: [...params.entries],
        entryFingerprints: buildFileEntryDiscardFingerprints(params.entries),
        prepared,
      },
    };
  } catch (err) {
    const normalized = normalizeCommandError(err);
    return {
      ok: false,
      feedback: formatDiscardCommandErrorFeedback(
        'prepare',
        normalized,
        params.capturedStateVersion !== undefined &&
          params.capturedIndexVersion !== undefined
          ? {
              expectedStateVersion: params.capturedStateVersion,
              expectedIndexVersion: params.capturedIndexVersion,
            }
          : undefined,
      ),
    };
  }
}

/** 执行 Discard 第二步：原样回传 expectedTargets（含 preparationToken）与绑定版本号至 repoDiscardFiles */
export async function runConfirmDiscardStep(params: {
  readonly pending: PendingFileDiscardConfirm;
  readonly discardExecutor?: (
    request: DiscardFilesRequest,
  ) => Promise<DiscardFilesResponse>;
  readonly operationId?: string;
}): Promise<
  | {
      readonly ok: true;
      readonly request: DiscardFilesRequest;
      readonly response: DiscardFilesResponse;
      readonly feedback: FileMenuFeedback;
    }
  | {
      readonly ok: false;
      readonly request: DiscardFilesRequest;
      readonly feedback: FileMenuFeedback;
    }
> {
  const request: DiscardFilesRequest = {
    repoId: params.pending.repoId,
    paths: [...params.pending.paths],
    expectedTargets: params.pending.prepared.expectedTargets,
    operationId: params.operationId ?? generateFileMenuOperationId('discard'),
    expectedStateVersion: params.pending.prepared.stateVersion,
    expectedIndexVersion: params.pending.prepared.indexVersion,
  };
  const executor = params.discardExecutor ?? repoDiscardFiles;
  try {
    const response = await executor(request);
    return {
      ok: true,
      request,
      response,
      feedback: formatDiscardFilesResponseFeedback(response),
    };
  } catch (err) {
    const normalized = normalizeCommandError(err);
    return {
      ok: false,
      request,
      feedback: formatDiscardCommandErrorFeedback('execute', normalized, {
        expectedStateVersion: request.expectedStateVersion,
        expectedIndexVersion: request.expectedIndexVersion,
      }),
    };
  }
}

/** 执行添加到 `.gitignore` 操作（先校验已追踪保护、目录类型与精确规则，再调用 repoAppendGitignore 或外部注入处理器） */
export async function runAppendGitignoreAction(params: {
  readonly repoId: string;
  readonly entry: FileStatusEntry;
  readonly mode: IgnoreRuleMode;
  readonly stateVersion: number;
  readonly indexVersion: number;
  readonly isDirectory?: boolean | null;
  readonly targetKind?: IgnoreTargetKind;
  readonly siblingEntries?: readonly FileStatusEntry[];
  readonly pathPlatform?: PathValidationPlatform;
  readonly appendExecutor?: (
    request: AppendGitignoreRequest,
  ) => Promise<AppendGitignoreResponse>;
  readonly operationId?: string;
}): Promise<
  | {
      readonly ok: true;
      readonly request: AppendGitignoreRequest;
      readonly response: AppendGitignoreResponse;
      readonly feedback: FileMenuFeedback;
    }
  | {
      readonly ok: false;
      readonly request?: AppendGitignoreRequest;
      readonly feedback: FileMenuFeedback;
    }
> {
  const built = buildAppendGitignoreRequestForEntry({
    repoId: params.repoId,
    entry: params.entry,
    mode: params.mode,
    operationId: params.operationId ?? generateFileMenuOperationId('gitignore'),
    expectedStateVersion: params.stateVersion,
    expectedIndexVersion: params.indexVersion,
    isDirectory: params.isDirectory,
    targetKind: params.targetKind,
    siblingEntries: params.siblingEntries,
    pathPlatform: params.pathPlatform,
  });

  if (!built.ok) {
    return {
      ok: false,
      feedback: {
        level:
          built.reason === 'tracked_file' ||
          built.reason === 'unknown_target_kind'
            ? 'warning'
            : 'error',
        title:
          built.reason === 'tracked_file'
            ? '已追踪文件保护（未修改 .gitignore）'
            : built.reason === 'unknown_target_kind'
              ? '无法确认目标文件/目录类型（未修改 .gitignore）'
              : '无法生成 .gitignore 规则',
        message: built.message,
        nextStep:
          built.reason === 'tracked_file'
            ? '请先手动移除追踪（如 git rm --cached）后再添加到 .gitignore。'
            : null,
        needsRefresh: false,
        needsRecovery: false,
        outcomeKind: 'rejected',
        errorCode: 'InvalidInput',
      },
    };
  }

  const executor = params.appendExecutor ?? repoAppendGitignore;
  try {
    const response = await executor(built.request);
    return {
      ok: true,
      request: built.request,
      response,
      feedback: formatAppendGitignoreResponseFeedback(response),
    };
  } catch (err) {
    const normalized = normalizeCommandError(err);
    return {
      ok: false,
      request: built.request,
      feedback: formatIgnoreCommandErrorFeedback(
        normalized,
        params.entry.displayPath,
        {
          expectedStateVersion: built.request.expectedStateVersion,
          expectedIndexVersion: built.request.expectedIndexVersion,
        },
      ),
    };
  }
}

/** 执行用外部编辑器打开文件（优先走外部注入 onOpenInEditor，未注入时默认走 repoOpenInEditor IPC） */
export async function runOpenFileInEditorAction(params: {
  readonly repoId: string;
  readonly entry: FileStatusEntry;
  readonly onOpenInEditor?: (repoPath: string) => void | Promise<void>;
}): Promise<{
  readonly ok: boolean;
  readonly feedback: FileMenuFeedback | null;
}> {
  try {
    if (params.onOpenInEditor) {
      await params.onOpenInEditor(params.entry.repoPath);
    } else {
      const res = await repoOpenInEditor({
        repoId: params.repoId,
        path: params.entry.repoPath,
      });
      if (!res.opened) {
        throw {
          code: 'IoError',
          message: '系统外部编辑器未能打开目标文件，请重试。',
          retryable: true,
        };
      }
    }
    return { ok: true, feedback: null };
  } catch (err) {
    const normalized = normalizeCommandError(err);
    return {
      ok: false,
      feedback: {
        level: 'error',
        title: '用外部编辑器打开失败',
        message: `无法在外部编辑器中打开「${params.entry.displayPath}」[${normalized.code}]：${normalized.message}`,
        nextStep: '请检查文件是否仍存在于工作区及系统默认编辑器关联配置。',
        needsRefresh: false,
        errorCode: normalized.code,
      },
    };
  }
}

/** 执行复制相对或绝对路径至剪贴板 */
export async function runCopyFilePathAction(params: {
  readonly entry: FileStatusEntry;
  readonly kind: 'relative' | 'absolute';
  readonly worktreePath?: string | null;
  readonly writeClipboardText?: ClipboardTextWriter;
}): Promise<{
  readonly ok: boolean;
  readonly copiedText: string | null;
  readonly feedback: FileMenuFeedback;
}> {
  return await copyFilePathToClipboard(params);
}

/** 挂载文件右键菜单的窗口级关闭监听器（Escape、外部点击/右键、外部滚动与窗口失焦） */
export function attachFileMenuDismissListeners(params: {
  readonly getMenuElement: () => HTMLDivElement | null;
  readonly onClose: (restoreFocus: boolean) => void;
}): () => void {
  if (
    typeof window === 'undefined' ||
    typeof window.addEventListener !== 'function'
  ) {
    return () => {};
  }

  const handleKeyDown = (event: KeyboardEvent): void => {
    if (event.key === 'Escape') {
      event.preventDefault?.();
      params.onClose(true);
    }
  };

  const handleOutsideInteraction = (event: Event): void => {
    if (!isEventInsideFileMenu(event, params.getMenuElement())) {
      params.onClose(false);
    }
  };

  const handleWindowScroll = (event: Event): void => {
    // 菜单自身内部滚动不关闭菜单；外部列表或容器滚动立即关闭
    if (!isEventInsideFileMenu(event, params.getMenuElement())) {
      params.onClose(false);
    }
  };

  const handleWindowBlur = (): void => {
    params.onClose(false);
  };

  window.addEventListener('keydown', handleKeyDown);
  window.addEventListener('mousedown', handleOutsideInteraction);
  window.addEventListener('pointerdown', handleOutsideInteraction);
  window.addEventListener('contextmenu', handleOutsideInteraction, true);
  window.addEventListener('scroll', handleWindowScroll, true);
  window.addEventListener('blur', handleWindowBlur);

  return () => {
    window.removeEventListener('keydown', handleKeyDown);
    window.removeEventListener('mousedown', handleOutsideInteraction);
    window.removeEventListener('pointerdown', handleOutsideInteraction);
    window.removeEventListener('contextmenu', handleOutsideInteraction, true);
    window.removeEventListener('scroll', handleWindowScroll, true);
    window.removeEventListener('blur', handleWindowBlur);
  };
}

/** 应用 Discard 或 Ignore 返回的最新快照（若有） */
export function extractMenuOperationSnapshot(
  response: DiscardFilesResponse | AppendGitignoreResponse | null | undefined,
): RepoSnapshot | null {
  if (response && typeof response === 'object' && 'snapshot' in response) {
    return response.snapshot ?? null;
  }
  return null;
}
