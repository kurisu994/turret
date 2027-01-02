// TagDialog 确认态冻结与漂移检测纯函数（W4B-R1-P1-01 / P1-02 / P1-03）：
// - 创建标签（侧栏入口）：冻结不可变的 targetRef + expectedTargetOid，目标移动或被删时禁提交并禁止回退 HEAD；
// - 标签推送（单推 / 全推）：冻结选定远端名称、指纹、唯一 Push URL 与标签对象 OID 集合，漂移时禁提交且禁止自动切换远端；
// - 远端删除标签：绑定准备阶段 repoId / remoteName / tagName / configFingerprint / pushUrl / stateVersion，任一漂移立即作废预览。
import type {
  PrepareTagDeleteRemoteResponse,
  RemoteEntry,
  TagEntry,
  TagPushExpectedRef,
} from '$lib/ipc';
import {
  hasTagExpectedSetDrifted,
  isTagEntryReadOnly,
} from '../../app/tag-operation-types';
import {
  resolveRemoteSinglePushUrl,
  type TagCreateTargetOption,
} from './tags-model';

/** 创建标签时已冻结的目标引用与提交 OID */
export interface FrozenTagCreateTarget {
  readonly optionId: string;
  readonly targetRef: string;
  readonly expectedTargetOid: string;
  readonly displayLabel: string;
  readonly frozenStateVersion: number | null;
}

/** 创建标签目标漂移评估结果 */
export interface TagCreateTargetDrift {
  readonly drifted: boolean;
  readonly kind: 'none' | 'target_moved' | 'target_removed';
  readonly reason: string | null;
  readonly latestOption: TagCreateTargetOption | null;
}

/** 标签推送时已冻结的远端与标签对象 OID 基线 */
export interface FrozenTagPushBaseline {
  readonly pushScope: 'single' | 'all';
  readonly remoteName: string;
  readonly configFingerprint: string;
  readonly pushUrl: string | null;
  readonly resolutionOk: boolean;
  readonly resolutionReason: string | null;
  readonly frozenTags: readonly TagEntry[];
  readonly expectedTags: readonly TagPushExpectedRef[];
  readonly hasReadOnlyTags: boolean;
  readonly frozenStateVersion: number | null;
  /** 单推打开时现有标签列表是否已包含目标标签（避免独立测试未传 existingTags 误判消失） */
  readonly trackLiveTagList: boolean;
}

/** 标签推送确认期间漂移检测结果 */
export interface TagPushDriftResult {
  readonly drifted: boolean;
  readonly kind:
    | 'none'
    | 'remote_removed'
    | 'remote_changed'
    | 'tags_changed'
    | 'state_version_changed';
  readonly reason: string | null;
  readonly remoteDrifted: boolean;
  readonly tagsDrifted: boolean;
  readonly stateVersionDrifted: boolean;
}

/** 两阶段远端删除预览有效性校验结果 */
export interface RemoteDeletePrepareValidity {
  readonly valid: boolean;
  readonly invalidatedReason: string | null;
}

/** 冻结当前选中的创建标签目标选项（保存不可变 targetRef + expectedTargetOid） */
export function captureTagCreateTarget(
  option: TagCreateTargetOption | null | undefined,
  stateVersion: number | null,
): FrozenTagCreateTarget | null {
  if (!option) {
    return null;
  }
  return {
    optionId: option.id,
    targetRef: option.targetRef,
    expectedTargetOid: option.expectedTargetOid,
    displayLabel: option.label,
    frozenStateVersion: stateVersion,
  };
}

