// Tags 本地与远端操作公共类型、非 UTF-8 不可写标签防护与逐项推送结果解析（12E.2）
import {
  validateTagNameField,
  type BranchOperationResponse,
  type CommandError,
  type PrepareTagDeleteRemoteResponse,
  type RemoteEntry,
  type RepoSnapshot,
  type SyncAuthMode,
  type TagCreateResponse,
  type TagDeleteLocalResponse,
  type TagDeleteRemoteResponse,
  type TagEntry,
  type TagKind,
  type TagPushExpectedRef,
  type TagPushMode,
  type TagPushRefResult,
  type TagPushResponse,
} from '$lib/ipc';
import {
  redactActivityText,
  redactCommandError,
} from '../components/toolbar/Activity.redact';
import type { ActivityController } from './activity-types';
import type { ShellNoticeInput } from './branch-operation-feedback';
import type {
  LoadRefsOptions,
  TransactionalApplyParams,
} from './branch-operation-support';
import { inspectWave3ErrorRecovery } from './m12-wave3-recovery';
import type { RepoOperationState } from './repo-operation-state.svelte';
import type { createSyncOperationChannel } from './sync-stream-channel';

/** 后端 `repo_list_tags` 为非 UTF-8 原始字节标签生成的不可写只读身份前后缀（与 Rust `reader/tags.rs` 严格对称） */
export const NON_UTF8_TAG_DISPLAY_PREFIX = '[non-utf8:';
export const NON_UTF8_TAG_DISPLAY_SUFFIX = ']';

/** 判定标签名是否为后端生成的非 UTF-8 不可写只读占位身份 */
export function isUnwritableNonUtf8TagName(name: string): boolean {
  return (
    name.startsWith(NON_UTF8_TAG_DISPLAY_PREFIX) &&
    name.endsWith(NON_UTF8_TAG_DISPLAY_SUFFIX) &&
    name.length >
      NON_UTF8_TAG_DISPLAY_PREFIX.length + NON_UTF8_TAG_DISPLAY_SUFFIX.length
  );
}

/** 远端唯一可推送地址解析结果（应用层与侧栏组件共用，保持零循环依赖） */
export interface RemoteSinglePushUrlResolution {
  readonly ok: boolean;
  readonly pushUrl: string | null;
  readonly reason: string | null;
}

/** 解析选定远端的唯一可推送地址（与 Wave 4A 后端单推送端点红线严格对称） */
export function resolveEffectiveSinglePushUrl(
  remote: RemoteEntry | null | undefined,
): RemoteSinglePushUrlResolution {
  if (!remote) {
    return {
      ok: false,
      pushUrl: null,
      reason: '请先选择一个目标远端。',
    };
  }
  const effectivePushUrls =
    remote.pushUrls.length > 0 ? remote.pushUrls : remote.fetchUrls;
  if (effectivePushUrls.length === 0) {
    return {
      ok: false,
      pushUrl: null,
      reason: `远端 "${remote.name}" 未配置任何有效推送地址。`,
    };
  }
  if (effectivePushUrls.length > 1) {
    return {
      ok: false,
      pushUrl: null,
      reason: `远端 "${remote.name}" 配置了 ${effectivePushUrls.length} 个推送地址（多 pushurl），为防止误推已禁止直接推送/删除远端标签。`,
    };
  }
  const hasEntryRedacted =
    (remote.pushUrlEntries?.some(
      (entry) => entry.hasRedactedCredentials === true,
    ) ??
      false) ||
    (remote.pushUrlInherited &&
      (remote.fetchUrlEntries?.some(
        (entry) => entry.hasRedactedCredentials === true,
      ) ??
        false));
  if (remote.hasRedactedCredentials === true || hasEntryRedacted) {
    return {
      ok: false,
      pushUrl: null,
      reason: `远端 "${remote.name}" 的地址包含已脱敏的明文凭据或敏感参数，请先编辑远端地址改用系统凭据管理器或 SSH 认证。`,
    };
  }
  return {
    ok: true,
    pushUrl: effectivePushUrls[0],
    reason: null,
  };
}

