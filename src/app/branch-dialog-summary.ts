// 分支全操作结构化确认摘要纯视图模型（覆盖 Create / Checkout / Rename / Delete / Merge / Rebase）：
// 统一输出 来源（Source）、目标（Target）、策略（Strategy）、风险（Risk）与 HEAD/浏览引用区分说明。
import type { HeadKind, RepoSnapshot } from '$lib/ipc';
import {
  CUSTOM_START_POINT_SENTINEL,
  type BranchCurrentSummary,
  type BranchDropdownItem,
  type BranchStartPointKind,
} from '../components/toolbar/Branch.types';
import { normalizeOptionalCommitOid } from './branch-input';
import type {
  BranchOpDialogState,
  CheckoutDialogOption,
} from './branch-dialog-model';

/** 分支操作风险语义等级 */
export type BranchOpRiskLevel = 'low' | 'medium' | 'high';

/** 结构化确认摘要所属的分支操作类型 */
export type BranchOpSummaryKind =
  | 'create'
  | 'checkout'
  | 'rename'
  | 'delete'
  | 'merge'
  | 'rebase';

/** 分支全操作统一结构化确认摘要（来源 / 目标 / 策略 / 风险） */
export interface BranchOpStructuredSummary {
  kind: BranchOpSummaryKind;
  /** 一句话清晰方向主标题 */
  headline: string;
  /** 风险徽章短标签 */
  riskBadge: string;
  /** 来源（Source） */
  sourceLabel: string;
  sourceValue: string;
  sourceDetail: string | null;
  /** 目标（Target） */
  targetLabel: string;
  targetValue: string;
  targetDetail: string | null;
  /** 策略（Strategy） */
  strategyLabel: string;
  strategyValue: string;
  strategyDetail: string | null;
  /** 风险（Risk） */
  riskLevel: BranchOpRiskLevel;
  riskTitle: string;
  riskSummary: string;
  /** 区分当前实际 HEAD 与侧栏正在浏览引用的显式说明 */
  headIdentityNote: string | null;
}

/** 构造轻量分支操作对话框摘要所需上下文 */
export interface BranchOpSummaryContext {
  dialog: BranchOpDialogState;
  checkoutOptions: readonly CheckoutDialogOption[];
  headBranch: string | null;
  headKind: HeadKind | null;
  headOid: string | null;
  /** 侧栏当前正在浏览的历史引用（绝不与当前实际 HEAD 混淆） */
  browsingRefName?: string | null;
}

/** 构造新建分支对话框摘要所需上下文 */
export interface BranchCreateSummaryContext {
  snapshot: RepoSnapshot | null;
  currentSummary: BranchCurrentSummary;
  branchName: string;
  startPointSelect: string;
  customStartPoint: string;
  startPointKind: BranchStartPointKind;
  trackUpstream: boolean;
  trackingUpstreamLabel: string | null;
  checkoutAfterCreate: boolean;
  localBranchItems: readonly BranchDropdownItem[];
  unbornCheckoutConflictError?: string | null;
}

/** 去除常见 Git 引用命名空间前缀用于可读展示 */
export function formatReadableRefLabel(rawRef: string | null | undefined): string {
  if (!rawRef) {
    return '';
  }
  const trimmed = rawRef.trim();
  if (trimmed.startsWith('refs/heads/')) {
    return trimmed.slice('refs/heads/'.length);
  }
  if (trimmed.startsWith('refs/remotes/')) {
    return trimmed.slice('refs/remotes/'.length);
  }
  if (trimmed.startsWith('refs/tags/')) {
    return trimmed.slice('refs/tags/'.length);
  }
  return trimmed;
}

