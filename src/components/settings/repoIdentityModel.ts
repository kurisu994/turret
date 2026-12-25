import type { CommandError } from '$lib/ipc';
import type {
  GpgSignFieldPatch,
  GpgSignSetting,
  IdentityValueOrigin,
  RepoIdentityField,
  RepoIdentityFieldWriteResult,
  RepoIdentityGpgSignField,
  RepoIdentityPatchOp,
  RepoIdentityRequest,
  RepoIdentitySnapshot,
  RepoIdentityStringField,
  RepoIdentityUpdateRequest,
  RepoIdentityUpdateResponse,
  StringFieldPatch,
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

export function isRecordObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

export function isIdentityOriginValue(value: unknown): value is IdentityValueOrigin {
  return (
    value === 'Local' ||
    value === 'Global' ||
    value === 'System' ||
    value === 'Inherited' ||
    value === 'Unset'
  );
}

export function isValidStringIdentityField(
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

export function isValidGpgSignIdentityField(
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

export function isValidIdentitySnapshot(value: unknown): value is RepoIdentitySnapshot {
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

export function isValidFieldWriteResult(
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

export let repoIdentityInstanceCounter = 0;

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

/** 单仓身份面板顶部告警汇总结构 */
export interface RepoIdentityActiveAlert {
  code: string;
  message: string;
}

/** 从保存响应或异常详情的逐项结果列表中查找指定字段的写入结果 */
export function findRepoIdentityFieldResult(
  results: readonly RepoIdentityFieldWriteResult[],
  field: RepoIdentityField,
): RepoIdentityFieldWriteResult | null {
  return results.find((item) => item.field === field) ?? null;
}

/** 从保存响应的逐项结果列表中提取写入结果不确定或要求恢复重扫的配置键（RES-R1-P1-01） */
export function extractUncertainFieldKeysFromResponse(
  response: RepoIdentityUpdateResponse,
): string[] {
  return response.results
    .filter(
      (item) =>
        !item.succeeded &&
        isRecordObject(item.error?.details) &&
        (Reflect.get(item.error.details, 'writeOutcomeUncertain') === true ||
          Reflect.get(item.error.details, 'needsRecovery') === true),
    )
    .map((item) => item.gitConfigKey);
}

/** 按优先级归并校验错误、读取错误、写后失败详情与部分失败告警文本 */
export function buildRepoIdentityActiveAlert(params: {
  validationError: string | null;
  loadError: CommandError | null;
  saveError: CommandError | null;
  lastResponse: RepoIdentityUpdateResponse | null;
}): RepoIdentityActiveAlert | null {
  const { validationError, loadError, saveError, lastResponse } = params;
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
}
