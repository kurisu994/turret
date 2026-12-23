<script module lang="ts">
  // 单仓身份设置纯辅助函数与 Props 契约（11D.2 / b09 / Q11）
  // 严格限定仅读写/清除 user.name、user.email、commit.gpgSign 三项标准 Git 本地配置
  import {
    IPC_COMMANDS,
    invokeCommand,
    normalizeCommandError,
    type CommandError,
  } from '$lib/ipc';
  import {
    repoGetIdentity,
    repoSetIdentity,
    validateRepoIdentityUpdateRequest,
    type GpgSignFieldPatch,
    type GpgSignSetting,
    type IdentityValueOrigin,
    type RepoIdentityField,
    type RepoIdentityFieldWriteResult,
    type RepoIdentityGpgSignField,
    type RepoIdentityPatchOp,
    type RepoIdentityRequest,
    type RepoIdentitySnapshot,
    type RepoIdentityStringField,
    type RepoIdentityUpdateRequest,
    type RepoIdentityUpdateResponse,
    type StringFieldPatch,
  } from '$lib/ipc_m11';

  /** 单仓身份设置组件 Props 冻结契约（供 App.svelte 与验收测试对接） */
  export interface RepoIdentityProps {
    /** 当前活跃仓库 ID；为 null 时展示无活跃仓库提示 */
    repoId: string | null;
    /** 可选仓库展示名称或路径标签 */
    repoLabel?: string | null;
    /** 可选关闭回调（无未保存编辑时点击取消触发） */
    onClose?: () => void;
    /** 保存请求返回响应后的回调（无论全成功或部分失败均传递权威响应） */
    onSaved?: (response: RepoIdentityUpdateResponse) => void;
    /** 可选回调：通知主壳当前是否处于在途保存阶段，避免保存中关闭抽屉丢失逐项结果 */
    onSavingChange?: (saving: boolean) => void;
    /** 可选依赖注入：读取单仓身份快照（默认走 ipc_m11.repoGetIdentity） */
    getIdentity?: (request: RepoIdentityRequest) => Promise<RepoIdentitySnapshot>;
    /** 可选依赖注入：更新单仓身份配置（默认走 ipc_m11.repoSetIdentity） */
    setIdentity?: (
      request: RepoIdentityUpdateRequest,
    ) => Promise<RepoIdentityUpdateResponse>;
    /** 可选依赖注入：生成操作唯一 ID（默认走 crypto.randomUUID()） */
    generateOperationId?: () => string;
    /** 可选依赖注入：在需要恢复重扫（`needsRecovery` / 不确定写入）时触发真实仓库恢复扫描（默认走 `repo_get_snapshot`） */
    recoverRepo?: (repoId: string) => Promise<void>;
  }

  /** 写后回读或重扫异常时，从 AppError.details 提取的逐项落盘与恢复信息 */
  export interface IdentityPostWriteErrorPayload {
    results: RepoIdentityFieldWriteResult[];
    succeededFields: string[];
    failedFields: string[];
    mutatedFields: string[];
    uncertainFields: string[];
    needsRecovery: boolean;
    writeOutcomeUncertain: boolean;
    recoveryHint: string | null;
    snapshot: RepoIdentitySnapshot | null;
  }

  /** 判断字符串字段是否存在工作树专属覆盖（config.worktree 导致实际生效值与公共本地值不同） */
  export function hasWorktreeOverrideForStringField(
    field: RepoIdentityStringField,
  ): boolean {
    return (
      field.origin === 'Local' &&
      field.effectiveValue !== null &&
      field.effectiveValue !== field.localValue
    );
  }

  /** 判断 commit.gpgSign 字段是否存在工作树专属覆盖（config.worktree 覆盖了公共本地配置） */
  export function hasWorktreeOverrideForGpgSignField(
    field: RepoIdentityGpgSignField,
  ): boolean {
    if (field.origin !== 'Local') {
      return false;
    }
    if (field.localSetting === 'Inherit') {
      return field.effectiveEnabled !== null;
    }
    if (field.localSetting === 'Enabled') {
      return field.effectiveEnabled === false;
    }
    return field.effectiveEnabled === true;
  }

  function isRecordObject(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value);
  }

  function isIdentityOriginValue(value: unknown): value is IdentityValueOrigin {
    return (
      value === 'Local' ||
      value === 'Global' ||
      value === 'System' ||
      value === 'Inherited' ||
      value === 'Unset'
    );
  }

  function isValidStringIdentityField(
    value: unknown,
  ): value is RepoIdentityStringField {
    if (!isRecordObject(value)) {
      return false;
    }
    const localValue = Reflect.get(value, 'localValue');
    const effectiveValue = Reflect.get(value, 'effectiveValue');
    const origin = Reflect.get(value, 'origin');
    return (
      (localValue === null || typeof localValue === 'string') &&
      (effectiveValue === null || typeof effectiveValue === 'string') &&
      isIdentityOriginValue(origin)
    );
  }

  function isValidGpgSignIdentityField(
    value: unknown,
  ): value is RepoIdentityGpgSignField {
    if (!isRecordObject(value)) {
      return false;
    }
    const localSetting = Reflect.get(value, 'localSetting');
    const effectiveEnabled = Reflect.get(value, 'effectiveEnabled');
    const origin = Reflect.get(value, 'origin');
    return (
      typeof localSetting === 'string' &&
      isGpgSignSettingValue(localSetting) &&
      (effectiveEnabled === null || typeof effectiveEnabled === 'boolean') &&
      isIdentityOriginValue(origin)
    );
  }

  function isValidIdentitySnapshot(value: unknown): value is RepoIdentitySnapshot {
    if (!isRecordObject(value)) {
      return false;
    }
    return (
      typeof Reflect.get(value, 'repoId') === 'string' &&
      typeof Reflect.get(value, 'gitDirPath') === 'string' &&
      typeof Reflect.get(value, 'commonGitDirPath') === 'string' &&
      typeof Reflect.get(value, 'sharesGitDir') === 'boolean' &&
      typeof Reflect.get(value, 'configVersion') === 'string' &&
      isValidStringIdentityField(Reflect.get(value, 'userName')) &&
      isValidStringIdentityField(Reflect.get(value, 'userEmail')) &&
      isValidGpgSignIdentityField(Reflect.get(value, 'gpgSign'))
    );
  }

  function isValidFieldWriteResult(
    value: unknown,
  ): value is RepoIdentityFieldWriteResult {
    if (!isRecordObject(value)) {
      return false;
    }
    const field = Reflect.get(value, 'field');
    const key = Reflect.get(value, 'gitConfigKey');
    const op = Reflect.get(value, 'requestedOp');
    const succeeded = Reflect.get(value, 'succeeded');
    return (
      (field === 'userName' || field === 'userEmail' || field === 'gpgSign') &&
      (key === 'user.name' ||
        key === 'user.email' ||
        key === 'commit.gpgSign') &&
      (op === 'keep' || op === 'set' || op === 'clear') &&
      typeof succeeded === 'boolean'
    );
  }

  /** 从写后回读/重扫异常的 details（或其 primaryDetails）中安全还原逐项写入结果，避免异常吞掉已落盘明细 */
  export function extractPostWriteErrorPayload(
    error: CommandError | null,
  ): IdentityPostWriteErrorPayload | null {
    if (error === null || !isRecordObject(error.details)) {
      return null;
    }
    const rawPrimary = Reflect.get(error.details, 'primaryDetails');
    const candidates: Record<string, unknown>[] = [error.details];
    if (isRecordObject(rawPrimary)) {
      candidates.push(rawPrimary);
    }

    for (const candidate of candidates) {
      const reason = Reflect.get(candidate, 'reason');
      const rawNeedsRecovery = Reflect.get(candidate, 'needsRecovery') === true;
      const rawWriteOutcomeUncertain =
        Reflect.get(candidate, 'writeOutcomeUncertain') === true;
      if (
        reason !== 'identity_post_write_failure' &&
        !rawNeedsRecovery &&
        !rawWriteOutcomeUncertain
      ) {
        continue;
      }
      const rawResults = Reflect.get(candidate, 'fieldResults');
      const results = Array.isArray(rawResults)
        ? rawResults.filter(isValidFieldWriteResult)
        : [];
      const rawSucceeded = Reflect.get(candidate, 'succeededFields');
      const succeededFields = Array.isArray(rawSucceeded)
        ? rawSucceeded.filter((item): item is string => typeof item === 'string')
        : [];
      const rawFailed = Reflect.get(candidate, 'failedFields');
      const failedFields = Array.isArray(rawFailed)
        ? rawFailed.filter((item): item is string => typeof item === 'string')
        : [];
      const rawMutated = Reflect.get(candidate, 'mutatedFields');
      const mutatedFields = Array.isArray(rawMutated)
        ? rawMutated.filter((item): item is string => typeof item === 'string')
        : [];
      const rawUncertain = Reflect.get(candidate, 'uncertainFields');
      const uncertainFields = Array.isArray(rawUncertain)
        ? rawUncertain.filter((item): item is string => typeof item === 'string')
        : [];
      const rawHint = Reflect.get(candidate, 'recoveryHint');
      const recoveryHint =
        typeof rawHint === 'string' && rawHint.trim().length > 0
          ? rawHint.trim()
          : null;
      const rawSnapshot = Reflect.get(candidate, 'snapshot');
      const snapshot = isValidIdentitySnapshot(rawSnapshot) ? rawSnapshot : null;
      const anyFieldUncertain = results.some(
        (item) =>
          isRecordObject(item.error?.details) &&
          (Reflect.get(item.error.details, 'writeOutcomeUncertain') === true ||
            Reflect.get(item.error.details, 'needsRecovery') === true),
      );
      const writeOutcomeUncertain =
        rawWriteOutcomeUncertain ||
        uncertainFields.length > 0 ||
        anyFieldUncertain;
      const needsRecovery =
        rawNeedsRecovery ||
        reason === 'identity_post_write_failure' ||
        writeOutcomeUncertain;
      if (
        results.length > 0 ||
        succeededFields.length > 0 ||
        failedFields.length > 0 ||
        mutatedFields.length > 0 ||
        uncertainFields.length > 0 ||
        recoveryHint !== null ||
        needsRecovery
      ) {
        return {
          results,
          succeededFields,
          failedFields,
          mutatedFields,
          uncertainFields,
          needsRecovery,
          writeOutcomeUncertain,
          recoveryHint,
          snapshot,
        };
      }
    }
    return null;
  }

  let repoIdentityInstanceCounter = 0;

  /** 分配单实例前缀，避免多实例挂载时表单 label/id 冲突 */
  export function nextRepoIdentityInstancePrefix(): string {
    repoIdentityInstanceCounter += 1;
    return `repo-identity-${repoIdentityInstanceCounter}`;
  }

  /** 将配置来源枚举映射为清晰中文标签 */
  export function formatIdentityOriginLabel(origin: IdentityValueOrigin): string {
    switch (origin) {
      case 'Local':
        return '本地仓库覆盖';
      case 'Global':
        return '继承自全局配置';
      case 'System':
        return '继承自系统配置';
      case 'Inherited':
        return '继承自外部配置';
      case 'Unset':
        return '未设置';
    }
  }

  /** 将配置来源枚举映射为补充中文说明 */
  export function formatIdentityOriginDescription(
    origin: IdentityValueOrigin,
  ): string {
    switch (origin) {
      case 'Local':
        return '当前仓库已通过本地配置单独覆盖，优先于全局与系统配置。';
      case 'Global':
        return '当前仓库未单独覆盖，正在继承用户全局 Git 配置。';
      case 'System':
        return '当前仓库未单独覆盖，正在继承系统级 Git 配置。';
      case 'Inherited':
        return '当前仓库未单独覆盖，正在继承外部或条件引入的 Git 配置。';
      case 'Unset':
        return '当前仓库及上级配置均未设置该项。';
    }
  }

  /** 将 commit.gpgSign 三态枚举映射为中文说明 */
  export function formatGpgSignSettingLabel(setting: GpgSignSetting): string {
    switch (setting) {
      case 'Inherit':
        return '继承上级配置';
      case 'Enabled':
        return '强制启用签名';
      case 'Disabled':
        return '强制禁用签名';
    }
  }

  /** 将 commit.gpgSign 实际生效布尔值映射为中文展示文本 */
  export function formatGpgSignEffectiveLabel(
    effectiveEnabled: boolean | null,
  ): string {
    if (effectiveEnabled === true) {
      return '已启用（true）';
    }
    if (effectiveEnabled === false) {
      return '已禁用（false）';
    }
    return '未设置（默认不签名）';
  }

  /** 将补丁操作类型映射为中文标签 */
  export function formatPatchOpLabel(op: RepoIdentityPatchOp): string {
    switch (op) {
      case 'keep':
        return '保持不变';
      case 'set':
        return '设置本地值';
      case 'clear':
        return '清除本地覆盖';
    }
  }

  /** 判定字符串是否为合法的补丁操作模式 */
  export function isRepoIdentityPatchOpValue(
    value: string,
  ): value is RepoIdentityPatchOp {
    return value === 'keep' || value === 'set' || value === 'clear';
  }

  /** 判定字符串是否为合法的 commit.gpgSign 三态值 */
  export function isGpgSignSettingValue(value: string): value is GpgSignSetting {
    return value === 'Inherit' || value === 'Enabled' || value === 'Disabled';
  }

  /** 构造严格符合白名单键集合的字符串字段局部变更补丁 */
  export function buildStringFieldPatch(
    mode: RepoIdentityPatchOp,
    rawValue: string,
  ): StringFieldPatch {
    if (mode === 'keep') {
      return { op: 'keep' };
    }
    if (mode === 'clear') {
      return { op: 'clear' };
    }
    return { op: 'set', value: rawValue };
  }

  /** 构造严格符合白名单键集合的 commit.gpgSign 字段局部变更补丁 */
  export function buildGpgSignFieldPatch(
    mode: RepoIdentityPatchOp,
    value: GpgSignSetting,
  ): GpgSignFieldPatch {
    if (mode === 'keep') {
      return { op: 'keep' };
    }
    if (mode === 'clear') {
      return { op: 'clear' };
    }
    return { op: 'set', value };
  }

  /** 将字段级校验错误列表格式化为清晰中文提示 */
  export function formatRepoIdentityValidationMessage(
    errors: readonly string[],
  ): string {
    if (errors.length === 0) {
      return '单仓身份配置校验未通过，请检查输入内容。';
    }
    return `配置校验未通过：${errors.join('；')}`;
  }

  /** 生成默认操作 ID（优先使用 Web Crypto 标准 UUID） */
  export function defaultGenerateRepoIdentityOperationId(): string {
    if (
      typeof crypto !== 'undefined' &&
      typeof crypto.randomUUID === 'function'
    ) {
      return crypto.randomUUID();
    }
    return `repo-identity-${Date.now()}-${Math.random().toString(16).slice(2)}`;
  }