/** 检测冻结标签对象集合与实时权威标签列表是否发生数量、名称或对象 OID 漂移 */
export function hasTagExpectedSetDrifted(
  frozenTags: readonly TagPushExpectedRef[],
  liveTags: readonly TagEntry[],
): boolean {
  if (frozenTags.length !== liveTags.length) {
    return true;
  }
  const liveMap = new Map<string, string>();
  for (const tag of liveTags) {
    liveMap.set(tag.name, tag.objectOid);
  }
  if (liveMap.size !== frozenTags.length) {
    return true;
  }
  for (const expected of frozenTags) {
    if (liveMap.get(expected.tagName) !== expected.objectOid) {
      return true;
    }
  }
  return false;
}

/** 判定单条标签是否属于只读/不可写条目（包含非 UTF-8 原始字节占位或不符合双端标签名规范的条目） */
export function isTagEntryReadOnly(entry: Pick<TagEntry, 'name'>): boolean {
  if (isUnwritableNonUtf8TagName(entry.name)) {
    return true;
  }
  const errors: string[] = [];
  validateTagNameField(entry.name, 'name', errors);
  return errors.length > 0;
}

/** 获取不可写标签的明确中文说明 */
export function getReadOnlyTagReason(
  entry: Pick<TagEntry, 'name'>,
): string | null {
  if (isUnwritableNonUtf8TagName(entry.name)) {
    return '该标签包含非 UTF-8 原始字节，仅支持只读查看，禁止执行检出、推送或删除以避免有损名称碰撞。';
  }
  const errors: string[] = [];
  validateTagNameField(entry.name, 'name', errors);
  if (errors.length > 0) {
    return `该标签名称不符合当前可写引用规范（${errors[0]}），仅支持只读查看。`;
  }
  return null;
}

/** 创建本地标签入参 */
export interface CreateTagInput {
  readonly repoId?: string;
  readonly name: string;
  readonly targetRef: string;
  readonly expectedTargetOid: string;
  readonly kind: TagKind;
  readonly message?: string | null;
  readonly sign?: boolean;
  readonly signingKey?: string | null;
  /** 可选：侧栏确认目标时冻结的仓库状态版本号（防后台刷新漂移静默替换） */
  readonly expectedStateVersion?: number;
}

/** 删除本地标签入参（前端二次确认门禁要求 confirmDelete === true） */
export interface DeleteTagLocalInput {
  readonly repoId?: string;
  readonly tag: TagEntry;
  readonly confirmDelete: boolean;
}

/** 推送标签入参 */
export interface PushTagsInput {
  readonly repoId?: string;
  readonly remoteName: string;
  readonly expectedPushUrl: string;
  /** 可选：确认推送时冻结的远端配置指纹（用于写前漂移核验） */
  readonly expectedConfigFingerprint?: string;
  /** 可选：确认推送时冻结的仓库状态版本号（严禁静默替换为最新快照版本） */
  readonly expectedStateVersion?: number;
  readonly mode: TagPushMode;
  readonly tags: readonly TagEntry[];
  readonly authMode?: SyncAuthMode;
}

/** 两阶段删除远端标签：第一阶段只读准备入参 */
export interface PrepareDeleteTagRemoteInput {
  readonly repoId?: string;
  readonly remoteName: string;
  readonly tag: TagEntry;
  readonly authMode?: SyncAuthMode;
  readonly operationId?: string;
}

/** 两阶段删除远端标签：第二阶段确认执行入参 */
export interface DeleteTagRemoteInput {
  readonly repoId?: string;
  readonly tag: TagEntry;
  readonly prepared: PrepareTagDeleteRemoteResponse;
  /** 可选：当前选定远端实时快照（用于二次核验配置指纹与唯一有效推送地址） */
  readonly currentRemote?: RemoteEntry | null;
  /** 可选：由调用方组件提供的持续漂移探测回调（捕获异步建通道期间经过的中间漂移，W4B-R1-P1-03） */
  readonly checkPreparedStillValid?: () => string | null;
  readonly authMode?: SyncAuthMode;
  readonly confirmDelete: boolean;
}

