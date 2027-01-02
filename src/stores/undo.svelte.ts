// 基于 Svelte 5 Runes 的按仓隔离撤销栈状态管理与预览/执行控制器（20C.3）
// - 严格按 repoId 隔离撤销栈状态、预览会话与覆盖确认勾选，绝不跨仓串写；
// - 为 refreshUndoState / openUndoPreview / executeUndo 维护单调请求序号与会话代次，过期或切仓/关仓后的晚到响应严格丢弃；
// - 关闭或取消预览绝不调用 repoExecuteUndo，不消耗任何后端恢复备份；
// - 严格区分硬阻断（canExecute === false）与需显式勾选覆盖的外部二次修改，以及 StaleState 过期自动刷新与确认重置。

import {
  getIpcTransportAdapter,
  isTauriRuntime,
  normalizeCommandError,
  type CommandError,
  type RepoSnapshot,
} from '$lib/ipc';
import {
  repoExecuteUndo,
  repoGetUndoState,
  repoPreviewUndo,
  type ExecuteUndoRequest,
  type ExecuteUndoResponse,
  type UndoEntrySummary,
  type UndoPreviewRequest,
  type UndoPreviewResponse,
  type UndoStateRequest,
  type UndoStateResponse,
} from '$lib/ipc_m2';
import { repoStore } from './repo.svelte';

/** 默认每仓最大撤销栈深度（与后端 20A.2 契约对齐） */
export const DEFAULT_UNDO_MAX_STACK_DEPTH = 50;

/** 仓库撤销摘要查询生命周期状态（区分尚未查询、加载中、已就绪与查询失败，W1B-R1-P2-06） */
export type UndoStateLoadStatus = 'idle' | 'loading' | 'ready' | 'error';

/** 撤销执行错误恢复信号解析结果（优先识别写后重扫失败、部分恢复与回滚失败，W1B-R1-P1-01） */
export interface UndoExecutionRecoveryInspection {
  readonly needsRecovery: boolean;
  readonly partialRecovery: boolean;
  readonly headRollbackFailed: boolean;
  readonly rescanError: string | null;
  readonly rollbackError: string | null;
  readonly reason: string;
}

/** 撤销执行命中写后恢复/部分恢复错误时的回调载荷 */
export interface UndoRecoveryRequiredInfo {
  readonly repoId: string;
  readonly selectionGeneration: number;
  readonly error: CommandError;
  readonly inspection: UndoExecutionRecoveryInspection;
}

/** 按仓库隔离的撤销栈与预览交互状态快照 */
export interface RepoUndoStateRecord {
  readonly repoId: string;
  readonly stateStatus: UndoStateLoadStatus;
  readonly canUndo: boolean;
  readonly depth: number;
  readonly maxStackDepth: number;
  readonly topEntry: UndoEntrySummary | null;
  readonly lastSkippedReason: string | null;
  readonly loading: boolean;
  readonly stateError: CommandError | null;
  readonly previewOpen: boolean;
  readonly previewLoading: boolean;
  readonly preview: UndoPreviewResponse | null;
  readonly previewError: CommandError | null;
  readonly executing: boolean;
  readonly executeError: CommandError | null;
  readonly staleNotice: string | null;
  readonly overwriteConfirmed: boolean;
  readonly lastUndoResult: ExecuteUndoResponse | null;
}

/** 可注入的撤销 IPC 传输层适配器（默认直连 $lib/ipc_m2） */
export interface UndoStoreTransport {
  readonly getUndoState?: (request: UndoStateRequest) => Promise<UndoStateResponse>;
  readonly previewUndo?: (request: UndoPreviewRequest) => Promise<UndoPreviewResponse>;
  readonly executeUndo?: (request: ExecuteUndoRequest) => Promise<ExecuteUndoResponse>;
}

/** 创建撤销 Store 时的可选依赖注入配置 */
export interface CreateUndoStoreOptions {
  readonly transport?: UndoStoreTransport;
  readonly generateOperationId?: () => string;
  readonly getCurrentRepoSnapshot?: (repoId: string) => RepoSnapshot | null;
  readonly onUndoExecuted?: (result: ExecuteUndoResponse) => void | Promise<void>;
  readonly onRecoveryRequired?: (info: UndoRecoveryRequiredInfo) => void;
  readonly refreshStateAfterExecute?: boolean;
}

/** 刷新撤销栈状态结果 */
export interface RefreshUndoStateResult {
  readonly ok: boolean;
  readonly stale: boolean;
  readonly state: UndoStateResponse | null;
  readonly error: CommandError | null;
}

/** 打开/刷新撤销预览结果 */
export interface OpenUndoPreviewResult {
  readonly ok: boolean;
  readonly stale: boolean;
  readonly preview: UndoPreviewResponse | null;
  readonly error: CommandError | null;
}

/** 执行本地撤销结果 */
export interface ExecuteUndoResult {
  readonly ok: boolean;
  readonly stale: boolean;
  readonly staleStateReloaded?: boolean;
  readonly needsRecovery?: boolean;
  readonly partialRecovery?: boolean;
  readonly headRollbackFailed?: boolean;
  readonly recoveryReason?: string | null;
  readonly responseMismatch?: boolean;
  readonly blockedReason?: string | null;
  readonly response: ExecuteUndoResponse | null;
  readonly error: CommandError | null;
}

/** 切换活跃仓库选项 */
export interface SetActiveUndoRepoOptions {
  readonly selectionGeneration?: number;
  readonly refresh?: boolean;
  /** 切仓或初始化时已知的当前仓库快照，用于同步首次预览版本基线（W1B-R1-P1-03） */
  readonly snapshot?: RepoSnapshot | null;
}

/** 打开撤销预览选项 */
export interface OpenUndoPreviewOptions {
  readonly repoId?: string | null;
  readonly expectedEntryId?: string | null;
  readonly preserveStaleNotice?: boolean;
  /** 仅当本次预览请求真正成功加载时写入的中文刷新提示（失败或取消绝不展示，W1B-R1-P1-03） */
  readonly staleNoticeOnSuccess?: string | null;
  /** 发起预览时已知的仓库快照基准版本（用于在途预览期间判定新快照是否已推进版本） */
  readonly baselineStateVersion?: number | null;
  readonly baselineIndexVersion?: number | null;
}

/** 执行本地撤销选项 */
export interface ExecuteUndoOptions {
  readonly expectedStateVersion?: number;
  readonly expectedIndexVersion?: number | null;
  readonly onExecuted?: (result: ExecuteUndoResponse) => void | Promise<void>;
  readonly onRecoveryRequired?: (info: UndoRecoveryRequiredInfo) => void;
}

interface RepoRequestCounters {
  stateSeq: number;
  previewSeq: number;
  executeSeq: number;
  sessionEpoch: number;
  /** 当前会话按仓库记录的最新已接纳快照版本水位（即使未注入外部 getter 亦可判定版本推进，W1B-R1-P1-03） */
  knownStateVersion: number | null;
  knownIndexVersion: number | null;
  previewBaselineStateVersion: number | null;
  previewBaselineIndexVersion: number | null;
  /** 撤销执行期间用于判定是否收到更新版本快照的追踪状态（W1B-R1-P1-03 遗漏 B） */
  executingBaselineStateVersion: number | null;
  executingBaselineIndexVersion: number | null;
  versionAdvancedDuringExecution: boolean;
  executionAdvancedStateVersion: number | null;
  executionAdvancedIndexVersion: number | null;
}

interface PreviewAutoReloadState {
  readonly attempts: number;
  readonly lastTargetStateVersion: number | null;
  readonly lastTargetIndexVersion: number | null;
}

/** 预览响应落后于已知快照时的最大自动重拉次数，防止后端异常持续返回旧版本时陷入死循环 */
const MAX_STALE_PREVIEW_AUTO_RELOADS = 2;

let fallbackOpCounter = 0;