</script>

<script lang="ts">
  // 单仓身份设置面板：仅通过冻结接口读写/清除当前仓库的 user.name、user.email 与 commit.gpgSign
  import { untrack } from 'svelte';

  let {
    repoId,
    repoLabel = null,
    onClose,
    onSaved,
    onSavingChange = undefined,
    getIdentity = repoGetIdentity,
    setIdentity = repoSetIdentity,
    generateOperationId = defaultGenerateRepoIdentityOperationId,
    recoverRepo = undefined,
  }: RepoIdentityProps = $props();

  const idPrefix = nextRepoIdentityInstancePrefix();

  const userNameModeId = `${idPrefix}-userName-mode`;
  const userNameInputId = `${idPrefix}-userName-input`;
  const userEmailModeId = `${idPrefix}-userEmail-mode`;
  const userEmailInputId = `${idPrefix}-userEmail-input`;
  const gpgSignModeId = `${idPrefix}-gpgSign-mode`;
  const gpgSignSelectId = `${idPrefix}-gpgSign-select`;

  let snapshot = $state<RepoIdentitySnapshot | null>(null);
  let isLoading = $state<boolean>(false);
  let isSaving = $state<boolean>(false);
  let loadError = $state<CommandError | null>(null);
  let saveError = $state<CommandError | null>(null);
  let validationError = $state<string | null>(null);
  let isStale = $state<boolean>(false);
  let staleMessage = $state<string | null>(null);
  let lastResponse = $state<RepoIdentityUpdateResponse | null>(null);
  let errorFieldResults = $state<RepoIdentityFieldWriteResult[]>([]);
  let postWriteRecoveryHint = $state<string | null>(null);
  let needsRecovery = $state<boolean>(false);
  let uncertainFieldKeys = $state<string[]>([]);

  let userNameMode = $state<RepoIdentityPatchOp>('keep');
  let userNameInput = $state<string>('');
  let userEmailMode = $state<RepoIdentityPatchOp>('keep');
  let userEmailInput = $state<string>('');
  let gpgSignMode = $state<RepoIdentityPatchOp>('keep');
  let gpgSignInput = $state<GpgSignSetting>('Inherit');

  // 非响应式竞态防护令牌：切仓或卸载时立即递增，确保迟到的旧仓读/写响应与错误一律丢弃
  let sessionGeneration = 0;
  let loadSeq = 0;
  let saveSeq = 0;
  let mounted = true;

  const normalizedRepoId = $derived<string | null>(
    typeof repoId === 'string' && repoId.trim().length > 0 ? repoId : null,
  );

  const pendingChangeCount = $derived<number>(
    (userNameMode !== 'keep' ? 1 : 0) +
      (userEmailMode !== 'keep' ? 1 : 0) +
      (gpgSignMode !== 'keep' ? 1 : 0),
  );

  const hasPendingChanges = $derived<boolean>(pendingChangeCount > 0);

  const hasAnyUnsavedDraft = $derived<boolean>(
    hasPendingChanges ||
      validationError !== null ||
      userNameInput !== (snapshot?.userName.localValue ?? '') ||
      userEmailInput !== (snapshot?.userEmail.localValue ?? '') ||
      gpgSignInput !== (snapshot?.gpgSign.localSetting ?? 'Inherit'),
  );

  const canSave = $derived<boolean>(
    normalizedRepoId !== null &&
      snapshot !== null &&
      !isLoading &&
      !isSaving &&
      !isStale &&
      !needsRecovery &&
      hasPendingChanges,
  );

  const controlsDisabled = $derived<boolean>(
    snapshot === null || isLoading || isSaving,
  );

  const activeResults = $derived<readonly RepoIdentityFieldWriteResult[]>(
    lastResponse !== null ? lastResponse.results : errorFieldResults,
  );

  const userNameResult = $derived<RepoIdentityFieldWriteResult | null>(
    findFieldResult(activeResults, 'userName'),
  );
  const userEmailResult = $derived<RepoIdentityFieldWriteResult | null>(
    findFieldResult(activeResults, 'userEmail'),
  );
  const gpgSignResult = $derived<RepoIdentityFieldWriteResult | null>(
    findFieldResult(activeResults, 'gpgSign'),
  );

  const isMainWorktreeSharingConfig = $derived<boolean>(
    snapshot !== null &&
      snapshot.sharesGitDir &&
      snapshot.gitDirPath === snapshot.commonGitDirPath,
  );
  const userNameHasWorktreeOverride = $derived<boolean>(
    snapshot !== null && hasWorktreeOverrideForStringField(snapshot.userName),
  );
  const userEmailHasWorktreeOverride = $derived<boolean>(
    snapshot !== null && hasWorktreeOverrideForStringField(snapshot.userEmail),
  );
  const gpgSignHasWorktreeOverride = $derived<boolean>(
    snapshot !== null && hasWorktreeOverrideForGpgSignField(snapshot.gpgSign),
  );

  const activeAlert = $derived.by<{ code: string; message: string } | null>(() => {
    if (validationError !== null) {
      return { code: 'InvalidInput', message: validationError };
    }
    if (loadError !== null) {
      return {
        code: loadError.code,
        message: `[${loadError.code}] ${loadError.message}`,
      };
    }
    if (saveError !== null) {
      const extracted = extractPostWriteErrorPayload(saveError);
      if (extracted !== null) {
        const parts: string[] = [`[${saveError.code}] ${saveError.message}`];
        if (extracted.mutatedFields.length > 0) {
          parts.push(`已确认修改字段：${extracted.mutatedFields.join('、')}`);
        } else if (extracted.succeededFields.length > 0) {
          parts.push(`已落盘字段：${extracted.succeededFields.join('、')}`);
        }
        if (extracted.uncertainFields.length > 0) {
          parts.push(`写入结果不确定字段：${extracted.uncertainFields.join('、')}`);
        }
        if (extracted.failedFields.length > 0) {
          parts.push(`失败字段：${extracted.failedFields.join('、')}`);
        }
        if (extracted.recoveryHint !== null) {
          parts.push(extracted.recoveryHint);
        }
        return {
          code: saveError.code,
          message: parts.join('；'),
        };
      }
      return {
        code: saveError.code,
        message: `[${saveError.code}] ${saveError.message}`,
      };
    }
    if (lastResponse !== null && !lastResponse.allSucceeded) {
      const hasMismatch = lastResponse.results.some(
        (item) =>
          !item.succeeded &&
          isRecordObject(item.error?.details) &&
          Reflect.get(item.error.details, 'reason') === 'post_write_value_mismatch',
      );
      return {
        code: 'PartialFailure',
        message: hasMismatch
          ? '写后回读发现实际配置与请求值不一致（可能存在外部并发修改），界面已按最新配置回读刷新，请核查下方逐项结果明细。'
          : '部分配置项保存失败，界面已按实际配置回读刷新，请核查下方逐项结果明细。',
      };
    }
    return null;
  });

  /** 从保存响应或异常详情的逐项结果列表中查找指定字段的写入结果 */
  function findFieldResult(
    results: readonly RepoIdentityFieldWriteResult[],
    field: RepoIdentityField,
  ): RepoIdentityFieldWriteResult | null {
    return results.find((item) => item.field === field) ?? null;
  }

  /** 将全部三项草稿状态重置为指定快照的本地覆盖基线，并恢复为 keep 模式 */
  function resetDraftToSnapshot(snap: RepoIdentitySnapshot | null): void {
    userNameMode = 'keep';
    userNameInput = snap?.userName.localValue ?? '';
    userEmailMode = 'keep';
    userEmailInput = snap?.userEmail.localValue ?? '';
    gpgSignMode = 'keep';
    gpgSignInput = snap?.gpgSign.localSetting ?? 'Inherit';
  }

  /** 校验当前异步读响应是否仍归属于当前活跃仓与最新请求代次 */
  function isCurrentLoadActive(
    targetRepoId: string,
    myGeneration: number,
    myLoadSeq: number,
  ): boolean {
    return (
      mounted &&
      myGeneration === sessionGeneration &&
      myLoadSeq === loadSeq &&
      normalizedRepoId === targetRepoId
    );
  }

  /** 校验当前异步写响应是否仍归属于当前活跃仓与最新请求代次 */
  function isCurrentSaveActive(
    targetRepoId: string,
    myGeneration: number,
    mySaveSeq: number,
  ): boolean {
    return (
      mounted &&
      myGeneration === sessionGeneration &&
      mySaveSeq === saveSeq &&
      normalizedRepoId === targetRepoId
    );
  }

  /** 按当前代次拉取指定仓库的单仓身份快照 */
  async function fetchIdentity(
    targetRepoId: string,
    myGeneration: number,
  ): Promise<void> {
    const myLoadSeq = ++loadSeq;
    isLoading = true;
    loadError = null;

    try {
      const result = await getIdentity({ repoId: targetRepoId });
      if (!isCurrentLoadActive(targetRepoId, myGeneration, myLoadSeq)) {
        return;
      }
      // 防御跨仓错配快照：响应 repoId 与请求不一致时一律拒收
      if (result.repoId !== targetRepoId) {
        return;
      }

      snapshot = result;
      isLoading = false;
      loadError = null;
      saveError = null;
      validationError = null;
      isStale = false;
      staleMessage = null;
      needsRecovery = false;
      uncertainFieldKeys = [];
      errorFieldResults = [];
      postWriteRecoveryHint = null;
      resetDraftToSnapshot(result);
    } catch (err) {
      if (!isCurrentLoadActive(targetRepoId, myGeneration, myLoadSeq)) {
        return;
      }
      isLoading = false;
      loadError = normalizeCommandError(err);
    }
  }

  // 组件卸载时递增全部代次令牌，阻断迟到响应写回，并通知主壳释放保存中保护态
  $effect(() => {
    mounted = true;
    return () => {
      mounted = false;
      sessionGeneration += 1;
      loadSeq += 1;
      saveSeq += 1;
      onSavingChange?.(false);
    };
  });

  // 实时向主壳同步当前是否处于在途保存状态，避免保存中途切页或关闭设置抽屉丢失逐项结果
  $effect(() => {
    const savingNow = isSaving;
    onSavingChange?.(savingNow);
  });

  // 监听活跃 repoId 变化：立即递增代次、丢弃旧仓未保存编辑与旧结果，并重新拉取新仓身份
  $effect(() => {
    const currentRepoId = normalizedRepoId;
    untrack(() => {
      sessionGeneration += 1;
      loadSeq += 1;
      saveSeq += 1;

      snapshot = null;
      isSaving = false;
      loadError = null;
      saveError = null;
      validationError = null;
      isStale = false;
      staleMessage = null;
      needsRecovery = false;
      uncertainFieldKeys = [];
      lastResponse = null;
      errorFieldResults = [];
      postWriteRecoveryHint = null;
      resetDraftToSnapshot(null);

      if (currentRepoId === null) {
        isLoading = false;
        return;
      }

      void fetchIdentity(currentRepoId, sessionGeneration);
    });
  });

  function clearTransientErrors(): void {
    validationError = null;
    saveError = null;
  }

  function handleUserNameModeChange(rawMode: string): void {
    if (!isRepoIdentityPatchOpValue(rawMode)) {
      return;
    }
    userNameMode = rawMode;
    if (rawMode === 'keep') {
      userNameInput = snapshot?.userName.localValue ?? '';
    }
    clearTransientErrors();
  }

  function handleUserNameInput(nextValue: string): void {
    userNameInput = nextValue;
    if (userNameMode !== 'set') {
      userNameMode = 'set';
    }
    clearTransientErrors();
  }

  function handleUserEmailModeChange(rawMode: string): void {
    if (!isRepoIdentityPatchOpValue(rawMode)) {
      return;
    }
    userEmailMode = rawMode;
    if (rawMode === 'keep') {
      userEmailInput = snapshot?.userEmail.localValue ?? '';
    }
    clearTransientErrors();
  }

  function handleUserEmailInput(nextValue: string): void {
    userEmailInput = nextValue;
    if (userEmailMode !== 'set') {
      userEmailMode = 'set';
    }
    clearTransientErrors();
  }

  function handleGpgSignModeChange(rawMode: string): void {
    if (!isRepoIdentityPatchOpValue(rawMode)) {
      return;
    }
    gpgSignMode = rawMode;
    if (rawMode === 'keep') {
      gpgSignInput = snapshot?.gpgSign.localSetting ?? 'Inherit';
    }
    clearTransientErrors();
  }

  function handleGpgSignSelectChange(rawSetting: string): void {
    if (!isGpgSignSettingValue(rawSetting)) {
      return;
    }
    gpgSignInput = rawSetting;
    if (gpgSignMode !== 'set') {
      gpgSignMode = 'set';
    }
    clearTransientErrors();
  }

  /** 显式重新加载（当处于 `needsRecovery` 或写后异常状态时，先调用后端仓库恢复重扫再重新拉取身份配置，RES-R1-P1-01） */
  async function handleReload(): Promise<void> {
    const currentRepoId = normalizedRepoId;
    if (currentRepoId === null || isSaving || isLoading) {
      return;
    }
    const myGeneration = sessionGeneration;
    const mustRunRepoRecovery =
      needsRecovery || postWriteRecoveryHint !== null || saveError !== null;

    // 显式重载推进保存序号，但仅在恢复重扫与 fetchIdentity 全部成功后才解除 isStale / needsRecovery
    saveSeq += 1;
    loadError = null;
    validationError = null;

    if (mustRunRepoRecovery) {
      const myLoadSeq = ++loadSeq;
      isLoading = true;
      try {
        if (recoverRepo) {
          await recoverRepo(currentRepoId);
        } else {
          await invokeCommand(IPC_COMMANDS.REPO_GET_SNAPSHOT, {
            repoId: currentRepoId,
          });
        }
      } catch (err) {
        if (!isCurrentLoadActive(currentRepoId, myGeneration, myLoadSeq)) {
          return;
        }
        isLoading = false;
        loadError = normalizeCommandError(err);
        // 恢复重扫失败时保持 needsRecovery = true，绝不放行后续写入
        return;
      }
      if (!isCurrentLoadActive(currentRepoId, myGeneration, myLoadSeq)) {
        return;
      }
    }

    saveError = null;
    lastResponse = null;
    errorFieldResults = [];
    postWriteRecoveryHint = null;
    await fetchIdentity(currentRepoId, myGeneration);
  }

  function handleCancel(): void {
    if (isSaving) {
      return;
    }
    if (hasAnyUnsavedDraft) {
      resetDraftToSnapshot(snapshot);
      validationError = null;
      saveError = null;
      return;
    }
    onClose?.();
  }

  async function handleSave(): Promise<void> {
    const currentRepoId = normalizedRepoId;
    const activeSnapshot = snapshot;
    if (
      currentRepoId === null ||
      activeSnapshot === null ||
      isLoading ||
      isSaving ||
      isStale ||
      !hasPendingChanges
    ) {
      return;
    }
    if (activeSnapshot.repoId !== currentRepoId) {
      void handleReload();
      return;
    }

    // 严格仅发送冻结的 7 个白名单键（Q11 红线）
    const request: RepoIdentityUpdateRequest = {
      repoId: currentRepoId,
      operationId: generateOperationId(),
      expectedConfigVersion: activeSnapshot.configVersion,
      expectedCommonGitDirPath: activeSnapshot.commonGitDirPath,
      userName: buildStringFieldPatch(userNameMode, userNameInput),
      userEmail: buildStringFieldPatch(userEmailMode, userEmailInput),
      gpgSign: buildGpgSignFieldPatch(gpgSignMode, gpgSignInput),
    };

    const validation = validateRepoIdentityUpdateRequest(request);
    if (!validation.ok) {
      validationError = formatRepoIdentityValidationMessage(validation.errors);
      saveError = null;
      return;
    }

    const myGeneration = sessionGeneration;
    const mySaveSeq = ++saveSeq;
    isSaving = true;
    validationError = null;
    saveError = null;
    isStale = false;
    staleMessage = null;
    lastResponse = null;
    errorFieldResults = [];
    postWriteRecoveryHint = null;

    try {
      const response = await setIdentity(request);
      if (!isCurrentSaveActive(currentRepoId, myGeneration, mySaveSeq)) {
        return;
      }
      if (
        response.repoId !== currentRepoId ||
        response.snapshot.repoId !== currentRepoId
      ) {
        return;
      }

      isSaving = false;
      snapshot = response.snapshot;
      lastResponse = response;

      // RES-R1-P1-01：若响应明细中存在不确定写入结果字段，保持待恢复态并禁用直接重复保存
      const responseUncertain = response.results
        .filter(
          (item) =>
            !item.succeeded &&
            isRecordObject(item.error?.details) &&
            (Reflect.get(item.error.details, 'writeOutcomeUncertain') === true ||
              Reflect.get(item.error.details, 'needsRecovery') === true),
        )
        .map((item) => item.gitConfigKey);
      if (responseUncertain.length > 0) {
        needsRecovery = true;
        uncertainFieldKeys = responseUncertain;
        postWriteRecoveryHint =
          '部分身份配置字段写入结果不确定，请先点击“恢复并重新加载”执行仓库恢复重扫，再核对实际盘面值。';
      } else {
        needsRecovery = false;
        uncertainFieldKeys = [];
      }

      // 无论全成功或部分失败，始终以 response.snapshot 权威回读刷新界面；
      // 未失败字段重置回 keep 与回读真实值，失败字段保留输入方便用户核查与修正
      const failedFields = new Set<RepoIdentityField>(
        response.results
          .filter((item) => !item.succeeded)
          .map((item) => item.field),
      );

      if (!failedFields.has('userName')) {
        userNameMode = 'keep';
        userNameInput = response.snapshot.userName.localValue ?? '';
      }
      if (!failedFields.has('userEmail')) {
        userEmailMode = 'keep';
        userEmailInput = response.snapshot.userEmail.localValue ?? '';
      }
      if (!failedFields.has('gpgSign')) {
        gpgSignMode = 'keep';
        gpgSignInput = response.snapshot.gpgSign.localSetting;
      }

      onSaved?.(response);
    } catch (err) {
      if (!isCurrentSaveActive(currentRepoId, myGeneration, mySaveSeq)) {
        return;
      }
      isSaving = false;
      const normalized = normalizeCommandError(err);
      if (normalized.code === 'StaleState') {
        const extracted = extractPostWriteErrorPayload(normalized);
        if (extracted !== null) {
          errorFieldResults = extracted.results;
          postWriteRecoveryHint = extracted.recoveryHint;
          needsRecovery = extracted.needsRecovery || extracted.writeOutcomeUncertain;
          uncertainFieldKeys = extracted.uncertainFields;
          if (extracted.snapshot !== null && extracted.snapshot.repoId === currentRepoId) {
            snapshot = extracted.snapshot;
          }
          saveError = normalized;
          isStale = false;
          staleMessage = null;
        } else {
          isStale = true;
          staleMessage =
            normalized.message.trim().length > 0
              ? normalized.message
              : '当前仓库的本地 Git 配置已在外部变更，请重新加载最新配置后再提交更改。';
          saveError = null;
        }
      } else {
        const extracted = extractPostWriteErrorPayload(normalized);
        if (extracted !== null) {
          errorFieldResults = extracted.results;
          postWriteRecoveryHint = extracted.recoveryHint;
          needsRecovery = extracted.needsRecovery || extracted.writeOutcomeUncertain;
          uncertainFieldKeys = extracted.uncertainFields;
          if (extracted.snapshot !== null && extracted.snapshot.repoId === currentRepoId) {
            snapshot = extracted.snapshot;
          }
        }
        saveError = normalized;
      }
    }
  }

  function handleFormSubmit(event: SubmitEvent): void {
    event.preventDefault();
    void handleSave();
  }