/** 标签本地写入已确认成功但写后重扫失败时后端返回的已知结果摘要（W4B-R1-P1-06） */
export interface TagKnownOutcome {
  readonly tagName: string | null;
  readonly deletedTagName: string | null;
  readonly objectOid: string | null;
  readonly deletedObjectOid: string | null;
  readonly targetOid: string | null;
  readonly kind: string | null;
  readonly metadataRefreshFailed: boolean;
}

/** 标签本地写入异常的完成态与恢复语义解析结果（W4B-R1-P1-06） */
export interface TagWriteErrorInspection {
  readonly writeSucceeded: boolean;
  readonly refreshFailed: boolean;
  readonly needsRecovery: boolean;
  readonly autoRetryAllowed: boolean | null;
  readonly completedAction: string | null;
  readonly knownOutcome: TagKnownOutcome | null;
  readonly postProbeError: string | null;
  readonly writeSucceededButRefreshFailed: boolean;
}

/** 标签推送逐项统计摘要 */
export interface TagPushOutcomeSummary {
  readonly total: number;
  readonly createdCount: number;
  readonly updatedCount: number;
  readonly deletedCount: number;
  readonly upToDateCount: number;
  readonly rejectedCount: number;
  readonly failedCount: number;
  readonly unknownCount: number;
  readonly succeededCount: number;
  readonly isPartialSuccess: boolean;
}

/** 分批推送中途异常时的远端对账条目 */
export interface TagPushReconciledTarget {
  readonly tagName: string;
  readonly remoteRef: string;
  readonly expectedOid: string;
  readonly porcelainStatus: string | null;
  readonly observedRemoteOid: string | null;
  readonly outcomeStatus: string;
}

/** 分批推送异常详情解析结果 */
export interface PartialTagPushErrorDetails {
  readonly partialRefResults: readonly TagPushRefResult[];
  readonly reconciledTargets: readonly TagPushReconciledTarget[];
  readonly remoteProbeSucceeded: boolean | null;
  readonly remoteProbeError: string | null;
  readonly remoteWritePossible: boolean;
  readonly clientProcessState: string | null;
}

/** 创建标签执行结果 */
export interface TagCreateExecutionResult {
  readonly response: TagCreateResponse;
  readonly snapshotApplied: boolean;
  readonly refreshFailed: boolean;
  readonly refreshError: string | null;
}

/** 本地删除标签执行结果 */
export interface TagDeleteLocalExecutionResult {
  readonly response: TagDeleteLocalResponse;
  readonly snapshotApplied: boolean;
}

/** 标签推送结构化结论类型 */
export type TagPushExecutionOutcomeKind =
  | 'all_succeeded'
  | 'partial_success'
  | 'rejected_or_failed'
  | 'cancelled_before_start'
  | 'cancelled_uncertain'
  | 'failed';

/** 标签推送执行结论 */
export interface TagPushExecutionResult {
  readonly outcome: TagPushExecutionOutcomeKind;
  readonly operationId: string;
  readonly remoteName: string;
  readonly message: string;
  readonly nextStep: string | null;
  readonly refResults: readonly TagPushRefResult[];
  readonly summary: TagPushOutcomeSummary;
  readonly reconciledTargets: readonly TagPushReconciledTarget[];
  readonly refreshFailed: boolean;
  readonly refreshError: string | null;
  readonly needsRecovery: boolean;
  readonly response?: TagPushResponse;
  readonly error?: CommandError;
}

/** 远端删除标签结构化结论类型 */
export type TagDeleteRemoteOutcomeKind =
  | 'deleted'
  | 'rejected'
  | 'cancelled_before_start'
  | 'cancelled_uncertain'
  | 'failed';

/** 远端删除标签执行结论 */
export interface TagDeleteRemoteExecutionResult {
  readonly outcome: TagDeleteRemoteOutcomeKind;
  readonly operationId: string;
  readonly remoteName: string;
  readonly tagName: string;
  readonly message: string;
  readonly nextStep: string | null;
  readonly refResult: TagPushRefResult | null;
  readonly refreshFailed: boolean;
  readonly refreshError: string | null;
  readonly needsRecovery: boolean;
  readonly response?: TagDeleteRemoteResponse;
  readonly error?: CommandError;
}