/** 格式化当前检出 HEAD 的用户可读标识（分离头严格输出 detached @ <shortOid>） */
export function formatHeadIdentityLabel(params: {
  headBranch: string | null;
  headKind: HeadKind | null;
  headOid: string | null;
}): { prefix: string; code: string; isDetached: boolean } {
  const { headBranch, headKind, headOid } = params;
  if (headKind === 'Detached') {
    const shortOid = headOid?.trim().slice(0, 7) ?? '';
    return {
      prefix: '当前分离头',
      code: shortOid.length > 0 ? `detached @ ${shortOid}` : 'HEAD (detached)',
      isDetached: true,
    };
  }
  if (headKind === 'Unborn') {
    const unbornName = formatReadableRefLabel(headBranch) || '初始分支';
    return {
      prefix: '当前未出生分支',
      code: `Unborn (${unbornName})`,
      isDetached: false,
    };
  }
  return {
    prefix: '当前分支',
    code: formatReadableRefLabel(headBranch) || 'HEAD',
    isDetached: false,
  };
}

/** 生成区分当前 HEAD 与侧栏正在浏览引用的防混淆说明 */
function buildHeadVsBrowsingNote(params: {
  headCode: string;
  headBranch: string | null;
  headKind: HeadKind | null;
  browsingRefName?: string | null;
  actionSubject: string;
}): string {
  const { headCode, headBranch, headKind, browsingRefName, actionSubject } = params;
  const browsingReadable = formatReadableRefLabel(browsingRefName);
  const currentHeadReadable =
    headKind === 'Normal' ? formatReadableRefLabel(headBranch) : null;
  if (
    browsingReadable.length > 0 &&
    browsingReadable !== 'HEAD' &&
    browsingReadable !== currentHeadReadable
  ) {
    return `实际生效对象为当前检出的 HEAD（${headCode}），不会${actionSubject}侧栏正在浏览的引用（${browsingReadable}）。`;
  }
  return `本次仅作用于当前检出的 HEAD（${headCode}），与侧栏当前选中浏览的引用相互独立。`;
}

/** 规范化非全零完整提交 OID（拒绝 40/64 位全零占位 OID，供标签检出目标绑定使用，W4A-R1-P1-08） */
function normalizeNonZeroCommitOid(rawOid: string | null | undefined): string | null {
  const normalized = normalizeOptionalCommitOid(rawOid);
  if (normalized === null || /^0+$/.test(normalized)) {
    return null;
  }
  return normalized;
}

/** 判定 Checkout 目标引用类别（本地分支 / 远端分支 / 标签 / 已是当前 HEAD / 自定义提交或引用）；短名解析严格保留同名本地分支优先语义并附带确认目标 OID（W4A-R1-P1-08） */
export function classifyCheckoutTargetRef(params: {
  targetRef: string;
  checkoutOptions: readonly CheckoutDialogOption[];
  headBranch: string | null;
  headKind: HeadKind | null;
  headOid: string | null;
}): {
  category: 'empty' | 'already_head' | 'local' | 'remote' | 'tag' | 'commit_or_custom';
  displayName: string;
  fullRef: string;
  targetOid: string | null;
} {
  const trimmed = params.targetRef.trim();
  if (trimmed.length === 0) {
    return {
      category: 'empty',
      displayName: '（尚未选择目标）',
      fullRef: '',
      targetOid: null,
    };
  }

  // 优先精确匹配完整引用名（refs/heads/...、refs/remotes/...、refs/tags/...）；
  // 短名匹配严格按「本地分支 > 远端分支 > 标签 > 其他」顺序解析，确保同名本地分支始终优先于同名标签
  const exactMatched = params.checkoutOptions.find((opt) => opt.value === trimmed);
  const matched =
    exactMatched ??
    (trimmed.startsWith('refs/')
      ? undefined
      : (params.checkoutOptions.find(
          (opt) =>
            opt.group === '本地分支' &&
            formatReadableRefLabel(opt.value) === trimmed,
        ) ??
        params.checkoutOptions.find(
          (opt) =>
            opt.group === '远端分支' &&
            formatReadableRefLabel(opt.value) === trimmed,
        ) ??
        params.checkoutOptions.find(
          (opt) =>
            opt.group === '标签' &&
            (formatReadableRefLabel(opt.value) === trimmed ||
              (trimmed.startsWith('tags/') && opt.value === `refs/${trimmed}`)),
        ) ??
        params.checkoutOptions.find(
          (opt) => formatReadableRefLabel(opt.value) === trimmed,
        )));

  const normalizedHeadBranch = formatReadableRefLabel(params.headBranch);
  const normalizedTargetOid = normalizeOptionalCommitOid(trimmed);
  const normalizedHeadOid = normalizeOptionalCommitOid(params.headOid);

  const isAlreadyHead =
    matched?.isHead === true ||
    (params.headKind === 'Normal' &&
      normalizedHeadBranch.length > 0 &&
      (trimmed === normalizedHeadBranch ||
        trimmed === `refs/heads/${normalizedHeadBranch}`)) ||
    (params.headKind === 'Detached' &&
      normalizedTargetOid !== null &&
      normalizedHeadOid !== null &&
      normalizedTargetOid === normalizedHeadOid);

  const displayName = formatReadableRefLabel(matched?.value ?? trimmed);
  const fullRef = matched?.value ?? trimmed;
  const targetOid = normalizeNonZeroCommitOid(matched?.targetOid);

  if (isAlreadyHead) {
    return { category: 'already_head', displayName, fullRef, targetOid };
  }
  if (trimmed.startsWith('refs/remotes/') || matched?.group === '远端分支') {
    return { category: 'remote', displayName, fullRef, targetOid };
  }
  if (trimmed.startsWith('refs/tags/') || matched?.group === '标签') {
    return { category: 'tag', displayName, fullRef, targetOid };
  }
  if (trimmed.startsWith('refs/heads/') || matched?.group === '本地分支') {
    return { category: 'local', displayName, fullRef, targetOid };
  }
  return { category: 'commit_or_custom', displayName, fullRef, targetOid };
}