</script>

<section
  class="settings-panel"
  data-testid="repo-identity-panel"
  data-repo-id={normalizedRepoId ?? ''}
  data-dirty={hasPendingChanges ? 'true' : 'false'}
  data-loading={isLoading ? 'true' : 'false'}
  data-saving={isSaving ? 'true' : 'false'}
  data-stale={isStale ? 'true' : 'false'}
  data-needs-recovery={needsRecovery ? 'true' : 'false'}
  aria-label="单仓 Git 身份设置"
>
  <header class="panel-header">
    <div class="panel-header-row">
      <div class="panel-header-text">
        <h2 class="panel-title">仓库身份设置 (Repository Identity)</h2>
        {#if normalizedRepoId !== null}
          <p class="panel-repo-label" title={repoLabel ?? normalizedRepoId}>
            当前仓库：{repoLabel && repoLabel.trim().length > 0 ? repoLabel : normalizedRepoId}
          </p>
        {/if}
      </div>

      {#if normalizedRepoId !== null && !isStale && !needsRecovery}
        <button
          type="button"
          class="btn btn-secondary btn-compact"
          data-testid="repo-identity-reload-btn"
          disabled={isLoading || isSaving}
          onclick={() => void handleReload()}
        >
          {isLoading ? '加载中...' : '重新加载'}
        </button>
      {/if}
    </div>

    <p class="panel-subtitle">
      仅通过标准 <code>git config --local</code> 管理当前仓库的 <code>user.name</code>、<code>user.email</code>
      与 <code>commit.gpgSign</code>，绝不修改全局配置或在工作区写入私有文件。
    </p>
  </header>

  {#if normalizedRepoId === null}
    <div class="empty-state" data-testid="repo-identity-empty" role="status">
      当前未打开仓库，请先打开仓库后再配置单仓身份。
    </div>
  {:else}
    {#if snapshot !== null && snapshot.sharesGitDir}
      <div
        class="banner banner-warning"
        role="note"
        data-testid="repo-identity-shared-notice"
        data-common-git-dir={snapshot.commonGitDirPath}
        data-share-role={isMainWorktreeSharingConfig ? 'main-worktree' : 'linked-worktree'}
      >
        <strong class="banner-title">
          {isMainWorktreeSharingConfig
            ? '主工作树共享配置提示'
            : 'Linked Worktree 共享配置提示'}
        </strong>
        <p class="banner-text">
          {isMainWorktreeSharingConfig
            ? '当前主工作树已关联其他 linked worktree，修改公共 Git 目录中的本地身份配置将同时影响所有关联工作树：'
            : '当前配置保存在公共 Git 目录，与主工作树及同组所有 linked worktree 共享；修改本地身份将同时影响该组工作树：'}
        </p>
        <code class="path-truncate" title={snapshot.commonGitDirPath}>
          {snapshot.commonGitDirPath}
        </code>
      </div>
    {/if}

    {#if needsRecovery}
      <div
        class="banner banner-warning stale-banner"
        role="alert"
        data-testid="repo-identity-recovery-banner"
      >
        <div class="stale-banner-body">
          <strong class="banner-title">仓库需要恢复重扫（写后状态不确定）</strong>
          <p class="banner-text">
            {postWriteRecoveryHint ??
              '写后回读或仓库重扫未完成，继续保存已被阻断；请先执行仓库恢复重扫并重新读取身份配置。'}
            {#if uncertainFieldKeys.length > 0}
              （不确定字段：{uncertainFieldKeys.join('、')}）
            {/if}
          </p>
        </div>
        <button
          type="button"
          class="btn btn-primary btn-compact"
          data-testid="repo-identity-recover-btn"
          disabled={isLoading || isSaving}
          onclick={() => void handleReload()}
        >
          {isLoading ? '恢复中...' : '恢复并重新加载'}
        </button>
      </div>
    {:else if postWriteRecoveryHint !== null && saveError === null}
      <p class="banner banner-warning" role="status" data-testid="repo-identity-recovery-hint">
        {postWriteRecoveryHint}
      </p>
    {/if}

    {#if isStale}
      <div
        class="banner banner-warning stale-banner"
        role="alert"
        data-testid="repo-identity-stale-banner"
      >
        <div class="stale-banner-body">
          <strong class="banner-title">配置版本已过期（StaleState）</strong>
          <p class="banner-text">
            {staleMessage ??
              '本地 Git 配置已在外部发生变更，请先重新加载最新快照后再重新应用修改。'}
          </p>
        </div>
        <button
          type="button"
          class="btn btn-primary btn-compact"
          data-testid="repo-identity-reload-btn"
          disabled={isLoading || isSaving}
          onclick={() => void handleReload()}
        >
          重新加载
        </button>
      </div>
    {/if}

    {#if activeAlert !== null}
      <p
        class="banner banner-error"
        role="alert"
        data-testid="repo-identity-error"
        data-error-code={activeAlert.code}
      >
        {activeAlert.message}
      </p>
    {/if}

    {#if lastResponse !== null && lastResponse.allSucceeded && !isStale && activeAlert === null}
      <p
        class="banner banner-success"
        role="status"
        data-testid="repo-identity-success"
      >
        单仓身份配置已保存，并已按仓库最新本地配置回读刷新。
      </p>
    {/if}

    {#if isLoading && snapshot === null}
      <div class="empty-state" data-testid="repo-identity-loading" role="status">
        正在读取当前仓库的身份配置...
      </div>
    {:else if snapshot !== null}
      <form
        class="settings-form"
        data-testid="repo-identity-form"
        novalidate
        onsubmit={handleFormSubmit}
      >
        <!-- 字段 1：user.name -->
        <div class="identity-card" data-field="userName">
          <div class="card-header">
            <div class="card-heading">
              <label class="field-label" for={userNameInputId}>
                作者姓名 (<code>user.name</code>)
              </label>
              <span
                class={[
                  'origin-badge',
                  snapshot.userName.origin === 'Local'
                    ? 'origin-badge-local'
                    : snapshot.userName.origin === 'Unset'
                      ? 'origin-badge-unset'
                      : 'origin-badge-inherited',
                ]}
                data-testid="repo-identity-userName-origin"
                data-origin={snapshot.userName.origin}
                title={formatIdentityOriginDescription(snapshot.userName.origin)}
              >
                {formatIdentityOriginLabel(snapshot.userName.origin)}
              </span>
            </div>

            <div class="mode-control">
              <label class="mode-label" for={userNameModeId}>变更方式</label>
              <select
                id={userNameModeId}
                class="field-select mode-select"
                data-testid="repo-identity-userName-mode"
                value={userNameMode}
                disabled={controlsDisabled}
                onchange={(event) =>
                  handleUserNameModeChange(event.currentTarget.value)}
              >
                <option value="keep">保持不变</option>
                <option value="set">设置本地值</option>
                <option value="clear">清除本地覆盖</option>
              </select>
            </div>
          </div>

          <div class="meta-grid">
            <div class="meta-item">
              <span class="meta-label">
                {userNameHasWorktreeOverride ? '当前工作树生效值（config.worktree）' : '当前生效值'}
              </span>
              <span
                class="meta-value"
                data-testid="repo-identity-userName-effective"
              >
                {snapshot.userName.effectiveValue ?? '（未设置）'}
              </span>
            </div>
            <div class="meta-item">
              <span class="meta-label">公共本地配置值（--local）</span>
              <span class="meta-value meta-value-secondary">
                {snapshot.userName.localValue ??
                  (userNameHasWorktreeOverride
                    ? '未在公共 .git/config 设置（当前由 config.worktree 覆盖）'
                    : '无（遵循上级继承）')}
              </span>
            </div>
          </div>

          <div class="field-group">
            <input
              id={userNameInputId}
              type="text"
              class={[
                'field-input',
                userNameMode === 'clear' && 'field-input-clearing',
              ]}
              data-testid="repo-identity-userName-input"
              value={userNameInput}
              placeholder={snapshot.userName.effectiveValue
                ? `当前生效：${snapshot.userName.effectiveValue}（输入将设置本地覆盖）`
                : '输入当前仓库专用 user.name'}
              spellcheck="false"
              autocomplete="off"
              disabled={controlsDisabled}
              oninput={(event) => handleUserNameInput(event.currentTarget.value)}
            />
            <p class="field-hint">
              {#if userNameMode === 'clear'}
                {#if userNameHasWorktreeOverride}
                  保存后将仅清除公共 <code>.git/config</code> 中的 <code>user.name</code>；当前工作树专属配置（<code>config.worktree</code>）仍优先覆盖生效值。
                {:else}
                  保存后将清除当前仓库的本地 <code>user.name</code> 覆盖，恢复继承上级配置。
                {/if}
              {:else if userNameMode === 'set'}
                {#if userNameHasWorktreeOverride}
                  保存后将以 <code>git config --local user.name</code> 写入公共 <code>.git/config</code>；但当前工作树专属配置（<code>config.worktree</code>）仍优先于公共本地值。
                {:else}
                  保存后将以 <code>git config --local user.name</code> 写入上方值。
                {/if}
              {:else if userNameHasWorktreeOverride}
                当前工作树存在专属 <code>config.worktree</code> 覆盖，实际生效值优先于公共本地配置（<code>--local</code>）。
              {:else}
                {formatIdentityOriginDescription(snapshot.userName.origin)}
              {/if}
            </p>
          </div>

          {#if userNameResult !== null}
            <p
              class={[
                'field-result',
                userNameResult.succeeded
                  ? 'field-result-success'
                  : 'field-result-error',
              ]}
              role={userNameResult.succeeded ? 'status' : 'alert'}
              data-testid="repo-identity-result-userName"
              data-succeeded={userNameResult.succeeded ? 'true' : 'false'}
              data-op={userNameResult.requestedOp}
              data-error-code={userNameResult.error?.code ?? ''}
            >
              {#if userNameResult.succeeded}
                <code>user.name</code> · {formatPatchOpLabel(userNameResult.requestedOp)}成功
              {:else}
                <code>user.name</code> · {formatPatchOpLabel(userNameResult.requestedOp)}失败：
                {userNameResult.error
                  ? `[${userNameResult.error.code}] ${userNameResult.error.message}`
                  : '写入未成功'}
              {/if}
            </p>
          {/if}
        </div>

        <!-- 字段 2：user.email -->
        <div class="identity-card" data-field="userEmail">
          <div class="card-header">
            <div class="card-heading">
              <label class="field-label" for={userEmailInputId}>
                作者邮箱 (<code>user.email</code>)
              </label>
              <span
                class={[
                  'origin-badge',
                  snapshot.userEmail.origin === 'Local'
                    ? 'origin-badge-local'
                    : snapshot.userEmail.origin === 'Unset'
                      ? 'origin-badge-unset'
                      : 'origin-badge-inherited',
                ]}
                data-testid="repo-identity-userEmail-origin"
                data-origin={snapshot.userEmail.origin}
                title={formatIdentityOriginDescription(snapshot.userEmail.origin)}
              >
                {formatIdentityOriginLabel(snapshot.userEmail.origin)}
              </span>
            </div>

            <div class="mode-control">
              <label class="mode-label" for={userEmailModeId}>变更方式</label>
              <select
                id={userEmailModeId}
                class="field-select mode-select"
                data-testid="repo-identity-userEmail-mode"
                value={userEmailMode}
                disabled={controlsDisabled}
                onchange={(event) =>
                  handleUserEmailModeChange(event.currentTarget.value)}
              >
                <option value="keep">保持不变</option>
                <option value="set">设置本地值</option>
                <option value="clear">清除本地覆盖</option>
              </select>
            </div>
          </div>

          <div class="meta-grid">
            <div class="meta-item">
              <span class="meta-label">
                {userEmailHasWorktreeOverride ? '当前工作树生效值（config.worktree）' : '当前生效值'}
              </span>
              <span
                class="meta-value"
                data-testid="repo-identity-userEmail-effective"
              >
                {snapshot.userEmail.effectiveValue ?? '（未设置）'}
              </span>
            </div>
            <div class="meta-item">
              <span class="meta-label">公共本地配置值（--local）</span>
              <span class="meta-value meta-value-secondary">
                {snapshot.userEmail.localValue ??
                  (userEmailHasWorktreeOverride
                    ? '未在公共 .git/config 设置（当前由 config.worktree 覆盖）'
                    : '无（遵循上级继承）')}
              </span>
            </div>
          </div>

          <div class="field-group">
            <input
              id={userEmailInputId}
              type="text"
              inputmode="email"
              class={[
                'field-input',
                userEmailMode === 'clear' && 'field-input-clearing',
              ]}
              data-testid="repo-identity-userEmail-input"
              value={userEmailInput}
              placeholder={snapshot.userEmail.effectiveValue
                ? `当前生效：${snapshot.userEmail.effectiveValue}（输入将设置本地覆盖）`
                : '输入当前仓库专用 user.email'}
              spellcheck="false"
              autocomplete="off"
              disabled={controlsDisabled}
              oninput={(event) => handleUserEmailInput(event.currentTarget.value)}
            />
            <p class="field-hint">
              {#if userEmailMode === 'clear'}
                {#if userEmailHasWorktreeOverride}
                  保存后将仅清除公共 <code>.git/config</code> 中的 <code>user.email</code>；当前工作树专属配置（<code>config.worktree</code>）仍优先覆盖生效值。
                {:else}
                  保存后将清除当前仓库的本地 <code>user.email</code> 覆盖，恢复继承上级配置。
                {/if}
              {:else if userEmailMode === 'set'}
                {#if userEmailHasWorktreeOverride}
                  保存后将以 <code>git config --local user.email</code> 写入公共 <code>.git/config</code>；但当前工作树专属配置（<code>config.worktree</code>）仍优先于公共本地值。
                {:else}
                  保存后将以 <code>git config --local user.email</code> 写入上方值。
                {/if}
              {:else if userEmailHasWorktreeOverride}
                当前工作树存在专属 <code>config.worktree</code> 覆盖，实际生效值优先于公共本地配置（<code>--local</code>）。
              {:else}
                {formatIdentityOriginDescription(snapshot.userEmail.origin)}
              {/if}
            </p>
          </div>

          {#if userEmailResult !== null}
            <p
              class={[
                'field-result',
                userEmailResult.succeeded
                  ? 'field-result-success'
                  : 'field-result-error',
              ]}
              role={userEmailResult.succeeded ? 'status' : 'alert'}
              data-testid="repo-identity-result-userEmail"
              data-succeeded={userEmailResult.succeeded ? 'true' : 'false'}
              data-op={userEmailResult.requestedOp}
              data-error-code={userEmailResult.error?.code ?? ''}
            >
              {#if userEmailResult.succeeded}
                <code>user.email</code> · {formatPatchOpLabel(userEmailResult.requestedOp)}成功
              {:else}
                <code>user.email</code> · {formatPatchOpLabel(userEmailResult.requestedOp)}失败：
                {userEmailResult.error
                  ? `[${userEmailResult.error.code}] ${userEmailResult.error.message}`
                  : '写入未成功'}
              {/if}
            </p>
          {/if}
        </div>

        <!-- 字段 3：commit.gpgSign -->
        <div class="identity-card" data-field="gpgSign">
          <div class="card-header">
            <div class="card-heading">
              <label class="field-label" for={gpgSignSelectId}>
                提交签名开关 (<code>commit.gpgSign</code>)
              </label>
              <span
                class={[
                  'origin-badge',
                  snapshot.gpgSign.origin === 'Local'
                    ? 'origin-badge-local'
                    : snapshot.gpgSign.origin === 'Unset'
                      ? 'origin-badge-unset'
                      : 'origin-badge-inherited',
                ]}
                data-testid="repo-identity-gpgSign-origin"
                data-origin={snapshot.gpgSign.origin}
                title={formatIdentityOriginDescription(snapshot.gpgSign.origin)}
              >
                {formatIdentityOriginLabel(snapshot.gpgSign.origin)}
              </span>
            </div>

            <div class="mode-control">
              <label class="mode-label" for={gpgSignModeId}>变更方式</label>
              <select
                id={gpgSignModeId}
                class="field-select mode-select"
                data-testid="repo-identity-gpgSign-mode"
                value={gpgSignMode}
                disabled={controlsDisabled}
                onchange={(event) =>
                  handleGpgSignModeChange(event.currentTarget.value)}
              >
                <option value="keep">保持不变</option>
                <option value="set">设置本地值</option>
                <option value="clear">清除本地覆盖</option>
              </select>
            </div>
          </div>

          <div class="meta-grid">
            <div class="meta-item">
              <span class="meta-label">
                {gpgSignHasWorktreeOverride ? '当前工作树生效状态（config.worktree）' : '当前生效状态'}
              </span>
              <span
                class="meta-value"
                data-testid="repo-identity-gpgSign-effective"
              >
                {formatGpgSignEffectiveLabel(snapshot.gpgSign.effectiveEnabled)}
              </span>
            </div>
            <div class="meta-item">
              <span class="meta-label">公共本地配置值（--local）</span>
              <span class="meta-value meta-value-secondary">
                {gpgSignHasWorktreeOverride && snapshot.gpgSign.localSetting === 'Inherit'
                  ? '未在公共 .git/config 设置（当前由 config.worktree 覆盖）'
                  : formatGpgSignSettingLabel(snapshot.gpgSign.localSetting)}
              </span>
            </div>
          </div>

          <div class="field-group">
            <select
              id={gpgSignSelectId}
              class={[
                'field-select',
                gpgSignMode === 'clear' && 'field-input-clearing',
              ]}
              data-testid="repo-identity-gpgSign-select"
              value={gpgSignInput}
              disabled={controlsDisabled}
              onchange={(event) =>
                handleGpgSignSelectChange(event.currentTarget.value)}
            >
              <option value="Inherit">继承上级配置 (Inherit)</option>
              <option value="Enabled">强制启用签名 (Enabled)</option>
              <option value="Disabled">强制禁用签名 (Disabled)</option>
            </select>
            <p class="field-hint">
              {#if gpgSignMode === 'clear'}
                {#if gpgSignHasWorktreeOverride}
                  保存后将仅清除公共 <code>.git/config</code> 中的 <code>commit.gpgSign</code>；当前工作树专属配置（<code>config.worktree</code>）仍优先覆盖生效状态。
                {:else}
                  保存后将清除当前仓库的本地 <code>commit.gpgSign</code> 覆盖，恢复继承上级配置。
                {/if}
              {:else if gpgSignMode === 'set'}
                {#if gpgSignHasWorktreeOverride}
                  保存后将按所选三态更新公共 <code>.git/config</code> 中的 <code>commit.gpgSign</code>；但当前工作树专属配置（<code>config.worktree</code>）仍优先于公共本地设置。
                {:else}
                  保存后将按所选三态更新当前仓库本地 <code>commit.gpgSign</code> 开关（不改动签名格式或密钥配置）。
                {/if}
              {:else if gpgSignHasWorktreeOverride}
                当前工作树存在专属 <code>config.worktree</code> 覆盖，实际生效状态优先于公共本地配置（<code>--local</code>）。
              {:else}
                {formatIdentityOriginDescription(snapshot.gpgSign.origin)}
              {/if}
            </p>
          </div>

          {#if gpgSignResult !== null}
            <p
              class={[
                'field-result',
                gpgSignResult.succeeded
                  ? 'field-result-success'
                  : 'field-result-error',
              ]}
              role={gpgSignResult.succeeded ? 'status' : 'alert'}
              data-testid="repo-identity-result-gpgSign"
              data-succeeded={gpgSignResult.succeeded ? 'true' : 'false'}
              data-op={gpgSignResult.requestedOp}
              data-error-code={gpgSignResult.error?.code ?? ''}
            >
              {#if gpgSignResult.succeeded}
                <code>commit.gpgSign</code> · {formatPatchOpLabel(gpgSignResult.requestedOp)}成功
              {:else}
                <code>commit.gpgSign</code> · {formatPatchOpLabel(gpgSignResult.requestedOp)}失败：
                {gpgSignResult.error
                  ? `[${gpgSignResult.error.code}] ${gpgSignResult.error.message}`
                  : '写入未成功'}
              {/if}
            </p>
          {/if}
        </div>

        <div class="form-actions">
          <span class="pending-summary" data-testid="repo-identity-pending-summary">
            {#if isSaving}
              正在保存本地配置...
            {:else if hasPendingChanges}
              已选择 {pendingChangeCount} 项待保存更改
            {:else}
              当前没有待保存的更改
            {/if}
          </span>

          <div class="action-buttons">
            <button
              type="button"
              class="btn btn-secondary"
              data-testid="repo-identity-cancel-btn"
              disabled={isSaving}
              onclick={handleCancel}
            >
              {hasAnyUnsavedDraft ? '放弃编辑' : onClose ? '关闭' : '取消'}
            </button>
            <button
              type="button"
              class="btn btn-primary"
              data-testid="repo-identity-save-btn"
              disabled={!canSave}
              onclick={() => void handleSave()}
            >
              {isSaving ? '保存中...' : '保存更改'}
            </button>
          </div>
        </div>
      </form>
    {/if}
  {/if}
</section>

<style>
  .settings-panel {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding: var(--space-3);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-md);
    line-height: var(--line-height-base);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
  }

  .panel-header {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding-bottom: var(--space-2);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .panel-header-row {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .panel-header-text {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
  }

  .panel-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
  }

  .panel-repo-label {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .panel-subtitle {
    margin: 0;
    font-size: var(--font-size-sm);
    color: var(--text-secondary);
  }

  .panel-subtitle code,
  .field-label code,
  .field-hint code,
  .field-result code {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .empty-state {
    padding: var(--space-3);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    color: var(--text-secondary);
    font-size: var(--font-size-sm);
  }

  .banner {
    margin: 0;
    padding: var(--space-2) var(--space-3);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-sm);
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .banner-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .banner-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .banner-success {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .banner-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .banner-text {
    margin: 0;
    font-size: var(--font-size-xs);
  }

  .stale-banner {
    flex-direction: row;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .stale-banner-body {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
  }

  .path-truncate {
    display: block;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .settings-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
  }

  .identity-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
  }

  .card-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .card-heading {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }

  .field-label {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
  }

  .origin-badge {
    display: inline-flex;
    align-items: center;
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .origin-badge-local {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .origin-badge-inherited {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
  }

  .origin-badge-unset {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .mode-control {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
  }

  .mode-label {
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    white-space: nowrap;
  }

  .meta-grid {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .meta-item {
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
    min-width: 0;
  }

  .meta-label {
    flex: 0 0 var(--meta-label-width);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .meta-value {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
  }

  .meta-value-secondary {
    color: var(--text-secondary);
  }

  .field-group {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .field-input,
  .field-select {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-size: var(--font-size-sm);
  }

  .field-input {
    font-family: var(--font-mono);
  }

  .field-select {
    font-family: var(--font-sans);
  }

  .mode-select {
    width: auto;
  }

  .field-input:focus,
  .field-select:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .field-input:disabled,
  .field-select:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  .field-input-clearing {
    opacity: 0.65;
    border-style: dashed;
  }

  .field-hint {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .field-result {
    margin: 0;
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
  }

  .field-result-success {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .field-result-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .form-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding-top: var(--space-2);
    border-top: var(--space-hairline) solid var(--border-subtle);
  }

  .pending-summary {
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .action-buttons {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
  }

  .btn {
    padding: var(--space-1) var(--space-3);
    border-radius: var(--radius-sm);
    border: var(--space-hairline) solid var(--border-subtle);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    cursor: pointer;
    white-space: nowrap;
  }

  .btn-compact {
    padding: var(--space-1) var(--space-2);
    font-size: var(--font-size-xs);
  }

  .btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .btn:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .btn-secondary {
    background: var(--bg-surface);
    color: var(--text-primary);
  }

  .btn-secondary:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }
</style>