/** 检测已冻结的创建标签目标是否因后台刷新发生推进、切换或删除（严禁静默回退 HEAD） */
export function evaluateTagCreateTargetDrift(
  frozen: FrozenTagCreateTarget | null,
  liveOptions: readonly TagCreateTargetOption[],
): TagCreateTargetDrift {
  if (frozen === null) {
    return {
      drifted: false,
      kind: 'none',
      reason: null,
      latestOption: null,
    };
  }

  const matched =
    liveOptions.find((opt) => opt.targetRef === frozen.targetRef) ?? null;
  if (matched === null) {
    return {
      drifted: true,
      kind: 'target_removed',
      reason: `所选目标引用 "${frozen.targetRef}"（原锁定提交 ${frozen.expectedTargetOid.slice(0, 7)}）已不存在或当前分支已切换，已禁止提交且不会回退到 HEAD，请重新选择目标。`,
      latestOption: null,
    };
  }
  if (matched.expectedTargetOid !== frozen.expectedTargetOid) {
    return {
      drifted: true,
      kind: 'target_moved',
      reason: `所选目标 "${frozen.targetRef}" 已由原锁定提交 ${frozen.expectedTargetOid.slice(0, 7)} 变更为 ${matched.expectedTargetOid.slice(0, 7)}，请核实后重新确认目标。`,
      latestOption: matched,
    };
  }
  return {
    drifted: false,
    kind: 'none',
    reason: null,
    latestOption: matched,
  };
}

/** 冻结推送确认时刻的远端配置、唯一有效 Push URL 与标签对象 OID 集合 */
export function captureTagPushBaseline(params: {
  readonly pushScope: 'single' | 'all';
  readonly remote: RemoteEntry | null | undefined;
  readonly singleTag?: TagEntry | null;
  readonly existingTags: readonly TagEntry[];
  readonly stateVersion: number | null;
}): FrozenTagPushBaseline | null {
  if (!params.remote) {
    return null;
  }
  const resolution = resolveRemoteSinglePushUrl(params.remote);
  const frozenTags: TagEntry[] =
    params.pushScope === 'single'
      ? params.singleTag
        ? [{ ...params.singleTag }]
        : []
      : params.existingTags.map((item) => ({ ...item }));
  const expectedTags: TagPushExpectedRef[] = frozenTags.map((item) => ({
    tagName: item.name,
    objectOid: item.objectOid,
  }));
  const hasReadOnlyTags = frozenTags.some((item) => isTagEntryReadOnly(item));
  const trackLiveTagList =
    params.pushScope === 'all' ||
    (params.singleTag !== null &&
      params.singleTag !== undefined &&
      params.existingTags.some((item) => item.name === params.singleTag?.name));

  return {
    pushScope: params.pushScope,
    remoteName: params.remote.name,
    configFingerprint: params.remote.configFingerprint,
    pushUrl: resolution.pushUrl,
    resolutionOk: resolution.ok,
    resolutionReason: resolution.reason,
    frozenTags,
    expectedTags,
    hasReadOnlyTags,
    frozenStateVersion: params.stateVersion,
    trackLiveTagList,
  };
}

/** 仅改选推送目标远端，严格保留原已确认的标签对象 OID 集合与冻结版本号（W4B-R1-P1-01） */
export function retargetTagPushBaselineRemote(
  baseline: FrozenTagPushBaseline,
  nextRemote: RemoteEntry | null | undefined,
  nextRemoteName?: string,
): FrozenTagPushBaseline {
  const resolution = resolveRemoteSinglePushUrl(nextRemote);
  return {
    ...baseline,
    remoteName: nextRemote?.name ?? nextRemoteName ?? '',
    configFingerprint: nextRemote?.configFingerprint ?? '',
    pushUrl: resolution.pushUrl,
    resolutionOk: resolution.ok,
    resolutionReason: resolution.reason,
  };
}

/** 检测两个标签集合是否发生数量、名称或任意标签对象 OID 变化 */
export function hasTagCollectionDrifted(
  frozenTags: readonly TagPushExpectedRef[],
  liveTags: readonly TagEntry[],
): boolean {
  return hasTagExpectedSetDrifted(frozenTags, liveTags);
}

