// 侧边栏 REMOTES 区块与 RemoteDialog 纯视图模型与表单校验逻辑（12D.3）：
// - 与 Wave 4A 后端 validateRemoteNameField / validateRemoteUrlField 严格对称；
// - 支持 Fetch URL 多值槽位选择、显式 Push URL 槽位选择与恢复继承（resetPushUrlToInherited）互斥校验；
// - 识别外部只读配置来源（sourceScope !== 'local' / editable === false）与含脱敏凭据的 URL 条目。
import {
  validateRemoteNameField,
  validateRemoteUrlField,
  type RemoteEntry,
  type RemoteUrlEntry,
} from '$lib/ipc';
import type { SetRemoteUrlInput } from '../../app/remote-operations';

/** 远端管理对话框模式 */
export type RemoteDialogMode = 'add' | 'edit' | 'rename' | 'delete' | 'prune';

/** 打开远端管理对话框时的请求载荷 */
export type RemoteDialogRequest =
  | { readonly mode: 'add' }
  | { readonly mode: 'edit'; readonly remote: RemoteEntry }
  | { readonly mode: 'rename'; readonly remote: RemoteEntry }
  | { readonly mode: 'delete'; readonly remote: RemoteEntry }
  | { readonly mode: 'prune'; readonly remote: RemoteEntry };

/** 远端上下文菜单动作标识 */
export type RemoteContextActionId = 'edit' | 'rename' | 'prune' | 'delete';

/** 远端上下文菜单条目 */
export interface RemoteContextMenuItem {
  readonly id: RemoteContextActionId;
  readonly label: string;
  readonly description: string | null;
  readonly disabled: boolean;
  readonly disabledReason: string | null;
  readonly destructive?: boolean;
}

/** 添加远端表单校验结果 */
export interface RemoteAddValidationResult {
  readonly ok: boolean;
  readonly nameError: string | null;
  readonly fetchUrlError: string | null;
  readonly pushUrlError: string | null;
}

/** 编辑远端 URL 表单校验结果 */
export interface RemoteEditValidationResult {
  readonly ok: boolean;
  readonly hasChanges: boolean;
  readonly fetchUrlError: string | null;
  readonly pushUrlError: string | null;
  readonly generalError: string | null;
  readonly payload: SetRemoteUrlInput | null;
}

/** 重命名远端表单校验结果 */
export interface RemoteRenameValidationResult {
  readonly ok: boolean;
  readonly newNameError: string | null;
}

/** 格式化配置来源中文标签 */
export function formatRemoteSourceScopeLabel(scope: string): string {
  const lower = scope.trim().toLowerCase();
  if (lower === 'local') {
    return '本地配置';
  }
  if (lower === 'included') {
    return '外部引入（只读）';
  }
  if (lower === 'global') {
    return '全局配置（只读）';
  }
  if (lower === 'system') {
    return '系统配置（只读）';
  }
  if (lower === 'worktree') {
    return '工作树配置（只读）';
  }
  return `${scope}（只读）`;
}

/** 读取远端 Fetch URL 条目列表（兼容未返回详细 entries 时的降级场景） */
export function resolveFetchUrlEntries(
  remote: RemoteEntry,
): readonly RemoteUrlEntry[] {
  if (remote.fetchUrlEntries && remote.fetchUrlEntries.length > 0) {
    return remote.fetchUrlEntries;
  }
  return remote.fetchUrls.map((url, idx) => ({
    entryId: `fallback-fetch-${idx}`,
    displayUrl: url,
    hasRedactedCredentials: remote.hasRedactedCredentials === true,
    sourceScope: 'local',
    editable: true,
  }));
}

/** 读取远端显式 Push URL 条目列表（仅在非继承态或后端返回了显式 pushUrlEntries 时非空） */
export function resolveExplicitPushUrlEntries(
  remote: RemoteEntry,
): readonly RemoteUrlEntry[] {
  if (remote.pushUrlEntries && remote.pushUrlEntries.length > 0) {
    return remote.pushUrlEntries;
  }
  if (remote.pushUrlInherited) {
    return [];
  }
  return remote.pushUrls.map((url, idx) => ({
    entryId: `fallback-push-${idx}`,
    displayUrl: url,
    hasRedactedCredentials: remote.hasRedactedCredentials === true,
    sourceScope: 'local',
    editable: true,
  }));
}

/** 判断条目标识是否为后端签发的 64 位 SHA-256 entryId */
function isRealSha256EntryId(entryId: string | null | undefined): boolean {
  return (
    typeof entryId === 'string' &&
    /^[0-9a-fA-F]{64}$/.test(entryId) &&
    !/^0+$/.test(entryId)
  );
}