/** Tags 写操作编排器显式依赖 */
export interface TagOperationsDeps {
  readonly activityController: ActivityController;
  readonly repoOperationState: RepoOperationState;
  readonly invokeCancelBackendOperation: (
    operationId: string,
    repoId: string | null,
  ) => Promise<void>;
  readonly cancelActiveSyncOperation?: (
    requestedOperationId?: string | null,
    explicitRepoId?: string | null,
    options?: { expectedGeneration?: number | null },
  ) => Promise<boolean>;
  readonly createSyncChannel?: typeof createSyncOperationChannel;
  readonly executeCheckoutRef: (
    targetRef: string,
    options?: { rethrowError?: boolean; expectedTargetOid?: string | null },
  ) => Promise<BranchOperationResponse | null>;
  readonly isSameActiveRepoSession: (
    repoId: string,
    capturedGen: number,
  ) => boolean;
  readonly isAnyOperationBusy: () => boolean;
  readonly rescanRepoSnapshot: (
    repoId: string,
    options?: { skipRefsReload?: boolean; autoCompensating?: boolean },
  ) => Promise<RepoSnapshot>;
  readonly loadRefsForActiveRepo: (
    repoId: string,
    expectedGen: number,
    options?: LoadRefsOptions,
  ) => Promise<unknown>;
  readonly loadTagsForActiveRepo: (
    repoId: string,
    expectedGen: number,
  ) => Promise<unknown>;
  readonly syncStoresAfterSnapshotApplied: (
    nextSnap: RepoSnapshot,
    switchedRepo: boolean,
    options?: {
      skipRefsReload?: boolean;
      skipRemotesReload?: boolean;
      skipTagsReload?: boolean;
      skipMetadataReload?: boolean;
      refreshFailed?: boolean;
    },
  ) => void;
  readonly applyTransactionalRepoAndRefs: (
    params: TransactionalApplyParams,
  ) => { snapshotApplied: boolean; refsApplied: boolean };
  readonly getCurrentRemotes?: () => readonly RemoteEntry[] | null;
  /** 可选：获取当前活跃仓库权威远端配置变化单调代次（防异步建通道期间 A->B->A 翻转绕过） */
  readonly getCurrentRemotesRevision?: () => number;
  readonly getCurrentTags?: () => readonly TagEntry[] | null;
  readonly bumpHistoryRefreshSeq: () => void;
  readonly setNotice: (notice: ShellNoticeInput) => void;
  readonly sanitizeToolbarError?: (error: CommandError) => CommandError;
  readonly redactActivityText?: (text: string) => string;
  readonly nextOperationId?: (prefix: string) => string;
}

/** 汇总单批或多批标签推送逐项结果 */
export function summarizeTagPushRefResults(
  refResults: readonly TagPushRefResult[],
): TagPushOutcomeSummary {
  let createdCount = 0;
  let updatedCount = 0;
  let deletedCount = 0;
  let upToDateCount = 0;
  let rejectedCount = 0;
  let failedCount = 0;
  let unknownCount = 0;

  for (const item of refResults) {
    switch (item.status) {
      case 'Created':
        createdCount += 1;
        break;
      case 'Updated':
        updatedCount += 1;
        break;
      case 'Deleted':
        deletedCount += 1;
        break;
      case 'UpToDate':
        upToDateCount += 1;
        break;
      case 'Rejected':
        rejectedCount += 1;
        break;
      case 'Failed':
        failedCount += 1;
        break;
      case 'Unknown':
        unknownCount += 1;
        break;
    }
  }

  const succeededCount =
    createdCount + updatedCount + deletedCount + upToDateCount;
  const issueCount = rejectedCount + failedCount + unknownCount;
  return {
    total: refResults.length,
    createdCount,
    updatedCount,
    deletedCount,
    upToDateCount,
    rejectedCount,
    failedCount,
    unknownCount,
    succeededCount,
    isPartialSuccess: succeededCount > 0 && issueCount > 0,
  };
}

