// Working Copy 文件右键菜单纯模型：菜单动作构建（不含 Reveal）、视口边界钳位定位、键盘导航、路径复制与 Discard/Ignore 反馈格式化
import {
  detectHostPathPlatform,
  type AllowedActions,
  type AppendGitignoreResponse,
  type CommandErrorCode,
  type DiscardFilesResponse,
  type DiscardTargetKind,
  type FileStatusEntry,
  type IgnoreRuleMode,
  type PathValidationPlatform,
  type PrepareDiscardFilesResponse,
} from '$lib/ipc';
import {
  isConflictedEntry,
  isStagedStatus,
  isUnstagedStatus,
} from './fileListModel';
import {
  decodeRepoPathToUtf8,
  evaluateIgnoreRuleOptions,
  isIndexDeletedWithUntrackedWorktree,
  isWorktreeUntrackedEntry,
  type IgnoreRuleEvaluation,
  type IgnoreTargetKind,
} from './gitignoreRuleModel';

/** 工作副本文件右键菜单动作 ID（M1.2 Wave 2B 明确不含 Reveal） */
export type FileContextMenuActionId =
  | 'stage'
  | 'unstage'
  | 'discard'
  | 'ignore_exact'
  | 'ignore_extension'
  | 'ignore_directory'
  | 'copy_relative_path'
  | 'copy_absolute_path'
  | 'open_in_editor';

/** 菜单视觉分组标识 */
export type FileContextMenuGroup = 'stage' | 'discard' | 'ignore' | 'utility';

/** 文件右键菜单打开态载荷（绑定当次打开的不可变令牌、仓库会话、双版本与目标条目指纹，防旧监听器跨目标错派，R3-P1-01） */
export interface FileContextMenuState {
  readonly menuToken?: string;
  readonly repoId?: string | null;
  readonly sessionKey?: string;
  readonly stateVersion?: number;
  readonly indexVersion?: number;
  readonly entryFingerprint?: string;
  readonly entry: FileStatusEntry;
  readonly triggerRowId: string;
  readonly clientX: number;
  readonly clientY: number;
}

/** 文件右键菜单项触发时显式携带的当次打开不可变上下文（R3-P1-01） */
export interface FileMenuInvocationContext {
  readonly menuToken: string;
  readonly contextMenu: FileContextMenuState;
}

/** 单条文件右键菜单项视图模型 */
export interface FileContextMenuItem {
  readonly id: FileContextMenuActionId;
  readonly group: FileContextMenuGroup;
  readonly label: string;
  readonly description: string | null;
  readonly disabled: boolean;
  readonly disabledReason: string | null;
  readonly destructive?: boolean;
  readonly ignoreMode?: IgnoreRuleMode;
  readonly expectedRule?: string | null;
}

/** 文件右键菜单完整构建模型 */
export interface FileContextMenuModel {
  readonly items: readonly FileContextMenuItem[];
  readonly ignoreEvaluation: IgnoreRuleEvaluation;
}

/** 文件右键菜单操作结果终态分类（严格区分明确拒写、写后刷新失败、结果不确定需恢复与部分失败） */
export type FileMenuOutcomeKind =
  | 'success'
  | 'info'
  | 'rejected'
  | 'write_succeeded_refresh_failed'
  | 'uncertain_needs_recovery'
  | 'partial_failure'
  | 'cancelled'
  | 'error';

/** 文件右键菜单操作结果中文反馈载荷 */
export interface FileMenuFeedback {
  readonly level: 'success' | 'info' | 'warning' | 'error';
  readonly title: string;
  readonly message: string;
  readonly nextStep?: string | null;
  readonly needsRefresh?: boolean;
  readonly needsRecovery?: boolean;
  readonly outcomeKind?: FileMenuOutcomeKind;
  readonly errorCode?: CommandErrorCode | null;
  readonly repoId?: string | null;
  /** 发起该菜单异步操作时捕获的仓库选择代次，供主壳过滤卸载或 A→B→A 回切后的迟到反馈（R2-P1-02） */
  readonly selectionGeneration?: number | null;
}

/** 待二次确认的 Discard Local Changes 会话状态（严格绑定发起时的不可变令牌、仓库代次、双版本、目标快照摘要与 Prepare 凭据，R3-P1-01） */
export interface PendingFileDiscardConfirm {
  readonly confirmToken?: string;
  readonly repoId: string;
  readonly sessionKey?: string;
  readonly capturedStateVersion: number;
  readonly capturedIndexVersion: number;
  readonly paths: readonly string[];
  readonly entries: readonly FileStatusEntry[];
  readonly entryFingerprints: Readonly<Record<string, string>>;
  readonly prepared: PrepareDiscardFilesResponse;
}

/** 核验两份 PendingFileDiscardConfirm 是否属于同一次打开的完全一致目标、版本与准备凭据（R3-P1-01） */
export function isSamePendingFileDiscardConfirm(
  expected: PendingFileDiscardConfirm,
  actual: PendingFileDiscardConfirm | null,
): boolean {
  if (actual === null) {
    return false;
  }
  if (
    expected.confirmToken === undefined ||
    expected.confirmToken.length === 0 ||
    expected.confirmToken !== actual.confirmToken
  ) {
    return false;
  }
  if (
    expected.repoId !== actual.repoId ||
    expected.sessionKey !== actual.sessionKey ||
    expected.capturedStateVersion !== actual.capturedStateVersion ||
    expected.capturedIndexVersion !== actual.capturedIndexVersion ||
    expected.prepared.repoId !== actual.prepared.repoId ||
    expected.prepared.stateVersion !== actual.prepared.stateVersion ||
    expected.prepared.indexVersion !== actual.prepared.indexVersion
  ) {
    return false;
  }
  if (
    expected.paths.length !== actual.paths.length ||
    !expected.paths.every((path, idx) => path === actual.paths[idx])
  ) {
    return false;
  }
  if (
    expected.prepared.expectedTargets.length !==
      actual.prepared.expectedTargets.length
  ) {
    return false;
  }
  return expected.prepared.expectedTargets.every((target, idx) => {
    const other = actual.prepared.expectedTargets[idx];
    return (
      other !== undefined &&
      target.repoPath === other.repoPath &&
      target.kind === other.kind &&
      target.preparationToken === other.preparationToken
    );
  });
}

