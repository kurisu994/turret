// 侧边栏 TAGS 区块与 TagDialog 纯视图模型、元数据格式化与表单校验（12E.2）：
// - 区分轻量标签（Lightweight）与附注标签（Annotated）、6 种签名状态、7 种逐 ref 推送状态；
// - 严格识别非 UTF-8 不可写标签（[non-utf8:...]）并禁用所有写/推送/检出操作；
// - 复用 validateTagNameField 与远端单 pushUrl 校验，保持前后端契约严格对称。
import {
  validateTagNameField,
  type RemoteEntry,
  type RepoSnapshot,
  type TagEntry,
  type TagKind,
  type TagPushRefStatus,
  type TagSignatureStatus,
} from '$lib/ipc';
import type { CommitSummaryEntry, RefTreeSnapshot } from '$lib/ipc_m11';
import {
  getReadOnlyTagReason,
  isTagEntryReadOnly,
  isUnwritableNonUtf8TagName,
  resolveEffectiveSinglePushUrl,
  type RemoteSinglePushUrlResolution,
} from '../../app/tag-operation-types';

export { getReadOnlyTagReason, isTagEntryReadOnly, isUnwritableNonUtf8TagName };

/** 标签管理对话框模式 */
export type TagDialogMode =
  | 'create'
  | 'delete_local'
  | 'push'
  | 'delete_remote';

/** 创建标签初始目标（支持来自历史提交右键菜单的精确锁定提交或侧栏默认 HEAD） */
export interface TagCreateTargetPreset {
  readonly targetRef: string;
  readonly expectedTargetOid: string;
  readonly displayLabel: string;
  readonly subject?: string | null;
  readonly lockedToCommit: boolean;
}

/** 打开标签管理对话框时的请求载荷 */
export type TagDialogRequest =
  | {
      readonly mode: 'create';
      readonly presetTarget?: TagCreateTargetPreset | null;
    }
  | {
      readonly mode: 'delete_local';
      readonly tag: TagEntry;
    }
  | {
      readonly mode: 'push';
      readonly pushScope: 'single';
      readonly tag: TagEntry;
    }
  | {
      readonly mode: 'push';
      readonly pushScope: 'all';
    }
  | {
      readonly mode: 'delete_remote';
      readonly tag: TagEntry;
    };

/** 标签上下文菜单动作标识 */
export type TagContextActionId =
  | 'browse'
  | 'checkout'
  | 'push_single'
  | 'delete_local'
  | 'delete_remote';

/** 标签上下文菜单条目 */
export interface TagContextMenuItem {
  readonly id: TagContextActionId;
  readonly label: string;
  readonly description: string | null;
  readonly disabled: boolean;
  readonly disabledReason: string | null;
  readonly destructive?: boolean;
}

/** 创建标签可选目标下拉项 */
export interface TagCreateTargetOption {
  readonly id: string;
  readonly targetRef: string;
  readonly expectedTargetOid: string;
  readonly label: string;
}

/** 创建标签表单校验结果 */
export interface TagCreateValidationResult {
  readonly ok: boolean;
  readonly nameError: string | null;
  readonly targetError: string | null;
  readonly messageError: string | null;
  readonly signingKeyError: string | null;
}

/** 远端唯一可推送地址解析结果 */
export type RemotePushTargetResolution = RemoteSinglePushUrlResolution;

/** 格式化标签类型中文标签 */
export function formatTagKindLabel(kind: TagKind): string {
  return kind === 'Annotated' ? '附注' : '轻量';
}

/** 格式化标签签名状态中文徽标 */
export function formatTagSignatureBadge(status: TagSignatureStatus): {
  readonly label: string;
  readonly tone: 'neutral' | 'success' | 'warning' | 'error';
  readonly showBadge: boolean;
} {
  switch (status) {
    case 'Unsigned':
      return { label: '未签名', tone: 'neutral', showBadge: false };
    case 'SignedValid':
      return { label: '签名有效', tone: 'success', showBadge: true };
    case 'SignedInvalid':
      return { label: '签名无效', tone: 'error', showBadge: true };
    case 'SignedUntrusted':
      return { label: '签名不受信任', tone: 'warning', showBadge: true };
    case 'SignedUnknownKey':
      return { label: '未知签名密钥', tone: 'warning', showBadge: true };
    case 'Unverified':
      return { label: '已签名（未核验）', tone: 'neutral', showBadge: true };
  }
}