/** 从分批推送中断或失败错误中提取部分成功回执与远端对账详情 */
export function extractPartialTagPushErrorDetails(
  error: CommandError,
): PartialTagPushErrorDetails {
  const details =
    error.details !== null &&
    typeof error.details === 'object' &&
    !Array.isArray(error.details)
      ? (error.details as Record<string, unknown>)
      : null;
  if (details === null) {
    return {
      partialRefResults: [],
      reconciledTargets: [],
      remoteProbeSucceeded: null,
      remoteProbeError: null,
      remoteWritePossible: false,
      clientProcessState: null,
    };
  }

  const rawPartial: unknown = Reflect.get(details, 'partialRefResults');
  const partialRefResults: TagPushRefResult[] = [];
  if (Array.isArray(rawPartial)) {
    for (const item of rawPartial) {
      if (
        item !== null &&
        typeof item === 'object' &&
        typeof Reflect.get(item, 'tagName') === 'string' &&
        typeof Reflect.get(item, 'remoteRef') === 'string' &&
        typeof Reflect.get(item, 'status') === 'string'
      ) {
        partialRefResults.push(item as TagPushRefResult);
      }
    }
  }

  const rawReconciled: unknown = Reflect.get(
    details,
    'reconciledRemoteTargets',
  );
  const reconciledTargets: TagPushReconciledTarget[] = [];
  if (Array.isArray(rawReconciled)) {
    for (const item of rawReconciled) {
      if (
        item !== null &&
        typeof item === 'object' &&
        typeof Reflect.get(item, 'tagName') === 'string' &&
        typeof Reflect.get(item, 'remoteRef') === 'string'
      ) {
        const expectedOid = Reflect.get(item, 'expectedOid');
        const porcelainStatus = Reflect.get(item, 'porcelainStatus');
        const observedRemoteOid = Reflect.get(item, 'observedRemoteOid');
        const outcomeStatus = Reflect.get(item, 'outcomeStatus');
        reconciledTargets.push({
          tagName: String(Reflect.get(item, 'tagName')),
          remoteRef: String(Reflect.get(item, 'remoteRef')),
          expectedOid: typeof expectedOid === 'string' ? expectedOid : '',
          porcelainStatus:
            typeof porcelainStatus === 'string' ? porcelainStatus : null,
          observedRemoteOid:
            typeof observedRemoteOid === 'string' ? observedRemoteOid : null,
          outcomeStatus:
            typeof outcomeStatus === 'string' ? outcomeStatus : 'unknown',
        });
      }
    }
  }

  const rawProbeOk: unknown = Reflect.get(details, 'remoteProbeSucceeded');
  const rawProbeErr: unknown = Reflect.get(details, 'remoteProbeError');
  const rawClientState: unknown = Reflect.get(details, 'clientProcessState');
  return {
    partialRefResults,
    reconciledTargets,
    remoteProbeSucceeded: typeof rawProbeOk === 'boolean' ? rawProbeOk : null,
    remoteProbeError:
      typeof rawProbeErr === 'string' && rawProbeErr.trim().length > 0
        ? redactActivityText(rawProbeErr.trim())
        : null,
    remoteWritePossible: Reflect.get(details, 'remoteWritePossible') === true,
    clientProcessState:
      typeof rawClientState === 'string' && rawClientState.trim().length > 0
        ? rawClientState.trim()
        : null,
  };
}

function readTagKnownOutcome(
  details: Record<string, unknown> | null,
): TagKnownOutcome | null {
  if (details === null) {
    return null;
  }
  const raw: unknown = Reflect.get(details, 'knownOutcome');
  if (raw === null || typeof raw !== 'object' || Array.isArray(raw)) {
    return null;
  }
  const readStr = (key: string): string | null => {
    const val: unknown = Reflect.get(raw, key);
    return typeof val === 'string' && val.trim().length > 0 ? val.trim() : null;
  };
  return {
    tagName: readStr('tagName'),
    deletedTagName: readStr('deletedTagName'),
    objectOid: readStr('objectOid'),
    deletedObjectOid: readStr('deletedObjectOid'),
    targetOid: readStr('targetOid'),
    kind: readStr('kind'),
    metadataRefreshFailed: Reflect.get(raw, 'metadataRefreshFailed') === true,
  };
}