/** 为 BranchOpDialog（Rename / Delete / Merge / Rebase / Checkout）构建结构化确认摘要 */
export function buildBranchOpSummary(
  ctx: BranchOpSummaryContext,
): BranchOpStructuredSummary {
  const { dialog, checkoutOptions, headBranch, headKind, headOid, browsingRefName } = ctx;
  const head = formatHeadIdentityLabel({ headBranch, headKind, headOid });

  if (dialog.kind === 'rebase') {
    const shortTargetOid = normalizeOptionalCommitOid(dialog.entry.targetOid)?.slice(0, 7) ?? null;
    const headline = head.isDetached
      ? `将当前分离头（${head.code}）的提交重放到 ${dialog.entry.shortName} 上`
      : `将当前分支（${head.code}）的提交重放到 ${dialog.entry.shortName} 上`;

    return {
      kind: 'rebase',
      headline,
      riskBadge: '重写历史',
      sourceLabel: '被重放提交（当前 HEAD）',
      sourceValue: head.code,
      sourceDetail: head.isDetached
        ? '当前处于分离头状态，将把该分离头上的独有提交按顺序重新应用到目标之上。'
        : `当前实际检出分支为 ${head.code}，变基会重写该分支的提交历史。`,
      targetLabel: '目标基准分支',
      targetValue: dialog.entry.shortName,
      targetDetail: shortTargetOid
        ? `目标引用 ${dialog.entry.fullName} · ${shortTargetOid}`
        : `目标引用 ${dialog.entry.fullName}`,
      strategyLabel: '变基策略',
      strategyValue: '逐提交重放（遇冲突进入恢复横幅，不自动强推）',
      strategyDetail:
        '工作区存在会被覆盖的未提交改动时会安全拒绝并保留原改动；若发生冲突将切回 Working Copy，支持逐提交解决后 Continue、Skip 或随时 Abort 还原。',
      riskLevel: 'high',
      riskTitle: '高注意 · 会重写当前 HEAD 提交历史',
      riskSummary: `变基会为当前 ${head.prefix}（${head.code}）生成新的提交 OID；若已推送至远端，后续请谨慎同步，客户端绝不会自动强推。`,
      headIdentityNote: buildHeadVsBrowsingNote({
        headCode: head.code,
        headBranch,
        headKind,
        browsingRefName,
        actionSubject: '改写',
      }),
    };
  }

  if (dialog.kind === 'merge') {
    const shortSourceOid = normalizeOptionalCommitOid(dialog.entry.targetOid)?.slice(0, 7) ?? null;
    const headline = `将 ${dialog.entry.shortName} 合入${head.prefix} ${head.code}`;

    return {
      kind: 'merge',
      headline,
      riskBadge: dialog.noFastForward ? '强制合并提交' : '可能冲突',
      sourceLabel: '来源分支（被合入）',
      sourceValue: dialog.entry.shortName,
      sourceDetail: shortSourceOid
        ? `完整引用 ${dialog.entry.fullName} · ${shortSourceOid}`
        : `完整引用 ${dialog.entry.fullName}`,
      targetLabel: '目标分支（当前 HEAD）',
      targetValue: head.code,
      targetDetail: head.isDetached
        ? '当前处于分离头状态，合入结果将直接更新分离头指针。'
        : `当前实际检出分支（HEAD），合并结果将合入并推进 ${head.code}。`,
      strategyLabel: '合并策略',
      strategyValue: dialog.noFastForward
        ? '强制创建合并提交（--no-ff）'
        : '默认策略（允许快进 / 遵循仓库 merge.ff，支持 --ff-only）',
      strategyDetail: dialog.noFastForward
        ? '即使可直接快进也会保留双父合并提交以记录合入边界；若遇冲突将进入冲突恢复流程，可随时 Abort 安全中止。'
        : '若无分叉且仓库允许快进则直接快进；若仓库配置了 merge.ff=only（--ff-only）且存在分叉将被安全拒绝；分叉合入时创建合并提交。遇冲突可前往状态横幅解决或随时中止。',
      riskLevel: 'medium',
      riskTitle: '中等风险 · 可能出现合并冲突',
      riskSummary:
        '工作区存在会被覆盖的未提交改动时会安全拒绝并完整保留原改动；若发生文件冲突，将切回 Working Copy 状态横幅引导解决并暂存，也可随时中止（Merge 不提供 Skip）。',
      headIdentityNote: buildHeadVsBrowsingNote({
        headCode: head.code,
        headBranch,
        headKind,
        browsingRefName,
        actionSubject: '合入到',
      }),
    };
  }

  if (dialog.kind === 'delete') {
    const shortLockedOid = dialog.expectedOid ? dialog.expectedOid.slice(0, 7) : null;
    const riskLevel: BranchOpRiskLevel =
      dialog.force || dialog.requiresReconfirmation ? 'high' : 'low';
    const headline = dialog.force
      ? `强制删除本地分支 ${dialog.entry.shortName}（-D）`
      : `安全删除本地分支 ${dialog.entry.shortName}（-d）`;

    return {
      kind: 'delete',
      headline,
      riskBadge: dialog.requiresReconfirmation
        ? '需重新确认'
        : dialog.force
          ? '强制删除 (-D)'
          : '安全删除 (-d)',
      sourceLabel: '待删除分支',
      sourceValue: dialog.entry.shortName,
      sourceDetail: shortLockedOid
        ? `${dialog.fullRefName} · 锁定提交 ${shortLockedOid}`
        : dialog.fullRefName,
      targetLabel: '影响范围',
      targetValue: '仅移除本地分支引用',
      targetDetail: '不会删除远端同名分支、标签或工作区本地文件。',
      strategyLabel: '删除策略',
      strategyValue: dialog.force ? '强制删除（git branch -D）' : '普通安全删除（git branch -d）',
      strategyDetail: dialog.force
        ? '跳过未合并检查并强制删除本地引用；执行前仍会校验锁定提交 OID，若期间分支已更新将拒绝删除。'
        : '仅删除已完整合并的本地分支；若包含尚未合并的提交，Git 会安全拒绝并保留该分支。',
      riskLevel,
      riskTitle: dialog.requiresReconfirmation
        ? '高风险 · 分支指向已变化，须重新确认'
        : dialog.force
          ? '高风险 · 未合并提交将失去分支引用'
          : '低风险 · 未合并提交受安全保护',
      riskSummary: dialog.requiresReconfirmation
        ? '自打开本对话框以来，该分支指向的提交 OID 已发生变更，已中止本次删除；请关闭后核对最新提交再重新操作。'
        : dialog.force
          ? '强制删除（-D）会直接移除未合并提交的分支引用，未合并提交将失去分支指针且不再可见于常规分支树，请务必核对提交后再确认。'
          : '普通删除（-d）不会误删未合并分支；若被 Git 拒绝，可核对历史后按需勾选「强制删除（-D）」。',
      headIdentityNote: null,
    };
  }

  if (dialog.kind === 'rename') {
    const isCurrentHead =
      dialog.entry.isHead ||
      (headKind === 'Normal' &&
        formatReadableRefLabel(headBranch) === dialog.entry.shortName);
    const trimmedNewName = dialog.newName.trim();
    const targetNameDisplay =
      trimmedNewName.length > 0 ? trimmedNewName : '（待输入新分支名）';

    return {
      kind: 'rename',
      headline: `将本地分支 ${dialog.entry.shortName} 重命名为 ${targetNameDisplay}`,
      riskBadge: isCurrentHead ? '同步更新 HEAD' : '仅本地重命名',
      sourceLabel: '原分支名',
      sourceValue: dialog.entry.shortName,
      sourceDetail: isCurrentHead
        ? `${dialog.entry.fullName} · 当前检出分支（HEAD）`
        : `${dialog.entry.fullName} · 非当前检出分支`,
      targetLabel: '新分支名',
      targetValue: targetNameDisplay,
      targetDetail:
        trimmedNewName.length > 0 && trimmedNewName !== dialog.entry.shortName
          ? `新引用路径 refs/heads/${trimmedNewName}`
          : '请输入与原名称不同且合法的本地分支短名。',
      strategyLabel: '重命名策略',
      strategyValue: isCurrentHead
        ? '原地重命名当前分支并同步更新 HEAD'
        : '原地重命名本地分支（git branch -m）',
      strategyDetail: isCurrentHead
        ? '重命名当前检出分支会同步更新 HEAD 指向新名称，不改动工作区和暂存区中的任何文件。'
        : '仅更新本地分支引用与既有上游跟踪配置，不会切换当前 HEAD，也不改动工作区文件。',
      riskLevel: 'low',
      riskTitle: '低风险 · 不改动工作区文件',
      riskSummary:
        '仅影响本地分支名称，不会修改远端分支；若目标分支名已存在将被安全拒绝。',
      headIdentityNote: null,
    };
  }

  // checkout
  const targetInfo = classifyCheckoutTargetRef({
    targetRef: dialog.targetRef,
    checkoutOptions,
    headBranch,
    headKind,
    headOid,
  });

  const isDetachingTarget =
    targetInfo.category === 'remote' ||
    targetInfo.category === 'tag' ||
    targetInfo.category === 'commit_or_custom';

  const headline =
    targetInfo.category === 'empty'
      ? `从${head.prefix} ${head.code} 切换/检出目标引用`
      : targetInfo.category === 'already_head'
        ? `目标 ${targetInfo.displayName} 已是当前 HEAD`
        : `从 ${head.code} 检出到 ${targetInfo.displayName}`;

  const targetDetailMap: Record<typeof targetInfo.category, string> = {
    empty: '请从下拉列表中选择分支/标签，或在下方直接输入目标引用或提交 SHA。',
    already_head: '当前工作区已检出在该目标位置，无需重复检出。',
    local: `本地分支引用 ${targetInfo.fullRef}，检出后 HEAD 将附着到该分支。`,
    remote: `远端引用 ${targetInfo.fullRef}，直接检出会进入分离头（Detached HEAD）。`,
    tag: `标签引用 ${targetInfo.fullRef}，直接检出会进入分离头（Detached HEAD）。`,
    commit_or_custom: `自定义引用或提交 ${targetInfo.fullRef}，直接检出提交会进入分离头（Detached HEAD）。`,
  };

  const strategyValueMap: Record<typeof targetInfo.category, string> = {
    empty: '安全检出（保护未提交改动）',
    already_head: '当前已检出该目标（无需切换）',
    local: '切换本地分支（保护未提交改动）',
    remote: '直接检出远端引用（将进入分离头）',
    tag: '直接检出标签（将进入分离头）',
    commit_or_custom: '检出自定义引用 / 提交（可能进入分离头）',
  };

  const strategyDetailMap: Record<typeof targetInfo.category, string> = {
    empty: '若工作区存在会被目标覆盖的未提交改动，Git 会安全拒绝并保留原改动。',
    already_head: '如需切换工作分支，请改选其他本地分支、远端分支、标签或提交。',
    local: '若工作区存在会被覆盖的未提交改动，操作会被安全拒绝，绝不静默丢弃改动。',
    remote:
      '如果打算基于该远端分支继续开发并跟踪上游，建议在侧栏右键该远端分支选择「创建本地跟踪分支…」。',
    tag: '检出标签适合只读排查或基于此标签创建新分支；在分离头直接提交后需及时建分支保存。',
    commit_or_custom:
      '直接检出提交 OID 将进入分离头状态；如需继续开发，可在状态横幅中点击「在此创建分支」。',
  };

  return {
    kind: 'checkout',
    headline,
    riskBadge:
      targetInfo.category === 'already_head'
        ? '已是当前 HEAD'
        : isDetachingTarget
          ? '将进入分离头'
          : '安全检出',
    sourceLabel: '当前检出（HEAD）',
    sourceValue: head.code,
    sourceDetail: head.isDetached
      ? '当前位于分离头指针；切换到本地分支即可恢复常规分支附着态。'
      : '当前检出的本地分支。',
    targetLabel: '目标引用',
    targetValue: targetInfo.displayName,
    targetDetail: targetDetailMap[targetInfo.category],
    strategyLabel: '检出策略',
    strategyValue: strategyValueMap[targetInfo.category],
    strategyDetail: strategyDetailMap[targetInfo.category],
    riskLevel: isDetachingTarget ? 'medium' : 'low',
    riskTitle:
      targetInfo.category === 'already_head'
        ? '提示 · 目标已是当前 HEAD'
        : targetInfo.category === 'remote'
          ? '注意 · 直接检出远端分支会进入分离头'
          : targetInfo.category === 'tag'
            ? '注意 · 检出标签会进入分离头'
            : targetInfo.category === 'commit_or_custom'
              ? '注意 · 可能进入分离头（Detached HEAD）'
              : '低风险 · 脏工作区改动受保护',
    riskSummary:
      targetInfo.category === 'already_head'
        ? '目标与当前 HEAD 一致，不会产生分支切换；请选择其他目标引用。'
        : targetInfo.category === 'remote'
          ? '直接检出远端引用会进入分离头（Detached HEAD）；若要持续提交并建立 upstream，请优先使用「创建本地跟踪分支…」。'
          : targetInfo.category === 'tag'
            ? '检出标签后 HEAD 不附着于任何本地分支，如需修改代码建议基于该标签新建本地分支。'
            : targetInfo.category === 'commit_or_custom'
              ? '检出提交或非本地分支引用会进入分离头状态；同时工作区冲突改动会受 Git 保护不被静默覆盖。'
              : '若当前工作区存在会被覆盖的未提交改动，Git 会安全拒绝切换并完整保留原改动。',
    headIdentityNote: null,
  };
}