/** 生成满足严格令牌校验（无空白与控制字符）的撤销操作 ID */
export function generateUndoOperationId(): string {
  const cryptoObj = typeof globalThis !== 'undefined' ? globalThis.crypto : undefined;
  if (cryptoObj && typeof cryptoObj.randomUUID === 'function') {
    const raw = cryptoObj.randomUUID().trim();
    if (raw.length > 0 && !/\s/.test(raw)) {
      return `op-undo-${raw}`;
    }
  }
  fallbackOpCounter += 1;
  return `op-undo-${Date.now()}-${fallbackOpCounter}`;
}

/** 创建指定仓库的空白初始撤销状态记录 */
export function createEmptyRepoUndoState(repoId = ''): RepoUndoStateRecord {
  return {
    repoId,
    stateStatus: 'idle',
    canUndo: false,
    depth: 0,
    maxStackDepth: DEFAULT_UNDO_MAX_STACK_DEPTH,
    topEntry: null,
    lastSkippedReason: null,
    loading: false,
    stateError: null,
    previewOpen: false,
    previewLoading: false,
    preview: null,
    previewError: null,
    executing: false,
    executeError: null,
    staleNotice: null,
    overwriteConfirmed: false,
    lastUndoResult: null,
  };
}

function readErrorDetailBool(
  details: Record<string, unknown> | null,
  key: string,
): boolean {
  if (details === null) {
    return false;
  }
  return Reflect.get(details, key) === true;
}

function readErrorDetailString(
  details: Record<string, unknown> | null,
  key: string,
): string | null {
  if (details === null) {
    return null;
  }
  const value: unknown = Reflect.get(details, key);
  if (typeof value === 'string' && value.trim().length > 0) {
    return value.trim();
  }
  return null;
}

/**
 * 识别撤销执行错误中的写后恢复/部分恢复/回滚失败信号（W1B-R1-P1-01）：
 * - 优先于 `StaleState` 过期自动重拉判定，防止已落盘撤销在写后重扫失败或部分恢复时被误导重试；
 * - 严格按布尔真值识别 `needsRecovery`、`partialRecovery`、`headRollbackFailed`、`refreshFailed`、`writeOutcomeUncertain`、`needsManualRecovery`、`rollbackFailed` 与 `rescanError`。
 */
export function inspectUndoExecutionRecovery(
  error: CommandError,
): UndoExecutionRecoveryInspection {
  const details =
    error.details !== null &&
    typeof error.details === 'object' &&
    !Array.isArray(error.details)
      ? (error.details as Record<string, unknown>)
      : null;

  const needsRecoveryFlag = readErrorDetailBool(details, 'needsRecovery');
  const partialRecovery = readErrorDetailBool(details, 'partialRecovery');
  const headRollbackFailed = readErrorDetailBool(details, 'headRollbackFailed');
  const refreshFailed = readErrorDetailBool(details, 'refreshFailed');
  const writeOutcomeUncertain =
    readErrorDetailBool(details, 'writeOutcomeUncertain') ||
    readErrorDetailBool(details, 'uncertainOutcome') ||
    readErrorDetailBool(details, 'needsManualRecovery') ||
    readErrorDetailBool(details, 'rollbackFailed');
  const rescanError = readErrorDetailString(details, 'rescanError');
  const rollbackError = readErrorDetailString(details, 'rollbackError');

  const needsRecovery =
    needsRecoveryFlag ||
    partialRecovery ||
    headRollbackFailed ||
    refreshFailed ||
    writeOutcomeUncertain ||
    rescanError !== null;

  let reason = '';
  if (headRollbackFailed) {
    const detail = rollbackError ?? error.message;
    reason = `撤销期间 HEAD/分支引用已部分修改且补偿回滚失败（${detail}），仓库可能处于部分恢复状态，已作废旧预览，请先刷新核对仓库状态。`;
  } else if (partialRecovery) {
    reason = `撤销操作已部分执行（${error.message}），已作废旧预览与覆盖授权，请先刷新核对仓库与撤销栈最新状态。`;
  } else if (rescanError !== null) {
    reason = `撤销操作可能已落盘，但写后重扫刷新仓库状态失败（${rescanError}），已作废旧预览，请先刷新核对仓库状态。`;
  } else if (needsRecovery) {
    reason = `撤销操作已落盘或状态不确定（${error.message}），已作废旧预览与覆盖授权，请先刷新核对仓库与撤销栈最新状态。`;
  }

  return {
    needsRecovery,
    partialRecovery,
    headRollbackFailed,
    rescanError,
    rollbackError,
    reason,
  };
}

/**
 * 判定当前撤销预览是否要求用户显式勾选确认覆盖外部二次修改：
 * - 硬阻断（`canExecute === false`）绝不通过勾选绕过，返回 `false`；
 * - 允许执行且后端声明 `requiresOverwriteConfirmation`、存在 `hasExternalChanges` 或 `externalChanges` 非空时返回 `true`。
 */
export function previewRequiresOverwriteConfirmation(
  preview: UndoPreviewResponse | null,
): boolean {
  if (preview === null || !preview.canExecute) {
    return false;
  }
  return (
    preview.requiresOverwriteConfirmation === true ||
    preview.hasExternalChanges === true ||
    preview.externalChanges.length > 0
  );
}

/** 判定当前撤销预览状态是否允许提交调用 `repoExecuteUndo` */
export function canSubmitUndoPreview(
  state: Pick<
    RepoUndoStateRecord,
    'previewOpen' | 'previewLoading' | 'executing' | 'preview' | 'overwriteConfirmed'
  >,
): boolean {
  if (!state.previewOpen || state.previewLoading || state.executing) {
    return false;
  }
  const preview = state.preview;
  if (preview === null || !preview.canExecute) {
    return false;
  }
  if (previewRequiresOverwriteConfirmation(preview) && !state.overwriteConfirmed) {
    return false;
  }
  return true;
}