/** Discard 目标风险分类 */
export type FileDiscardClassification =
  | 'tracked_restore'
  | 'untracked_trash'
  | 'index_deleted_untracked_trash';

/** Discard 确认弹框中的单条目标分类展示项 */
export interface FileDiscardTargetViewItem {
  readonly repoPath: string;
  readonly displayPath: string;
  readonly kind: DiscardTargetKind;
  readonly kindLabel: string;
  readonly isUntracked: boolean;
  readonly discardClassification: FileDiscardClassification;
  readonly actionSummary: string;
  readonly recoverableHint: string;
  readonly mixedStateNote: string | null;
}

/** 菜单视口边界钳位配置 */
export interface FileMenuPositionOptions {
  readonly items?: readonly FileContextMenuItem[];
  readonly hasTrackedIgnoreNotice?: boolean;
  readonly measuredWidth?: number | null;
  readonly measuredHeight?: number | null;
  readonly viewportWidth?: number;
  readonly viewportHeight?: number;
  readonly margin?: number;
}

/** 菜单定位计算结果 */
export interface FileMenuPosition {
  readonly left: number;
  readonly top: number;
  readonly width: number;
  readonly height: number;
  readonly flippedX: boolean;
  readonly flippedY: boolean;
}

/** 自定义剪贴板写入器签名（测试可注入） */
export type ClipboardTextWriter = (text: string) => Promise<void> | void;

const NARROW_VIEWPORT_BREAKPOINT = 960;
const DEFAULT_MENU_WIDTH_REGULAR = 280;
const DEFAULT_MENU_WIDTH_NARROW = 244;
const DEFAULT_MENU_HEIGHT_FALLBACK = 360;
const DEFAULT_VIEWPORT_MARGIN = 8;

let fileMenuOperationSeq = 0;

/** 生成唯一文件菜单写操作 ID（Discard / Ignore 共用） */
export function generateFileMenuOperationId(prefix: string): string {
  fileMenuOperationSeq += 1;
  const maybeCrypto = globalThis.crypto;
  if (maybeCrypto && typeof maybeCrypto.randomUUID === 'function') {
    return `${prefix}-${fileMenuOperationSeq}-${maybeCrypto.randomUUID()}`;
  }
  const randomPart = Math.random().toString(36).slice(2, 10);
  return `${prefix}-${Date.now()}-${fileMenuOperationSeq}-${randomPart}`;
}

/** 生成单个文件条目的状态指纹（用于校验 Prepare→Confirm 期间目标状态未发生漂移） */
export function buildFileEntryDiscardFingerprint(
  entry: FileStatusEntry,
): string {
  return `${entry.repoPath}|${entry.indexStatus}|${entry.worktreeStatus}|${entry.oldPath ?? ''}|${entry.isConflicted ? '1' : '0'}`;
}

/** 构造文件列表的状态指纹映射表 */
export function buildFileEntryDiscardFingerprints(
  entries: readonly FileStatusEntry[],
): Readonly<Record<string, string>> {
  const map: Record<string, string> = {};
  for (const entry of entries) {
    map[entry.repoPath] = buildFileEntryDiscardFingerprint(entry);
  }
  return map;
}

/**
 * 校验 Prepare 返回结果与发起时界面快照、当前最新界面快照是否完全一致（P1-W2B-02）：
 * - 任一版本漂移（点击到 Prepare 期间后端版本已推进）、目标集合失配、目标文件消失/状态变化或目标类型与后端不符，
 *   均立即拒绝打开确认框并作废旧凭据，绝不把旧文件状态说明与新版本凭据混用发送。
 */
export function validatePreparedDiscardConsistency(params: {
  readonly repoId: string;
  readonly capturedStateVersion: number;
  readonly capturedIndexVersion: number;
  readonly capturedEntries: readonly FileStatusEntry[];
  readonly currentStateVersion: number;
  readonly currentIndexVersion: number;
  readonly currentFiles: readonly FileStatusEntry[];
  readonly prepared: PrepareDiscardFilesResponse;
}): { readonly ok: true } | { readonly ok: false; readonly reason: string } {
  const {
    repoId,
    capturedStateVersion,
    capturedIndexVersion,
    capturedEntries,
    currentStateVersion,
    currentIndexVersion,
    currentFiles,
    prepared,
  } = params;

  if (prepared.repoId !== repoId) {
    return {
      ok: false,
      reason: '准备确认数据的目标仓库与当前仓库不一致，已作废旧凭据。',
    };
  }

  if (
    currentStateVersion !== capturedStateVersion ||
    currentIndexVersion !== capturedIndexVersion
  ) {
    return {
      ok: false,
      reason: `准备确认期间界面仓库版本已从 state v${capturedStateVersion}/index v${capturedIndexVersion} 变更为 state v${currentStateVersion}/index v${currentIndexVersion}，已作废旧凭据，请核对最新状态后重新确认。`,
    };
  }

  if (
    prepared.stateVersion !== capturedStateVersion ||
    prepared.indexVersion !== capturedIndexVersion
  ) {
    return {
      ok: false,
      reason: `后端准备凭据版本（state v${prepared.stateVersion}/index v${prepared.indexVersion}）与点击时的界面快照版本（state v${capturedStateVersion}/index v${capturedIndexVersion}）不一致，已作废旧凭据并拒绝混用旧文件状态。`,
    };
  }

  if (prepared.expectedTargets.length !== capturedEntries.length) {
    return {
      ok: false,
      reason: '后端准备返回的丢弃目标数量与所选文件不一致，已作废旧凭据，请刷新后重新确认。',
    };
  }

  const currentByPath = new Map<string, FileStatusEntry>();
  for (const file of currentFiles) {
    currentByPath.set(file.repoPath, file);
  }
  const targetByPath = new Map(
    prepared.expectedTargets.map((target) => [target.repoPath, target]),
  );

  for (const captured of capturedEntries) {
    const target = targetByPath.get(captured.repoPath);
    if (!target) {
      return {
        ok: false,
        reason: `后端准备结果缺少目标文件「${captured.displayPath}」，已作废旧凭据，请刷新后重新确认。`,
      };
    }

    const currentEntry = currentByPath.get(captured.repoPath);
    if (
      !currentEntry ||
      buildFileEntryDiscardFingerprint(currentEntry) !==
        buildFileEntryDiscardFingerprint(captured)
    ) {
      return {
        ok: false,
        reason: `目标文件「${captured.displayPath}」在准备确认期间状态已发生变化或已不存在，已作废旧凭据，请刷新后重新确认。`,
      };
    }

    const untrackedInUi = isWorktreeUntrackedEntry(captured);
    if (untrackedInUi && target.kind === 'Missing') {
      return {
        ok: false,
        reason: `未跟踪文件「${captured.displayPath}」在准备确认时已不存在，已作废旧凭据，请刷新后重新确认。`,
      };
    }
    if (!untrackedInUi && target.kind === 'Directory') {
      return {
        ok: false,
        reason: `已追踪路径「${captured.displayPath}」在工作区中已变为目录，与界面状态不一致，已作废旧凭据。`,
      };
    }
    if (
      !untrackedInUi &&
      captured.worktreeStatus !== 'Deleted' &&
      target.kind === 'Missing'
    ) {
      return {
        ok: false,
        reason: `已追踪文件「${captured.displayPath}」在工作区中已缺失，与点击时界面状态不一致，已作废旧凭据，请刷新后重新确认。`,
      };
    }
  }

  return { ok: true };
}