/** 为 BranchCreateDialog 构建结构化确认摘要（覆盖本地分支 / 远端跟踪 / 分离头 / Unborn / 自定义起点） */
export function buildBranchCreateSummary(
  ctx: BranchCreateSummaryContext,
): BranchOpStructuredSummary {
  const {
    snapshot,
    currentSummary,
    branchName,
    startPointSelect,
    customStartPoint,
    startPointKind,
    trackUpstream,
    trackingUpstreamLabel,
    checkoutAfterCreate,
    localBranchItems,
    unbornCheckoutConflictError,
  } = ctx;

  const isUnborn = snapshot?.headKind === 'Unborn';
  const isDetached = snapshot?.headKind === 'Detached';
  const trimmedName = branchName.trim();
  const displayTargetName = trimmedName.length > 0 ? trimmedName : '（待输入新分支名）';

  const rawExplicitStart =
    startPointSelect === CUSTOM_START_POINT_SENTINEL
      ? customStartPoint
      : startPointSelect.length > 0
        ? startPointSelect
        : null;
  const trimmedExplicit = rawExplicitStart?.trim() ?? '';

  let sourceLabel = '创建起点';
  let sourceValue = '';
  let sourceDetail: string | null = null;

  if (trackUpstream || startPointKind === 'remote_tracking') {
    sourceLabel = '起点（远端分支）';
    sourceValue =
      trackingUpstreamLabel?.trim() ||
      formatReadableRefLabel(trimmedExplicit) ||
      '远端跟踪分支';
    sourceDetail = `将基于远端引用 ${trimmedExplicit || sourceValue} 创建本地分支，并自动建立 upstream 上游跟踪关系。`;
  } else if (
    trimmedExplicit.length > 0 &&
    normalizeOptionalCommitOid(trimmedExplicit) !== null
  ) {
    const shortOid = trimmedExplicit.slice(0, 7);
    const matchesDetachedHead =
      isDetached &&
      normalizeOptionalCommitOid(snapshot?.headOid) !== null &&
      normalizeOptionalCommitOid(trimmedExplicit) === normalizeOptionalCommitOid(snapshot?.headOid);
    sourceLabel = matchesDetachedHead ? '起点（分离头提交）' : '起点（提交 OID）';
    sourceValue = matchesDetachedHead ? `detached @ ${shortOid}` : `提交 ${shortOid}`;
    sourceDetail = matchesDetachedHead
      ? '直接锁定当前分离头提交 OID（跳过同名本地分支映射），创建并检出后即可安全脱离分离头状态。'
      : `以提交 ${trimmedExplicit} 为起点创建本地分支，不依赖当前 HEAD 分支。`;
  } else if (startPointSelect === CUSTOM_START_POINT_SENTINEL && trimmedExplicit.length > 0) {
    const readable = formatReadableRefLabel(trimmedExplicit);
    if (trimmedExplicit.startsWith('refs/remotes/')) {
      sourceLabel = '起点（远端引用）';
      sourceValue = readable;
      sourceDetail = `以远端引用 ${trimmedExplicit} 为起点创建普通本地分支（不自动绑定 upstream）。`;
    } else if (trimmedExplicit.startsWith('refs/tags/')) {
      sourceLabel = '起点（标签引用）';
      sourceValue = readable;
      sourceDetail = `以标签 ${trimmedExplicit} 指向的提交为起点创建本地分支。`;
    } else {
      sourceLabel = '起点（自定义引用）';
      sourceValue = readable;
      sourceDetail = `将以自定义引用 ${trimmedExplicit} 解析出的提交作为新分支起点。`;
    }
  } else if (trimmedExplicit.length > 0) {
    const matchedLocal = localBranchItems.find(
      (b) => b.fullName === trimmedExplicit || b.shortName === trimmedExplicit,
    );
    sourceLabel = '起点（本地分支）';
    sourceValue = matchedLocal ? matchedLocal.shortName : formatReadableRefLabel(trimmedExplicit);
    sourceDetail = matchedLocal
      ? `${matchedLocal.fullName} · ${matchedLocal.targetOid.slice(0, 7)}`
      : `基于本地分支 ${trimmedExplicit} 创建新分支。`;
  } else if (isUnborn) {
    const unbornName = formatReadableRefLabel(snapshot?.headBranch) || '初始分支';
    sourceLabel = '起点（空仓库 HEAD）';
    sourceValue = `空仓库 Unborn HEAD (${unbornName})`;
    sourceDetail =
      '当前空仓库尚无任何提交，无法直接基于空 HEAD 创建分支；请先完成首个提交，或从远端分支创建跟踪分支。';
  } else if (isDetached) {
    const shortOid = snapshot?.headOid?.trim().slice(0, 7) ?? '';
    sourceLabel = '起点（当前分离头）';
    sourceValue = shortOid.length > 0 ? `detached @ ${shortOid}` : 'HEAD (detached)';
    sourceDetail =
      '基于当前分离头所在提交创建本地分支；勾选创建后检出即可退出分离头并保存后续提交。';
  } else {
    sourceLabel = '起点（当前 HEAD）';
    sourceValue = currentSummary.displayLabel;
    sourceDetail = '基于当前检出分支的最新提交创建新本地分支。';
  }

  const upstreamPart = trackUpstream
    ? `自动建立上游跟踪（${trackingUpstreamLabel ?? formatReadableRefLabel(trimmedExplicit)}）`
    : '不建立远端上游跟踪';
  const checkoutPart = checkoutAfterCreate
    ? '创建后立即检出并切换 HEAD'
    : '仅创建分支引用，保留当前 HEAD 不变';

  const strategyValue = trackUpstream
    ? checkoutAfterCreate
      ? '建立本地跟踪分支并立即检出'
      : '仅建立本地跟踪分支（不切换 HEAD）'
    : checkoutAfterCreate
      ? '创建本地分支并立即检出'
      : '仅创建本地分支（不切换 HEAD）';

  let riskLevel: BranchOpRiskLevel = 'low';
  let riskBadge = trackUpstream ? '跟踪远端' : '本地创建';
  let riskTitle = '低风险 · 安全创建本地分支';
  let riskSummary =
    '仅在本地创建分支引用，不会自动推送至远端；若创建后检出且目标与当前工作区存在冲突改动，Git 会安全拒绝并保留原改动。';

  if (unbornCheckoutConflictError) {
    riskLevel = 'high';
    riskBadge = 'Unborn 冲突';
    riskTitle = '已拦截 · 未出生仓库同名 HEAD 冲突';
    riskSummary = unbornCheckoutConflictError;
  } else if (isUnborn && trimmedExplicit.length === 0 && !trackUpstream) {
    riskLevel = 'medium';
    riskBadge = '空仓库限制';
    riskTitle = '提示 · 空仓库尚无提交';
    riskSummary =
      '当前仓库处于 Unborn（未出生）状态且无历史提交，无法基于当前 HEAD 建分支；请先提交首个提交或指定已有远端分支起点。';
  } else if (isDetached && !checkoutAfterCreate) {
    riskLevel = 'medium';
    riskBadge = '仍留分离头';
    riskTitle = '注意 · 创建后仍保持分离头状态';
    riskSummary =
      '已取消「创建后立即检出」，分支创建成功后工作区仍停留在 Detached HEAD；如希望后续提交落在新分支上，建议勾选立即检出。';
  } else if (isDetached && checkoutAfterCreate) {
    riskLevel = 'low';
    riskBadge = '退出分离头';
    riskTitle = '推荐 · 创建并附着到新本地分支';
    riskSummary =
      '创建并检出后将从分离头安全附着到新分支，后续提交将被该分支正常记录。';
  }

  const headline = trackUpstream
    ? `从远端 ${sourceValue} 创建本地跟踪分支 ${displayTargetName}`
    : `从 ${sourceValue} 创建分支 ${displayTargetName}`;

  return {
    kind: 'create',
    headline,
    riskBadge,
    sourceLabel,
    sourceValue,
    sourceDetail,
    targetLabel: '新建分支',
    targetValue: displayTargetName,
    targetDetail: `${upstreamPart} · ${checkoutPart}`,
    strategyLabel: '创建策略',
    strategyValue,
    strategyDetail: `${upstreamPart}；${checkoutPart}。`,
    riskLevel,
    riskTitle,
    riskSummary,
    headIdentityNote: null,
  };
}