/** 检测推送确认期间远端配置、Push URL、标签对象 OID 集合或仓库状态版本是否发生漂移（独立评估各维度，避免远端漂移遮蔽标签集合变化） */
export function evaluateTagPushDrift(params: {
  readonly baseline: FrozenTagPushBaseline | null;
  readonly remotes: readonly RemoteEntry[];
  readonly existingTags: readonly TagEntry[];
  readonly currentStateVersion: number | null;
  readonly remotesLoaded?: boolean;
  readonly tagsLoaded?: boolean;
}): TagPushDriftResult {
  const { baseline, remotes, existingTags, currentStateVersion } = params;
  if (baseline === null) {
    return {
      drifted: false,
      kind: 'none',
      reason: null,
      remoteDrifted: false,
      tagsDrifted: false,
      stateVersionDrifted: false,
    };
  }

  let remoteDriftKind: 'remote_removed' | 'remote_changed' | null = null;
  let remoteDriftReason: string | null = null;

  if (params.remotesLoaded !== false) {
    const liveRemote =
      remotes.find((item) => item.name === baseline.remoteName) ?? null;
    if (liveRemote === null) {
      remoteDriftKind = 'remote_removed';
      remoteDriftReason = `已选远端 "${baseline.remoteName}" 已消失或被重命名，已禁止提交且绝不自动改选其他远端，请重新选择目标远端并确认。`;
    } else {
      const liveResolution = resolveRemoteSinglePushUrl(liveRemote);
      if (
        liveRemote.configFingerprint !== baseline.configFingerprint ||
        liveResolution.ok !== baseline.resolutionOk ||
        liveResolution.pushUrl !== baseline.pushUrl
      ) {
        remoteDriftKind = 'remote_changed';
        remoteDriftReason = `远端 "${baseline.remoteName}" 的配置指纹或有效推送地址已发生变化（原地址：${baseline.pushUrl ?? '无'}），请重新确认推送目标。`;
      }
    }
  }

  let tagsDriftReason: string | null = null;
  if (params.tagsLoaded !== false) {
    if (baseline.pushScope === 'all') {
      if (hasTagCollectionDrifted(baseline.expectedTags, existingTags)) {
        tagsDriftReason = `本地标签集合或标签对象 OID 在确认期间已变化（原冻结 ${baseline.expectedTags.length} 项，当前 ${existingTags.length} 项），请重新确认后再推送。`;
      }
    } else if (baseline.expectedTags.length === 1) {
      const target = baseline.expectedTags[0];
      const liveTag =
        existingTags.find((item) => item.name === target.tagName) ?? null;
      if (liveTag !== null) {
        if (liveTag.objectOid !== target.objectOid) {
          tagsDriftReason = `标签 "${target.tagName}" 的对象 OID 已由 ${target.objectOid.slice(0, 7)} 变更为 ${liveTag.objectOid.slice(0, 7)}，请重新确认后再推送。`;
        }
      } else if (baseline.trackLiveTagList) {
        tagsDriftReason = `标签 "${target.tagName}" 在确认期间已被删除，请刷新标签列表后重新确认。`;
      }
    }
  }

  let stateVersionDriftReason: string | null = null;
  if (
    baseline.frozenStateVersion !== null &&
    currentStateVersion !== null &&
    baseline.frozenStateVersion !== currentStateVersion
  ) {
    stateVersionDriftReason = `仓库状态在确认期间已更新（确认时 v${baseline.frozenStateVersion}，当前 v${currentStateVersion}），请核对最新远端与标签并重新确认。`;
  }

  const remoteDrifted = remoteDriftKind !== null;
  const tagsDrifted = tagsDriftReason !== null;
  const stateVersionDrifted = stateVersionDriftReason !== null;

  if (!remoteDrifted && !tagsDrifted && !stateVersionDrifted) {
    return {
      drifted: false,
      kind: 'none',
      reason: null,
      remoteDrifted: false,
      tagsDrifted: false,
      stateVersionDrifted: false,
    };
  }

  const kind: TagPushDriftResult['kind'] =
    remoteDriftKind ?? (tagsDrifted ? 'tags_changed' : 'state_version_changed');
  const reasonParts: string[] = [];
  if (remoteDriftReason !== null) {
    reasonParts.push(remoteDriftReason);
  }
  if (tagsDriftReason !== null) {
    reasonParts.push(tagsDriftReason);
  }
  if (
    stateVersionDriftReason !== null &&
    !remoteDrifted &&
    !tagsDrifted
  ) {
    reasonParts.push(stateVersionDriftReason);
  }

  return {
    drifted: true,
    kind,
    reason: reasonParts.join(' 同时：'),
    remoteDrifted,
    tagsDrifted,
    stateVersionDrifted,
  };
}