/** 核验已打开的待确认 Discard 会话是否仍与当前仓库、代次、双版本及目标文件状态完全一致 */
export function validatePendingDiscardBeforeConfirm(params: {
  readonly pending: PendingFileDiscardConfirm;
  readonly currentRepoId: string | null;
  readonly currentSessionKey?: string;
  readonly currentStateVersion: number;
  readonly currentIndexVersion: number;
  readonly currentFiles: readonly FileStatusEntry[];
}): { readonly ok: true } | { readonly ok: false; readonly reason: string } {
  const {
    pending,
    currentRepoId,
    currentSessionKey,
    currentStateVersion,
    currentIndexVersion,
    currentFiles,
  } = params;

  if (currentRepoId !== pending.repoId) {
    return {
      ok: false,
      reason: '当前活动仓库已切换，已作废旧仓库的丢弃确认凭据。',
    };
  }
  if (
    pending.sessionKey !== undefined &&
    currentSessionKey !== undefined &&
    pending.sessionKey !== currentSessionKey
  ) {
    return {
      ok: false,
      reason: '仓库会话已更新，已作废旧会话的丢弃确认凭据。',
    };
  }
  if (
    currentStateVersion !== pending.capturedStateVersion ||
    currentIndexVersion !== pending.capturedIndexVersion ||
    currentStateVersion !== pending.prepared.stateVersion ||
    currentIndexVersion !== pending.prepared.indexVersion
  ) {
    return {
      ok: false,
      reason: `仓库版本已变更（当前 state v${currentStateVersion}/index v${currentIndexVersion}，凭据锁定 state v${pending.prepared.stateVersion}/index v${pending.prepared.indexVersion}），已作废旧确认凭据，请重新确认。`,
    };
  }

  const currentByPath = new Map<string, FileStatusEntry>();
  for (const file of currentFiles) {
    currentByPath.set(file.repoPath, file);
  }
  for (const entry of pending.entries) {
    const current = currentByPath.get(entry.repoPath);
    const expectedFp =
      pending.entryFingerprints[entry.repoPath] ??
      buildFileEntryDiscardFingerprint(entry);
    if (
      !current ||
      buildFileEntryDiscardFingerprint(current) !== expectedFp
    ) {
      return {
        ok: false,
        reason: `目标文件「${entry.displayPath}」已从变更列表消失或状态发生变化，已作废旧确认凭据，请重新确认。`,
      };
    }
  }

  return { ok: true };
}

/**
 * 解析单个文件条目的无损相对路径与绝对路径（P2-W2B-04）：
 * - 完整保留合法首尾空格（不调用 `.trim()` 破坏 `" a.log "` 或 `gitraw:20`）；
 * - 非 UTF-8 原始字节路径明确标记不可无损复制，绝不静默回退到有损显示文本；
 * - 按真实宿主平台语义拼接绝对路径，绝不因 POSIX 路径含字面反斜杠误判 Windows。
 */