/** 即时校验添加远端表单（名称规范、重名、Fetch URL 与可选独立 Push URL） */
export function validateRemoteAddDraft(params: {
  readonly name: string;
  readonly fetchUrl: string;
  readonly pushUrl: string;
  readonly existingNames: readonly string[];
}): RemoteAddValidationResult {
  const nameErrors: string[] = [];
  validateRemoteNameField(params.name, '远端名称', nameErrors);
  if (
    nameErrors.length === 0 &&
    params.existingNames.includes(params.name)
  ) {
    nameErrors.push(`远端 "${params.name}" 已存在，请更换其他名称。`);
  }

  const fetchErrors: string[] = [];
  validateRemoteUrlField(params.fetchUrl, 'Fetch URL', fetchErrors);

  const pushErrors: string[] = [];
  if (params.pushUrl.length > 0) {
    validateRemoteUrlField(params.pushUrl, 'Push URL', pushErrors);
  }

  return {
    ok:
      nameErrors.length === 0 &&
      fetchErrors.length === 0 &&
      pushErrors.length === 0,
    nameError: nameErrors[0] ?? null,
    fetchUrlError: fetchErrors[0] ?? null,
    pushUrlError: pushErrors[0] ?? null,
  };
}

/**
 * 即时校验编辑远端 URL 表单并构造精确的 `SetRemoteUrlInput` 载荷：
 * - 严格按槽位（`targetFetchUrlEntryId` / `targetPushUrlEntryId`）与前置期望值绑定；
 * - 禁止修改 `editable === false` 的外部配置条目；
 * - 勾选 `resetPushUrlToInherited` 时与 `pushUrl` 严格互斥。
 */
export function validateRemoteEditDraft(params: {
  readonly remote: RemoteEntry;
  readonly selectedFetchEntryId: string | null;
  readonly fetchUrlInput: string;
  readonly selectedPushEntryId: string | null;
  readonly pushUrlInput: string;
  readonly resetPushUrlToInherited: boolean;
}): RemoteEditValidationResult {
  const { remote, resetPushUrlToInherited } = params;
  const fetchEntries = resolveFetchUrlEntries(remote);
  const pushEntries = resolveExplicitPushUrlEntries(remote);

  const selectedFetchEntry =
    params.selectedFetchEntryId !== null
      ? (fetchEntries.find((e) => e.entryId === params.selectedFetchEntryId) ??
        null)
      : (fetchEntries[0] ?? null);

  const selectedPushEntry =
    params.selectedPushEntryId !== null
      ? (pushEntries.find((e) => e.entryId === params.selectedPushEntryId) ??
        null)
      : (pushEntries[0] ?? null);

  const originalFetchDisplay = selectedFetchEntry?.displayUrl ?? '';
  const fetchChanged =
    selectedFetchEntry !== null &&
    params.fetchUrlInput !== originalFetchDisplay;

  let fetchUrlError: string | null = null;
  if (fetchChanged) {
    if (!selectedFetchEntry.editable) {
      fetchUrlError = `该 Fetch URL 来自${formatRemoteSourceScopeLabel(selectedFetchEntry.sourceScope)}，无法通过本地仓库配置修改。`;
    } else {
      const errs: string[] = [];
      validateRemoteUrlField(params.fetchUrlInput, 'Fetch URL', errs);
      fetchUrlError = errs[0] ?? null;
    }
  }

  let pushUrlError: string | null = null;
  let pushChanged = false;
  let effectiveResetPush = false;

  if (resetPushUrlToInherited) {
    const hasNonEditablePush = pushEntries.some((e) => !e.editable);
    if (remote.pushUrlInherited && pushEntries.length === 0) {
      pushUrlError = '当前 Push URL 已处于继承 Fetch URL 状态，无需重复恢复继承。';
    } else if (hasNonEditablePush) {
      pushUrlError = '该远端存在非本地主配置文件来源的 Push URL，无法仅在本地清除恢复继承。';
    } else {
      effectiveResetPush = true;
    }
  } else {
    const originalPushDisplay = selectedPushEntry?.displayUrl ?? '';
    const trimmedPushInput = params.pushUrlInput;
    if (selectedPushEntry !== null) {
      pushChanged = trimmedPushInput !== originalPushDisplay;
      if (pushChanged) {
        if (!selectedPushEntry.editable) {
          pushUrlError = `该 Push URL 来自${formatRemoteSourceScopeLabel(selectedPushEntry.sourceScope)}，无法通过本地仓库配置修改。`;
        } else {
          const errs: string[] = [];
          validateRemoteUrlField(trimmedPushInput, 'Push URL', errs);
          pushUrlError = errs[0] ?? null;
        }
      }
    } else if (trimmedPushInput.length > 0) {
      // 原先为继承态，现新增一条显式 Push URL
      pushChanged = true;
      const errs: string[] = [];
      validateRemoteUrlField(trimmedPushInput, 'Push URL', errs);
      pushUrlError = errs[0] ?? null;
    }
  }

  const hasChanges = fetchChanged || pushChanged || effectiveResetPush;
  const generalError = !hasChanges ? '尚未修改 Fetch URL 或 Push URL。' : null;
  const ok =
    hasChanges && fetchUrlError === null && pushUrlError === null;

  if (!ok) {
    return {
      ok: false,
      hasChanges,
      fetchUrlError,
      pushUrlError,
      generalError,
      payload: null,
    };
  }

  const payload: SetRemoteUrlInput = {
    name: remote.name,
    expectedConfigFingerprint: remote.configFingerprint,
    ...(fetchChanged
      ? {
          fetchUrl: params.fetchUrlInput,
          ...(selectedFetchEntry && isRealSha256EntryId(selectedFetchEntry.entryId)
            ? { targetFetchUrlEntryId: selectedFetchEntry.entryId }
            : {}),
          ...(originalFetchDisplay.length > 0
            ? { expectedFetchUrl: originalFetchDisplay }
            : {}),
        }
      : {}),
    ...(effectiveResetPush
      ? {
          resetPushUrlToInherited: true,
        }
      : pushChanged
        ? {
            pushUrl: params.pushUrlInput,
            ...(selectedPushEntry && isRealSha256EntryId(selectedPushEntry.entryId)
              ? { targetPushUrlEntryId: selectedPushEntry.entryId }
              : {}),
            ...(selectedPushEntry && selectedPushEntry.displayUrl.length > 0
              ? { expectedPushUrl: selectedPushEntry.displayUrl }
              : {}),
          }
        : {}),
  };

  return {
    ok: true,
    hasChanges: true,
    fetchUrlError: null,
    pushUrlError: null,
    generalError: null,
    payload,
  };
}