/** 格式化单条远端标签同步逐 ref 状态 */
export function formatTagPushRefStatus(status: TagPushRefStatus): {
  readonly label: string;
  readonly tone: 'success' | 'neutral' | 'warning' | 'error';
} {
  switch (status) {
    case 'Created':
      return { label: '已创建', tone: 'success' };
    case 'Updated':
      return { label: '已更新', tone: 'success' };
    case 'Deleted':
      return { label: '已删除', tone: 'success' };
    case 'UpToDate':
      return { label: '已最新（跳过）', tone: 'neutral' };
    case 'Rejected':
      return { label: '已拒绝', tone: 'error' };
    case 'Failed':
      return { label: '失败', tone: 'error' };
    case 'Unknown':
      return { label: '状态未知', tone: 'warning' };
  }
}

/** 格式化附注标签打标时间戳为本地紧凑时间字符串 */
export function formatTagTimestamp(timestampMs: number | null | undefined): string | null {
  if (
    typeof timestampMs !== 'number' ||
    !Number.isFinite(timestampMs) ||
    timestampMs <= 0
  ) {
    return null;
  }
  const d = new Date(timestampMs);
  if (Number.isNaN(d.getTime())) {
    return null;
  }
  const year = d.getFullYear();
  const month = String(d.getMonth() + 1).padStart(2, '0');
  const day = String(d.getDate()).padStart(2, '0');
  const hour = String(d.getHours()).padStart(2, '0');
  const minute = String(d.getMinutes()).padStart(2, '0');
  return `${year}-${month}-${day} ${hour}:${minute}`;
}

/** 从历史提交条目构造创建标签目标预设（严密绑定提交 OID） */
export function buildTagPresetFromCommit(
  entry: CommitSummaryEntry,
): TagCreateTargetPreset {
  return {
    targetRef: entry.oid,
    expectedTargetOid: entry.oid,
    displayLabel: `${entry.shortOid} · ${entry.subject || '(无提交说明)'}`,
    subject: entry.subject || null,
    lockedToCommit: true,
  };
}

/** 构建创建标签可选目标引用下拉列表（优先当前 HEAD，其次本地分支） */
export function buildTagCreateTargetOptions(
  snapshot: RepoSnapshot | null,
  refs: RefTreeSnapshot | null,
): readonly TagCreateTargetOption[] {
  const options: TagCreateTargetOption[] = [];
  if (snapshot !== null && snapshot.headOid !== null && snapshot.headKind !== 'Unborn') {
    const shortOid = snapshot.headOid.slice(0, 7);
    const headLabel =
      snapshot.headKind === 'Detached'
        ? `当前分离头 HEAD (${shortOid})`
        : `当前分支 ${snapshot.headBranch ?? 'HEAD'} (${shortOid})`;
    options.push({
      id: 'head',
      targetRef:
        snapshot.headKind === 'Normal' && snapshot.headBranch
          ? `refs/heads/${snapshot.headBranch}`
          : 'HEAD',
      expectedTargetOid: snapshot.headOid,
      label: headLabel,
    });
  }

  if (refs !== null) {
    for (const branch of refs.localBranches) {
      if (!branch.targetOid || branch.targetOid.trim().length === 0) {
        continue;
      }
      if (options.some((opt) => opt.targetRef === branch.fullName)) {
        continue;
      }
      options.push({
        id: branch.fullName,
        targetRef: branch.fullName,
        expectedTargetOid: branch.targetOid,
        label: `本地分支 ${branch.shortName} (${branch.targetOid.slice(0, 7)})`,
      });
    }
  }
  return options;
}