export function resolveFileMenuCopyPaths(
  entry: FileStatusEntry,
  worktreePath: string | null | undefined,
  pathPlatform: PathValidationPlatform = detectHostPathPlatform(),
): {
  readonly relativePath: string | null;
  readonly absolutePath: string | null;
  readonly relativeDisabledReason: string | null;
  readonly absoluteDisabledReason: string | null;
} {
  const decoded = decodeRepoPathToUtf8(entry.repoPath);
  if (!decoded.ok) {
    const reason =
      '该文件路径包含非 UTF-8 原始字节或非法编码，无法无损复制为纯文本路径。';
    return {
      relativePath: null,
      absolutePath: null,
      relativeDisabledReason: reason,
      absoluteDisabledReason: reason,
    };
  }

  const relativePath = decoded.path;
  if (relativePath.length === 0 || relativePath.includes('\0')) {
    return {
      relativePath: null,
      absolutePath: null,
      relativeDisabledReason: '当前文件路径无效，无法复制。',
      absoluteDisabledReason: '当前文件路径无效，无法复制。',
    };
  }

  if (
    typeof worktreePath !== 'string' ||
    worktreePath.length === 0 ||
    worktreePath.includes('\0')
  ) {
    return {
      relativePath,
      absolutePath: null,
      relativeDisabledReason: null,
      absoluteDisabledReason: '无法解析仓库根目录，暂不可复制绝对路径。',
    };
  }

  const hasExplicitWindowsRoot =
    /^[A-Za-z]:[\\/]/.test(worktreePath) || worktreePath.startsWith('\\\\');
  const useWindowsSep = pathPlatform === 'windows' || hasExplicitWindowsRoot;

  if (useWindowsSep) {
    const strippedRoot = worktreePath.replace(/[\\/]+$/, '');
    const joinedRelative = relativePath
      .replace(/\//g, '\\')
      .replace(/^\\+/, '');
    const absolutePath =
      strippedRoot.length > 0
        ? `${strippedRoot}\\${joinedRelative}`
        : `\\${joinedRelative}`;
    return {
      relativePath,
      absolutePath,
      relativeDisabledReason: null,
      absoluteDisabledReason: null,
    };
  }

  // POSIX：仅按 `/` 分隔拼接，完整保留根目录与文件名中的字面反斜杠及合法首尾空格
  const isPosixRootOnly = /^\/+$/.test(worktreePath);
  const strippedRoot = isPosixRootOnly
    ? ''
    : worktreePath.replace(/\/+$/, '');
  const joinedRelative = relativePath.replace(/^\/+/, '');
  const absolutePath = `${strippedRoot}/${joinedRelative}`;

  return {
    relativePath,
    absolutePath,
    relativeDisabledReason: null,
    absoluteDisabledReason: null,
  };
}

/** 判断文件是否可从工作区用外部编辑器打开（工作区已删除的文件禁止打开） */
export function isFileDeletedInWorktree(entry: FileStatusEntry): boolean {
  return (
    entry.worktreeStatus === 'Deleted' ||
    (entry.indexStatus === 'Deleted' && entry.worktreeStatus === 'Unmodified')
  );
}

/** 构造工作副本文件右键菜单全部动作项（严格不含 Reveal 项） */
export function buildFileContextMenuModel(params: {
  readonly entry: FileStatusEntry;
  readonly hasActiveRepo: boolean;
  readonly isBusy: boolean;
  readonly isPending: boolean;
  readonly allowedActions?: AllowedActions;
  readonly worktreePath?: string | null;
  readonly hasStageHandler: boolean;
  readonly hasUnstageHandler: boolean;
  readonly hasDiscardHandler: boolean;
  readonly hasIgnoreHandler: boolean;
  readonly hasOpenInEditorHandler: boolean;
  readonly pathPlatform?: PathValidationPlatform;
  readonly isDirectory?: boolean | null;
  readonly targetKind?: IgnoreTargetKind;
  readonly siblingEntries?: readonly FileStatusEntry[];
  readonly isEditorOpening?: boolean;
  readonly pendingEditorPath?: string | null;
  readonly needsRecovery?: boolean;
  readonly recoveryReason?: string | null;
}): FileContextMenuModel {
  const { entry, hasActiveRepo, isBusy, isPending, allowedActions } = params;
  const conflicted = isConflictedEntry(entry);
  const hasStaged = !conflicted && isStagedStatus(entry.indexStatus);
  const hasUnstaged = conflicted || isUnstagedStatus(entry.worktreeStatus);
  const isWorktreeUntracked = isWorktreeUntrackedEntry(entry);
  const isMixedDeletedUntracked = isIndexDeletedWithUntrackedWorktree(entry);
  const recoveryBlocked = params.needsRecovery === true;
  const recoveryBlockedMessage =
    typeof params.recoveryReason === 'string' &&
    params.recoveryReason.trim().length > 0
      ? params.recoveryReason.trim()
      : '仓库状态待刷新恢复，请先刷新核对后再执行写操作';
  const copyPaths = resolveFileMenuCopyPaths(
    entry,
    params.worktreePath,
    params.pathPlatform,
  );
  const ignoreEvaluation = evaluateIgnoreRuleOptions(entry, {
    isDirectory: params.isDirectory,
    targetKind: params.targetKind,
    siblingEntries: params.siblingEntries,
    pathPlatform: params.pathPlatform,
  });

  const items: FileContextMenuItem[] = [];

  // 1. 暂存 / 取消暂存（按文件当前状态匹配对应动作）
  if (hasUnstaged) {
    const stageLabel = conflicted
      ? '标记已解决并暂存'
      : hasStaged
        ? '暂存剩余更改'
        : '暂存更改';
    let disabled = false;
    let disabledReason: string | null = null;
    if (!hasActiveRepo) {
      disabled = true;
      disabledReason = '当前无活动仓库';
    } else if (recoveryBlocked) {
      disabled = true;
      disabledReason = recoveryBlockedMessage;
    } else if (isBusy || isPending) {
      disabled = true;
      disabledReason = '当前正在执行仓库操作，请稍候';
    } else if (allowedActions && !allowedActions.canStage) {
      disabled = true;
      disabledReason = '当前仓库状态不允许暂存操作';
    } else if (!params.hasStageHandler) {
      disabled = true;
      disabledReason = '未绑定暂存处理器';
    }
    items.push({
      id: 'stage',
      group: 'stage',
      label: stageLabel,
      description: null,
      disabled,
      disabledReason,
    });
  }

  if (hasStaged) {
    let disabled = false;
    let disabledReason: string | null = null;
    if (!hasActiveRepo) {
      disabled = true;
      disabledReason = '当前无活动仓库';
    } else if (recoveryBlocked) {
      disabled = true;
      disabledReason = recoveryBlockedMessage;
    } else if (isBusy || isPending) {
      disabled = true;
      disabledReason = '当前正在执行仓库操作，请稍候';
    } else if (allowedActions && !allowedActions.canUnstage) {
      disabled = true;
      disabledReason = '当前仓库状态不允许取消暂存操作';
    } else if (!params.hasUnstageHandler) {
      disabled = true;
      disabledReason = '未绑定取消暂存处理器';
    }
    items.push({
      id: 'unstage',
      group: 'stage',
      label: '取消暂存',
      description: null,
      disabled,
      disabledReason,
    });
  }

  // 2. 丢弃本地更改（严格两步流；准确区分已追踪还原、未跟踪移入废纸篓与 Deleted/Untracked 混合态）
  {
    let disabled = false;
    let disabledReason: string | null = null;
    const description = isMixedDeletedUntracked
      ? '工作区未跟踪副本移入系统废纸篓（保留暂存区已移除追踪状态）'
      : isWorktreeUntracked
        ? '移入系统废纸篓（非永久删除，可恢复）'
        : '还原工作区修改至暂存区 / HEAD 状态';
    if (!hasActiveRepo) {
      disabled = true;
      disabledReason = '当前无活动仓库';
    } else if (recoveryBlocked) {
      disabled = true;
      disabledReason = recoveryBlockedMessage;
    } else if (isBusy || isPending) {
      disabled = true;
      disabledReason = '当前正在执行仓库操作，请稍候';
    } else if (conflicted) {
      disabled = true;
      disabledReason = '冲突文件禁止直接丢弃本地更改，请先解决冲突或中止当前操作';
    } else if (entry.worktreeStatus === 'Unmodified') {
      disabled = true;
      disabledReason =
        '该文件仅有已暂存改动，没有可丢弃的工作区本地更改；如需撤回请先取消暂存';
    } else if (!params.hasDiscardHandler) {
      disabled = true;
      disabledReason = '未绑定丢弃更改处理器';
    }
    items.push({
      id: 'discard',
      group: 'discard',
      label: '丢弃本地更改…',
      description: disabled ? null : description,
      disabled,
      disabledReason,
      destructive: true,
    });
  }

  // 3. 添加到 .gitignore（精确路径 / 同扩展名 / 所在目录）
  const ignoreEntries: Array<{
    readonly id: 'ignore_exact' | 'ignore_extension' | 'ignore_directory';
    readonly mode: IgnoreRuleMode;
  }> = [
    { id: 'ignore_exact', mode: 'ExactPath' },
    { id: 'ignore_extension', mode: 'Extension' },
    { id: 'ignore_directory', mode: 'Directory' },
  ];

  for (const spec of ignoreEntries) {
    const opt = ignoreEvaluation.options[spec.mode];
    let disabled = !opt.available;
    let disabledReason = opt.disabledReason;
    if (!disabled) {
      if (!hasActiveRepo) {
        disabled = true;
        disabledReason = '当前无活动仓库';
      } else if (recoveryBlocked) {
        disabled = true;
        disabledReason = recoveryBlockedMessage;
      } else if (isBusy || isPending) {
        disabled = true;
        disabledReason = '当前正在执行仓库操作，请稍候';
      } else if (!params.hasIgnoreHandler) {
        disabled = true;
        disabledReason = '未绑定忽略规则处理器';
      }
    }

    items.push({
      id: spec.id,
      group: 'ignore',
      label: `添加到 .gitignore：${opt.label}`,
      description: !disabled && opt.expectedRule ? `规则：${opt.expectedRule}` : null,
      disabled,
      disabledReason,
      ignoreMode: spec.mode,
      expectedRule: opt.expectedRule,
    });
  }

  // 4. 复制相对路径 / 复制绝对路径
  items.push({
    id: 'copy_relative_path',
    group: 'utility',
    label: '复制相对路径',
    description: copyPaths.relativePath,
    disabled: copyPaths.relativePath === null,
    disabledReason:
      copyPaths.relativePath === null
        ? (copyPaths.relativeDisabledReason ?? '当前文件路径无效，无法复制')
        : null,
  });

  items.push({
    id: 'copy_absolute_path',
    group: 'utility',
    label: '复制绝对路径',
    description: copyPaths.absolutePath,
    disabled: copyPaths.absolutePath === null,
    disabledReason:
      copyPaths.absolutePath === null
        ? (copyPaths.absoluteDisabledReason ?? '无法解析仓库根目录，暂不可复制绝对路径')
        : null,
  });

  // 5. 用外部编辑器打开（复用 pendingEditorPath / isEditorOpening 防重入；不提供 Reveal 项）
  {
    const deleted = isFileDeletedInWorktree(entry);
    const openingThisEntry =
      params.pendingEditorPath !== undefined &&
      params.pendingEditorPath !== null &&
      params.pendingEditorPath === entry.repoPath;
    const editorOpening =
      params.isEditorOpening === true ||
      (params.pendingEditorPath !== undefined &&
        params.pendingEditorPath !== null);
    let label = '用外部编辑器打开';
    let disabled = false;
    let disabledReason: string | null = null;
    if (!hasActiveRepo) {
      disabled = true;
      disabledReason = '当前无活动仓库';
    } else if (editorOpening) {
      disabled = true;
      if (openingThisEntry) {
        label = '用外部编辑器打开（正在打开…）';
        disabledReason = '正在打开当前文件，请稍候';
      } else {
        disabledReason = '外部编辑器正在打开其他文件，请稍候';
      }
    } else if (isBusy || isPending) {
      disabled = true;
      disabledReason = '当前正在执行仓库操作，请稍候';
    } else if (deleted) {
      disabled = true;
      disabledReason = '文件已从工作区删除，无法在外部编辑器中打开';
    } else if (!params.hasOpenInEditorHandler) {
      disabled = true;
      disabledReason = '未绑定外部编辑器打开处理器';
    }

    items.push({
      id: 'open_in_editor',
      group: 'utility',
      label,
      description: null,
      disabled,
      disabledReason,
    });
  }

  return {
    items,
    ignoreEvaluation,
  };
}

/** 估算文件右键菜单宽高 */
export function estimateFileMenuSize(
  options: FileMenuPositionOptions = {},
  viewportWidth?: number,
): { readonly width: number; readonly height: number } {
  const isNarrow =
    typeof viewportWidth === 'number' &&
    Number.isFinite(viewportWidth) &&
    viewportWidth <= NARROW_VIEWPORT_BREAKPOINT;

  const fallbackWidth = isNarrow
    ? DEFAULT_MENU_WIDTH_NARROW
    : DEFAULT_MENU_WIDTH_REGULAR;

  const width =
    typeof options.measuredWidth === 'number' &&
    Number.isFinite(options.measuredWidth) &&
    options.measuredWidth > 0
      ? Math.ceil(options.measuredWidth)
      : fallbackWidth;

  if (
    typeof options.measuredHeight === 'number' &&
    Number.isFinite(options.measuredHeight) &&
    options.measuredHeight > 0
  ) {
    return {
      width,
      height: Math.ceil(options.measuredHeight),
    };
  }

  const items = options.items;
  if (!items || items.length === 0) {
    return { width, height: DEFAULT_MENU_HEIGHT_FALLBACK };
  }

  let estimatedHeight = 40;
  if (options.hasTrackedIgnoreNotice) {
    estimatedHeight += 52;
  }
  const charsPerLine = width <= DEFAULT_MENU_WIDTH_NARROW ? 16 : 20;
  let lastGroup: FileContextMenuGroup | null = null;
  for (const item of items) {
    if (lastGroup !== null && lastGroup !== item.group) {
      estimatedHeight += 6;
    }
    lastGroup = item.group;
    estimatedHeight += 28;
    const subText = item.disabled ? item.disabledReason : item.description;
    if (subText && subText.trim().length > 0) {
      const lines = Math.max(1, Math.ceil(subText.trim().length / charsPerLine));
      estimatedHeight += lines * 16 + 2;
    }
  }
  return { width, height: estimatedHeight };
}

/** 计算文件右键菜单的视口边界防溢出定位坐标 */
export function computeFileMenuPosition(
  menu: Pick<FileContextMenuState, 'clientX' | 'clientY'> | null,
  options: FileMenuPositionOptions = {},
): FileMenuPosition | null {
  if (menu === null) {
    return null;
  }
  if (menu.clientX <= 0 && menu.clientY <= 0) {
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

  const estimated = estimateFileMenuSize(options, viewportWidth ?? undefined);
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

/** 计算文件右键菜单固定定位内联样式 */
export function computeFileMenuPositionStyle(
  menu: Pick<FileContextMenuState, 'clientX' | 'clientY'> | null,
  options: FileMenuPositionOptions = {},
): string | undefined {
  const pos = computeFileMenuPosition(menu, options);
  if (pos === null) {
    return undefined;
  }
  return `left: ${pos.left}px; top: ${pos.top}px;`;
}

/** 判断事件目标是否落在文件右键菜单容器内部（兼容真实 DOM 与内存渲染器） */
export function isEventInsideFileMenu(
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
  const maybeClosest: unknown = Reflect.get(target, 'closest');
  if (typeof maybeClosest === 'function') {
    const matched = (maybeClosest as (selector: string) => unknown).call(
      target,
      '[data-file-context-menu="true"]',
    );
    if (matched === currentMenuEl) {
      return true;
    }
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

/** 读取元素上的 data-action 属性 */
export function readFileMenuActionAttribute(element: unknown): string | null {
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

/** 处理文件右键菜单键盘事件：Escape 关闭、ArrowUp/ArrowDown/Home/End 导航、Enter/Space 触发 */
export function handleFileMenuKeyDown(params: {
  readonly event: KeyboardEvent;
  readonly items: readonly FileContextMenuItem[];
  readonly menuElement: HTMLDivElement | null;
  readonly onClose: (restoreFocus: boolean) => void;
  readonly onDispatch: (item: FileContextMenuItem) => void;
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
      readFileMenuActionAttribute(event.target) ??
      readFileMenuActionAttribute(activeEl);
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
    readFileMenuActionAttribute(activeEl) ??
    readFileMenuActionAttribute(event.target);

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

/** 将焦点归还给触发右键菜单的文件行 */
export function restoreFocusToFileRow(
  root: HTMLElement | null,
  triggerRowId: string,
): void {
  if (!root || triggerRowId.length === 0) {
    return;
  }
  const escaped = triggerRowId.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
  const target: unknown = root.querySelector(`[data-row-id="${escaped}"]`);
  if (
    target !== null &&
    typeof target === 'object' &&
    typeof Reflect.get(target, 'focus') === 'function'
  ) {
    (Reflect.get(target, 'focus') as () => void).call(target);
  }
}

/** 写入相对路径或绝对路径至系统剪贴板并返回清晰中文结果反馈 */
export async function copyFilePathToClipboard(params: {
  readonly entry: FileStatusEntry;
  readonly kind: 'relative' | 'absolute';
  readonly worktreePath?: string | null;
  readonly pathPlatform?: PathValidationPlatform;
  readonly writeClipboardText?: ClipboardTextWriter;
}): Promise<{
  readonly ok: boolean;
  readonly copiedText: string | null;
  readonly feedback: FileMenuFeedback;
}> {
  const paths = resolveFileMenuCopyPaths(
    params.entry,
    params.worktreePath,
    params.pathPlatform,
  );
  const label = params.kind === 'relative' ? '相对路径' : '绝对路径';
  const candidate =
    params.kind === 'relative' ? paths.relativePath : paths.absolutePath;
  const fallbackReason =
    params.kind === 'relative'
      ? paths.relativeDisabledReason
      : paths.absoluteDisabledReason;

  if (candidate === null) {
    return {
      ok: false,
      copiedText: null,
      feedback: {
        level: 'error',
        title: `复制${label}失败`,
        message:
          fallbackReason ??
          (params.kind === 'absolute'
            ? '当前无法解析仓库根目录，无法生成绝对路径。'
            : '当前文件路径无效，无法复制。'),
      },
    };
  }

  try {
    if (params.writeClipboardText) {
      await params.writeClipboardText(candidate);
    } else if (
      typeof navigator !== 'undefined' &&
      navigator.clipboard &&
      typeof navigator.clipboard.writeText === 'function'
    ) {
      await navigator.clipboard.writeText(candidate);
    } else {
      throw new Error('当前环境不支持剪贴板写入接口。');
    }

    return {
      ok: true,
      copiedText: candidate,
      feedback: {
        level: 'success',
        title: `已复制${label}`,
        message: `已将${label}复制到剪贴板：${candidate}`,
      },
    };
  } catch (err) {
    const detail = err instanceof Error ? err.message : String(err);
    return {
      ok: false,
      copiedText: null,
      feedback: {
        level: 'error',
        title: `复制${label}失败`,
        message: `无法写入剪贴板（${detail}），请检查系统剪贴板权限后重试。`,
      },
    };
  }
}

/** 将 DiscardTargetKind 转换为中文类型标签 */
export function getDiscardTargetKindLabel(kind: DiscardTargetKind): string {
  switch (kind) {
    case 'RegularFile':
      return '常规文件';
    case 'Symlink':
      return '符号链接';
    case 'Directory':
      return '目录';
    case 'Missing':
      return '工作区已缺失';
  }
}

/** 根据 PrepareDiscardFilesResponse 与文件状态构建确认弹框明细清单（严格区分已追踪还原、未追踪移入废纸篓与 Deleted/Untracked 混合态） */
export function buildFileDiscardTargetViews(
  pending: PendingFileDiscardConfirm,
): FileDiscardTargetViewItem[] {
  const entryMap = new Map<string, FileStatusEntry>();
  for (const entry of pending.entries) {
    entryMap.set(entry.repoPath, entry);
  }

  return pending.prepared.expectedTargets.map((target) => {
    const matched = entryMap.get(target.repoPath);
    const displayPath = matched?.displayPath ?? target.repoPath;
    const isMixedDeletedUntracked =
      matched !== undefined && isIndexDeletedWithUntrackedWorktree(matched);
    const isUntracked =
      matched !== undefined
        ? isWorktreeUntrackedEntry(matched)
        : target.kind === 'Directory';
    const kindLabel = getDiscardTargetKindLabel(target.kind);

    if (isMixedDeletedUntracked) {
      const targetNoun =
        target.kind === 'Directory'
          ? '未追踪目录副本'
          : target.kind === 'Symlink'
            ? '未追踪符号链接副本'
            : '未追踪工作区文件副本';
      return {
        repoPath: target.repoPath,
        displayPath,
        kind: target.kind,
        kindLabel,
        isUntracked: true,
        discardClassification: 'index_deleted_untracked_trash',
        actionSummary: `${targetNoun}（暂存区已标记移除追踪）：将移入系统废纸篓`,
        recoverableHint: '不会永久删除，后续可从系统废纸篓恢复；暂存区删除追踪记录保持不变。',
        mixedStateNote:
          '该路径处于「Index 已删除（Deleted）/ 工作区未跟踪（Untracked）」混合态：本次仅把工作区未跟踪副本移入系统废纸篓，不会还原为已追踪文件。',
      };
    }

    if (isUntracked) {
      const targetNoun =
        target.kind === 'Directory'
          ? '未追踪目录'
          : target.kind === 'Symlink'
            ? '未追踪符号链接'
            : '未追踪文件';
      return {
        repoPath: target.repoPath,
        displayPath,
        kind: target.kind,
        kindLabel,
        isUntracked: true,
        discardClassification: 'untracked_trash',
        actionSummary: `${targetNoun}：将移入系统废纸篓`,
        recoverableHint: '非永久删除，可随时从系统废纸篓恢复。',
        mixedStateNote: null,
      };
    }

    if (target.kind === 'Missing') {
      return {
        repoPath: target.repoPath,
        displayPath,
        kind: target.kind,
        kindLabel,
        isUntracked: false,
        discardClassification: 'tracked_restore',
        actionSummary: '已追踪文件（工作区已缺失）：从暂存区 / HEAD 恢复',
        recoverableHint: '将从暂存区 / HEAD 重新签出该文件至工作区，已暂存改动保持不变。',
        mixedStateNote: null,
      };
    }

    return {
      repoPath: target.repoPath,
      displayPath,
      kind: target.kind,
      kindLabel,
      isUntracked: false,
      discardClassification: 'tracked_restore',
      actionSummary: '已追踪文件：还原到暂存区 / HEAD 状态',
      recoverableHint: '已暂存改动将保留，工作区本地未暂存修改将被还原。',
      mixedStateNote: null,
    };
  });
}

/** 格式化单条 pendingPaths 记录（区分确定未移动与 UncertainOutcome 并完整展示 trashedPath） */
function formatDiscardPendingItemDetail(
  item: NonNullable<DiscardFilesResponse['pendingPaths']>[number],
): string {
  const hasTrashedPath =
    typeof item.trashedPath === 'string' && item.trashedPath.trim().length > 0;
  const trashedLocation = hasTrashedPath ? item.trashedPath!.trim() : null;

  if (item.reason === 'UncertainOutcome') {
    if (trashedLocation !== null) {
      return `${item.repoPath}（结果不确定，已收到系统回收位置：${trashedLocation}）`;
    }
    return `${item.repoPath}（结果不确定，未能确认原文件是否已移入系统废纸篓）`;
  }

  if (trashedLocation !== null) {
    return `${item.repoPath}（${item.reason}，回收位置：${trashedLocation}）`;
  }
  return `${item.repoPath}（已确认未移动：${item.reason}）`;
}

/** 将 DiscardFilesResponse 的全部状态字段转化为清晰中文用户反馈（严格区分确定未移动、UncertainOutcome 与写后刷新失败） */
export function formatDiscardFilesResponseFeedback(
  response: DiscardFilesResponse,
): FileMenuFeedback {
  const restoredCount = response.results.filter(
    (item) => item.kind === 'RestoredTracked',
  ).length;
  const trashedCount = response.results.filter(
    (item) => item.kind === 'TrashedUntracked',
  ).length;
  const pendingPaths = response.pendingPaths ?? [];
  const uncertainItems = pendingPaths.filter(
    (item) => item.reason === 'UncertainOutcome',
  );
  const hasUncertainOutcome = uncertainItems.length > 0;
  const hasPartial = response.partialFailure === true || pendingPaths.length > 0;
  const hasRefreshFailure = response.refreshFailed === true;
  const summaryParts: string[] = [];
  if (restoredCount > 0) {
    summaryParts.push(`已还原 ${restoredCount} 个已追踪文件`);
  }
  if (trashedCount > 0) {
    summaryParts.push(`已将 ${trashedCount} 个未追踪项移入系统废纸篓（可恢复）`);
  }
  const doneSummary =
    summaryParts.length > 0 ? summaryParts.join('，') : '尚未确认完成任何路径修改';

  const pendingDetail =
    pendingPaths.length > 0
      ? `待核对/未完成路径：${pendingPaths
          .map(formatDiscardPendingItemDetail)
          .join('；')}`
      : null;

  const refreshSuffix = hasRefreshFailure
    ? `；写后仓库状态刷新失败：${response.refreshError ?? '请先完成刷新恢复再继续操作'}`
    : '';

  if (response.cancelled === true) {
    const details = [
      `丢弃本地更改已取消（${doneSummary}）`,
      pendingDetail,
      response.errorMessage ?? null,
    ]
      .filter((part): part is string => part !== null && part.length > 0)
      .join('；');
    return {
      level: 'warning',
      title: '丢弃本地更改已取消',
      message: `${details}${refreshSuffix}。`,
      nextStep: hasRefreshFailure
        ? '写后状态刷新失败，在刷新恢复完成前请勿重复提交。'
        : '已取消项未做进一步修改，请核对工作区与系统废纸篓中的当前状态。',
      needsRefresh: hasRefreshFailure || pendingPaths.length > 0,
      needsRecovery: hasRefreshFailure,
      outcomeKind: 'cancelled',
      errorCode: 'Cancelled',
    };
  }

  if (hasUncertainOutcome) {
    const details = [
      `部分未追踪项移入系统废纸篓的结果不确定（${doneSummary}）`,
      pendingDetail,
      response.errorMessage ?? null,
    ]
      .filter((part): part is string => part !== null && part.length > 0)
      .join('；');
    return {
      level: 'error',
      title: '丢弃本地更改结果不确定（请先核对）',
      message: `${details}${refreshSuffix}。`,
      nextStep:
        '部分未追踪文件可能已移入系统废纸篓（请优先核对上方已返回的回收位置与工作区文件），刷新核实后再决定是否重新操作。',
      needsRefresh: true,
      needsRecovery: hasRefreshFailure,
      outcomeKind: 'uncertain_needs_recovery',
      errorCode: 'IoError',
    };
  }

  if (hasPartial) {
    const details = [
      `部分丢弃操作未完成（${doneSummary}）`,
      pendingDetail,
      response.errorMessage ?? null,
    ]
      .filter((part): part is string => part !== null && part.length > 0)
      .join('；');
    return {
      level: 'error',
      title: '丢弃本地更改部分失败',
      message: `${details}${refreshSuffix}。`,
      nextStep:
        '以上明确失败项已确认未被移动且未永久删除；请根据原因排查并刷新仓库状态后再重试。',
      needsRefresh: true,
      needsRecovery: hasRefreshFailure,
      outcomeKind: 'partial_failure',
      errorCode: 'IoError',
    };
  }

  if (hasRefreshFailure) {
    return {
      level: 'warning',
      title: '写入已完成，但仓库状态刷新失败',
      message: `${doneSummary}，但写后重扫刷新仓库状态失败：${response.refreshError ?? '未知刷新错误'}。`,
      nextStep:
        '需先刷新恢复仓库状态，恢复完成前已暂停后续写操作以防重复提交。',
      needsRefresh: true,
      needsRecovery: true,
      outcomeKind: 'write_succeeded_refresh_failed',
      errorCode: 'IoError',
    };
  }

  if (response.errorMessage && response.errorMessage.trim().length > 0) {
    return {
      level: 'warning',
      title: '丢弃本地更改完成（附提示）',
      message: `${doneSummary}。${response.errorMessage.trim()}`,
      nextStep: null,
      needsRefresh: false,
      needsRecovery: false,
      outcomeKind: 'success',
      errorCode: null,
    };
  }

  return {
    level: 'success',
    title: '已丢弃本地更改',
    message: `${doneSummary}（state v${response.snapshot.stateVersion}）。`,
    nextStep: null,
    needsRefresh: false,
    needsRecovery: false,
    outcomeKind: 'success',
    errorCode: null,
  };
}

/** 将 AppendGitignoreResponse 转化为清晰中文反馈（区分 alreadyPresent 与新追加规则） */
export function formatAppendGitignoreResponseFeedback(
  response: AppendGitignoreResponse,
): FileMenuFeedback {
  if (response.alreadyPresent) {
    return {
      level: 'info',
      title: '忽略规则已存在',
      message: `.gitignore 中已存在规则「${response.rule}」，未重复追加。`,
      nextStep: null,
      needsRefresh: false,
      needsRecovery: false,
      outcomeKind: 'info',
      errorCode: null,
    };
  }
  return {
    level: 'success',
    title: '已添加到 .gitignore',
    message: `已向仓库根目录 .gitignore 追加规则「${response.rule}」（state v${response.snapshot.stateVersion}）。`,
    nextStep: null,
    needsRefresh: false,
    needsRecovery: false,
    outcomeKind: 'success',
    errorCode: null,
  };
}