/** 对撤销流程错误文案执行轻量凭据脱敏，避免日志或提示中泄露 URL 凭据或令牌 */
function sanitizeUndoError(error: CommandError): CommandError {
  const safeMessage = error.message
    .replace(/([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)([^/\s@:]+):([^/\s@]+)@/g, '$1***:***@')
    .replace(/\b(Bearer\s+)[A-Za-z0-9._~+/-]+=*/gi, '$1***')
    .replace(/\b(gh[pousr]_[A-Za-z0-9_]{8,}|sk-[A-Za-z0-9_-]{8,})\b/g, '***');
  if (safeMessage === error.message) {
    return error;
  }
  return {
    ...error,
    message: safeMessage,
  };
}

/** 判定是否为旧测试桩未注册撤销命令时的静默降级错误（仅用于后台只读状态探测） */
function isGracefulFallbackStateError(error: CommandError): boolean {
  if (error.code === 'NotImplemented') {
    return true;
  }
  const lower = error.message.toLowerCase();
  return (
    lower.includes('not mocked') ||
    lower.includes('unhandled command') ||
    lower.includes('unexpected command') ||
    lower.includes('unknown command') ||
    lower.includes('unsupported command') ||
    lower.includes('未注册')
  );
}

/** 解析多个候选版本号中的最大合法正整数版本（>= 1） */
function resolveMaxPositiveVersion(
  ...candidates: ReadonlyArray<number | null | undefined>
): number | null {
  let maxVersion: number | null = null;
  for (const candidate of candidates) {
    if (
      typeof candidate === 'number' &&
      Number.isSafeInteger(candidate) &&
      candidate >= 1
    ) {
      if (maxVersion === null || candidate > maxVersion) {
        maxVersion = candidate;
      }
    }
  }
  return maxVersion;
}

/** 判定预览观测版本是否已落后于当前已知最新仓库快照版本 */
function isPreviewVersionBehindLatest(
  observedStateVersion: number,
  observedIndexVersion: number,
  latest: {
    readonly stateVersion: number | null;
    readonly indexVersion: number | null;
  },
): boolean {
  if (
    latest.stateVersion !== null &&
    observedStateVersion < latest.stateVersion
  ) {
    return true;
  }
  if (
    latest.indexVersion !== null &&
    observedIndexVersion > 0 &&
    observedIndexVersion < latest.indexVersion
  ) {
    return true;
  }
  return false;
}

/** 构造预览响应落后于已知快照时的中文自动刷新提示 */
function buildPreviewVersionAdvancedNotice(
  stateVersion: number | null,
): string {
  if (stateVersion !== null) {
    return `仓库状态已更新（state v${stateVersion}），已作废旧撤销预览与覆盖确认并自动刷新，请重新核对后再确认。`;
  }
  return '仓库状态已更新，已作废旧撤销预览与覆盖确认并自动刷新，请重新核对后再确认。';
}

/** 解析第一个满足 `>= 1` 的合法安全整数版本号 */
function resolvePositiveVersion(
  ...candidates: ReadonlyArray<number | null | undefined>
): number | undefined {
  for (const candidate of candidates) {
    if (
      typeof candidate === 'number' &&
      Number.isSafeInteger(candidate) &&
      candidate >= 1
    ) {
      return candidate;
    }
  }
  return undefined;
}

/** 从撤销预览推导用于展示的最小栈顶摘要（仅当栈顶摘要缺失或 entryId 变更时回补） */
function deriveTopEntryFromPreview(
  preview: UndoPreviewResponse,
  existing: UndoEntrySummary | null,
): UndoEntrySummary {
  if (existing !== null && existing.entryId === preview.entryId) {
    return existing;
  }
  const affectedPaths: string[] = [];
  const affectedRefs: string[] = [];
  for (const item of preview.scopeItems) {
    if (item.kind === 'WorktreeFile') {
      if (!affectedPaths.includes(item.target)) {
        affectedPaths.push(item.target);
      }
    } else if (item.kind === 'Head' || item.kind === 'BranchRef') {
      if (!affectedRefs.includes(item.target)) {
        affectedRefs.push(item.target);
      }
    }
  }
  return {
    entryId: preview.entryId,
    repoId: preview.repoId,
    actionKind: preview.actionKind,
    summary: preview.summary,
    createdAtMs: preview.createdAtMs,
    affectedPaths,
    affectedRefs,
  };
}

/** 构造 StaleState 过期重验后的中文引导提示 */
function buildStaleStateNotice(error: CommandError): string {
  const detail = error.message.trim();
  if (detail.length > 0) {
    return `仓库状态或暂存区已变更（${detail}），已作废旧重验令牌并自动重新获取最新撤销预览，请重新核对后再确认。`;
  }
  return '仓库状态或暂存区自上次预览后已发生变化，已作废旧重验令牌并自动重新获取最新撤销预览，请重新核对后再确认。';
}

/** 构造撤销错误提示（针对空栈等常见情况补足清晰中文说明） */
function enrichPreviewError(error: CommandError): CommandError {
  const safe = sanitizeUndoError(error);
  const lower = safe.message.toLowerCase();
  if (
    lower.includes('empty') ||
    lower.includes('no undo') ||
    safe.message.includes('无可撤销') ||
    safe.message.includes('撤销栈为空')
  ) {
    return {
      ...safe,
      message: safe.message.includes('可撤销')
        ? safe.message
        : `当前仓库没有可撤销的本地操作（${safe.message}）。`,
    };
  }
  return safe;
}

const EMPTY_ACTIVE_STATE: RepoUndoStateRecord = createEmptyRepoUndoState('');

/** 创建按仓库隔离的响应式撤销状态与控制器 Store 实例 */
export function createUndoStore(options?: CreateUndoStoreOptions) {
  const hasCustomGetState = options?.transport?.getUndoState !== undefined;
  const getUndoStateFn = options?.transport?.getUndoState ?? repoGetUndoState;
  const previewUndoFn = options?.transport?.previewUndo ?? repoPreviewUndo;
  const executeUndoFn = options?.transport?.executeUndo ?? repoExecuteUndo;
  const generateOpId = options?.generateOperationId ?? generateUndoOperationId;

  let activeRepoId = $state<string | null>(null);
  let activeSelectionGeneration = $state<number>(0);
  let repoStates = $state<Record<string, RepoUndoStateRecord>>({});

  // 非响应式单调请求序号表：随切仓、关仓、清理递增，保证任何在途旧请求严格失效
  const countersByRepo = new Map<string, RepoRequestCounters>();

  function getOrCreateCounters(repoId: string): RepoRequestCounters {
    let counters = countersByRepo.get(repoId);
    if (counters === undefined) {
      counters = {
        stateSeq: 0,
        previewSeq: 0,
        executeSeq: 0,
        sessionEpoch: 1,
        knownStateVersion: null,
        knownIndexVersion: null,
        previewBaselineStateVersion: null,
        previewBaselineIndexVersion: null,
        executingBaselineStateVersion: null,
        executingBaselineIndexVersion: null,
        versionAdvancedDuringExecution: false,
        executionAdvancedStateVersion: null,
        executionAdvancedIndexVersion: null,
      };
      countersByRepo.set(repoId, counters);
    }
    return counters;
  }

  function clearExecutionTracking(counters: RepoRequestCounters): void {
    counters.executingBaselineStateVersion = null;
    counters.executingBaselineIndexVersion = null;
    counters.versionAdvancedDuringExecution = false;
    counters.executionAdvancedStateVersion = null;
    counters.executionAdvancedIndexVersion = null;
  }

  function clearKnownSnapshotVersions(counters: RepoRequestCounters): void {
    counters.knownStateVersion = null;
    counters.knownIndexVersion = null;
  }

  function recordKnownSnapshotVersions(
    repoId: string,
    snapshot: Pick<RepoSnapshot, 'stateVersion' | 'indexVersion'> | null | undefined,
  ): void {
    if (snapshot === null || snapshot === undefined) {
      return;
    }
    const counters = getOrCreateCounters(repoId);
    counters.knownStateVersion = resolveMaxPositiveVersion(
      counters.knownStateVersion,
      snapshot.stateVersion,
    );
    counters.knownIndexVersion = resolveMaxPositiveVersion(
      counters.knownIndexVersion,
      snapshot.indexVersion,
    );
  }

  function resolveLatestKnownVersions(repoId: string): {
    readonly stateVersion: number | null;
    readonly indexVersion: number | null;
  } {
    const counters = countersByRepo.get(repoId);
    const externalSnap = options?.getCurrentRepoSnapshot?.(repoId) ?? null;
    const validExternalSnap =
      externalSnap !== null && externalSnap.repoId === repoId
        ? externalSnap
        : null;
    return {
      stateVersion: resolveMaxPositiveVersion(
        counters?.knownStateVersion,
        validExternalSnap?.stateVersion,
      ),
      indexVersion: resolveMaxPositiveVersion(
        counters?.knownIndexVersion,
        validExternalSnap?.indexVersion,
      ),
    };
  }

  function invalidateRepoInFlight(
    repoId: string,
    invalidateOptions?: { readonly clearKnownVersions?: boolean },
  ): void {
    const counters = getOrCreateCounters(repoId);
    counters.sessionEpoch += 1;
    counters.stateSeq += 1;
    counters.previewSeq += 1;
    counters.executeSeq += 1;
    counters.previewBaselineStateVersion = null;
    counters.previewBaselineIndexVersion = null;
    clearExecutionTracking(counters);
    if (invalidateOptions?.clearKnownVersions === true) {
      clearKnownSnapshotVersions(counters);
    }
  }

  function ensureRepoRecord(repoId: string): RepoUndoStateRecord {
    const existing = repoStates[repoId];
    if (existing !== undefined) {
      return existing;
    }
    const created = createEmptyRepoUndoState(repoId);
    repoStates = {
      ...repoStates,
      [repoId]: created,
    };
    return created;
  }

  function patchRepoRecord(
    repoId: string,
    patch: Partial<RepoUndoStateRecord>,
  ): RepoUndoStateRecord {
    const base = repoStates[repoId] ?? createEmptyRepoUndoState(repoId);
    const next: RepoUndoStateRecord = {
      ...base,
      ...patch,
      repoId,
    };
    repoStates = {
      ...repoStates,
      [repoId]: next,
    };
    return next;
  }

  function resetPreviewFieldsOnRecord(repoId: string): void {
    const existing = repoStates[repoId];
    if (existing === undefined) {
      return;
    }
    if (
      !existing.previewOpen &&
      !existing.previewLoading &&
      existing.preview === null &&
      existing.previewError === null &&
      !existing.executing &&
      existing.executeError === null &&
      existing.staleNotice === null &&
      !existing.overwriteConfirmed
    ) {
      return;
    }
    patchRepoRecord(repoId, {
      previewOpen: false,
      previewLoading: false,
      preview: null,
      previewError: null,
      executing: false,
      executeError: null,
      staleNotice: null,
      overwriteConfirmed: false,
    });
  }

  const activeState = $derived<RepoUndoStateRecord>(
    activeRepoId !== null
      ? (repoStates[activeRepoId] ?? createEmptyRepoUndoState(activeRepoId))
      : EMPTY_ACTIVE_STATE,
  );

  const stateStatus = $derived<UndoStateLoadStatus>(activeState.stateStatus);
  const canUndo = $derived<boolean>(activeState.canUndo);
  const depth = $derived<number>(activeState.depth);
  const maxStackDepth = $derived<number>(activeState.maxStackDepth);
  const topEntry = $derived<UndoEntrySummary | null>(activeState.topEntry);
  const lastSkippedReason = $derived<string | null>(activeState.lastSkippedReason);
  const loading = $derived<boolean>(activeState.loading);
  const stateError = $derived<CommandError | null>(activeState.stateError);
  const previewOpen = $derived<boolean>(activeState.previewOpen);
  const previewLoading = $derived<boolean>(activeState.previewLoading);
  const preview = $derived<UndoPreviewResponse | null>(activeState.preview);
  const previewError = $derived<CommandError | null>(activeState.previewError);
  const executing = $derived<boolean>(activeState.executing);
  const executeError = $derived<CommandError | null>(activeState.executeError);
  const staleNotice = $derived<string | null>(activeState.staleNotice);
  const overwriteConfirmed = $derived<boolean>(activeState.overwriteConfirmed);
  const requiresOverwriteConfirmation = $derived<boolean>(
    previewRequiresOverwriteConfirmation(activeState.preview),
  );
  const canSubmit = $derived<boolean>(
    activeRepoId !== null &&
      activeState.preview?.repoId === activeRepoId &&
      canSubmitUndoPreview(activeState),
  );

  /** 查询指定仓库的当前撤销状态快照（按 repoId 隔离） */
  function getRepoState(repoId: string | null): RepoUndoStateRecord {
    if (repoId === null || repoId.trim().length === 0) {
      return EMPTY_ACTIVE_STATE;
    }
    return repoStates[repoId] ?? createEmptyRepoUndoState(repoId);
  }

  /**
   * 切换或同步当前活跃仓库：
   * - 仓库或选择代次真正变更时，关闭旧仓预览并递增旧仓会话代次以作废全部在途旧响应，绝不调用 repoExecuteUndo；
   * - 同仓同代次重复调用严格幂等，不打断在途请求或已打开预览。
   */
  function setActiveRepo(
    nextRepoId: string | null,
    setOptions?: SetActiveUndoRepoOptions,
  ): void {
    const normalizedNext =
      typeof nextRepoId === 'string' && nextRepoId.trim().length > 0
        ? nextRepoId.trim()
        : null;
    const prevRepoId = activeRepoId;
    const prevGen = activeSelectionGeneration;
    const nextGen =
      setOptions?.selectionGeneration !== undefined
        ? setOptions.selectionGeneration
        : normalizedNext !== prevRepoId
          ? prevGen + 1
          : prevGen;

    const changed = normalizedNext !== prevRepoId || nextGen !== prevGen;
    if (changed) {
      if (prevRepoId !== null) {
        invalidateRepoInFlight(prevRepoId, { clearKnownVersions: true });
        resetPreviewFieldsOnRecord(prevRepoId);
        if (repoStates[prevRepoId]?.loading) {
          patchRepoRecord(prevRepoId, { loading: false });
        }
      }
      if (normalizedNext !== null && normalizedNext !== prevRepoId) {
        // 回切至目标仓库时同样清理其历史残余预览态并推进会话代次
        invalidateRepoInFlight(normalizedNext, { clearKnownVersions: true });
        resetPreviewFieldsOnRecord(normalizedNext);
      }
      activeRepoId = normalizedNext;
      activeSelectionGeneration = nextGen;
      if (normalizedNext !== null) {
        ensureRepoRecord(normalizedNext);
      }
    }

    if (
      normalizedNext !== null &&
      setOptions?.snapshot !== undefined &&
      setOptions.snapshot !== null &&
      setOptions.snapshot.repoId === normalizedNext
    ) {
      recordKnownSnapshotVersions(normalizedNext, setOptions.snapshot);
    }

    if (normalizedNext !== null && setOptions?.refresh === true) {
      void refreshUndoState(normalizedNext);
    }
  }

  /** 关闭并彻底移除指定仓库的撤销状态缓存，同时作废该仓全部在途请求 */
  function removeRepo(repoId: string): void {
    const normalized = repoId.trim();
    if (normalized.length === 0) {
      return;
    }
    invalidateRepoInFlight(normalized, { clearKnownVersions: true });
    if (Object.prototype.hasOwnProperty.call(repoStates, normalized)) {
      const nextStates: Record<string, RepoUndoStateRecord> = {};
      for (const [key, value] of Object.entries(repoStates)) {
        if (key !== normalized) {
          nextStates[key] = value;
        }
      }
      repoStates = nextStates;
    }
    if (activeRepoId === normalized) {
      activeRepoId = null;
      activeSelectionGeneration += 1;
    }
  }

  /** 按有效仓库集合裁剪已关闭或已移除仓库的撤销状态缓存 */
  function pruneRepos(validRepoIds: Iterable<string>): void {
    const validSet = new Set<string>();
    for (const id of validRepoIds) {
      const trimmed = id.trim();
      if (trimmed.length > 0) {
        validSet.add(trimmed);
      }
    }
    for (const existingId of Object.keys(repoStates)) {
      if (!validSet.has(existingId)) {
        removeRepo(existingId);
      }
    }
  }

  /** 清空全部撤销状态并作废所有在途请求（供测试隔离与重置） */
  function reset(): void {
    for (const key of countersByRepo.keys()) {
      invalidateRepoInFlight(key, { clearKnownVersions: true });
    }
    repoStates = {};
    activeRepoId = null;
    activeSelectionGeneration += 1;
  }

  /** 只读刷新指定仓库（默认当前活跃仓库）的撤销栈顶状态摘要 */
  async function refreshUndoState(
    repoId?: string | null,
  ): Promise<RefreshUndoStateResult> {
    const targetRepoId =
      repoId !== undefined
        ? typeof repoId === 'string' && repoId.trim().length > 0
          ? repoId.trim()
          : null
        : activeRepoId;
    if (targetRepoId === null) {
      return { ok: false, stale: true, state: null, error: null };
    }
    if (
      !hasCustomGetState &&
      !isTauriRuntime() &&
      getIpcTransportAdapter() === null
    ) {
      return { ok: false, stale: false, state: null, error: null };
    }

    ensureRepoRecord(targetRepoId);
    const counters = getOrCreateCounters(targetRepoId);
    const capturedSeq = ++counters.stateSeq;
    const capturedEpoch = counters.sessionEpoch;
    const wasActive = activeRepoId === targetRepoId;
    const capturedGen = activeSelectionGeneration;

    patchRepoRecord(targetRepoId, {
      stateStatus: 'loading',
      loading: true,
      stateError: null,
    });

    const isStillCurrent = (): boolean =>
      Object.prototype.hasOwnProperty.call(repoStates, targetRepoId) &&
      counters.sessionEpoch === capturedEpoch &&
      counters.stateSeq === capturedSeq &&
      (!wasActive ||
        (activeRepoId === targetRepoId &&
          activeSelectionGeneration === capturedGen));

    try {
      const response = await getUndoStateFn({ repoId: targetRepoId });
      if (!isStillCurrent() || response.repoId !== targetRepoId) {
        return { ok: false, stale: true, state: null, error: null };
      }
      const nextTop = response.topEntry ?? null;
      const nextDepth = Math.max(0, response.stackDepth);
      patchRepoRecord(targetRepoId, {
        stateStatus: 'ready',
        canUndo: response.canUndo === true,
        depth: nextDepth,
        maxStackDepth: response.maxStackDepth,
        topEntry: nextTop,
        lastSkippedReason: response.lastSkippedReason ?? null,
        loading: false,
        stateError: null,
      });
      return { ok: true, stale: false, state: response, error: null };
    } catch (err) {
      if (!isStillCurrent()) {
        return { ok: false, stale: true, state: null, error: null };
      }
      const safeErr = sanitizeUndoError(normalizeCommandError(err));
      if (!hasCustomGetState && isGracefulFallbackStateError(safeErr)) {
        patchRepoRecord(targetRepoId, {
          stateStatus: 'ready',
          loading: false,
          stateError: null,
        });
        return { ok: false, stale: false, state: null, error: null };
      }
      // W1B-R1-P2-06：摘要查询失败后绝不保留陈旧 canUndo / topEntry，明确进入 error 态
      patchRepoRecord(targetRepoId, {
        stateStatus: 'error',
        canUndo: false,
        depth: 0,
        topEntry: null,
        lastSkippedReason: null,
        loading: false,
        stateError: safeErr,
      });
      return { ok: false, stale: false, state: null, error: safeErr };
    }
  }

  /**
   * 打开撤销预览对话框并调用纯只读 `repoPreviewUndo`（绝不触发写入或消耗备份）：
   * - 切仓、关仓、关闭预览或更新预览发起后，旧预览响应严格丢弃；
   * - 首次打开即同步当前已知快照版本基线，响应落地前复核最新快照版本，发现已过期则作废并有限次自动重拉（W1B-R1-P1-03 遗漏 A）；
   * - 每次重新打开或刷新均重置 `overwriteConfirmed` 为 `false`。
   */
  async function runOpenUndoPreview(
    openOptions: OpenUndoPreviewOptions | undefined,
    retryState: PreviewAutoReloadState,
  ): Promise<OpenUndoPreviewResult> {
    const requestedRepoId =
      openOptions?.repoId !== undefined
        ? typeof openOptions.repoId === 'string' && openOptions.repoId.trim().length > 0
          ? openOptions.repoId.trim()
          : null
        : activeRepoId;

    if (requestedRepoId === null || requestedRepoId !== activeRepoId) {
      return { ok: false, stale: true, preview: null, error: null };
    }

    const current = ensureRepoRecord(requestedRepoId);
    if (current.executing) {
      return { ok: false, stale: false, preview: null, error: null };
    }

    const counters = getOrCreateCounters(requestedRepoId);
    const capturedSeq = ++counters.previewSeq;
    const capturedEpoch = counters.sessionEpoch;
    const capturedGen = activeSelectionGeneration;
    const initialKnown = resolveLatestKnownVersions(requestedRepoId);
    const baselineStateVersion = resolveMaxPositiveVersion(
      openOptions?.baselineStateVersion,
      initialKnown.stateVersion,
    );
    const baselineIndexVersion = resolveMaxPositiveVersion(
      openOptions?.baselineIndexVersion,
      initialKnown.indexVersion,
    );
    counters.previewBaselineStateVersion = baselineStateVersion;
    counters.previewBaselineIndexVersion = baselineIndexVersion;
    counters.knownStateVersion = resolveMaxPositiveVersion(
      counters.knownStateVersion,
      baselineStateVersion,
    );
    counters.knownIndexVersion = resolveMaxPositiveVersion(
      counters.knownIndexVersion,
      baselineIndexVersion,
    );

    patchRepoRecord(requestedRepoId, {
      previewOpen: true,
      previewLoading: true,
      preview: null,
      previewError: null,
      executeError:
        openOptions?.preserveStaleNotice || openOptions?.staleNoticeOnSuccess
          ? current.executeError
          : null,
      staleNotice: openOptions?.preserveStaleNotice ? current.staleNotice : null,
      overwriteConfirmed: false,
    });

    const isStillCurrent = (): boolean => {
      const record = repoStates[requestedRepoId];
      return (
        record !== undefined &&
        record.previewOpen &&
        activeRepoId === requestedRepoId &&
        activeSelectionGeneration === capturedGen &&
        counters.sessionEpoch === capturedEpoch &&
        counters.previewSeq === capturedSeq
      );
    };

    try {
      const request: UndoPreviewRequest = {
        repoId: requestedRepoId,
        ...(openOptions?.expectedEntryId !== undefined &&
        openOptions.expectedEntryId !== null
          ? { expectedEntryId: openOptions.expectedEntryId }
          : {}),
      };
      const response = await previewUndoFn(request);
      if (!isStillCurrent() || response.repoId !== requestedRepoId) {
        return { ok: false, stale: true, preview: null, error: null };
      }

      // W1B-R1-P1-03 遗漏 A：迟到或落后版本的预览响应落地前再次核对当前已知最新快照版本，
      // 发现响应版本落后则绝不展示旧预览，有限次自动重拉最新预览并防止死循环。
      const latestKnown = resolveLatestKnownVersions(requestedRepoId);
      if (
        isPreviewVersionBehindLatest(
          response.observedStateVersion,
          response.observedIndexVersion,
          latestKnown,
        )
      ) {
        const sameTargetRetried =
          retryState.attempts >= 1 &&
          retryState.lastTargetStateVersion === latestKnown.stateVersion &&
          retryState.lastTargetIndexVersion === latestKnown.indexVersion;
        if (
          sameTargetRetried ||
          retryState.attempts >= MAX_STALE_PREVIEW_AUTO_RELOADS
        ) {
          const stalePreviewErr: CommandError = {
            code: 'StaleState',
            message: `撤销预览版本（state v${response.observedStateVersion}）落后于当前仓库最新状态（state v${latestKnown.stateVersion ?? response.observedStateVersion}），自动刷新后仍未对齐，请重新预览或刷新仓库状态。`,
            retryable: true,
            details: {
              reason: 'preview_version_behind_latest_snapshot',
              observedStateVersion: response.observedStateVersion,
              observedIndexVersion: response.observedIndexVersion,
              latestStateVersion: latestKnown.stateVersion,
              latestIndexVersion: latestKnown.indexVersion,
            },
          };
          patchRepoRecord(requestedRepoId, {
            previewOpen: true,
            previewLoading: false,
            preview: null,
            previewError: stalePreviewErr,
            staleNotice: null,
            overwriteConfirmed: false,
          });
          return {
            ok: false,
            stale: false,
            preview: null,
            error: stalePreviewErr,
          };
        }

        const nextNotice =
          openOptions?.staleNoticeOnSuccess ??
          buildPreviewVersionAdvancedNotice(latestKnown.stateVersion);
        return await runOpenUndoPreview(
          {
            ...openOptions,
            repoId: requestedRepoId,
            baselineStateVersion: latestKnown.stateVersion,
            baselineIndexVersion: latestKnown.indexVersion,
            staleNoticeOnSuccess: nextNotice,
          },
          {
            attempts: retryState.attempts + 1,
            lastTargetStateVersion: latestKnown.stateVersion,
            lastTargetIndexVersion: latestKnown.indexVersion,
          },
        );
      }

      const latestRecord = repoStates[requestedRepoId] ?? current;
      const syncedTop = deriveTopEntryFromPreview(response, latestRecord.topEntry);
      const nextStaleNotice =
        openOptions?.staleNoticeOnSuccess !== undefined
          ? openOptions.staleNoticeOnSuccess
          : openOptions?.preserveStaleNotice
            ? latestRecord.staleNotice
            : null;
      patchRepoRecord(requestedRepoId, {
        stateStatus: 'ready',
        stateError: null,
        canUndo: true,
        depth: Math.max(1, latestRecord.depth),
        topEntry: syncedTop,
        previewOpen: true,
        previewLoading: false,
        preview: response,
        previewError: null,
        staleNotice: nextStaleNotice,
        overwriteConfirmed: false,
      });
      return { ok: true, stale: false, preview: response, error: null };
    } catch (err) {
      if (!isStillCurrent()) {
        return { ok: false, stale: true, preview: null, error: null };
      }
      const safeErr = enrichPreviewError(normalizeCommandError(err));
      // W1B-R1-P1-03：预览加载失败时强制清空 staleNotice，绝不同时显示“预览状态已过期并已刷新”和“无法加载撤销预览”
      patchRepoRecord(requestedRepoId, {
        previewOpen: true,
        previewLoading: false,
        preview: null,
        previewError: safeErr,
        staleNotice: null,
        overwriteConfirmed: false,
      });
      if (
        safeErr.code === 'InvalidInput' ||
        safeErr.code === 'StaleState' ||
        safeErr.message.includes('无可撤销') ||
        safeErr.message.includes('撤销栈为空')
      ) {
        void refreshUndoState(requestedRepoId);
      }
      return { ok: false, stale: false, preview: null, error: safeErr };
    }
  }

  async function openUndoPreview(
    openOptions?: OpenUndoPreviewOptions,
  ): Promise<OpenUndoPreviewResult> {
    return await runOpenUndoPreview(openOptions, {
      attempts: 0,
      lastTargetStateVersion: null,
      lastTargetIndexVersion: null,
    });
  }

  /**
   * 处理同仓新版本快照到达事件（W1B-R1-P1-03）：
   * - 始终同步记录当前会话已知最新快照版本水位，供首次预览基线与响应落地复核使用；
   * - 撤销正在执行期间（`executing === true`），记录“执行期版本已推进”标记并跳过中断，若随后执行普通失败则立即作废旧预览与覆盖授权并重拉；
   * - 非执行期间若预览已打开（含首次预览仍在途）且快照版本推进，立即作废旧预览/在途旧请求与覆盖确认勾选并重新拉取最新预览。
   */
  function handleRepoSnapshotUpdated(
    snapshot: RepoSnapshot,
    syncOptions?: { readonly selectionGeneration?: number },
  ): {
    readonly invalidated: boolean;
    readonly skippedWhileExecuting: boolean;
  } {
    const targetRepoId = snapshot.repoId.trim();
    if (targetRepoId.length === 0 || activeRepoId !== targetRepoId) {
      return { invalidated: false, skippedWhileExecuting: false };
    }
    if (
      syncOptions?.selectionGeneration !== undefined &&
      activeSelectionGeneration !== syncOptions.selectionGeneration
    ) {
      return { invalidated: false, skippedWhileExecuting: false };
    }

    recordKnownSnapshotVersions(targetRepoId, snapshot);

    const record = repoStates[targetRepoId];
    if (record === undefined || !record.previewOpen) {
      return { invalidated: false, skippedWhileExecuting: false };
    }
    const counters = getOrCreateCounters(targetRepoId);
    if (record.executing) {
      const baseStateVer =
        counters.executingBaselineStateVersion ??
        record.preview?.observedStateVersion ??
        null;
      const baseIndexVer =
        counters.executingBaselineIndexVersion ??
        (record.preview !== null && record.preview.observedIndexVersion > 0
          ? record.preview.observedIndexVersion
          : null);
      const advancedDuringExec =
        (baseStateVer !== null && snapshot.stateVersion > baseStateVer) ||
        (baseIndexVer !== null && snapshot.indexVersion > baseIndexVer);
      if (advancedDuringExec) {
        counters.versionAdvancedDuringExecution = true;
        counters.executionAdvancedStateVersion = resolveMaxPositiveVersion(
          counters.executionAdvancedStateVersion,
          snapshot.stateVersion,
        );
        counters.executionAdvancedIndexVersion = resolveMaxPositiveVersion(
          counters.executionAdvancedIndexVersion,
          snapshot.indexVersion,
        );
      }
      return { invalidated: false, skippedWhileExecuting: true };
    }

    let versionAdvanced = false;
    if (record.preview !== null) {
      versionAdvanced =
        snapshot.stateVersion > record.preview.observedStateVersion ||
        snapshot.indexVersion > record.preview.observedIndexVersion;
    } else if (record.previewLoading) {
      versionAdvanced =
        (counters.previewBaselineStateVersion !== null &&
          snapshot.stateVersion > counters.previewBaselineStateVersion) ||
        (counters.previewBaselineIndexVersion !== null &&
          snapshot.indexVersion > counters.previewBaselineIndexVersion);
    }

    if (!versionAdvanced) {
      return { invalidated: false, skippedWhileExecuting: false };
    }

    // 立即作废旧预览与覆盖确认勾选，并重新拉取最新预览；仅在新预览成功加载后才展示刷新提示
    void openUndoPreview({
      repoId: targetRepoId,
      baselineStateVersion: snapshot.stateVersion,
      baselineIndexVersion: snapshot.indexVersion,
      staleNoticeOnSuccess: buildPreviewVersionAdvancedNotice(snapshot.stateVersion),
    });
    return { invalidated: true, skippedWhileExecuting: false };
  }

  /** 手动重新拉取当前仓库的最新撤销预览，重置覆盖确认勾选 */
  async function refreshUndoPreview(
    refreshOptions?: Pick<
      OpenUndoPreviewOptions,
      'baselineStateVersion' | 'baselineIndexVersion'
    >,
  ): Promise<OpenUndoPreviewResult> {
    return await openUndoPreview({
      preserveStaleNotice: false,
      baselineStateVersion: refreshOptions?.baselineStateVersion,
      baselineIndexVersion: refreshOptions?.baselineIndexVersion,
    });
  }

  /**
   * 安全关闭/取消撤销预览：
   * - 绝不调用 `repoExecuteUndo`，绝不消耗任何后端备份；
   * - 递增 `previewSeq` 立即作废在途预览请求，防止关闭后迟到回包重新弹回弹窗；
   * - 执行中默认拒绝关闭（除非显式传入 `{ force: true }` 用于组件卸载清理）。
   */
  function closeUndoPreview(closeOptions?: { readonly force?: boolean }): boolean {
    const targetRepoId = activeRepoId;
    if (targetRepoId === null) {
      return false;
    }
    const current = repoStates[targetRepoId];
    if (current === undefined) {
      return false;
    }
    if (current.executing && closeOptions?.force !== true) {
      return false;
    }
    const counters = getOrCreateCounters(targetRepoId);
    counters.previewSeq += 1;
    counters.previewBaselineStateVersion = null;
    counters.previewBaselineIndexVersion = null;
    clearExecutionTracking(counters);
    resetPreviewFieldsOnRecord(targetRepoId);
    return true;
  }

  /** 切换外部二次修改覆盖确认复选框状态（仅在预览打开、非执行中且非硬阻断时生效） */
  function setOverwriteConfirmed(confirmed: boolean): void {
    const targetRepoId = activeRepoId;
    if (targetRepoId === null) {
      return;
    }
    const current = repoStates[targetRepoId];
    if (
      current === undefined ||
      !current.previewOpen ||
      current.executing ||
      current.preview === null ||
      !current.preview.canExecute
    ) {
      return;
    }
    patchRepoRecord(targetRepoId, {
      overwriteConfirmed: Boolean(confirmed),
    });
  }

  /**
   * 执行本地撤销恢复：
   * - 硬阻断（`canExecute === false`）直接拒绝，绝不发送写请求；
   * - 需覆盖确认（`requiresOverwriteConfirmation` 或存在 `externalChanges`）但未勾选时直接拒绝；
   * - 命中 `StaleState` 时保留预览打开状态、重置覆盖确认、作废旧令牌并自动重新拉取最新预览；
   * - 执行成功后立即同步更新撤销栈状态、关闭预览并触发快照同步回调。
   */
  async function executeUndo(
    execOptions?: ExecuteUndoOptions,
  ): Promise<ExecuteUndoResult> {
    const targetRepoId = activeRepoId;
    if (targetRepoId === null) {
      return { ok: false, stale: true, response: null, error: null };
    }
    const current = repoStates[targetRepoId];
    if (
      current === undefined ||
      !current.previewOpen ||
      current.previewLoading ||
      current.executing ||
      current.preview === null
    ) {
      return { ok: false, stale: false, response: null, error: null };
    }

    const activePreview = current.preview;
    if (activePreview.repoId !== targetRepoId) {
      return { ok: false, stale: true, response: null, error: null };
    }

    // 1. 硬阻断保护：无论是否勾选覆盖均严禁执行
    if (!activePreview.canExecute) {
      return {
        ok: false,
        stale: false,
        blockedReason:
          activePreview.blockingReason ??
          '当前撤销操作命中强制阻断条件，无法执行。',
        response: null,
        error: null,
      };
    }

    // 2. 外部二次修改显式确认保护
    const needsOverwrite = previewRequiresOverwriteConfirmation(activePreview);
    if (needsOverwrite && !current.overwriteConfirmed) {
      return {
        ok: false,
        stale: false,
        blockedReason: '检测到外部二次修改，请先勾选确认覆盖后再执行撤销。',
        response: null,
        error: null,
      };
    }

    const fallbackSnapshot = options?.getCurrentRepoSnapshot?.(targetRepoId) ?? null;
    // W1B-R1-P2-03：缺少可信状态版本时严禁硬编码回退 1，直接阻断执行并自动刷新最新预览；
    // 仍保留契约允许省略 expectedIndexVersion 的场景。
    const expectedStateVersion = resolvePositiveVersion(
      execOptions?.expectedStateVersion,
      activePreview.observedStateVersion,
      fallbackSnapshot?.stateVersion,
    );
    if (expectedStateVersion === undefined) {
      const missingVersionErr: CommandError = {
        code: 'StaleState',
        message:
          '缺少可信的仓库状态版本（expectedStateVersion），已阻止执行撤销并重新获取最新撤销预览。',
        retryable: true,
        details: {
          reason: 'missing_trusted_state_version',
          entryId: activePreview.entryId,
        },
      };
      patchRepoRecord(targetRepoId, {
        previewOpen: true,
        executing: false,
        preview: null,
        previewError: null,
        overwriteConfirmed: false,
        executeError: missingVersionErr,
        staleNotice: null,
      });
      const reloadRes = await openUndoPreview({
        repoId: targetRepoId,
        staleNoticeOnSuccess:
          '原预览缺少可信仓库状态版本，已阻止执行并自动重新获取最新撤销预览，请重新核对后再确认。',
      });
      const reloaded =
        reloadRes.ok && !reloadRes.stale && reloadRes.preview !== null;
      return {
        ok: false,
        stale: reloadRes.stale,
        staleStateReloaded: reloaded,
        blockedReason: missingVersionErr.message,
        response: null,
        error: missingVersionErr,
      };
    }
    const expectedIndexVersion = resolvePositiveVersion(
      execOptions?.expectedIndexVersion,
      activePreview.observedIndexVersion,
      fallbackSnapshot?.indexVersion,
    );

    // W1B-R1-P1-03：提交前再次核对当前已知最新快照版本，绝不向后端发送已知过期的旧版本与旧覆盖授权
    const latestKnownBeforeExec = resolveLatestKnownVersions(targetRepoId);
    if (
      isPreviewVersionBehindLatest(
        expectedStateVersion,
        expectedIndexVersion ?? 0,
        latestKnownBeforeExec,
      )
    ) {
      const staleBeforeExecErr: CommandError = {
        code: 'StaleState',
        message: `当前撤销预览版本（state v${expectedStateVersion}）已落后于最新仓库状态（state v${latestKnownBeforeExec.stateVersion ?? expectedStateVersion}），已阻止提交旧预览并自动刷新。`,
        retryable: true,
        details: {
          reason: 'preview_stale_before_execute',
          expectedStateVersion,
          latestStateVersion: latestKnownBeforeExec.stateVersion,
          latestIndexVersion: latestKnownBeforeExec.indexVersion,
        },
      };
      patchRepoRecord(targetRepoId, {
        previewOpen: true,
        executing: false,
        preview: null,
        previewError: null,
        overwriteConfirmed: false,
        executeError: staleBeforeExecErr,
        staleNotice: null,
      });
      const reloadRes = await openUndoPreview({
        repoId: targetRepoId,
        baselineStateVersion: latestKnownBeforeExec.stateVersion,
        baselineIndexVersion: latestKnownBeforeExec.indexVersion,
        staleNoticeOnSuccess: buildStaleStateNotice(staleBeforeExecErr),
      });
      const reloaded =
        reloadRes.ok && !reloadRes.stale && reloadRes.preview !== null;
      return {
        ok: false,
        stale: reloadRes.stale,
        staleStateReloaded: reloaded,
        blockedReason: staleBeforeExecErr.message,
        response: null,
        error: staleBeforeExecErr,
      };
    }

    const request: ExecuteUndoRequest = {
      repoId: targetRepoId,
      entryId: activePreview.entryId,
      revalidationToken: activePreview.revalidationToken,
      allowOverwriteExternalChanges: needsOverwrite ? true : false,
      operationId: generateOpId(),
      expectedStateVersion,
      ...(expectedIndexVersion !== undefined ? { expectedIndexVersion } : {}),
    };

    const counters = getOrCreateCounters(targetRepoId);
    const capturedExecSeq = ++counters.executeSeq;
    const capturedPreviewSeq = counters.previewSeq;
    const capturedEpoch = counters.sessionEpoch;
    const capturedGen = activeSelectionGeneration;
    counters.executingBaselineStateVersion = expectedStateVersion;
    counters.executingBaselineIndexVersion = expectedIndexVersion ?? null;
    counters.versionAdvancedDuringExecution = false;
    counters.executionAdvancedStateVersion = null;
    counters.executionAdvancedIndexVersion = null;

    patchRepoRecord(targetRepoId, {
      executing: true,
      executeError: null,
    });

    const isStillCurrent = (): boolean =>
      Object.prototype.hasOwnProperty.call(repoStates, targetRepoId) &&
      activeRepoId === targetRepoId &&
      activeSelectionGeneration === capturedGen &&
      counters.sessionEpoch === capturedEpoch &&
      counters.executeSeq === capturedExecSeq &&
      counters.previewSeq === capturedPreviewSeq;

    try {
      const response = await executeUndoFn(request);
      if (!isStillCurrent()) {
        return { ok: false, stale: true, response: null, error: null };
      }
      clearExecutionTracking(counters);

      // W1B-R1-P2-03：执行成功回写前严格校验响应的 operationId、undoneEntryId 与 snapshot.repoId 归属
      const opIdMatches = response.operationId === request.operationId;
      const entryIdMatches = response.undoneEntryId === request.entryId;
      const repoIdMatches = response.snapshot?.repoId === targetRepoId;
      if (!opIdMatches || !entryIdMatches || !repoIdMatches) {
        const mismatchFields: string[] = [];
        if (!opIdMatches) {
          mismatchFields.push('operationId');
        }
        if (!entryIdMatches) {
          mismatchFields.push('undoneEntryId');
        }
        if (!repoIdMatches) {
          mismatchFields.push('snapshot.repoId');
        }
        const mismatchErr: CommandError = {
          code: 'InvalidInput',
          message: `撤销执行响应归属校验失败（${mismatchFields.join('、')} 与当前请求不匹配），已拒绝回写本地撤销栈，请刷新核对仓库状态。`,
          retryable: false,
          details: {
            reason: 'undo_execute_response_mismatch',
            mismatchFields,
            expectedOperationId: request.operationId,
            actualOperationId: response.operationId ?? null,
            expectedEntryId: request.entryId,
            actualEntryId: response.undoneEntryId ?? null,
            expectedRepoId: targetRepoId,
            actualRepoId: response.snapshot?.repoId ?? null,
          },
        };
        counters.previewSeq += 1;
        patchRepoRecord(targetRepoId, {
          previewOpen: true,
          previewLoading: false,
          preview: null,
          previewError: null,
          executing: false,
          executeError: mismatchErr,
          staleNotice: null,
          overwriteConfirmed: false,
        });
        void refreshUndoState(targetRepoId);
        return {
          ok: false,
          stale: false,
          responseMismatch: true,
          response: null,
          error: mismatchErr,
        };
      }

      const nextDepth = Math.max(0, response.remainingUndoCount);
      const nextTop = response.nextUndoEntry ?? null;
      patchRepoRecord(targetRepoId, {
        stateStatus: 'ready',
        stateError: null,
        canUndo: nextDepth > 0,
        depth: nextDepth,
        topEntry: nextTop,
        previewOpen: false,
        previewLoading: false,
        preview: null,
        previewError: null,
        executing: false,
        executeError: null,
        staleNotice: null,
        overwriteConfirmed: false,
        lastUndoResult: response,
      });

      const onExecutedCallback = execOptions?.onExecuted ?? options?.onUndoExecuted;
      if (onExecutedCallback !== undefined) {
        await onExecutedCallback(response);
      }
      if (options?.refreshStateAfterExecute === true) {
        void refreshUndoState(targetRepoId);
      }
      return { ok: true, stale: false, response, error: null };
    } catch (err) {
      if (!isStillCurrent()) {
        return { ok: false, stale: true, response: null, error: null };
      }
      const versionAdvancedFlag = counters.versionAdvancedDuringExecution;
      const advancedStateVer = counters.executionAdvancedStateVersion;
      const advancedIndexVer = counters.executionAdvancedIndexVersion;
      clearExecutionTracking(counters);

      const latestKnownAfterExec = resolveLatestKnownVersions(targetRepoId);
      const execVersionAdvanced =
        versionAdvancedFlag ||
        isPreviewVersionBehindLatest(
          expectedStateVersion,
          expectedIndexVersion ?? 0,
          latestKnownAfterExec,
        );
      const nextBaselineStateVersion = resolveMaxPositiveVersion(
        advancedStateVer,
        latestKnownAfterExec.stateVersion,
      );
      const nextBaselineIndexVersion = resolveMaxPositiveVersion(
        advancedIndexVer,
        latestKnownAfterExec.indexVersion,
      );

      const safeErr = sanitizeUndoError(normalizeCommandError(err));

      // W1B-R1-P1-01：优先识别写后恢复、部分恢复与回滚失败错误（即使错误码为 StaleState 也不得落入普通过期重拉分支）
      const recovery = inspectUndoExecutionRecovery(safeErr);
      if (recovery.needsRecovery) {
        counters.previewSeq += 1;
        patchRepoRecord(targetRepoId, {
          canUndo: false,
          depth: 0,
          topEntry: null,
          previewOpen: false,
          previewLoading: false,
          preview: null,
          previewError: null,
          executing: false,
          executeError: safeErr,
          staleNotice: null,
          overwriteConfirmed: false,
        });
        const onRecoveryCallback =
          execOptions?.onRecoveryRequired ?? options?.onRecoveryRequired;
        onRecoveryCallback?.({
          repoId: targetRepoId,
          selectionGeneration: capturedGen,
          error: safeErr,
          inspection: recovery,
        });
        return {
          ok: false,
          stale: false,
          needsRecovery: true,
          partialRecovery: recovery.partialRecovery,
          headRollbackFailed: recovery.headRollbackFailed,
          recoveryReason: recovery.reason,
          response: null,
          error: safeErr,
        };
      }

      if (safeErr.code === 'StaleState') {
        // StaleState：保留预览弹窗打开，立即作废旧重验令牌并重置覆盖勾选，自动拉取最新预览；
        // W1B-R1-P1-03：仅当二次预览真正成功加载时才置 staleStateReloaded=true 并展示“已刷新”提示。
        patchRepoRecord(targetRepoId, {
          previewOpen: true,
          executing: false,
          preview: null,
          previewError: null,
          overwriteConfirmed: false,
          executeError: safeErr,
          staleNotice: null,
        });
        const reloadRes = await openUndoPreview({
          repoId: targetRepoId,
          baselineStateVersion: nextBaselineStateVersion,
          baselineIndexVersion: nextBaselineIndexVersion,
          staleNoticeOnSuccess: buildStaleStateNotice(safeErr),
        });
        const reloaded =
          reloadRes.ok && !reloadRes.stale && reloadRes.preview !== null;
        return {
          ok: false,
          stale: reloadRes.stale,
          staleStateReloaded: reloaded,
          response: null,
          error: safeErr,
        };
      }

      // W1B-R1-P1-03 遗漏 B：执行期间收到更新版本快照后发生普通失败（如 IoError / ExternalLock），
      // 严禁保留旧预览与覆盖确认勾选态并重新启用确认按钮，立即作废旧预览与覆盖授权并重拉最新预览，同时保留普通失败错误提示。
      if (execVersionAdvanced) {
        patchRepoRecord(targetRepoId, {
          previewOpen: true,
          executing: false,
          preview: null,
          previewError: null,
          overwriteConfirmed: false,
          executeError: safeErr,
          staleNotice: null,
        });
        const reloadNotice =
          nextBaselineStateVersion !== null
            ? `撤销执行失败期间仓库状态已更新（state v${nextBaselineStateVersion}），已作废旧预览与覆盖确认并自动重新获取最新撤销预览，请重新核对后再确认。`
            : '撤销执行失败期间仓库状态已更新，已作废旧预览与覆盖确认并自动重新获取最新撤销预览，请重新核对后再确认。';
        const reloadRes = await openUndoPreview({
          repoId: targetRepoId,
          baselineStateVersion: nextBaselineStateVersion,
          baselineIndexVersion: nextBaselineIndexVersion,
          staleNoticeOnSuccess: reloadNotice,
        });
        const reloaded =
          reloadRes.ok && !reloadRes.stale && reloadRes.preview !== null;
        return {
          ok: false,
          stale: reloadRes.stale,
          staleStateReloaded: reloaded,
          response: null,
          error: safeErr,
        };
      }

      patchRepoRecord(targetRepoId, {
        previewOpen: true,
        executing: false,
        executeError: safeErr,
      });
      return { ok: false, stale: false, response: null, error: safeErr };
    }
  }

  return {
    get activeRepoId() {
      return activeRepoId;
    },
    get activeSelectionGeneration() {
      return activeSelectionGeneration;
    },
    get activeState() {
      return activeState;
    },
    get stateStatus() {
      return stateStatus;
    },
    get canUndo() {
      return canUndo;
    },
    get depth() {
      return depth;
    },
    get maxStackDepth() {
      return maxStackDepth;
    },
    get topEntry() {
      return topEntry;
    },
    get lastSkippedReason() {
      return lastSkippedReason;
    },
    get loading() {
      return loading;
    },
    get stateError() {
      return stateError;
    },
    get previewOpen() {
      return previewOpen;
    },
    get previewLoading() {
      return previewLoading;
    },
    get preview() {
      return preview;
    },
    get previewError() {
      return previewError;
    },
    get executing() {
      return executing;
    },
    get executeError() {
      return executeError;
    },
    get staleNotice() {
      return staleNotice;
    },
    get overwriteConfirmed() {
      return overwriteConfirmed;
    },
    get requiresOverwriteConfirmation() {
      return requiresOverwriteConfirmation;
    },
    get canSubmit() {
      return canSubmit;
    },
    getRepoState,
    setActiveRepo,
    removeRepo,
    pruneRepos,
    reset,
    refreshUndoState,
    openUndoPreview,
    refreshUndoPreview,
    handleRepoSnapshotUpdated,
    closeUndoPreview,
    setOverwriteConfirmed,
    executeUndo,
  };
}

/** 撤销状态 Store 实例类型 */
export type UndoStore = ReturnType<typeof createUndoStore>;

/** 全局按仓隔离撤销状态 Store 单例（自动读取 repoStore 最新快照基线，防止首次预览在途与落地竞态，W1B-R1-P1-03） */
export const undoStore: UndoStore = createUndoStore({
  getCurrentRepoSnapshot: (repoId) =>
    repoStore.snapshot !== null && repoStore.snapshot.repoId === repoId
      ? repoStore.snapshot
      : null,
});