/** 即时校验创建标签表单（名称格式、重名禁覆盖、目标 OID、附注说明与签名密钥） */
export function validateTagCreateDraft(params: {
  readonly name: string;
  readonly kind: TagKind;
  readonly targetRef: string;
  readonly expectedTargetOid: string;
  readonly message: string;
  readonly sign: boolean;
  readonly signingKey: string;
  readonly existingTagNames: readonly string[];
}): TagCreateValidationResult {
  const nameErrors: string[] = [];
  validateTagNameField(params.name, '标签名称', nameErrors);
  if (nameErrors.length === 0 && params.existingTagNames.includes(params.name)) {
    nameErrors.push(`标签 "${params.name}" 已存在，禁止静默覆盖，请更换标签名称。`);
  }

  let targetError: string | null = null;
  if (
    params.targetRef.trim().length === 0 ||
    !/^[0-9a-fA-F]{40}(?:[0-9a-fA-F]{24})?$/.test(params.expectedTargetOid.trim())
  ) {
    targetError = '缺少有效的目标提交 OID（当前仓库可能尚无提交）。';
  }

  let messageError: string | null = null;
  let signingKeyError: string | null = null;
  if (params.kind === 'Annotated') {
    if (params.message.trim().length === 0) {
      messageError = '附注标签必须填写非空的附注说明。';
    }
    if (params.sign && params.signingKey.trim().length > 0) {
      const trimmedKey = params.signingKey.trim();
      if (trimmedKey.startsWith('-')) {
        signingKeyError = "签名密钥标识不得以 '-' 开头。";
      } else if (/\s/.test(trimmedKey)) {
        signingKeyError = '签名密钥标识不得包含空白字符。';
      }
    }
  }

  return {
    ok:
      nameErrors.length === 0 &&
      targetError === null &&
      messageError === null &&
      signingKeyError === null,
    nameError: nameErrors[0] ?? null,
    targetError,
    messageError,
    signingKeyError,
  };
}

/** 解析选定远端的唯一可推送地址（与 Wave 4A 后端单推送端点红线严格对称） */
export function resolveRemoteSinglePushUrl(
  remote: RemoteEntry | null | undefined,
): RemotePushTargetResolution {
  return resolveEffectiveSinglePushUrl(remote);
}

/** 构建单个标签行的上下文菜单项（严格保护非 UTF-8 不可写标签） */
export function buildTagContextMenuItems(
  tag: TagEntry,
  options: {
    readonly isBusy?: boolean;
    readonly disabled?: boolean;
    readonly disabledReason?: string | null;
    readonly hasRemotes?: boolean;
  } = {},
): readonly TagContextMenuItem[] {
  const readOnly = isTagEntryReadOnly(tag);
  const readOnlyReason = readOnly
    ? (getReadOnlyTagReason(tag) ?? '该标签包含非 UTF-8 原始字节，仅支持只读查看')
    : null;
  const blocked = options.isBusy === true || options.disabled === true;
  const blockedReason = options.isBusy
    ? '仓库正在执行其他操作，请稍后再试'
    : options.disabled
      ? (options.disabledReason ?? '当前仓库暂不可执行标签写操作')
      : null;
  const hasRemotes = options.hasRemotes !== false;

  const writeReason = readOnlyReason ?? blockedReason;
  const writeDisabled = readOnly || blocked;
  const remoteReason =
    writeReason ?? (!hasRemotes ? '当前仓库尚未配置任何远端' : null);
  const remoteDisabled = writeDisabled || !hasRemotes;

  return [
    {
      id: 'browse',
      label: '浏览标签指向提交历史',
      description: readOnly
        ? null
        : `查看 ${tag.name}（${tag.targetOid.slice(0, 7)}）的历史记录`,
      disabled: readOnly,
      disabledReason: readOnlyReason,
    },
    {
      id: 'checkout',
      label: '检出标签（分离头）',
      description: writeDisabled
        ? null
        : `按锁定提交 ${tag.targetOid.slice(0, 7)} 检出至分离头状态`,
      disabled: writeDisabled,
      disabledReason: writeReason,
    },
    {
      id: 'push_single',
      label: '推送此标签到远端…',
      description: remoteDisabled
        ? null
        : `将 ${tag.name} 推送至选定远端`,
      disabled: remoteDisabled,
      disabledReason: remoteReason,
    },
    {
      id: 'delete_local',
      label: '删除本地标签…',
      description: writeDisabled
        ? null
        : '仅删除本地标签，不影响远端仓库',
      disabled: writeDisabled,
      disabledReason: writeReason,
      destructive: true,
    },
    {
      id: 'delete_remote',
      label: '删除远端标签…',
      description: remoteDisabled
        ? null
        : '先只读查询远端目标 OID，再二次确认删除',
      disabled: remoteDisabled,
      disabledReason: remoteReason,
      destructive: true,
    },
  ];
}