/** 即时校验重命名远端表单 */
export function validateRemoteRenameDraft(params: {
  readonly oldName: string;
  readonly newName: string;
  readonly existingNames: readonly string[];
}): RemoteRenameValidationResult {
  const errors: string[] = [];
  validateRemoteNameField(params.newName, '新远端名称', errors);
  if (errors.length === 0 && params.newName === params.oldName) {
    errors.push('新远端名称与原名称相同，请输入不同的名称。');
  }
  if (
    errors.length === 0 &&
    params.existingNames.includes(params.newName)
  ) {
    errors.push(`远端 "${params.newName}" 已存在，请更换其他名称。`);
  }
  return {
    ok: errors.length === 0,
    newNameError: errors[0] ?? null,
  };
}

/** 构建单个远端的上下文菜单项 */
export function buildRemoteContextMenuItems(
  remote: RemoteEntry,
  options: {
    readonly isBusy?: boolean;
    readonly disabled?: boolean;
    readonly disabledReason?: string | null;
  } = {},
): readonly RemoteContextMenuItem[] {
  const blocked = options.isBusy === true || options.disabled === true;
  const blockedReason = options.isBusy
    ? '仓库正在执行其他操作，请稍后再试'
    : options.disabled
      ? (options.disabledReason ?? '当前仓库暂不可执行远端写操作')
      : null;
  const trackingCount = remote.trackingBranches.length;
  const upstreamCount = remote.upstreamLocalBranches.length;

  return [
    {
      id: 'edit',
      label: '编辑 Fetch / Push URL…',
      description: blocked
        ? null
        : remote.pushUrlInherited
          ? '修改拉取地址或配置独立推送地址'
          : '分别修改 Fetch/Push 地址或恢复继承',
      disabled: blocked,
      disabledReason: blockedReason,
    },
    {
      id: 'rename',
      label: '重命名远端…',
      description: blocked
        ? null
        : upstreamCount > 0
          ? `同步迁移 ${trackingCount} 条追踪分支与 ${upstreamCount} 条上游配置`
          : `同步迁移 ${trackingCount} 条追踪分支`,
      disabled: blocked,
      disabledReason: blockedReason,
    },
    {
      id: 'prune',
      label: '清理失效追踪分支 (Prune)…',
      description: blocked
        ? null
        : `检查并清理 ${remote.name} 已删除的失效追踪分支`,
      disabled: blocked,
      disabledReason: blockedReason,
    },
    {
      id: 'delete',
      label: '删除远端…',
      description: blocked
        ? null
        : '仅移除本地远端配置与追踪引用（不动远端仓库）',
      disabled: blocked,
      disabledReason: blockedReason,
      destructive: true,
    },
  ];
}