/** 识别标签写入错误是否属于「主写入已确认成功，但写后重扫失败」（W4B-R1-P1-06） */
export function inspectTagWriteOutcomeError(
  error: CommandError,
): TagWriteErrorInspection {
  const details =
    error.details !== null &&
    typeof error.details === 'object' &&
    !Array.isArray(error.details)
      ? (error.details as Record<string, unknown>)
      : null;
  const wave3 = inspectWave3ErrorRecovery(error);
  const knownOutcome = readTagKnownOutcome(details);
  const rawCompletedAction =
    details !== null ? Reflect.get(details, 'completedAction') : undefined;
  const completedAction =
    typeof rawCompletedAction === 'string' &&
    rawCompletedAction.trim().length > 0
      ? rawCompletedAction.trim()
      : null;
  const rawPostProbeError =
    details !== null ? Reflect.get(details, 'postProbeError') : undefined;
  const postProbeError =
    typeof rawPostProbeError === 'string' && rawPostProbeError.trim().length > 0
      ? redactActivityText(rawPostProbeError.trim())
      : null;
  const rawWriteOutcomeUncertain =
    details !== null ? Reflect.get(details, 'writeOutcomeUncertain') : undefined;
  const rawWriteOutcomeStatus =
    details !== null ? Reflect.get(details, 'writeOutcomeStatus') : undefined;
  const explicitOutcomeUncertain =
    rawWriteOutcomeUncertain === true ||
    rawWriteOutcomeStatus === 'outcome_unknown';
  const refreshFailed =
    wave3.refreshFailed ||
    wave3.reason === 'post_write_rescan_failed' ||
    wave3.rescanError !== null;
  const writeSucceeded =
    wave3.writeSucceeded && !wave3.partialWrite && !explicitOutcomeUncertain;
  const writeSucceededButRefreshFailed =
    writeSucceeded && (refreshFailed || wave3.needsRecovery);

  return {
    writeSucceeded,
    refreshFailed,
    needsRecovery: wave3.needsRecovery || writeSucceededButRefreshFailed,
    autoRetryAllowed: wave3.autoRetryAllowed,
    completedAction,
    knownOutcome,
    postProbeError,
    writeSucceededButRefreshFailed,
  };
}

/** 将「标签写入已确认成功但写后刷新失败」格式化为明确中文提示（禁止误报操作失败） */
export function formatTagWriteCompletedRefreshFailed(
  actionLabel: string,
  error: CommandError,
): {
  readonly title: string;
  readonly message: string;
  readonly nextStep: string;
  readonly inspection: TagWriteErrorInspection;
} {
  const safeErr = redactCommandError(error);
  const inspection = inspectTagWriteOutcomeError(safeErr);
  const known = inspection.knownOutcome;
  const detailParts: string[] = [];
  if (known !== null) {
    if (known.deletedTagName) {
      const oidSuffix = known.deletedObjectOid
        ? `（对象 ${known.deletedObjectOid.slice(0, 7)}）`
        : '';
      detailParts.push(`已删除本地标签 ${known.deletedTagName}${oidSuffix}`);
    } else if (known.tagName) {
      const oidSuffix = known.objectOid
        ? `（对象 ${known.objectOid.slice(0, 7)}）`
        : known.targetOid
          ? `（目标 ${known.targetOid.slice(0, 7)}）`
          : '';
      detailParts.push(`已创建标签 ${known.tagName}${oidSuffix}`);
    }
  }
  const outcomeClause =
    detailParts.length > 0 ? `（${detailParts.join('，')}）` : '';
  const probeClause =
    inspection.postProbeError !== null
      ? `；元数据复读异常：${inspection.postProbeError}`
      : '';

  return {
    title: `${actionLabel}已完成，刷新失败`,
    message: `${actionLabel}已完成${outcomeClause}，但写后状态重扫失败：${safeErr.message}${probeClause}。`,
    nextStep:
      '请勿重复执行此操作；已锁定写入口，请点击顶部「刷新恢复」核实最新标签与仓库状态。',
    inspection,
  };
}