/** 校验两阶段远端删除准备结果是否仍与当前仓库、选定远端配置指纹、有效 Push URL 与版本严格一致 */
export function evaluateRemoteDeletePrepareValidity(params: {
  readonly prepared: PrepareTagDeleteRemoteResponse | null;
  readonly repoId: string | null;
  readonly tagName: string;
  readonly selectedRemoteName: string;
  readonly remotes: readonly RemoteEntry[];
  readonly currentStateVersion: number | null;
  readonly remotesLoaded?: boolean;
}): RemoteDeletePrepareValidity {
  const {
    prepared,
    repoId,
    tagName,
    selectedRemoteName,
    remotes,
    currentStateVersion,
  } = params;
  if (prepared === null) {
    return { valid: false, invalidatedReason: null };
  }
  if (repoId !== null && prepared.repoId !== repoId) {
    return {
      valid: false,
      invalidatedReason: '当前活跃仓库已切换，原远端删除预览已失效，请重新查询远端。',
    };
  }
  if (prepared.tagName !== tagName) {
    return {
      valid: false,
      invalidatedReason: '目标标签已变化，原远端删除预览已失效，请重新查询远端。',
    };
  }
  if (prepared.remoteName !== selectedRemoteName) {
    return {
      valid: false,
      invalidatedReason: `目标远端已切换（准备时为 "${prepared.remoteName}"），原查询预览已失效，请重新查询远端。`,
    };
  }
  if (params.remotesLoaded === false) {
    return {
      valid: false,
      invalidatedReason: `远端 "${prepared.remoteName}" 的权威配置列表已失效或正在刷新，原查询预览已作废，请等待列表就绪后重新查询远端。`,
    };
  }
  const liveRemote =
    remotes.find((item) => item.name === prepared.remoteName) ?? null;
  if (liveRemote === null) {
    return {
      valid: false,
      invalidatedReason: `远端 "${prepared.remoteName}" 已不存在或被重命名，原查询预览已失效，请重新选择远端并查询。`,
    };
  }
  if (liveRemote.configFingerprint !== prepared.configFingerprint) {
    return {
      valid: false,
      invalidatedReason: `远端 "${prepared.remoteName}" 的配置指纹已变化，原查询预览已失效，请重新查询远端。`,
    };
  }
  const resolution = resolveRemoteSinglePushUrl(liveRemote);
  if (!resolution.ok || resolution.pushUrl !== prepared.pushUrl) {
    return {
      valid: false,
      invalidatedReason: `远端 "${prepared.remoteName}" 的有效推送地址已变化或不再唯一，原查询预览已失效，请重新查询远端。`,
    };
  }
  if (
    currentStateVersion !== null &&
    prepared.stateVersion !== currentStateVersion
  ) {
    return {
      valid: false,
      invalidatedReason: `仓库状态版本已更新（准备时 v${prepared.stateVersion}，当前 v${currentStateVersion}），原查询预览已失效，请重新查询远端。`,
    };
  }
  return { valid: true, invalidatedReason: null };
}
