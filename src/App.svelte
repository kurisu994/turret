<script module lang="ts">
  // 导出主应用壳纯生产接线辅助（图片预览协议解析、快照后文件与基准同步、AI 配置恢复与版本协同控制器、垂直分隔线跨仓会话拖动控制器），供生产组件与测试共用
  import {
    extractActiveAiConfigVersionInfo,
    extractConfirmedAiConfigVersion,
    fetchTurretPreviewBytes,
    getIpcTransportAdapter,
    invokeAiSecretStatus,
    isTauriRuntime,
    normalizeCommandError,
    type AiConfigAuthorityState,
    type AiGenerateCommitRequest,
    type AiSecretStatusProbeResult,
    type CommandError,
    type DiffBasis,
    type FileStatusEntry,
    type NativeWindowBridge,
    type NativeWindowCloseEvent,
    type PlatformTarget,
    type RepoSnapshot,
  } from '$lib/ipc';
  import type { RepoStore } from '$stores/repo.svelte';
  import {
    evaluateAiConfigurationReadiness,
    invokeClearAiRuntimeConfig,
    invokeSyncAiRuntimeConfig,
    sanitizeAiError,
    syncDispatchedAiConfigVersionFloor,
    type AiConfigurationReadiness,
    type AiGenerationHandle,
    type AiRuntimeConfigSyncPayload,
    type DraftStore,
    type StartAiGenerationOptions,
    type StartAiGenerationParams,
  } from '$stores/draft.svelte';
  import type { VerticalSplitterKind } from '$stores/layout.svelte';
  import {
    validateAiSettings,
    type AiSettingsState,
    type SettingsStore,
  } from '$stores/settings.svelte';
  import {
    isStagedStatus,
    isUnstagedStatus,
    resolveSpaceToggleAction,
    resolveToggleTargetPaths,
  } from './components/working-copy/FileList.svelte';
  import type {
    ActivityController,
    ActivityTaskRecord,
  } from './components/toolbar/Activity.svelte';
  import type {
    ImagePreviewReleaser,
    ImagePreviewRequestContext,
    ImagePreviewResolver,
    ResolvePreviewResult,
  } from './components/diff-viewer/ImageDiff.svelte';

  /** App.svelte 可选依赖注入属性（生产默认走 Tauri 运行时，测试环境可注入替身） */
  export interface AppProps {
    resolvePreview?: ImagePreviewResolver;
    releasePreview?: ImagePreviewReleaser;
    windowBridge?: NativeWindowBridge | null;
    /** 当前窗口标签（默认探测 Tauri 当前窗口标签或回退为 'main'） */
    windowLabel?: string;
  }

  /**
   * 探测当前桌面窗口标签（零越层导入 Tauri 原生 API，缺省安全回退 'main'，10F P0-07）。
   */
  export function resolveCurrentWindowLabel(override?: string): string {
    if (typeof override === 'string' && override.trim().length > 0) {
      return override.trim();
    }
    if (typeof window !== 'undefined') {
      const internals: unknown = Reflect.get(window, '__TAURI_INTERNALS__');
      if (internals !== null && typeof internals === 'object') {
        const metadata: unknown = Reflect.get(internals, 'metadata');
        if (metadata !== null && typeof metadata === 'object') {
          const currentWindow: unknown = Reflect.get(metadata, 'currentWindow');
          if (currentWindow !== null && typeof currentWindow === 'object') {
            const label: unknown = Reflect.get(currentWindow, 'label');
            if (typeof label === 'string' && label.trim().length > 0) {
              return label.trim();
            }
          }
        }
      }
    }
    return 'main';
  }

  /**
   * 根据 `ai.secret.status` 或后端 `StaleState` 响应中的 `details.confirmedConfigVersion`
   * 单调抬高本地 AI 配置同步版本计数器，避免重载或多窗口从 0 撞墙（10I P0-07）。
   */
  export function syncLocalAiConfigVersionFloor(
    currentLatestVersion: number,
    remoteConfirmedVersion: number | null | undefined,
  ): number {
    if (
      typeof remoteConfirmedVersion === 'number' &&
      Number.isSafeInteger(remoteConfirmedVersion) &&
      remoteConfirmedVersion > currentLatestVersion
    ) {
      return remoteConfirmedVersion;
    }
    return currentLatestVersion;
  }

  /** 计算 AI 非敏感配置指纹，用于自动检测配置变化并触发单调版本同步 */
  export function computeAiSyncFingerprint(aiState: AiSettingsState): string {
    return JSON.stringify({
      baseUrl: aiState.baseUrl,
      model: aiState.model,
      systemPrompt: aiState.systemPrompt,
      charBudget: aiState.charBudget,
      includeRecentTitles: aiState.includeRecentTitles,
      recentTitleLimit: aiState.recentTitleLimit,
    });
  }

  /** App 级 AI 运行时配置同步、恢复阻断与生成绑定状态快照（R2-NEW-P0-01 / P0-07） */
  export interface AppAiConfigState {
    latestConfigVersion: number;
    authoritativeWatermark: number;
    authoritativeActiveVersion: number | null;
    confirmedConfigVersion: number;
    confirmedBaseUrl: string | null;
    confirmedModel: string | null;
    bootstrapped: boolean;
    syncInFlight: boolean;
    syncError: CommandError | null;
    recoveryBlocked: boolean;
    recoveryBlockReason: string | null;
    endpointBindingRequired: boolean;
    configConfirmed: boolean;
  }

  /** App 级 AI 配置控制器启动结果 */
  export interface AppAiBootstrapOutcome {
    ok: boolean;
    synced: boolean;
    cleared: boolean;
  }

  /** App 级 AI 配置协同控制器入参 */
  export interface AppAiConfigControllerOptions {
    settings: SettingsStore;
    draft: DraftStore;
    syncConfig?: (
      payload: AiRuntimeConfigSyncPayload,
    ) => Promise<AiConfigAuthorityState | void>;
    clearConfig?: (
      configVersion?: number | null,
      expectedBaseConfigVersion?: number | null,
    ) => Promise<AiConfigAuthorityState | void>;
    probeSecretStatus?: () => Promise<AiSecretStatusProbeResult>;
    canDispatchIpc?: () => boolean;
    onStateChange?: (state: AppAiConfigState) => void;
  }

  /** App 级 AI 配置协同控制器接口（供 App.svelte 生产运行与 10I 单测共用同一实现） */
  export interface AppAiConfigController {
    getState(): AppAiConfigState;
    getLastSyncedFingerprint(): string | null;
    raiseVersionFloor(
      remoteConfirmedVersion: number | null | undefined,
      remoteActiveVersion?: number | null,
    ): void;
    bootstrap(options?: { isMounted?: () => boolean }): Promise<AppAiBootstrapOutcome>;
    clearBackendConfig(options?: {
      markRecoveryBlocked?: boolean;
      blockReason?: string | null;
      unboundCredentialOnly?: boolean;
    }): Promise<boolean>;
    syncRuntimeConfig(aiState: AiSettingsState): Promise<boolean>;
    handleUserExplicitAiSave(savedAi: AiSettingsState): Promise<boolean>;
    handleUserResetAi(resetAi: AiSettingsState): Promise<boolean>;
    handleUserApiKeyChange(): Promise<boolean>;
    evaluateReadiness(): AiConfigurationReadiness;
    startGuardedAiGeneration(
      params: StartAiGenerationParams,
      options?: StartAiGenerationOptions,
    ): AiGenerationHandle;
  }

  const MAX_AI_SYNC_CONFLICT_RETRIES = 2;
  const MAX_AI_CLEAR_CONFLICT_RETRIES = 1;

  /**
   * 创建 App 级 AI 配置启动恢复守卫、后端权威水位协同与生成绑定控制器（R2-NEW-P0-01 / P0-07）：
   * - 启动加载设置后强校验 `load().ok`、`endpointConfirmationRequired`、`recoveryBlocked` 与 `endpointBindingRequired`；
   * - 未确认/恢复异常/旧未绑定端点凭据时严禁向后端同步默认端点，立即清空不比本次更新的本地确认绑定并携带 CAS 基线发送 `ai.config.clear`，阻断生成入口；
   * - 版本分配以最新观测到的后端权威水位为准：`clear` 携带 `expectedBaseConfigVersion` 做 CAS，若远端已被其他窗口同步更新的合法配置则绝不盲目重试清除；
   * - 同步/清除的迟到失败或成功回调按单调请求序号与版本号护栏隔离，仅允许清理不比失败请求更新的本地确认绑定（v7 确认后，v6 迟到失败绝不清空 v7 绑定）。
   */
  export function createAppAiConfigController(
    options: AppAiConfigControllerOptions,
  ): AppAiConfigController {
    const { settings, draft } = options;
    const syncConfigFn = options.syncConfig ?? invokeSyncAiRuntimeConfig;
    const clearConfigFn = options.clearConfig ?? invokeClearAiRuntimeConfig;
    const probeSecretStatusFn = options.probeSecretStatus ?? invokeAiSecretStatus;
    const canDispatchIpcFn =
      options.canDispatchIpc ??
      (() =>
        options.syncConfig !== undefined ||
        options.clearConfig !== undefined ||
        isTauriRuntime() ||
        getIpcTransportAdapter() !== null);

    let latestConfigVersion = 0;
    let authoritativeWatermark = 0;
    let authoritativeActiveVersion: number | null = null;
    let confirmedConfigVersion = 0;
    let confirmedBaseUrl: string | null = null;
    let confirmedModel: string | null = null;
    let bootstrapped = false;
    let syncInFlight = false;
    let syncError: CommandError | null = null;
    let recoveryBlocked = false;
    let recoveryBlockReason: string | null = null;
    let blockedAtAiSaveRevision = -1;
    let blockedOnlyByUnboundCredential = false;
    let probeDetectedUnboundCredential = false;
    let lastSyncedFingerprint: string | null = null;
    let latestRequestSeq = 0;

    function isEndpointBindingBlocked(): boolean {
      if (settings.endpointBindingRequired) {
        return true;
      }
      if (probeDetectedUnboundCredential) {
        if (!settings.ai.apiKeyConfigured || settings.hasBoundEndpoint) {
          probeDetectedUnboundCredential = false;
          return false;
        }
        return true;
      }
      return false;
    }

    function isStillRecoveryBlocked(): boolean {
      if (settings.endpointConfirmationRequired || settings.recoveryBlocked) {
        if (!recoveryBlocked || blockedAtAiSaveRevision < 0) {
          blockedAtAiSaveRevision = settings.aiSaveRevision;
        }
        recoveryBlocked = true;
        blockedOnlyByUnboundCredential =
          !settings.endpointConfirmationRequired &&
          settings.recoveryBlockCode === 'unbound_endpoint_credential';
        recoveryBlockReason =
          settings.recoveryBlockReason ??
          recoveryBlockReason ??
          '本地 AI 设置未能安全恢复，端点尚未重新确认，已阻断同步默认端点与 AI 生成';
        return true;
      }
      if (isEndpointBindingBlocked()) {
        if (!recoveryBlocked) {
          blockedOnlyByUnboundCredential = true;
        }
        recoveryBlocked = true;
        recoveryBlockReason =
          settings.recoveryBlockReason ??
          recoveryBlockReason ??
          '检测到已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点）。请在设置页核对 Base URL 并重新保存 API Key 以建立端点绑定。';
        return true;
      }
      if (recoveryBlocked) {
        if (blockedOnlyByUnboundCredential) {
          recoveryBlocked = false;
          recoveryBlockReason = null;
          blockedAtAiSaveRevision = -1;
          blockedOnlyByUnboundCredential = false;
          return false;
        }
        if (
          blockedAtAiSaveRevision >= 0 &&
          settings.aiSaveRevision > blockedAtAiSaveRevision
        ) {
          recoveryBlocked = false;
          recoveryBlockReason = null;
          blockedAtAiSaveRevision = -1;
          return false;
        }
        return true;
      }
      return false;
    }

    function snapshotState(): AppAiConfigState {
      const blockedNow = isStillRecoveryBlocked();
      const bindingRequiredNow = isEndpointBindingBlocked();
      const confirmedNow =
        !blockedNow &&
        !bindingRequiredNow &&
        !settings.endpointBindingMismatch &&
        latestConfigVersion > 0 &&
        confirmedConfigVersion === latestConfigVersion &&
        confirmedBaseUrl !== null &&
        confirmedModel !== null &&
        syncError === null &&
        !syncInFlight;
      return {
        latestConfigVersion,
        authoritativeWatermark,
        authoritativeActiveVersion,
        confirmedConfigVersion,
        confirmedBaseUrl,
        confirmedModel,
        bootstrapped,
        syncInFlight,
        syncError,
        recoveryBlocked: blockedNow,
        recoveryBlockReason: blockedNow
          ? (settings.recoveryBlockReason ?? recoveryBlockReason)
          : null,
        endpointBindingRequired: bindingRequiredNow,
        configConfirmed: confirmedNow,
      };
    }

    function emitState(): void {
      options.onStateChange?.(snapshotState());
    }

    function clearLocalConfirmedBinding(): void {
      confirmedConfigVersion = 0;
      confirmedBaseUrl = null;
      confirmedModel = null;
      draft.setConfirmedAiConfigBinding(null);
    }

    /** 仅当当前已确认绑定不比指定请求版本更新时才清理，杜绝迟到旧回调清空新确认绑定（P0-07） */
    function clearLocalConfirmedBindingIfNotNewerThan(requestVersion: number): void {
      const binding = draft.confirmedAiConfigBinding;
      const currentConfirmed = Math.max(
        confirmedConfigVersion,
        binding?.configVersion ?? 0,
      );
      if (currentConfirmed > requestVersion) {
        return;
      }
      clearLocalConfirmedBinding();
    }

    function applyAuthorityObservation(
      remoteConfirmedVersion: number | null | undefined,
      remoteActiveVersion?: number | null,
      hasActiveField = false,
    ): void {
      const prevWatermark = authoritativeWatermark;
      if (
        typeof remoteConfirmedVersion === 'number' &&
        Number.isSafeInteger(remoteConfirmedVersion) &&
        remoteConfirmedVersion >= authoritativeWatermark
      ) {
        authoritativeWatermark = remoteConfirmedVersion;
        if (
          hasActiveField &&
          (remoteConfirmedVersion > prevWatermark || remoteActiveVersion !== undefined)
        ) {
          authoritativeActiveVersion = remoteActiveVersion ?? null;
        }
      } else if (
        hasActiveField &&
        (remoteConfirmedVersion === null || remoteConfirmedVersion === undefined) &&
        remoteActiveVersion !== undefined
      ) {
        authoritativeActiveVersion = remoteActiveVersion;
      }

      const raised = syncLocalAiConfigVersionFloor(
        latestConfigVersion,
        remoteConfirmedVersion,
      );
      if (raised > latestConfigVersion) {
        latestConfigVersion = raised;
        syncDispatchedAiConfigVersionFloor(raised);
      }
    }

    function raiseVersionFloor(
      remoteConfirmedVersion: number | null | undefined,
      remoteActiveVersion?: number | null,
    ): void {
      applyAuthorityObservation(
        remoteConfirmedVersion,
        remoteActiveVersion,
        remoteActiveVersion !== undefined,
      );
    }

    function allocateNextVersionFromAuthority(): {
      baseVersion: number;
      targetVersion: number;
    } {
      const baseVersion = authoritativeWatermark;
      const nextVersion =
        Math.max(authoritativeWatermark, latestConfigVersion, 0) + 1;
      latestConfigVersion = nextVersion;
      syncDispatchedAiConfigVersionFloor(nextVersion);
      return { baseVersion, targetVersion: nextVersion };
    }

    async function clearBackendConfig(clearOptions?: {
      markRecoveryBlocked?: boolean;
      blockReason?: string | null;
      unboundCredentialOnly?: boolean;
    }): Promise<boolean> {
      if (clearOptions?.markRecoveryBlocked === true) {
        recoveryBlocked = true;
        blockedOnlyByUnboundCredential =
          clearOptions.unboundCredentialOnly === true &&
          !settings.endpointConfirmationRequired;
        recoveryBlockReason =
          clearOptions.blockReason ??
          settings.recoveryBlockReason ??
          recoveryBlockReason ??
          'AI 端点尚未重新确认，已清除后端配置并阻断生成';
        blockedAtAiSaveRevision = settings.aiSaveRevision;
      }

      const myRequestSeq = ++latestRequestSeq;
      lastSyncedFingerprint = null;

      // 捕获本次清除意图所针对的初始权威水位基线，供后端 CAS 校验及冲突分流使用（P0-07）
      const intentBaseWatermark = authoritativeWatermark;
      let { baseVersion: currentBaseVersion, targetVersion } =
        allocateNextVersionFromAuthority();
      clearLocalConfirmedBindingIfNotNewerThan(targetVersion);
      syncInFlight = true;
      syncError = null;
      emitState();

      if (!canDispatchIpcFn()) {
        if (myRequestSeq === latestRequestSeq) {
          syncInFlight = false;
          syncError = null;
          emitState();
        }
        return true;
      }

      for (let attempt = 0; attempt <= MAX_AI_CLEAR_CONFLICT_RETRIES; attempt += 1) {
        try {
          const authorityResult = await clearConfigFn(
            targetVersion,
            currentBaseVersion,
          );
          const resolvedWatermark =
            authorityResult &&
            typeof authorityResult.confirmedConfigVersion === 'number'
              ? authorityResult.confirmedConfigVersion
              : targetVersion;
          const resolvedActive =
            authorityResult && authorityResult.hasActiveConfigVersionField
              ? authorityResult.activeConfigVersion
              : null;
          applyAuthorityObservation(resolvedWatermark, resolvedActive, true);
          clearLocalConfirmedBindingIfNotNewerThan(resolvedWatermark);

          if (myRequestSeq === latestRequestSeq) {
            syncInFlight = false;
            syncError = null;
            emitState();
          }
          return true;
        } catch (err) {
          const normalized =
            sanitizeAiError(normalizeCommandError(err)) ??
            normalizeCommandError(err);
          const observedWatermark = extractConfirmedAiConfigVersion(normalized);
          const observedActiveInfo = extractActiveAiConfigVersionInfo(normalized);
          if (observedWatermark !== null || observedActiveInfo.present) {
            applyAuthorityObservation(
              observedWatermark,
              observedActiveInfo.value,
              observedActiveInfo.present,
            );
          }

          const isLatestRequest = myRequestSeq === latestRequestSeq;
          if (normalized.code === 'StaleState' && isLatestRequest) {
            // 远端已明确无活跃配置（activeConfigVersion === null）：清除语义已满足，同步权威水位后直接收口
            if (observedActiveInfo.present && observedActiveInfo.value === null) {
              clearLocalConfirmedBindingIfNotNewerThan(
                observedWatermark ?? targetVersion,
              );
              syncInFlight = false;
              syncError = null;
              emitState();
              return true;
            }

            // 若远端已有更新的合法活跃配置（activeConfigVersion > 本次清除基线）或活跃态未知，严禁盲目重试清掉另一窗口的新配置！
            const remoteHasNewerActive =
              !observedActiveInfo.present ||
              (observedActiveInfo.value !== null &&
                observedActiveInfo.value > intentBaseWatermark);

            if (
              !remoteHasNewerActive &&
              observedWatermark !== null &&
              attempt < MAX_AI_CLEAR_CONFLICT_RETRIES
            ) {
              const retryAlloc = allocateNextVersionFromAuthority();
              currentBaseVersion = retryAlloc.baseVersion;
              targetVersion = retryAlloc.targetVersion;
              continue;
            }
          }

          clearLocalConfirmedBindingIfNotNewerThan(targetVersion);
          if (isLatestRequest) {
            syncInFlight = false;
            syncError = normalized;
            emitState();
          }
          return false;
        }
      }

      return false;
    }

    async function syncRuntimeConfig(aiState: AiSettingsState): Promise<boolean> {
      if (isStillRecoveryBlocked()) {
        const onlyUnbound =
          !settings.endpointConfirmationRequired &&
          (settings.recoveryBlockCode === 'unbound_endpoint_credential' ||
            isEndpointBindingBlocked());
        await clearBackendConfig({
          markRecoveryBlocked: true,
          unboundCredentialOnly: onlyUnbound,
          blockReason:
            settings.recoveryBlockReason ??
            recoveryBlockReason ??
            (onlyUnbound
              ? '检测到已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点）。请在设置页核对 Base URL 并重新保存 API Key 以建立端点绑定。'
              : '本地 AI 设置尚未重新确认，严禁向后端同步默认端点'),
        });
        return false;
      }

      const validation = validateAiSettings(aiState);
      if (!validation.valid) {
        await clearBackendConfig();
        return false;
      }

      const normalizedBaseUrl = aiState.baseUrl.trim();
      const normalizedModel = aiState.model.trim();
      const fingerprint = computeAiSyncFingerprint(aiState);
      lastSyncedFingerprint = fingerprint;

      const myRequestSeq = ++latestRequestSeq;
      let targetVersion = allocateNextVersionFromAuthority().targetVersion;
      clearLocalConfirmedBindingIfNotNewerThan(targetVersion);
      syncInFlight = true;
      syncError = null;
      emitState();

      if (!canDispatchIpcFn()) {
        if (myRequestSeq === latestRequestSeq) {
          syncInFlight = false;
          emitState();
        }
        return false;
      }

      for (let attempt = 0; attempt <= MAX_AI_SYNC_CONFLICT_RETRIES; attempt += 1) {
        try {
          const authorityResult = await syncConfigFn({
            configVersion: targetVersion,
            baseUrl: normalizedBaseUrl,
            model: normalizedModel,
            systemPrompt: aiState.systemPrompt,
            charBudget: aiState.charBudget,
            includeRecentTitles: aiState.includeRecentTitles,
            recentTitleLimit: aiState.recentTitleLimit,
          });
          const resolvedVersion =
            authorityResult &&
            typeof authorityResult.confirmedConfigVersion === 'number'
              ? authorityResult.confirmedConfigVersion
              : targetVersion;
          const resolvedActive =
            authorityResult && authorityResult.hasActiveConfigVersionField
              ? authorityResult.activeConfigVersion
              : resolvedVersion;
          applyAuthorityObservation(resolvedVersion, resolvedActive, true);

          if (
            myRequestSeq === latestRequestSeq &&
            resolvedVersion >= confirmedConfigVersion &&
            !isStillRecoveryBlocked() &&
            !isEndpointBindingBlocked()
          ) {
            confirmedConfigVersion = resolvedVersion;
            confirmedBaseUrl = normalizedBaseUrl;
            confirmedModel = normalizedModel;
            syncError = null;
            syncInFlight = false;
            draft.setConfirmedAiConfigBinding({
              configVersion: resolvedVersion,
              expectedBaseUrl: normalizedBaseUrl,
              expectedModel: normalizedModel,
            });
            emitState();
            return true;
          }
          if (myRequestSeq === latestRequestSeq) {
            syncInFlight = false;
          }
          emitState();
          return false;
        } catch (err) {
          const normalized =
            sanitizeAiError(normalizeCommandError(err)) ??
            normalizeCommandError(err);
          const observedWatermark = extractConfirmedAiConfigVersion(normalized);
          const observedActiveInfo = extractActiveAiConfigVersionInfo(normalized);
          if (observedWatermark !== null || observedActiveInfo.present) {
            applyAuthorityObservation(
              observedWatermark,
              observedActiveInfo.value,
              observedActiveInfo.present,
            );
          }

          const isLatestRequest = myRequestSeq === latestRequestSeq;
          if (
            normalized.code === 'StaleState' &&
            isLatestRequest &&
            attempt < MAX_AI_SYNC_CONFLICT_RETRIES &&
            observedWatermark !== null &&
            observedWatermark >= targetVersion &&
            !isStillRecoveryBlocked() &&
            !isEndpointBindingBlocked()
          ) {
            targetVersion = allocateNextVersionFromAuthority().targetVersion;
            continue;
          }

          // P0-07：同步失败回调仅允许清除不比失败请求更新的本地确认绑定，绝不清空已确认的更新版本绑定（如 v7 已确认时 v6 迟到失败）
          clearLocalConfirmedBindingIfNotNewerThan(targetVersion);
          if (isLatestRequest) {
            syncError = normalized;
            syncInFlight = false;
            emitState();
          }
          return false;
        }
      }

      return false;
    }

    async function bootstrap(bootstrapOptions?: {
      isMounted?: () => boolean;
    }): Promise<AppAiBootstrapOutcome> {
      const checkMounted = bootstrapOptions?.isMounted ?? (() => true);
      const loadResult = await settings.load();
      if (!checkMounted()) {
        return { ok: false, synced: false, cleared: false };
      }

      // 10I P0-07：初始化先按 ai.secret.status 回报的后端权威水位与活跃配置版本同步基线
      applyAuthorityObservation(
        settings.confirmedConfigVersion,
        settings.activeConfigVersion,
        settings.hasConfirmedConfigVersionProbe,
      );

      let probeSerializationFailed = false;
      probeDetectedUnboundCredential = false;
      if (!settings.hasConfirmedConfigVersionProbe && canDispatchIpcFn()) {
        const probe = await probeSecretStatusFn();
        if (!checkMounted()) {
          return { ok: false, synced: false, cleared: false };
        }
        applyAuthorityObservation(
          probe.confirmedConfigVersion,
          probe.activeConfigVersion,
          true,
        );
        if (probe.error !== null && probe.error.code === 'SerializationError') {
          probeSerializationFailed = true;
        }
        if (
          probe.error === null &&
          (probe.endpointBindingRequired ||
            (probe.configured &&
              (!probe.hasBoundEndpoint || probe.boundEndpointFingerprint === null)))
        ) {
          probeDetectedUnboundCredential = true;
        }
      }

      bootstrapped = true;

      const unboundOnly =
        !probeSerializationFailed &&
        loadResult.ok &&
        !loadResult.endpointConfirmationRequired &&
        !settings.endpointConfirmationRequired &&
        (settings.recoveryBlockCode === 'unbound_endpoint_credential' ||
          settings.endpointBindingRequired ||
          probeDetectedUnboundCredential);

      const blockedByLoad =
        !loadResult.ok ||
        loadResult.endpointConfirmationRequired ||
        loadResult.recoveryBlocked ||
        settings.endpointConfirmationRequired ||
        settings.recoveryBlocked ||
        settings.endpointBindingRequired ||
        probeDetectedUnboundCredential ||
        probeSerializationFailed;

      if (blockedByLoad) {
        const reason = probeSerializationFailed
          ? '系统凭据状态响应格式异常（缺少有效布尔 configured 字段），已阻断自动同步与 AI 生成'
          : unboundOnly
            ? (settings.recoveryBlockReason ??
              '检测到已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点）。请在设置页核对 Base URL 并重新保存 API Key 以建立端点绑定。')
            : (settings.recoveryBlockReason ??
              loadResult.recoveryBlockReason ??
              loadResult.error ??
              '本地 AI 设置未能安全恢复，已阻断同步默认端点，请在设置中显式保存确认');
        await clearBackendConfig({
          markRecoveryBlocked: true,
          unboundCredentialOnly: unboundOnly,
          blockReason: reason,
        });
        return { ok: false, synced: false, cleared: true };
      }

      recoveryBlocked = false;
      recoveryBlockReason = null;
      blockedAtAiSaveRevision = -1;
      blockedOnlyByUnboundCredential = false;
      emitState();

      const currentFingerprint = computeAiSyncFingerprint(settings.ai);
      if (
        lastSyncedFingerprint !== currentFingerprint ||
        confirmedConfigVersion < latestConfigVersion ||
        latestConfigVersion === 0
      ) {
        const synced = await syncRuntimeConfig(settings.ai);
        return { ok: synced, synced, cleared: false };
      }
      return { ok: true, synced: false, cleared: false };
    }

    async function handleUserExplicitAiSave(
      savedAi: AiSettingsState,
    ): Promise<boolean> {
      if (
        settings.endpointConfirmationRequired ||
        settings.recoveryBlocked ||
        isEndpointBindingBlocked()
      ) {
        const onlyUnbound =
          !settings.endpointConfirmationRequired &&
          (settings.recoveryBlockCode === 'unbound_endpoint_credential' ||
            isEndpointBindingBlocked());
        await clearBackendConfig({
          markRecoveryBlocked: true,
          unboundCredentialOnly: onlyUnbound,
          blockReason: settings.recoveryBlockReason,
        });
        return false;
      }
      recoveryBlocked = false;
      recoveryBlockReason = null;
      blockedAtAiSaveRevision = -1;
      blockedOnlyByUnboundCredential = false;
      emitState();
      return await syncRuntimeConfig(savedAi);
    }

    async function handleUserResetAi(resetAi: AiSettingsState): Promise<boolean> {
      // 重置默认不能绕过恢复确认态或未绑定凭据阻断；未确认时严禁向后端同步默认端点
      if (isStillRecoveryBlocked()) {
        await clearBackendConfig({
          markRecoveryBlocked: true,
          unboundCredentialOnly: blockedOnlyByUnboundCredential,
          blockReason:
            settings.recoveryBlockReason ??
            recoveryBlockReason ??
            '恢复默认端点后尚未显式保存确认，已阻止向后端同步默认端点',
        });
        return false;
      }
      return await syncRuntimeConfig(resetAi);
    }

    async function handleUserApiKeyChange(): Promise<boolean> {
      // 端点未确认或凭据仍未绑定端点时均不得顺带向后端同步未经确认的默认端点；
      // 若原仅因旧凭据未绑定而阻断且用户刚重新保存密钥建立了有效绑定，则自动解除阻断并同步当前已确认端点
      if (isStillRecoveryBlocked()) {
        await clearBackendConfig({
          markRecoveryBlocked: true,
          unboundCredentialOnly: blockedOnlyByUnboundCredential,
          blockReason:
            settings.recoveryBlockReason ??
            recoveryBlockReason ??
            'AI 端点尚未在设置中显式保存确认，已阻止向后端同步默认端点',
        });
        return false;
      }
      return await syncRuntimeConfig(settings.ai);
    }

    function evaluateReadiness(): AiConfigurationReadiness {
      if (isStillRecoveryBlocked()) {
        return {
          configured: false,
          reason:
            settings.recoveryBlockReason ??
            recoveryBlockReason ??
            '本地 AI 设置未能安全恢复或端点尚未确认，已阻止 AI 生成，请在设置中核对 Base URL 并显式保存确认',
        };
      }
      if (isEndpointBindingBlocked()) {
        return {
          configured: false,
          reason:
            '已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点），请在设置页核对 Base URL 并重新保存 API Key 以建立端点绑定',
        };
      }
      if (settings.endpointBindingMismatch) {
        return {
          configured: false,
          reason:
            '当前 AI Base URL 与已保存凭据绑定的端点不一致，已阻止生成，请在设置中重新保存该端点对应的 API Key',
        };
      }
      const base = evaluateAiConfigurationReadiness(settings.ai, {
        apiKeyUnavailable: settings.apiKeyUnavailable,
        apiKeyError: settings.apiKeyError,
        endpointBindingRequired: isEndpointBindingBlocked(),
        endpointBindingMismatch: settings.endpointBindingMismatch,
      });
      if (!base.configured) {
        return base;
      }
      if (syncInFlight) {
        return {
          configured: false,
          reason: '正在向后端同步最新 AI 配置，待确认完成后即可生成',
        };
      }
      if (syncError !== null) {
        return {
          configured: false,
          reason: `AI 配置同步到后端失败（[${syncError.code}] ${syncError.message}），已阻止使用旧配置生成`,
        };
      }
      const binding = draft.confirmedAiConfigBinding;
      const expectedBaseUrl = settings.ai.baseUrl.trim();
      const expectedModel = settings.ai.model.trim();
      const isConfirmed =
        latestConfigVersion > 0 &&
        confirmedConfigVersion === latestConfigVersion &&
        confirmedBaseUrl === expectedBaseUrl &&
        confirmedModel === expectedModel &&
        binding !== null &&
        binding.configVersion === confirmedConfigVersion &&
        binding.expectedBaseUrl === expectedBaseUrl &&
        binding.expectedModel === expectedModel;
      if (!isConfirmed) {
        return {
          configured: false,
          reason: '最新 AI 配置尚未获得后端确认，已阻止生成，请保存设置后重试',
        };
      }
      return base;
    }

    function startGuardedAiGeneration(
      params: StartAiGenerationParams,
      genOptions?: StartAiGenerationOptions,
    ): AiGenerationHandle {
      const readiness = evaluateReadiness();
      const binding = draft.confirmedAiConfigBinding;
      if (!readiness.configured || binding === null) {
        const unboundBlocked = isEndpointBindingBlocked();
        return {
          started: false,
          skipReason: 'invalid_params',
          request: null,
          identity: null,
          done: Promise.resolve({
            requestId: null,
            operationId: null,
            terminal: 'rejected',
            reason: null,
            error: {
              code: unboundBlocked ? 'AuthFailed' : 'InvalidInput',
              message:
                readiness.reason ??
                'AI 配置尚未确认，已阻止发起提交信息生成',
              retryable: false,
              details: {
                reason: unboundBlocked
                  ? 'ai_endpoint_binding_missing'
                  : isStillRecoveryBlocked()
                    ? 'ai_endpoint_confirmation_required'
                    : 'ai_config_unconfirmed',
              },
            },
            subject: draft.subject,
            body: draft.body,
          }),
        };
      }

      return draft.startAiGeneration(
        {
          ...params,
          configVersion: binding.configVersion,
          expectedBaseUrl: binding.expectedBaseUrl,
          expectedModel: binding.expectedModel,
        },
        genOptions,
      );
    }

    return {
      getState: snapshotState,
      getLastSyncedFingerprint: () => lastSyncedFingerprint,
      raiseVersionFloor,
      bootstrap,
      clearBackendConfig,
      syncRuntimeConfig,
      handleUserExplicitAiSave,
      handleUserResetAi,
      handleUserApiKeyChange,
      evaluateReadiness,
      startGuardedAiGeneration,
    };
  }

  /** AI 生成与 Activity 面板任务协同器入参（10E P0-06 / 10I P0-09，供 App.svelte 与测试共用真实生产回调） */
  export interface AiActivityCoordinatorOptions {
    draft: DraftStore;
    activity: ActivityController;
  }

  /** AI 生成与 Activity 面板任务协同器接口 */
  export interface AiActivityCoordinator {
    trackGeneration(request: {
      repoId: string;
      requestId: string;
      operationId: string;
    }): ActivityTaskRecord;
    reconcile(): void;
    getTrackedCount(): number;
    dispose(): void;
  }

  /**
   * 创建 AI 流式生成与 Activity 任务的生产级协同器（10E P0-06 / 10I P0-09）：
   * - 订阅 draftStore 终态与取消生命周期事件，通过真实生产回调收口 Activity；
   * - `uninvoked` 取消在本地直接收口为 `cancelled`；
   * - `in_flight` 取消保持 Channel 接收真实终态，直至收到后端 `completed` / `failed` / `cancelled` 帧
   *   或后端 `ai_cancel_generation` 确认取消，彻底杜绝 Activity 永久停留在 `running`；
   * - 底层取消短暂失败（且后端尚未交付终态）时保持任务可重试，绝不虚假标为已取消。
   */
  export function createAiActivityCoordinator(
    options: AiActivityCoordinatorOptions,
  ): AiActivityCoordinator {
    const { draft, activity } = options;

    interface TrackedAiActivityTask {
      taskId: string;
      requestId: string;
      operationId: string;
      repoId: string;
      lastLoggedPhase: string | null;
      lastLoggedAttempts: number;
    }

    const trackedTasks = new Map<string, TrackedAiActivityTask>();
    let disposed = false;

    const makeTupleKey = (requestId: string, operationId: string): string =>
      `${requestId}::${operationId}`;

    function reconcile(): void {
      if (disposed || trackedTasks.size === 0) {
        return;
      }

      for (const [tupleKey, tracked] of Array.from(trackedTasks.entries())) {
        const task = activity.getTask(tracked.taskId);
        if (
          task === null ||
          task.requestId !== tracked.requestId ||
          task.operationId !== tracked.operationId ||
          task.status !== 'running'
        ) {
          trackedTasks.delete(tupleKey);
          continue;
        }

        const terminal = draft.getRequestTerminal(tracked.requestId);
        if (terminal !== null && terminal.operationId === tracked.operationId) {
          if (terminal.terminal === 'completed') {
            activity.completeTask(tracked.taskId, {
              message: 'AI 提交信息生成完成',
            });
            trackedTasks.delete(tupleKey);
            continue;
          }
          if (terminal.terminal === 'failed') {
            activity.failTask(
              tracked.taskId,
              terminal.error ?? 'AI 提交信息生成失败',
            );
            trackedTasks.delete(tupleKey);
            continue;
          }
        }

        const lifecycle = draft.getCancelLifecycle(tracked.requestId);
        if (
          lifecycle !== null &&
          (lifecycle.operationId === null || lifecycle.operationId === tracked.operationId)
        ) {
          if (
            lifecycle.phase === 'cancelled' &&
            (lifecycle.backendConfirmed || lifecycle.cancelledBeforeInvoke === true)
          ) {
            activity.markCancelled(tracked.taskId, {
              message:
                lifecycle.cancelledBeforeInvoke === true
                  ? 'AI 提交信息生成在派发前已取消'
                  : 'AI 提交信息生成已取消',
            });
            trackedTasks.delete(tupleKey);
            continue;
          }

          if (
            lifecycle.phase === 'cancelling' &&
            (tracked.lastLoggedPhase !== 'cancelling' ||
              tracked.lastLoggedAttempts !== lifecycle.attempts)
          ) {
            tracked.lastLoggedPhase = 'cancelling';
            tracked.lastLoggedAttempts = lifecycle.attempts;
            activity.updateProgress(tracked.taskId, {
              phase: 'cancelling',
              message: '已停止更新草稿预览，正在等待底层终态或确认取消 AI 生成...',
            });
            continue;
          }

          if (
            lifecycle.phase === 'cancel_failed' &&
            (tracked.lastLoggedPhase !== 'cancel_failed' ||
              tracked.lastLoggedAttempts !== lifecycle.attempts)
          ) {
            tracked.lastLoggedPhase = 'cancel_failed';
            tracked.lastLoggedAttempts = lifecycle.attempts;
            const errDetail = lifecycle.error
              ? `[${lifecycle.error.code}] ${lifecycle.error.message}`
              : '未知底层取消错误';
            activity.updateProgress(tracked.taskId, {
              phase: 'cancel_failed',
            });
            activity.appendOutput(tracked.taskId, {
              stream: 'stderr',
              text: `底层取消 AI 生成失败（可重试取消）：${errDetail}`,
            });
          }
        }
      }
    }

    const unsubscribeDraft = draft.subscribeAiLifecycle(() => {
      reconcile();
    });

    function trackGeneration(request: {
      repoId: string;
      requestId: string;
      operationId: string;
    }): ActivityTaskRecord {
      const task = activity.startTask({
        operationId: request.operationId,
        requestId: request.requestId,
        repoId: request.repoId,
        title: 'AI Commit Message Generation',
        operationType: 'ai_generate',
        cancellable: true,
        phase: 'streaming',
        onCancel: async (taskRecord) => {
          const targetReqId = taskRecord.requestId;
          if (targetReqId === null || targetReqId.trim().length === 0) {
            return;
          }
          const cancelResult =
            draft.activeStream?.requestId === targetReqId && draft.isGenerating
              ? await draft.stopAiGeneration('user_cancel')
              : await draft.retryCancelAiGeneration(targetReqId);
          reconcile();
          if (!cancelResult.ok) {
            // 抛出底层失败错误，令 Activity 还原 cancelling=false 并保持该任务可重试，绝不虚假标为已取消
            throw (
              cancelResult.error ?? {
                code: 'Internal',
                message: '底层取消 AI 生成请求失败，请稍后重试取消。',
                retryable: true,
                details: {
                  requestId: targetReqId,
                  operationId: taskRecord.operationId,
                },
              }
            );
          }
        },
        select: false,
      });
      const tupleKey = makeTupleKey(request.requestId, request.operationId);
      trackedTasks.set(tupleKey, {
        taskId: task.taskId,
        requestId: request.requestId,
        operationId: request.operationId,
        repoId: request.repoId,
        lastLoggedPhase: 'streaming',
        lastLoggedAttempts: 0,
      });
      reconcile();
      return task;
    }

    function dispose(): void {
      if (disposed) {
        return;
      }
      disposed = true;
      unsubscribeDraft();
      trackedTasks.clear();
    }

    return {
      trackGeneration,
      reconcile,
      getTrackedCount(): number {
        return trackedTasks.size;
      },
      dispose,
    };
  }

  /**
   * 解析选中文件执行 Stage / Unstage 切换时的意图与目标路径列表（10F P0-N01 / 10I P0-12）：
   * - 严格复用 FileList.svelte 的 resolveSpaceToggleAction / resolveToggleTargetPaths 语义；
   * - 执行 Stage（含已暂存重命名且新路径有工作区未暂存改动的半选状态）时仅传 [entry.repoPath]，绝不传 [oldPath, newPath]；
   * - 仅在执行 Unstage 且条目为已暂存重命名（indexStatus === 'Renamed' 且存在非空且不同的 oldPath）时才传 [oldPath, entry.repoPath]。
   */
  export function resolveSelectedFileTogglePaths(
    entry: FileStatusEntry,
  ): { intent: 'stage' | 'unstage'; paths: string[] } {
    const intent = resolveSpaceToggleAction(entry);
    const paths = resolveToggleTargetPaths(entry, intent);
    return { intent, paths };
  }

  /** 垂直分隔线拖动会话作用域（绑定仓库与选择代次，防跨仓污染） */
  export interface VerticalDragScope {
    repoId: string | null;
    selectionGeneration: number;
  }

  /** 单次垂直分隔线拖动会话完整元数据 */
  export interface VerticalDragSessionMeta extends VerticalDragScope {
    splitter: VerticalSplitterKind;
    pointerId: number;
  }

  /** 垂直分隔线拖动取消原因 */
  export type VerticalDragCancelReason =
    | 'repo_switch'
    | 'blur'
    | 'pointercancel'
    | 'dispose';

  /** 垂直分隔线指针事件最小抽象 */
  export interface VerticalPointerEventLike {
    pointerId: number;
    clientX: number;
    button?: number;
    pointerType?: string;
    preventDefault?: () => void;
  }

  /** 窗口级事件目标最小抽象 */
  export interface VerticalWindowTargetLike {
    addEventListener(type: string, listener: (event: unknown) => void): void;
    removeEventListener(type: string, listener: (event: unknown) => void): void;
  }

  /** 垂直分隔线拖动控制器配置 */
  export interface VerticalSplitterDragControllerOptions {
    getScope: () => VerticalDragScope;
    getViewportWidth: () => number;
    getWindowTarget?: () => VerticalWindowTargetLike | null;
    onActiveSplitterChange?: (splitter: VerticalSplitterKind | null) => void;
    onDragDelta: (
      splitter: VerticalSplitterKind,
      deltaX: number,
      viewportWidth: number,
      session: VerticalDragSessionMeta,
    ) => void;
    onCommit: (session: VerticalDragSessionMeta) => void;
    onCancel?: (
      reason: VerticalDragCancelReason,
      session: VerticalDragSessionMeta,
    ) => void;
  }

  /** 垂直分隔线拖动控制器接口 */
  export interface VerticalSplitterDragController {
    readonly activeSplitter: VerticalSplitterKind | null;
    readonly activeSession: VerticalDragSessionMeta | null;
    start(splitter: VerticalSplitterKind, event: VerticalPointerEventLike): boolean;
    cancel(reason?: VerticalDragCancelReason): void;
    dispose(): void;
  }

  function isVerticalPointerEventPayload(
    value: unknown,
  ): value is VerticalPointerEventLike {
    if (value === null || typeof value !== 'object') {
      return false;
    }
    const pointerId: unknown = Reflect.get(value, 'pointerId');
    const clientX: unknown = Reflect.get(value, 'clientX');
    return (
      typeof pointerId === 'number' &&
      typeof clientX === 'number' &&
      Number.isFinite(clientX)
    );
  }

  function wrapVerticalWindow(win: Window): VerticalWindowTargetLike {
    return {
      addEventListener(type, listener) {
        win.addEventListener(type, listener);
      },
      removeEventListener(type, listener) {
        win.removeEventListener(type, listener);
      },
    };
  }

  /**
   * 创建带跨仓/代次/pointerId 严格隔离的三栏垂直分隔线拖动控制器（P0-04）：
   * - 切仓、窗口 blur、pointercancel 或组件卸载时立即取消会话且绝不提交；
   * - 指针松手提交前二次核对当前作用域匹配，彻底杜绝跨仓拖动污染。
   */
  export function createVerticalSplitterDragController(
    options: VerticalSplitterDragControllerOptions,
  ): VerticalSplitterDragController {
    let activeSession: VerticalDragSessionMeta | null = null;
    let lastClientX = 0;
    let moved = false;
    let detachListeners: (() => void) | null = null;

    function normalizeScope(scope: VerticalDragScope): VerticalDragScope {
      const repoId =
        typeof scope.repoId === 'string' && scope.repoId.trim().length > 0
          ? scope.repoId
          : null;
      const selectionGeneration =
        typeof scope.selectionGeneration === 'number' &&
        Number.isFinite(scope.selectionGeneration)
          ? scope.selectionGeneration
          : 0;
      return { repoId, selectionGeneration };
    }

    function isScopeMatching(session: VerticalDragSessionMeta): boolean {
      const current = normalizeScope(options.getScope());
      return (
        session.repoId === current.repoId &&
        session.selectionGeneration === current.selectionGeneration
      );
    }

    function cleanupListeners(): void {
      if (detachListeners !== null) {
        const detach = detachListeners;
        detachListeners = null;
        detach();
      }
      if (activeSession !== null) {
        activeSession = null;
        options.onActiveSplitterChange?.(null);
      }
    }

    function cancel(reason: VerticalDragCancelReason = 'repo_switch'): void {
      if (activeSession === null) {
        return;
      }
      const cancelled = { ...activeSession };
      moved = false;
      cleanupListeners();
      options.onCancel?.(reason, cancelled);
    }

    function start(
      splitter: VerticalSplitterKind,
      event: VerticalPointerEventLike,
    ): boolean {
      const isMouse = event.pointerType === undefined || event.pointerType === 'mouse';
      if (isMouse && event.button !== undefined && event.button !== 0) {
        return false;
      }
      if (activeSession !== null) {
        cancel('repo_switch');
      }

      event.preventDefault?.();

      const scope = normalizeScope(options.getScope());
      activeSession = {
        splitter,
        repoId: scope.repoId,
        selectionGeneration: scope.selectionGeneration,
        pointerId: event.pointerId,
      };
      lastClientX = event.clientX;
      moved = false;
      options.onActiveSplitterChange?.(splitter);

      const winTarget =
        options.getWindowTarget !== undefined
          ? options.getWindowTarget()
          : typeof window !== 'undefined'
            ? wrapVerticalWindow(window)
            : null;

      if (winTarget !== null) {
        const handleMove = (rawEvent: unknown): void => {
          if (activeSession === null || !isVerticalPointerEventPayload(rawEvent)) {
            return;
          }
          if (rawEvent.pointerId !== activeSession.pointerId) {
            return;
          }
          if (!isScopeMatching(activeSession)) {
            cancel('repo_switch');
            return;
          }
          const deltaX = rawEvent.clientX - lastClientX;
          if (deltaX === 0) {
            return;
          }
          lastClientX = rawEvent.clientX;
          moved = true;
          options.onDragDelta(
            activeSession.splitter,
            deltaX,
            options.getViewportWidth(),
            { ...activeSession },
          );
        };

        const handleUp = (rawEvent: unknown): void => {
          if (activeSession === null || !isVerticalPointerEventPayload(rawEvent)) {
            return;
          }
          if (rawEvent.pointerId !== activeSession.pointerId) {
            return;
          }
          if (!isScopeMatching(activeSession)) {
            cancel('repo_switch');
            return;
          }
          const sessionSnapshot: VerticalDragSessionMeta = { ...activeSession };
          const deltaX = rawEvent.clientX - lastClientX;
          if (deltaX !== 0) {
            lastClientX = rawEvent.clientX;
            moved = true;
            options.onDragDelta(
              sessionSnapshot.splitter,
              deltaX,
              options.getViewportWidth(),
              sessionSnapshot,
            );
          }
          const shouldCommit = moved;
          moved = false;
          cleanupListeners();
          if (shouldCommit && isScopeMatching(sessionSnapshot)) {
            options.onCommit(sessionSnapshot);
          }
        };

        const handleCancel = (rawEvent: unknown): void => {
          if (activeSession === null) {
            return;
          }
          if (
            isVerticalPointerEventPayload(rawEvent) &&
            rawEvent.pointerId !== activeSession.pointerId
          ) {
            return;
          }
          cancel('pointercancel');
        };

        const handleBlur = (): void => {
          if (activeSession === null) {
            return;
          }
          cancel('blur');
        };

        winTarget.addEventListener('pointermove', handleMove);
        winTarget.addEventListener('pointerup', handleUp);
        winTarget.addEventListener('pointercancel', handleCancel);
        winTarget.addEventListener('blur', handleBlur);

        detachListeners = () => {
          winTarget.removeEventListener('pointermove', handleMove);
          winTarget.removeEventListener('pointerup', handleUp);
          winTarget.removeEventListener('pointercancel', handleCancel);
          winTarget.removeEventListener('blur', handleBlur);
        };
      }

      return true;
    }

    function dispose(): void {
      if (activeSession !== null) {
        cancel('dispose');
      } else {
        cleanupListeners();
      }
    }

    return {
      get activeSplitter() {
        return activeSession?.splitter ?? null;
      },
      get activeSession() {
        return activeSession ? { ...activeSession } : null;
      },
      start,
      cancel,
      dispose,
    };
  }

  /**
   * 构造生产图片预览字节解析器（P0-01）：
   * - 在 Tauri 运行时（或测试注入 fetchImpl）经受限 turret-preview 协议拉取实际二进制字节与 Content-Type；
   * - 交由 ImageDiff.svelte 统一完成魔数/SVG 安全审计与 Blob URL 创建，绝不回传裸 blob: URL。
   */
  export function createProductionImagePreviewResolver(options?: {
    platform?: PlatformTarget;
    fetchImpl?: typeof fetch;
    fallbackResolver?: ImagePreviewResolver;
  }): ImagePreviewResolver {
    return async (
      ctx: ImagePreviewRequestContext,
    ): Promise<ResolvePreviewResult | null> => {
      if (options?.fallbackResolver !== undefined) {
        return await options.fallbackResolver(ctx);
      }
      if (!isTauriRuntime() && options?.fetchImpl === undefined) {
        return null;
      }
      const fetched = await fetchTurretPreviewBytes(
        {
          handle: ctx.previewHandle,
          repoId: ctx.repoId,
          basis: ctx.basis,
          stateVersion: ctx.stateVersion,
          indexVersion: ctx.indexVersion,
          side: ctx.side,
          fingerprint: ctx.fingerprint,
        },
        {
          platform: options?.platform,
          fetchImpl: options?.fetchImpl,
        },
      );
      return {
        bytes: fetched.bytes,
        contentType: fetched.contentType ?? undefined,
        metadata: {
          repoId: ctx.repoId,
          basis: ctx.basis,
          side: ctx.side,
          fingerprint: ctx.fingerprint,
          previewHandle: ctx.previewHandle,
          format: ctx.format,
          byteSize: fetched.bytes.byteLength,
        },
      };
    };
  }

  /**
   * 每次应用仓库快照后同步选中文件与 Diff 对比基准（P1-04）：
   * - 若选中文件仅在 Staged 侧存在改动，自动切换至 Staged；
   * - 若仅在 Unstaged 侧存在改动，自动切换至 Unstaged；
   * - 若双侧同时存在改动（半选），保留用户当前基准选择。
   */
  export function resolveFileAndDiffBasisAfterSnapshot(params: {
    files: readonly FileStatusEntry[];
    currentSelectedPath: string | null;
    currentBasis: DiffBasis;
    switchedRepo: boolean;
  }): { selectedPath: string | null; diffBasis: DiffBasis } {
    const { files, currentSelectedPath, currentBasis, switchedRepo } = params;

    let selectedPath: string | null;
    if (switchedRepo) {
      selectedPath = files[0]?.repoPath ?? null;
    } else if (
      currentSelectedPath !== null &&
      files.some((entry) => entry.repoPath === currentSelectedPath)
    ) {
      selectedPath = currentSelectedPath;
    } else {
      selectedPath = files[0]?.repoPath ?? null;
    }

    if (selectedPath === null) {
      return { selectedPath: null, diffBasis: currentBasis };
    }

    const entry = files.find((item) => item.repoPath === selectedPath) ?? null;
    if (entry === null) {
      return { selectedPath, diffBasis: currentBasis };
    }

    const hasStaged = isStagedStatus(entry.indexStatus);
    const hasUnstaged = isUnstagedStatus(entry.worktreeStatus);

    if (hasStaged && !hasUnstaged) {
      return { selectedPath, diffBasis: 'Staged' };
    }
    if (hasUnstaged && !hasStaged) {
      return { selectedPath, diffBasis: 'Unstaged' };
    }
    return { selectedPath, diffBasis: currentBasis };
  }

  /**
   * 窗口冷启动引导：按当前窗口标签向后端拉取绑定仓库初始快照（11A P1-04）。
   * - 若后端已为当前窗口绑定仓库，立即同步关联 Store 与单仓布局；
   * - 若当前窗口尚未绑定仓库，保持空仓态并回退加载全局默认布局。
   */
  export async function bootstrapWindowRepositoryOnStartup(params: {
    windowLabel: string;
    isMounted: () => boolean;
    repo: Pick<
      RepoStore,
      'activeRepoId' | 'selectionGeneration' | 'bootstrapApp' | 'loadBoundRepoForWindow'
    >;
    onBoundSnapshotLoaded: (snapshot: RepoSnapshot) => void;
    onFallbackNoRepoLayout: (selectionGeneration: number) => void | Promise<void>;
  }): Promise<RepoSnapshot | null> {
    await params.repo.bootstrapApp().catch(() => null);
    if (!params.isMounted() || params.repo.activeRepoId !== null) {
      return null;
    }

    const boundSnapshot = await params.repo.loadBoundRepoForWindow(params.windowLabel);
    if (!params.isMounted()) {
      return null;
    }

    if (boundSnapshot !== null) {
      params.onBoundSnapshotLoaded(boundSnapshot);
      return boundSnapshot;
    }

    if (params.repo.activeRepoId === null) {
      await params.onFallbackNoRepoLayout(params.repo.selectionGeneration);
    }
    return null;
  }

  /** 原生窗口关闭生命周期结果类型（11A P1-06） */
  export type NativeWindowCloseOutcomeKind =
    | 'destroyed'
    | 'closed_fallback'
    | 'passthrough'
    | 'ignored_in_flight'
    | 'failed';

  /** 原生窗口关闭生命周期结构化执行结果 */
  export interface NativeWindowCloseOutcome {
    outcome: NativeWindowCloseOutcomeKind;
    layoutFlushed: boolean;
    error: CommandError | null;
  }

  /** 原生窗口关闭防重入与失败恢复控制器选项（11A P1-06） */
  export interface NativeWindowCloseControllerOptions {
    bridge: Pick<NativeWindowBridge, 'destroy' | 'close'>;
    prepareAndFlushLayout: () => Promise<void>;
    onBeforeClose?: () => void;
    onCloseFailed?: (error: CommandError) => void;
    /** 销毁失败时是否尝试调用 close() 回退（默认 true） */
    allowCloseFallback?: boolean;
  }

  /** 原生窗口关闭控制器接口（供 App.svelte 生产运行与回归单测共用） */
  export interface NativeWindowCloseController {
    readonly isClosing: boolean;
    handleCloseRequested(event: NativeWindowCloseEvent): Promise<NativeWindowCloseOutcome>;
    requestProgrammaticClose(forceDestroy: boolean): Promise<NativeWindowCloseOutcome>;
    reset(): void;
  }

  /**
   * 创建原生窗口关闭生命周期控制器（11A P1-06）：
   * - `onCloseRequested` 仅执行布局落盘与必要准备，绝不提前释放或清空 `repoStore` 及仓库广播监听；
   * - 后端仓库资源仅在真正 `WindowEvent::Destroyed` 阶段回收；
   * - 若 `destroy()` / `close()` 失败或关闭被平台中止，安全重置关闭中标志并防止 `close()` 回退造成重入死循环，保证存活窗口保持可用。
   */
  export function createNativeWindowCloseController(
    options: NativeWindowCloseControllerOptions,
  ): NativeWindowCloseController {
    const allowCloseFallback = options.allowCloseFallback ?? true;
    let isClosing = false;
    let pendingFallbackClosePassthrough = false;

    async function flushLayoutSafely(): Promise<boolean> {
      try {
        options.onBeforeClose?.();
        await options.prepareAndFlushLayout();
        return true;
      } catch {
        // 布局落盘异常不阻断关闭尝试，也绝不破坏存活窗口仓库状态
        return false;
      }
    }

    async function executeFallbackClose(
      layoutFlushed: boolean,
      destroyError: CommandError,
    ): Promise<NativeWindowCloseOutcome> {
      if (!allowCloseFallback) {
        isClosing = false;
        pendingFallbackClosePassthrough = false;
        options.onCloseFailed?.(destroyError);
        return {
          outcome: 'failed',
          layoutFlushed,
          error: destroyError,
        };
      }

      pendingFallbackClosePassthrough = true;
      try {
        await options.bridge.close();
        return {
          outcome: 'closed_fallback',
          layoutFlushed,
          error: null,
        };
      } catch (closeErr) {
        const normalizedCloseErr = normalizeCommandError(closeErr);
        options.onCloseFailed?.(normalizedCloseErr);
        return {
          outcome: 'failed',
          layoutFlushed,
          error: normalizedCloseErr,
        };
      } finally {
        pendingFallbackClosePassthrough = false;
        isClosing = false;
      }
    }

    async function handleCloseRequested(
      event: NativeWindowCloseEvent,
    ): Promise<NativeWindowCloseOutcome> {
      // 回退调用 close() 再次触发 onCloseRequested 时放行原生关闭，杜绝重入死循环
      if (pendingFallbackClosePassthrough) {
        pendingFallbackClosePassthrough = false;
        return {
          outcome: 'passthrough',
          layoutFlushed: false,
          error: null,
        };
      }

      if (isClosing) {
        event.preventDefault();
        return {
          outcome: 'ignored_in_flight',
          layoutFlushed: false,
          error: null,
        };
      }

      event.preventDefault();
      isClosing = true;
      const layoutFlushed = await flushLayoutSafely();

      try {
        await options.bridge.destroy();
        isClosing = false;
        return {
          outcome: 'destroyed',
          layoutFlushed,
          error: null,
        };
      } catch (destroyErr) {
        return await executeFallbackClose(
          layoutFlushed,
          normalizeCommandError(destroyErr),
        );
      }
    }

    async function requestProgrammaticClose(
      forceDestroy: boolean,
    ): Promise<NativeWindowCloseOutcome> {
      if (isClosing) {
        return {
          outcome: 'ignored_in_flight',
          layoutFlushed: false,
          error: null,
        };
      }

      isClosing = true;
      const layoutFlushed = await flushLayoutSafely();

      if (forceDestroy) {
        try {
          await options.bridge.destroy();
          isClosing = false;
          return {
            outcome: 'destroyed',
            layoutFlushed,
            error: null,
          };
        } catch (destroyErr) {
          return await executeFallbackClose(
            layoutFlushed,
            normalizeCommandError(destroyErr),
          );
        }
      }

      pendingFallbackClosePassthrough = true;
      try {
        await options.bridge.close();
        return {
          outcome: 'closed_fallback',
          layoutFlushed,
          error: null,
        };
      } catch (closeErr) {
        const normalizedCloseErr = normalizeCommandError(closeErr);
        options.onCloseFailed?.(normalizedCloseErr);
        return {
          outcome: 'failed',
          layoutFlushed,
          error: normalizedCloseErr,
        };
      } finally {
        pendingFallbackClosePassthrough = false;
        isClosing = false;
      }
    }

    function reset(): void {
      isClosing = false;
      pendingFallbackClosePassthrough = false;
    }

    return {
      get isClosing() {
        return isClosing;
      },
      handleCloseRequested,
      requestProgrammaticClose,
      reset,
    };
  }
</script>

<script lang="ts">
  // Turret 生产主应用壳：Tower 经典三栏可调布局、10E/10F 全组件生产接线（Toolbar/Activity/Sidebar/WorkingCopySplit/StatusBanner/AiControls/Composer/FileList/DiffViewer/ImageDiff/MetadataDiff/Settings）、双端动作路由、原生窗口几何同步与后端事件订阅
  import { onDestroy, onMount, untrack } from 'svelte';
  import {
    PRODUCTION_NATIVE_MENU_ACTION_IDS,
    buildNativeMenuSyncItems,
    type FocusScope,
    type NativeMenuSyncPayload,
  } from '$lib/actions';
  import {
    IPC_COMMANDS,
    getNativeWindowBridge,
    invokeCommand,
    invokeRepoOperationExit,
    listenIpcEvent,
    windowFocusOrOpenRepo,
    type CommitRequest,
    type LayoutSnapshot,
    type NativeMonitorInfo,
    type RepoOperationExitActionKind,
    type UnlistenFn,
  } from '$lib/ipc';
  import {
    PRODUCTION_DELIVERED_WAVES,
    actionsStore,
    registerProductionShellActions,
    type ProductionDiffViewMode,
  } from '$stores/actions.svelte';
  import {
    draftStore,
    resolveDomFocusContext,
  } from '$stores/draft.svelte';
  import {
    createFocusStore,
    detectKeyboardPlatform,
    type KeyboardPlatform,
    type SidebarBranchInput,
    type SidebarSelectionItem,
  } from '$stores/focus.svelte';
  import {
    computeVerticalSplitterAriaBounds,
    layoutStore,
    type VerticalSplitterAriaBounds,
  } from '$stores/layout.svelte';
  import { repoStore } from '$stores/repo.svelte';
  import {
    settingsStore,
  } from '$stores/settings.svelte';
  import Sidebar from './components/sidebar/Sidebar.svelte';
  import Toolbar, {
    invokeRefreshRepoSnapshot,
    sanitizeToolbarError,
    type ToolbarActivitySummary,
  } from './components/toolbar/Toolbar.svelte';
  import Activity, {
    createActivityController,
    invokeCancelBackendOperation,
    type ActivityControllerState,
  } from './components/toolbar/Activity.svelte';
  import WorkingCopySplit, {
    type WorkingCopyDragCancelReason,
    type WorkingCopyDragSessionMeta,
  } from './components/working-copy/WorkingCopySplit.svelte';
  import StatusBanner from './components/working-copy/StatusBanner.svelte';
  import AiControls from './components/working-copy/AiControls.svelte';
  import Composer from './components/working-copy/Composer.svelte';
  import FileList, {
    getStageablePaths,
    getUnstageablePaths,
  } from './components/working-copy/FileList.svelte';
  import DiffViewer, {
    type DiffSelectionTarget,
    type DiffViewMode,
  } from './components/diff-viewer/DiffViewer.svelte';
  import ImageDiff, {
    defaultReleaseImagePreview,
  } from './components/diff-viewer/ImageDiff.svelte';
  import MetadataDiff from './components/diff-viewer/MetadataDiff.svelte';
  import AiSettings from './components/settings/AiSettings.svelte';
  import GeneralSettings from './components/settings/GeneralSettings.svelte';

  let {
    resolvePreview,
    releasePreview,
    windowBridge,
    windowLabel,
  }: AppProps = $props();

  type ThemeMode = 'auto' | 'light' | 'dark';

  /** Tower 侧边栏严格五分区标识常量 */
  const TOWER_SIDEBAR_SECTIONS = [
    'WORKSPACE',
    'BRANCHES',
    'REMOTES',
    'TAGS',
    'SUBMODULES',
  ] as const;

  /** 后端仓库快照版本广播事件名（与 Rust REPO_SNAPSHOT_UPDATED_EVENT 对齐） */
  const REPO_SNAPSHOT_UPDATED_EVENT = 'turret:repo-snapshot-updated';

  /** 原生窗口移动/缩放持久化防抖时间窗（毫秒） */
  const NATIVE_WINDOW_BOUNDS_DEBOUNCE_MS = 150;

  const VALID_FOCUS_SCOPES: ReadonlySet<FocusScope> = new Set<FocusScope>([
    'global',
    'bookmarks',
    'sidebar',
    'working_copy',
    'file_list',
    'composer',
    'commit_list',
    'stash_list',
    'diff_viewer',
    'text_input',
  ]);

  const appFocusStore = createFocusStore({
    actions: actionsStore,
    deliveredWaves: PRODUCTION_DELIVERED_WAVES,
  });

  const activityController = createActivityController();
  const defaultProductionPreviewResolver = createProductionImagePreviewResolver();

  let themeMode = $state<ThemeMode>('auto');
  let systemPrefersDark = $state<boolean>(false);
  let activeView = $state<'working_copy'>('working_copy');
  let activeShellNotice = $state<string | null>(null);
  let openQuicklyOpen = $state<boolean>(false);
  let openQuicklyQuery = $state<string>('');
  let openQuicklySubmitting = $state<boolean>(false);
  let openQuicklyError = $state<string | null>(null);
  let openQuicklyInputEl = $state<HTMLInputElement | null>(null);
  let activityOpen = $state<boolean>(false);
  let settingsOpen = $state<boolean>(false);
  let settingsTab = $state<'ai' | 'general'>('ai');
  let selectedFilePath = $state<string | null>(null);
  let diffBasis = $state<DiffBasis>('Unstaged');
  let diffViewMode = $state<DiffViewMode>('unified');
  let ignoreWhitespace = $state<boolean>(false);
  let sidebarVisible = $state<boolean>(true);
  let activityStateTick = $state<number>(0);
  let workspaceColumnsEl = $state<HTMLDivElement | null>(null);
  let activeVerticalSplitter = $state<VerticalSplitterKind | null>(null);
  let writeOperationSeq = 0;
  let openQuicklyRequestSeq = 0;
  let openQuicklyPreviousFocusEl: { focus(): void } | null = null;

  // 原生桌面窗口几何同步内部状态（非 Tauri 环境自动保持静默降级）
  let isShellMounted = false;
  let isApplyingRestoredBounds = false;
  let nativeBoundsCommitTimer: ReturnType<typeof setTimeout> | null = null;

  // AI 后端配置同步单调确认版本号、恢复阻断态与生成绑定协同状态（R2-NEW-P0-01 / 10E P0-04 / 10I P0-07）
  let aiConfigState = $state<AppAiConfigState>({
    latestConfigVersion: 0,
    authoritativeWatermark: 0,
    authoritativeActiveVersion: null,
    confirmedConfigVersion: 0,
    confirmedBaseUrl: null,
    confirmedModel: null,
    bootstrapped: false,
    syncInFlight: false,
    syncError: null,
    recoveryBlocked: false,
    recoveryBlockReason: null,
    endpointBindingRequired: false,
    configConfirmed: false,
  });

  const aiConfigController = createAppAiConfigController({
    settings: settingsStore,
    draft: draftStore,
    onStateChange: (nextState) => {
      aiConfigState = nextState;
    },
  });

  // 原生菜单状态同步去重缓存（10F P0-07）
  let lastMenuSyncSerialized: string | null = null;

  // 记录经 Toolbar 手动刷新签发的一次性 reloadToken，用于同版本刷新安全落库
  let pendingManualRefresh: {
    repoId: string;
    generation: number;
    reloadToken: string;
  } | null = null;

  // 10E P0-06 / 10I P0-09：由导出生产协同器统一管理活跃 AI Activity 任务与真实回调收口
  const aiActivityCoordinator = createAiActivityCoordinator({
    draft: draftStore,
    activity: activityController,
  });

  const currentWindowLabel = $derived<string>(resolveCurrentWindowLabel(windowLabel));

  const aiRecoveryBlocked = $derived.by<boolean>(() => {
    void settingsStore.aiSaveRevision;
    void settingsStore.endpointBindingRequired;
    void settingsStore.hasBoundEndpoint;
    void settingsStore.ai.apiKeyConfigured;
    void aiConfigState;
    return (
      settingsStore.endpointConfirmationRequired ||
      settingsStore.recoveryBlocked ||
      settingsStore.endpointBindingRequired ||
      aiConfigController.getState().recoveryBlocked
    );
  });

  const aiConfigConfirmed = $derived<boolean>(
    !aiRecoveryBlocked &&
      aiConfigState.configConfirmed &&
      !settingsStore.endpointBindingRequired &&
      !settingsStore.endpointBindingMismatch &&
      draftStore.confirmedAiConfigBinding !== null,
  );

  const keyboardPlatform = $derived<KeyboardPlatform>(detectKeyboardPlatform());

  const activeLayout = $derived(layoutStore.layout);

  const effectiveResolvePreview = $derived<ImagePreviewResolver>(
    resolvePreview ?? defaultProductionPreviewResolver,
  );

  const effectiveReleasePreview = $derived<ImagePreviewReleaser>(
    releasePreview ?? defaultReleaseImagePreview,
  );

  const leftCenterAria = $derived<VerticalSplitterAriaBounds>(
    computeVerticalSplitterAriaBounds(
      activeLayout,
      'left-center',
      layoutStore.viewportWidth,
    ),
  );

  const centerRightAria = $derived<VerticalSplitterAriaBounds>(
    computeVerticalSplitterAriaBounds(
      activeLayout,
      'center-right',
      layoutStore.viewportWidth,
    ),
  );

  const shellLayoutStyle = $derived(
    `--sidebar-ratio: ${activeLayout.sidebarRatio}; --middle-ratio: ${activeLayout.middleRatio}; --right-ratio: ${activeLayout.rightRatio}; --sidebar-width: ${activeLayout.sidebarWidth}px; --right-panel-width: ${activeLayout.rightPanelWidth}px; --working-copy-composer-ratio: ${activeLayout.workingCopyComposerRatio};`,
  );

  const resolvedDiffTheme = $derived<'light' | 'dark'>(
    themeMode === 'dark' || (themeMode === 'auto' && systemPrefersDark)
      ? 'dark'
      : 'light',
  );

  const activityState = $derived.by<ActivityControllerState>(() => {
    void activityStateTick;
    return activityController.getState();
  });

  const toolbarActivitySummary = $derived<ToolbarActivitySummary>({
    runningCount: activityState.summary.runningCount,
    failedCount: activityState.summary.failedCount,
    completedCount: activityState.summary.completedCount,
    cancelledCount: activityState.summary.cancelledCount,
    totalCount: activityState.summary.totalCount,
    activeTitle: activityState.summary.activeTitle,
    hasRunning: activityState.summary.hasRunning,
    hasFailure: activityState.summary.hasFailure,
  });

  const sidebarBranches = $derived.by<SidebarBranchInput[]>(() => {
    const snap = repoStore.snapshot;
    if (!snap || !snap.headBranch) {
      return [];
    }
    return [{ name: snap.headBranch, isHead: true }];
  });

  const selectedFileEntry = $derived.by<FileStatusEntry | null>(() => {
    const snap = repoStore.snapshot;
    if (!snap || selectedFilePath === null) {
      return null;
    }
    return snap.files.find((entry) => entry.repoPath === selectedFilePath) ?? null;
  });

  const diffTarget = $derived.by<DiffSelectionTarget | null>(() => {
    const snap = repoStore.snapshot;
    const entry = selectedFileEntry;
    if (!snap || !entry) {
      return null;
    }
    return {
      repoId: snap.repoId,
      repoPath: entry.repoPath,
      displayPath: entry.displayPath,
      stateVersion: snap.stateVersion,
      indexVersion: snap.indexVersion,
    };
  });

  /** 计算 AI 生产配置就绪态：覆盖恢复阻断、未绑定凭据、端点绑定一致、钥匙串元数据与后端最新 configVersion 确认（R2-NEW-P0-01 / 10E P0-04 / P0-07） */
  const aiReadiness = $derived.by(() => {
    void settingsStore.ai;
    void settingsStore.aiSaveRevision;
    void settingsStore.apiKeyUnavailable;
    void settingsStore.apiKeyError;
    void settingsStore.endpointConfirmationRequired;
    void settingsStore.recoveryBlocked;
    void settingsStore.recoveryBlockReason;
    void settingsStore.endpointBindingRequired;
    void settingsStore.endpointBindingMismatch;
    void draftStore.confirmedAiConfigBinding;
    void aiConfigState;
    return aiConfigController.evaluateReadiness();
  });

  const bootstrapHealthText = $derived.by(() => {
    if (repoStore.lastError) {
      return `IPC Error (${repoStore.lastError.code}): ${repoStore.lastError.message}`;
    }
    if (repoStore.bootstrap) {
      return `IPC Ready · ${repoStore.bootstrap.platform}/${repoStore.bootstrap.arch}`;
    }
    if (repoStore.isNonTauriFallback) {
      return 'Browser Preview Mode (Non-Tauri Fallback)';
    }
    return 'Initializing IPC...';
  });

  function nextOperationId(prefix: string): string {
    writeOperationSeq += 1;
    return `op-${prefix}-${Date.now()}-${writeOperationSeq}`;
  }

  /** 解析当前生效的原生窗口桥接（非 Tauri 运行时返回 null 安全降级） */
  function resolveActiveWindowBridge(): NativeWindowBridge | null {
    return windowBridge !== undefined ? windowBridge : getNativeWindowBridge();
  }

  function clearNativeBoundsCommitTimer(): void {
    if (nativeBoundsCommitTimer !== null) {
      clearTimeout(nativeBoundsCommitTimer);
      nativeBoundsCommitTimer = null;
    }
  }

  /** 同时校验 repoStore 与 layoutStore 是否处于同一目标 (repoId, selectionEpoch) 作用域（10F P0-04） */
  function isCurrentRepoAndLayoutScope(
    expectedRepoId: string | null,
    expectedEpoch: number,
  ): boolean {
    return (
      isShellMounted &&
      repoStore.activeRepoId === expectedRepoId &&
      repoStore.selectionGeneration === expectedEpoch &&
      layoutStore.matchesScope(expectedRepoId, expectedEpoch)
    );
  }

  function scheduleNativeBoundsCommit(): void {
    clearNativeBoundsCommitTimer();
    const expectedRepoId = repoStore.activeRepoId;
    const expectedEpoch = repoStore.selectionGeneration;
    nativeBoundsCommitTimer = setTimeout(() => {
      nativeBoundsCommitTimer = null;
      if (
        isApplyingRestoredBounds ||
        !isCurrentRepoAndLayoutScope(expectedRepoId, expectedEpoch)
      ) {
        return;
      }
      void layoutStore.commitLayout({
        expectedRepoId,
        expectedSelectionEpoch: expectedEpoch,
      });
    }, NATIVE_WINDOW_BOUNDS_DEBOUNCE_MS);
  }

  /**
   * 将已完成唯一一次 DPI 缩放与钳位的窗口几何同步至原生 Tauri 窗口（10F P0-02 / P0-04）：
   * - 严禁在此处再次调用 clampWindowToVisibleDisplays 造成不同 DPI 下重复缩放；
   * - applyGeometry 完成后先读取实际窗口/容器视口尺寸，再按实际视口恢复三栏比例与 Working Copy 上下分栏比例。
   */
  async function applyRestoredBoundsToNativeWindow(
    bridge: NativeWindowBridge,
    restoredSnapshot: LayoutSnapshot,
    targetRepoId: string | null,
    targetSelectionEpoch: number,
  ): Promise<void> {
    if (!isCurrentRepoAndLayoutScope(targetRepoId, targetSelectionEpoch)) {
      return;
    }

    const restoredRatios = {
      sidebarRatio: restoredSnapshot.sidebarRatio,
      middleRatio: restoredSnapshot.middleRatio,
      rightRatio: restoredSnapshot.rightRatio,
      workingCopyComposerRatio: restoredSnapshot.workingCopyComposerRatio,
    };

    isApplyingRestoredBounds = true;
    try {
      await bridge.applyGeometry({
        x: restoredSnapshot.x,
        y: restoredSnapshot.y,
        width: restoredSnapshot.width,
        height: restoredSnapshot.height,
      });
    } catch {
      // 平台窗口系统拒绝移动/调整尺寸时安全降级，不阻断布局恢复
    } finally {
      isApplyingRestoredBounds = false;
    }

    if (!isCurrentRepoAndLayoutScope(targetRepoId, targetSelectionEpoch)) {
      return;
    }

    const actualGeom = await bridge.readGeometry().catch(() => null);
    if (!isCurrentRepoAndLayoutScope(targetRepoId, targetSelectionEpoch)) {
      return;
    }

    const containerWidth = workspaceColumnsEl?.clientWidth ?? 0;
    const actualViewportWidth =
      Number.isFinite(containerWidth) && containerWidth > 0
        ? containerWidth
        : actualGeom !== null &&
            Number.isFinite(actualGeom.width) &&
            actualGeom.width > 0
          ? actualGeom.width
          : resolveWorkspaceViewportWidth();

    layoutStore.reconcileRestoredViewport(actualViewportWidth, restoredRatios, {
      expectedRepoId: targetRepoId,
      expectedSelectionEpoch: targetSelectionEpoch,
    });
  }

  /**
   * 加载指定仓库布局并恢复原生窗口几何与分栏比例（10F P0-02 / P0-04）：
   * - 在第一次 await windowBridge.listMonitors() 之前立即同步切换并冻结 layoutStore 作用域；
   * - 每次异步回调均双重校验 repoStore 与 layoutStore 的 (repoId, selectionEpoch)；
   * - DPI 缩放与可见屏钳位仅由 layoutStore.loadForRepo 执行唯一一次。
   */
  async function loadAndRestoreRepoLayout(
    repoId: string | null,
    targetSelectionEpoch: number = repoStore.selectionGeneration,
  ): Promise<void> {
    if (
      !isShellMounted ||
      repoStore.activeRepoId !== repoId ||
      repoStore.selectionGeneration !== targetSelectionEpoch
    ) {
      return;
    }

    // 在任何 await 之前同步取消拖动、清理旧防抖定时器并冻结目标布局作用域
    clearNativeBoundsCommitTimer();
    verticalDragController.cancel('repo_switch');
    const boundEpoch = layoutStore.bindRepoScope(repoId, {
      selectionEpoch: targetSelectionEpoch,
    });

    const bridge = resolveActiveWindowBridge();
    if (bridge === null) {
      const loaded = await layoutStore.loadForRepo(repoId, {
        selectionEpoch: boundEpoch,
      });
      if (
        !isCurrentRepoAndLayoutScope(repoId, boundEpoch) ||
        layoutStore.isWritePaused
      ) {
        return;
      }
      layoutStore.reconcileRestoredViewport(
        resolveWorkspaceViewportWidth(),
        {
          sidebarRatio: loaded.sidebarRatio,
          middleRatio: loaded.middleRatio,
          rightRatio: loaded.rightRatio,
          workingCopyComposerRatio: loaded.workingCopyComposerRatio,
        },
        {
          expectedRepoId: repoId,
          expectedSelectionEpoch: boundEpoch,
        },
      );
      return;
    }

    const monitors = await bridge.listMonitors().catch(() => [] as NativeMonitorInfo[]);
    if (!isCurrentRepoAndLayoutScope(repoId, boundEpoch)) {
      return;
    }

    // 10I P1-08：快照未记录来源 DPI 时，不再将当前窗口 DPI 冒充为快照源 DPI 做缩放，保持逻辑尺寸不变
    const loaded = await layoutStore.loadForRepo(repoId, {
      displays: monitors.length > 0 ? monitors : undefined,
      selectionEpoch: boundEpoch,
    });
    if (
      !isCurrentRepoAndLayoutScope(repoId, boundEpoch) ||
      layoutStore.isWritePaused
    ) {
      return;
    }

    await applyRestoredBoundsToNativeWindow(bridge, loaded, repoId, boundEpoch);
  }

  /** 解析当前三栏工作区可用视口宽度（优先容器实测宽度，回退窗口宽度与 layoutStore） */
  function resolveWorkspaceViewportWidth(): number {
    const containerWidth = workspaceColumnsEl?.clientWidth ?? 0;
    if (Number.isFinite(containerWidth) && containerWidth > 0) {
      return containerWidth;
    }
    if (
      typeof window !== 'undefined' &&
      Number.isFinite(window.innerWidth) &&
      window.innerWidth > 0
    ) {
      return window.innerWidth;
    }
    return layoutStore.viewportWidth;
  }

  const verticalDragController = createVerticalSplitterDragController({
    getScope: () => ({
      repoId: repoStore.activeRepoId,
      selectionGeneration: repoStore.selectionGeneration,
    }),
    getViewportWidth: () => resolveWorkspaceViewportWidth(),
    onActiveSplitterChange: (splitter) => {
      activeVerticalSplitter = splitter;
    },
    onDragDelta: (splitter, deltaX, viewportWidth, session) => {
      if (!isCurrentRepoAndLayoutScope(session.repoId, session.selectionGeneration)) {
        return;
      }
      layoutStore.dragVerticalSplitter(splitter, deltaX, viewportWidth);
    },
    onCommit: (session) => {
      if (!isCurrentRepoAndLayoutScope(session.repoId, session.selectionGeneration)) {
        return;
      }
      void layoutStore.commitLayout({
        expectedRepoId: session.repoId,
        expectedSelectionEpoch: session.selectionGeneration,
      });
    },
  });

  /** 启动左右垂直分隔条指针拖动（绑定 repoId + selectionGeneration + pointerId，防跨仓污染） */
  function handleVerticalSplitterPointerDown(
    splitter: VerticalSplitterKind,
    event: PointerEvent,
  ): void {
    verticalDragController.start(splitter, event);
  }

  /** 垂直分隔条键盘微调（ArrowLeft / ArrowRight 步进，Home / End 贴合实时 ARIA 边界并落盘） */
  function handleVerticalSplitterKeyDown(
    splitter: VerticalSplitterKind,
    event: KeyboardEvent,
  ): void {
    const viewport = resolveWorkspaceViewportWidth();
    const stepPx = event.shiftKey ? 40 : 16;
    const expectedRepoId = repoStore.activeRepoId;
    const expectedSelectionEpoch = repoStore.selectionGeneration;
    if (!isCurrentRepoAndLayoutScope(expectedRepoId, expectedSelectionEpoch)) {
      return;
    }
    if (event.key === 'ArrowLeft') {
      event.preventDefault();
      layoutStore.dragVerticalSplitter(splitter, -stepPx, viewport);
      void layoutStore.commitLayout({ expectedRepoId, expectedSelectionEpoch });
    } else if (event.key === 'ArrowRight') {
      event.preventDefault();
      layoutStore.dragVerticalSplitter(splitter, stepPx, viewport);
      void layoutStore.commitLayout({ expectedRepoId, expectedSelectionEpoch });
    } else if (event.key === 'Home') {
      event.preventDefault();
      const minDelta = splitter === 'left-center' ? -viewport : viewport;
      layoutStore.dragVerticalSplitter(splitter, minDelta, viewport);
      void layoutStore.commitLayout({ expectedRepoId, expectedSelectionEpoch });
    } else if (event.key === 'End') {
      event.preventDefault();
      const maxDelta = splitter === 'left-center' ? viewport : -viewport;
      layoutStore.dragVerticalSplitter(splitter, maxDelta, viewport);
      void layoutStore.commitLayout({ expectedRepoId, expectedSelectionEpoch });
    }
  }

  /** 双击垂直分隔条重置三栏比例为默认比例并持久化 */
  function handleVerticalSplitterDoubleClick(): void {
    if (!isCurrentRepoAndLayoutScope(repoStore.activeRepoId, repoStore.selectionGeneration)) {
      return;
    }
    void layoutStore.resetColumnRatios({ commit: true });
  }

  /** Working Copy 上下分隔条拖动更新回调（双重校验 repoStore 与 layoutStore 作用域匹配） */
  function handleWorkingCopyRatioChange(
    nextRatio: number,
    session?: WorkingCopyDragSessionMeta,
  ): void {
    if (
      session !== undefined &&
      !isCurrentRepoAndLayoutScope(session.repoId, session.selectionGeneration)
    ) {
      return;
    }
    layoutStore.setWorkingCopyComposerRatio(nextRatio, { commit: false });
  }

  /** Working Copy 上下分隔条提交落盘回调（提交前双重校验 repoStore 与 layoutStore 作用域匹配，防跨仓写入） */
  function handleWorkingCopyCommitRatio(
    finalRatio: number,
    session?: WorkingCopyDragSessionMeta,
  ): void {
    if (
      session !== undefined &&
      !isCurrentRepoAndLayoutScope(session.repoId, session.selectionGeneration)
    ) {
      return;
    }
    layoutStore.setWorkingCopyComposerRatio(finalRatio, { commit: true });
  }

  /** Working Copy 拖动被失焦/pointercancel/切仓取消时清理未提交临时偏移，绝不触发跨仓写盘 */
  function handleWorkingCopyCancelDrag(
    reason: WorkingCopyDragCancelReason,
    session?: WorkingCopyDragSessionMeta,
    startRatio?: number,
  ): void {
    if (
      (reason === 'blur' || reason === 'pointercancel') &&
      startRatio !== undefined &&
      session !== undefined &&
      isCurrentRepoAndLayoutScope(session.repoId, session.selectionGeneration) &&
      Math.abs(layoutStore.layout.workingCopyComposerRatio - startRatio) > 1e-6
    ) {
      layoutStore.setWorkingCopyComposerRatio(startRatio, { commit: false });
    }
  }

  function isTextInputElement(element: Element | null): boolean {
    if (!element) {
      return false;
    }
    if (element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement) {
      return !element.readOnly && !element.disabled;
    }
    if (element instanceof HTMLElement && element.isContentEditable) {
      return true;
    }
    return false;
  }

  function resolveFocusScopeFromElement(element: Element | null): FocusScope {
    const scopeHost = element?.closest('[data-focus-scope]');
    const rawScope = scopeHost?.getAttribute('data-focus-scope') ?? null;
    if (rawScope && VALID_FOCUS_SCOPES.has(rawScope as FocusScope)) {
      return rawScope as FocusScope;
    }
    return 'working_copy';
  }

  function syncFocusFromDom(): { scope: FocusScope; isTextInput: boolean } {
    const active = typeof document !== 'undefined' ? document.activeElement : null;
    const domCtx = resolveDomFocusContext(active, 'working_copy');
    const isTextInput = domCtx.isTextInputFocused || isTextInputElement(active);
    const scope = VALID_FOCUS_SCOPES.has(domCtx.focusScope)
      ? domCtx.focusScope
      : resolveFocusScopeFromElement(active);
    actionsStore.setFocusState(scope, isTextInput);
    appFocusStore.setScope(scope, { isTextInputFocused: isTextInput });
    return { scope, isTextInput };
  }

  function buildActionContext(scope: FocusScope, isTextInput: boolean) {
    const snap = repoStore.snapshot;
    return {
      focusScope: scope,
      isTextInputFocused: isTextInput,
      hasRepo: repoStore.hasRepo,
      hasSelection: selectedFileEntry !== null,
      hasStagedChanges: repoStore.hasStagedChanges,
      hasUnstagedChanges: snap !== null && snap.allowedActions.canStage,
      hasActiveOperation: repoStore.hasActiveOperation,
      hasUpstream: false,
      isBusy: repoStore.isBusy,
    };
  }

  function handleGlobalKeyDown(event: KeyboardEvent): void {
    if (event.defaultPrevented) {
      return;
    }
    if (openQuicklyOpen && event.key === 'Escape') {
      event.preventDefault();
      closeOpenQuicklyPanel(true);
      return;
    }
    const { scope, isTextInput } = syncFocusFromDom();
    void actionsStore.handleKeyDown(event, buildActionContext(scope, isTextInput));
  }

  /** 安全捕获当前拥有 focus() 方法的 DOM 元素，用于 Open Quickly 取消/关闭后恢复焦点 */
  function captureFocusableElement(element: unknown): { focus(): void } | null {
    if (element === null || typeof element !== 'object') {
      return null;
    }
    const focusFn: unknown = Reflect.get(element, 'focus');
    if (typeof focusFn !== 'function') {
      return null;
    }
    return {
      focus() {
        Reflect.apply(focusFn, element, []);
      },
    };
  }

  /** 打开或聚焦轻量 Open Quickly 快速打开仓库面板（11A P1-24） */
  function openOpenQuicklyPanel(): void {
    if (!openQuicklyOpen && typeof document !== 'undefined') {
      openQuicklyPreviousFocusEl = captureFocusableElement(document.activeElement);
    }
    openQuicklyError = null;
    openQuicklyOpen = true;
    if (openQuicklyInputEl !== null) {
      openQuicklyInputEl.focus();
      syncFocusFromDom();
    }
  }

  /** 关闭 Open Quickly 面板并按需恢复先前焦点（11A P1-24） */
  function closeOpenQuicklyPanel(restoreFocus = true): void {
    openQuicklyOpen = false;
    openQuicklyError = null;
    const prevFocus = openQuicklyPreviousFocusEl;
    openQuicklyPreviousFocusEl = null;
    if (restoreFocus && prevFocus !== null) {
      prevFocus.focus();
      syncFocusFromDom();
    }
  }

  /** 在 Open Quickly 面板内响应 Escape 关闭并恢复先前焦点 */
  function handleOpenQuicklyKeyDown(event: KeyboardEvent): void {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      closeOpenQuicklyPanel(true);
    }
  }

  /** 提交 Open Quickly 仓库路径：调用 windowFocusOrOpenRepo 聚焦已有窗口或开新窗（11A P1-24） */
  async function handleOpenQuicklySubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (openQuicklySubmitting) {
      return;
    }
    const rawPath = openQuicklyQuery;
    if (rawPath.trim().length === 0) {
      openQuicklyError = '请输入本地 Git 仓库路径。';
      return;
    }

    openQuicklySubmitting = true;
    openQuicklyError = null;
    openQuicklyRequestSeq += 1;
    const requestId = `open-quickly-${Date.now()}-${openQuicklyRequestSeq}`;

    try {
      const response = await windowFocusOrOpenRepo({
        path: rawPath,
        preferredWindowLabel: null,
        requestId,
      });
      if (!isShellMounted) {
        return;
      }

      if (response.windowLabel === currentWindowLabel && response.snapshot !== null) {
        handleIncomingSnapshot(response.snapshot);
        openQuicklyQuery = '';
        closeOpenQuicklyPanel(true);
      } else if (response.outcome === 'OpenedNew') {
        activeShellNotice = `已在窗口 ${response.windowLabel} 打开仓库：${response.canonicalWorktreePath}`;
        openQuicklyQuery = '';
        closeOpenQuicklyPanel(true);
      } else if (response.outcome === 'FocusedExisting') {
        activeShellNotice = `已聚焦已有仓库窗口 ${response.windowLabel}：${response.canonicalWorktreePath}`;
        openQuicklyQuery = '';
        closeOpenQuicklyPanel(true);
      } else {
        activeShellNotice = `仓库正在窗口 ${response.windowLabel} 打开中，请稍候。`;
        closeOpenQuicklyPanel(true);
      }
    } catch (err) {
      if (!isShellMounted) {
        return;
      }
      const sanitized = sanitizeToolbarError(normalizeCommandError(err));
      openQuicklyError = `[${sanitized.code}] ${sanitized.message}`;
    } finally {
      openQuicklySubmitting = false;
    }
  }

  function setThemeMode(mode: ThemeMode): void {
    themeMode = mode;
    if (typeof document === 'undefined') {
      return;
    }
    if (mode === 'auto') {
      delete document.documentElement.dataset.theme;
    } else {
      document.documentElement.dataset.theme = mode;
    }
  }

  /** 将最新仓库快照统一同步至 repoStore、focusStore、draftStore、layoutStore 与选中文件/Diff 基准（P1-04） */
  function syncStoresAfterSnapshotApplied(nextSnap: RepoSnapshot, switchedRepo: boolean): void {
    appFocusStore.syncFromRepoSnapshot(nextSnap, { isBusy: repoStore.isBusy });

    const syncedSelection = resolveFileAndDiffBasisAfterSnapshot({
      files: nextSnap.files,
      currentSelectedPath: selectedFilePath,
      currentBasis: diffBasis,
      switchedRepo,
    });
    selectedFilePath = syncedSelection.selectedPath;
    diffBasis = syncedSelection.diffBasis;

    if (switchedRepo) {
      verticalDragController.cancel('repo_switch');
      draftStore.resetForRepoSwitch(nextSnap.repoId, nextSnap.indexVersion);
      void loadAndRestoreRepoLayout(nextSnap.repoId, repoStore.selectionGeneration);
    }
  }

  /** 执行进行中仓库操作出口（Continue / Skip / Abort）：接入后端真实 execute_operation_exit 与 Activity 任务追踪（P1-05） */
  async function runRepoOperationExit(
    action: RepoOperationExitActionKind,
  ): Promise<void> {
    const snap = repoStore.snapshot;
    if (!snap || snap.operationKind === 'None') {
      return;
    }
    if (action === 'continue' && !snap.allowedActions.canContinueOperation) {
      return;
    }
    if (
      action === 'skip' &&
      (snap.operationKind === 'Merging' || !snap.allowedActions.canSkipOperation)
    ) {
      return;
    }
    if (action === 'abort' && !snap.allowedActions.canAbortOperation) {
      return;
    }

    const targetRepoId = snap.repoId;
    const operationId = nextOperationId(`operation-${action}`);
    const labelMap: Record<RepoOperationExitActionKind, string> = {
      continue: 'Continue Operation',
      skip: 'Skip Operation Step',
      abort: 'Abort Operation',
    };
    const cancellable = action !== 'abort';

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: `${labelMap[action]} (${snap.operationKind})`,
      operationType: 'operation_exit',
      cancellable,
      backendCancellable: cancellable,
      onCancel: cancellable
        ? () => invokeCancelBackendOperation(operationId, targetRepoId)
        : undefined,
      select: false,
    });

    repoStore.setBusy(true);
    try {
      await invokeRepoOperationExit({
        repoId: targetRepoId,
        action,
        operationId,
        expectedStateVersion: snap.stateVersion,
        expectedIndexVersion: snap.indexVersion,
      });
      const rescanned = await rescanRepoSnapshot(targetRepoId);
      activityController.completeTask(task.taskId, {
        message: `${labelMap[action]} 完成 (state v${rescanned.stateVersion})`,
      });
    } catch (err) {
      const normalized = normalizeCommandError(err);
      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        try {
          const rescanned = await rescanRepoSnapshot(targetRepoId);
          rescannedVersion = rescanned.stateVersion;
        } catch {
          // 重扫失败不阻断已取消终态收口
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
      } else {
        repoStore.setError(normalized);
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      repoStore.setBusy(false);
    }
  }

  /** 应用经 Toolbar 或外部刷新返回的仓库快照（跨仓切换自动递增代数，同仓刷新安全使用 reloadToken） */
  function handleIncomingSnapshot(nextSnap: RepoSnapshot): void {
    const currentRepoId = repoStore.activeRepoId;
    if (currentRepoId !== nextSnap.repoId) {
      pendingManualRefresh = null;
      const gen = repoStore.selectRepo(nextSnap.repoId);
      if (repoStore.applySnapshot(nextSnap, { generation: gen })) {
        syncStoresAfterSnapshotApplied(nextSnap, true);
      }
      return;
    }

    const gen = repoStore.selectionGeneration;
    let reloadToken: string | undefined = undefined;
    if (
      pendingManualRefresh !== null &&
      pendingManualRefresh.repoId === nextSnap.repoId &&
      pendingManualRefresh.generation === gen
    ) {
      reloadToken = pendingManualRefresh.reloadToken;
      pendingManualRefresh = null;
    }
    if (repoStore.applySnapshot(nextSnap, { generation: gen, reloadToken })) {
      syncStoresAfterSnapshotApplied(nextSnap, false);
    }
  }

  /** 手动刷新当前仓库快照（经 Activity 记录任务、通过 reloadToken 保护并交由 Toolbar 复核归属） */
  async function handleRefreshRepo(repoId: string): Promise<RepoSnapshot | undefined> {
    const gen = repoStore.selectionGeneration;
    const reloadToken = repoStore.issueReloadToken(repoId);
    pendingManualRefresh = { repoId, generation: gen, reloadToken };

    const opId = nextOperationId('refresh');
    const task = activityController.startTask({
      operationId: opId,
      repoId,
      title: `Refresh ${repoStore.snapshot?.worktreePath ?? repoId}`,
      operationType: 'refresh',
      cancellable: false,
      select: false,
    });

    try {
      const refreshed = await invokeRefreshRepoSnapshot(repoId);
      activityController.completeTask(task.taskId, {
        message: `刷新完成 (state v${refreshed.stateVersion})`,
      });
      return refreshed;
    } catch (err) {
      if (
        pendingManualRefresh?.repoId === repoId &&
        pendingManualRefresh.reloadToken === reloadToken
      ) {
        pendingManualRefresh = null;
      }
      const normalized = normalizeCommandError(err);
      activityController.failTask(task.taskId, normalized);
      throw normalized;
    }
  }

  /** 为 Composer 与取消后重扫提供带跨仓代数保护的最新快照拉取 */
  async function rescanRepoSnapshot(repoId: string): Promise<RepoSnapshot> {
    const capturedGen = repoStore.selectionGeneration;
    const reloadToken = repoStore.issueReloadToken(repoId);
    const refreshed = await invokeRefreshRepoSnapshot(repoId);
    if (
      repoStore.activeRepoId === repoId &&
      repoStore.selectionGeneration === capturedGen
    ) {
      if (
        repoStore.applySnapshot(refreshed, {
          generation: capturedGen,
          reloadToken,
        })
      ) {
        syncStoresAfterSnapshotApplied(refreshed, false);
      }
    }
    return refreshed;
  }

  /** 执行暂存或取消暂存操作：按 operationId 接入 Activity 真实后端取消闭环，取消或失败后完成仓库重扫再落定终态 */
  async function runStageOrUnstagePaths(
    kind: 'stage' | 'unstage',
    paths: string[],
  ): Promise<void> {
    const snap = repoStore.snapshot;
    if (!snap || paths.length === 0) {
      return;
    }
    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const operationId = nextOperationId(kind);
    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: `${kind === 'stage' ? 'Stage' : 'Unstage'} (${paths.length} file${paths.length > 1 ? 's' : ''})`,
      operationType: kind,
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoStore.setBusy(true);
    try {
      const command =
        kind === 'stage'
          ? IPC_COMMANDS.REPO_STAGE_PATHS
          : IPC_COMMANDS.REPO_UNSTAGE_PATHS;
      const nextSnap = await invokeCommand(command, {
        request: {
          repoId: targetRepoId,
          paths,
          operationId,
          expectedStateVersion: snap.stateVersion,
          expectedIndexVersion: snap.indexVersion,
        },
      });
      if (
        repoStore.activeRepoId === targetRepoId &&
        repoStore.selectionGeneration === capturedGen &&
        repoStore.applySnapshot(nextSnap, { generation: capturedGen })
      ) {
        syncStoresAfterSnapshotApplied(nextSnap, false);
      }
      activityController.completeTask(task.taskId, {
        message: `${kind === 'stage' ? '暂存' : '取消暂存'}完成 (state v${nextSnap.stateVersion})`,
      });
    } catch (err) {
      const normalized = normalizeCommandError(err);
      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        try {
          const rescanned = await rescanRepoSnapshot(targetRepoId);
          rescannedVersion = rescanned.stateVersion;
        } catch {
          // 重扫失败不阻断已取消终态收口，保留后端回报版本号
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
      } else {
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      repoStore.setBusy(false);
    }
  }

  /** 执行生产提交流程：将 repo_commit 的 operationId 绑定至 Activity 真实取消路径，取消时待底层终态并完成重扫后再收口 */
  async function executeRepoCommit(request: CommitRequest): Promise<RepoSnapshot> {
    const task = activityController.startTask({
      operationId: request.operationId,
      repoId: request.repoId,
      title: request.amend ? 'Git Commit (Amend)' : 'Git Commit',
      operationType: 'commit',
      cancellable: true,
      backendCancellable: true,
      phase: 'running hooks & commit',
      onCancel: () => invokeCancelBackendOperation(request.operationId, request.repoId),
      select: true,
    });

    repoStore.setBusy(true);
    try {
      const committedSnap = await invokeCommand(IPC_COMMANDS.REPO_COMMIT, { request });
      activityController.completeTask(task.taskId, {
        message: `提交成功 (state v${committedSnap.stateVersion})`,
      });
      return committedSnap;
    } catch (err) {
      const normalized = normalizeCommandError(err);
      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        try {
          const rescanned = await rescanRepoSnapshot(request.repoId);
          rescannedVersion = rescanned.stateVersion;
        } catch {
          // 重扫异常时沿用后端回传的最新状态版本
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
      } else {
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      repoStore.setBusy(false);
    }
  }

  function handleSelectFile(entry: FileStatusEntry | null): void {
    selectedFilePath = entry?.repoPath ?? null;
    if (!entry) {
      return;
    }
    const hasStaged = isStagedStatus(entry.indexStatus);
    const hasUnstaged = isUnstagedStatus(entry.worktreeStatus);
    if (hasStaged && !hasUnstaged) {
      diffBasis = 'Staged';
    } else if (hasUnstaged && !hasStaged) {
      diffBasis = 'Unstaged';
    }
  }

  function handleSidebarSelect(item: SidebarSelectionItem): void {
    if (item.id === 'workspace:working_copy') {
      activeView = 'working_copy';
      activeShellNotice = null;
    }
  }

  function handleAiGenerateStart(request: AiGenerateCommitRequest): void {
    const state = aiConfigController.getState();
    const expectedBinding = draftStore.confirmedAiConfigBinding;
    if (
      !state.configConfirmed ||
      state.recoveryBlocked ||
      state.endpointBindingRequired ||
      settingsStore.endpointConfirmationRequired ||
      settingsStore.recoveryBlocked ||
      settingsStore.endpointBindingRequired ||
      settingsStore.endpointBindingMismatch ||
      expectedBinding === null ||
      request.configVersion !== expectedBinding.configVersion ||
      request.expectedBaseUrl !== expectedBinding.expectedBaseUrl ||
      request.expectedModel !== expectedBinding.expectedModel
    ) {
      void draftStore.stopAiGeneration('user_cancel');
      return;
    }
    aiActivityCoordinator.trackGeneration(request);
  }

  /** 解析后端仓库快照广播事件载荷（同时兼容直接推送与 IpcEventEnvelope 封装） */
  function extractBroadcastSnapshot(raw: unknown): RepoSnapshot | null {
    if (raw === null || typeof raw !== 'object') {
      return null;
    }
    const directSnapshot = Reflect.get(raw, 'snapshot');
    if (
      directSnapshot !== null &&
      typeof directSnapshot === 'object' &&
      typeof Reflect.get(directSnapshot, 'repoId') === 'string'
    ) {
      return directSnapshot as RepoSnapshot;
    }
    const nestedPayload = Reflect.get(raw, 'payload');
    if (nestedPayload !== null && typeof nestedPayload === 'object') {
      const innerSnapshot = Reflect.get(nestedPayload, 'snapshot');
      if (
        innerSnapshot !== null &&
        typeof innerSnapshot === 'object' &&
        typeof Reflect.get(innerSnapshot, 'repoId') === 'string'
      ) {
        return innerSnapshot as RepoSnapshot;
      }
    }
    return null;
  }

  // 订阅 ActivityController 状态变更以驱动工具栏活动徽章与抽屉同步
  $effect(() => {
    const unsubscribe = activityController.subscribe(() => {
      untrack(() => {
        activityStateTick += 1;
      });
    });
    return () => {
      unsubscribe();
    };
  });

  // 同步 AI 生成真实终态与底层取消确认状态到对应 Activity 任务（按三元组严格匹配，10E P0-06 / 10I P0-09）
  $effect(() => {
    void draftStore.streamPhase;
    void draftStore.lastTerminalRecord;
    void draftStore.cancelLifecycleVersion;
    void draftStore.lastCancelRecord;
    if (aiActivityCoordinator.getTrackedCount() === 0) {
      return;
    }
    untrack(() => {
      aiActivityCoordinator.reconcile();
    });
  });

  // 监测 AI 非敏感配置经任意入口变更：恢复阻断/端点未确认/旧凭据未绑定期间严禁自动同步默认端点，确认后再发起单调 configVersion 后端同步（R2-NEW-P0-01 / 10E P0-04 / 10I P0-07）
  $effect(() => {
    if (!settingsStore.isLoaded || !aiConfigState.bootstrapped) {
      return;
    }
    void settingsStore.aiSaveRevision;
    void settingsStore.endpointBindingRequired;
    if (aiRecoveryBlocked || settingsStore.endpointBindingRequired) {
      if (aiConfigState.configConfirmed || draftStore.confirmedAiConfigBinding !== null) {
        const onlyUnbound =
          !settingsStore.endpointConfirmationRequired &&
          (settingsStore.recoveryBlockCode === 'unbound_endpoint_credential' ||
            settingsStore.endpointBindingRequired);
        untrack(() => {
          void aiConfigController.clearBackendConfig({
            markRecoveryBlocked: true,
            unboundCredentialOnly: onlyUnbound,
            blockReason:
              settingsStore.recoveryBlockReason ??
              aiConfigState.recoveryBlockReason ??
              (settingsStore.endpointBindingRequired
                ? '已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点），请在设置页核对 Base URL 并重新保存 API Key 以建立端点绑定'
                : null),
          });
        });
      }
      return;
    }
    const aiSnapshot = settingsStore.ai;
    const fingerprint = computeAiSyncFingerprint(aiSnapshot);
    if (fingerprint !== aiConfigController.getLastSyncedFingerprint()) {
      untrack(() => {
        void aiConfigController.syncRuntimeConfig(aiSnapshot);
      });
    }
  });

  // 将当前活动仓库、selectionEpoch、忙碌态、选中文件、allowedActions 与视图/侧栏/忽略空白开关同步至后端原生菜单（10F P0-07）
  $effect(() => {
    const snap = repoStore.snapshot;
    const repoId = repoStore.activeRepoId;
    const selectionEpoch = repoStore.selectionGeneration;
    const isBusyNow = repoStore.isBusy;
    const hasSel = selectedFileEntry !== null;
    const hasStaged = repoStore.hasStagedChanges;
    const hasUnstaged = snap !== null && snap.allowedActions.canStage;
    const hasActiveOp = repoStore.hasActiveOperation;
    const isTextInput = actionsStore.isTextInputFocused;
    const focusScopeNow = actionsStore.activeFocusScope;
    const winLabel = currentWindowLabel;
    const currentView = activeView;
    const currentDiffMode = diffViewMode;
    const currentIgnoreWs = ignoreWhitespace;
    const currentSidebarVisible = sidebarVisible;
    const isAmend = draftStore.amend;
    const canAiNow = aiReadiness.configured;

    const ctx = {
      focusScope: focusScopeNow,
      isTextInputFocused: isTextInput,
      hasRepo: snap !== null,
      hasSelection: hasSel,
      hasStagedChanges: hasStaged,
      hasUnstagedChanges: hasUnstaged,
      hasActiveOperation: hasActiveOp,
      hasUpstream: false,
      isBusy: isBusyNow,
    };

    const items = buildNativeMenuSyncItems(ctx, {
      actionIds: PRODUCTION_NATIVE_MENU_ACTION_IDS,
      isChecked: (id) => {
        switch (id) {
          case 'view.working_copy':
            return currentView === 'working_copy';
          case 'view.diff_unified':
            return currentDiffMode === 'unified';
          case 'view.diff_split':
            return currentDiffMode === 'split';
          case 'view.ignore_whitespace':
            return currentIgnoreWs;
          case 'view.toggle_sidebar':
            return currentSidebarVisible;
          default:
            return actionsStore.isChecked(id);
        }
      },
      canCommit:
        snap !== null &&
        (snap.allowedActions.canCommit || (isAmend && snap.headKind !== 'Unborn')),
      canStage: snap !== null && snap.allowedActions.canStage,
      canUnstage: snap !== null && snap.allowedActions.canUnstage,
      canContinueOperation: snap !== null && snap.allowedActions.canContinueOperation,
      canSkipOperation:
        snap !== null &&
        snap.operationKind !== 'Merging' &&
        snap.allowedActions.canSkipOperation,
      canAbortOperation: snap !== null && snap.allowedActions.canAbortOperation,
      canAiGenerate: canAiNow,
    });

    const payload: NativeMenuSyncPayload = {
      windowLabel: winLabel,
      repoId,
      selectionEpoch,
      items,
    };
    const serialized = JSON.stringify(payload);
    if (serialized === lastMenuSyncSerialized) {
      return;
    }
    lastMenuSyncSerialized = serialized;

    if (!isTauriRuntime() && getIpcTransportAdapter() === null) {
      return;
    }

    untrack(() => {
      void invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
        actionId: `menu.sync:${serialized}`,
        repoId,
      }).catch(() => {
        // 原生菜单同步失败不阻断前端交互；清空去重指纹允许下次状态变化重试
        if (lastMenuSyncSerialized === serialized) {
          lastMenuSyncSerialized = null;
        }
      });
    });
  });

  // Open Quickly 面板打开且输入框挂载后立即聚焦并同步焦点上下文（11A P1-24）
  $effect(() => {
    const inputEl = openQuicklyInputEl;
    if (openQuicklyOpen && inputEl !== null) {
      untrack(() => {
        inputEl.focus();
        syncFocusFromDom();
      });
    }
  });

  // 切仓或仓库选择代次变化时立即取消进行中的垂直分隔线拖动会话（P0-04）
  $effect(() => {
    void repoStore.activeRepoId;
    void repoStore.selectionGeneration;
    untrack(() => {
      verticalDragController.cancel('repo_switch');
    });
  });

  // 侧边栏折叠切换时取消进行中的垂直分隔线拖动，避免隐藏分隔线仍持有监听
  $effect(() => {
    void sidebarVisible;
    untrack(() => {
      verticalDragController.cancel('dispose');
    });
  });

  onDestroy(() => {
    isShellMounted = false;
    clearNativeBoundsCommitTimer();
    aiActivityCoordinator.dispose();
    verticalDragController.dispose();
    activityController.dispose();
  });

  onMount(() => {
    isShellMounted = true;
    // 挂载伊始同步对齐 layoutStore 与 repoStore 的初始作用域与 selectionEpoch，避免冷启动瞬间失配
    layoutStore.bindRepoScope(repoStore.activeRepoId, {
      selectionEpoch: repoStore.selectionGeneration,
    });
    syncFocusFromDom();

    const handleWindowResize = (): void => {
      layoutStore.setViewportWidth(resolveWorkspaceViewportWidth());
    };
    const handleBeforeUnload = (): void => {
      clearNativeBoundsCommitTimer();
      void layoutStore.flush();
    };
    if (typeof window !== 'undefined') {
      handleWindowResize();
      window.addEventListener('resize', handleWindowResize);
      window.addEventListener('beforeunload', handleBeforeUnload);
    }

    let mediaQuery: MediaQueryList | null = null;
    const handleColorSchemeChange = (event: MediaQueryListEvent): void => {
      systemPrefersDark = event.matches;
    };
    if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
      mediaQuery = window.matchMedia('(prefers-color-scheme: dark)');
      systemPrefersDark = mediaQuery.matches;
      mediaQuery.addEventListener?.('change', handleColorSchemeChange);
    }

    const activeBridge = resolveActiveWindowBridge();
    const nativeCloseController =
      activeBridge !== null
        ? createNativeWindowCloseController({
            bridge: activeBridge,
            onBeforeClose: () => {
              clearNativeBoundsCommitTimer();
              verticalDragController.cancel('dispose');
            },
            prepareAndFlushLayout: async () => {
              const liveGeom = await activeBridge.readGeometry().catch(() => null);
              if (liveGeom !== null) {
                const monitors = await activeBridge
                  .listMonitors()
                  .catch(() => [] as NativeMonitorInfo[]);
                layoutStore.setWindowBounds(
                  {
                    displayId: liveGeom.displayId,
                    x: liveGeom.x,
                    y: liveGeom.y,
                    width: liveGeom.width,
                    height: liveGeom.height,
                  },
                  {
                    displays: monitors.length > 0 ? monitors : undefined,
                    commit: false,
                  },
                );
              }
              await layoutStore.flush();
            },
          })
        : null;

    const flushAndCloseNativeWindow = async (forceDestroy: boolean): Promise<void> => {
      if (nativeCloseController !== null) {
        await nativeCloseController.requestProgrammaticClose(forceDestroy);
        return;
      }
      clearNativeBoundsCommitTimer();
      verticalDragController.cancel('dispose');
      try {
        await layoutStore.flush();
      } catch {
        // 落盘异常时不阻断关闭流程
      }
    };

    // 统一经生产注册链路绑定全部已交付主壳动作（零空处理器，供 a14 同源校验）
    const actionRegistration = registerProductionShellActions(
      actionsStore,
      {
        getActiveView: () => activeView,
        setActiveView: (view) => {
          activeView = view;
        },
        getDiffViewMode: (): ProductionDiffViewMode => diffViewMode,
        setDiffViewMode: (mode) => {
          diffViewMode = mode;
        },
        getIgnoreWhitespace: () => ignoreWhitespace,
        setIgnoreWhitespace: (next) => {
          ignoreWhitespace = next;
        },
        getSidebarVisible: () => sidebarVisible,
        setSidebarVisible: (visible) => {
          sidebarVisible = visible;
        },
        getSettingsOpen: () => settingsOpen,
        setSettingsOpen: (open) => {
          settingsOpen = open;
        },
        getOpenQuicklyOpen: () => openQuicklyOpen,
        setOpenQuicklyOpen: (open) => {
          if (open) {
            openOpenQuicklyPanel();
          } else {
            closeOpenQuicklyPanel(true);
          }
        },
        getShellNotice: () => activeShellNotice,
        setShellNotice: (notice) => {
          activeShellNotice = notice;
        },
      },
      {
        onStageAll: async () => {
          const snap = repoStore.snapshot;
          if (!snap) {
            return;
          }
          const paths = getStageablePaths(snap.files);
          if (paths.length > 0) {
            await runStageOrUnstagePaths('stage', paths);
          }
        },
        onUnstageAll: async () => {
          const snap = repoStore.snapshot;
          if (!snap) {
            return;
          }
          const paths = getUnstageablePaths(snap.files);
          if (paths.length > 0) {
            await runStageOrUnstagePaths('unstage', paths);
          }
        },
        onToggleStageSelected: async () => {
          const snap = repoStore.snapshot;
          const entry = selectedFileEntry;
          if (!snap || !entry || repoStore.isBusy) {
            return;
          }
          const { intent, paths } = resolveSelectedFileTogglePaths(entry);
          if (paths.length === 0) {
            return;
          }
          if (intent === 'stage' && !snap.allowedActions.canStage) {
            return;
          }
          if (intent === 'unstage' && !snap.allowedActions.canUnstage) {
            return;
          }
          await runStageOrUnstagePaths(intent, paths);
        },
        onCommit: async () => {
          const snap = repoStore.snapshot;
          if (
            !snap ||
            repoStore.isBusy ||
            draftStore.submitting ||
            draftStore.repoId !== snap.repoId ||
            draftStore.subject.trim().length === 0
          ) {
            return;
          }
          if (!draftStore.amend && !snap.allowedActions.canCommit) {
            return;
          }
          const res = await draftStore.commit(
            {
              repoId: snap.repoId,
              stateVersion: snap.stateVersion,
              indexVersion: snap.indexVersion,
            },
            executeRepoCommit,
            {
              refreshSnapshot: rescanRepoSnapshot,
              onSnapshotRefreshed: handleIncomingSnapshot,
            },
          );
          if (res.ok && res.snapshot !== null) {
            handleIncomingSnapshot(res.snapshot);
          }
        },
        onOperationContinue: async () => {
          await runRepoOperationExit('continue');
        },
        onOperationSkip: async () => {
          await runRepoOperationExit('skip');
        },
        onOperationAbort: async () => {
          await runRepoOperationExit('abort');
        },
        onMinimizeWindow: async () => {
          const bridge = resolveActiveWindowBridge();
          if (bridge !== null) {
            await bridge.minimize().catch(() => {});
          }
        },
        onCloseWindow: async () => {
          await flushAndCloseNativeWindow(false);
        },
        onQuitApp: async () => {
          await flushAndCloseNativeWindow(true);
        },
      },
    );

    let mounted = true;
    const nativeWindowUnlistens: UnlistenFn[] = [];
    const registerNativeUnlisten = (unlisten: UnlistenFn): void => {
      if (!mounted) {
        try {
          unlisten();
        } catch {
          // 忽略卸载后的单次解绑异常
        }
        return;
      }
      nativeWindowUnlistens.push(unlisten);
    };

    // P0-02 / P1-08 / 11A P1-06：在 Tauri 原生桌面运行时接入窗口几何读取、resize/move/scale 监听与防提前释放的关闭落盘流程
    if (activeBridge !== null) {
      void activeBridge
        .readGeometry()
        .then((geom) => {
          if (!mounted || geom === null) {
            return;
          }
          layoutStore.setViewportWidth(resolveWorkspaceViewportWidth());
        })
        .catch(() => {
          // 非 Tauri 或权限受限时静默降级
        });

      void activeBridge
        .onResized(({ width, height }) => {
          if (!mounted) {
            return;
          }
          layoutStore.setViewportWidth(resolveWorkspaceViewportWidth());
          if (
            isApplyingRestoredBounds ||
            !isCurrentRepoAndLayoutScope(repoStore.activeRepoId, repoStore.selectionGeneration)
          ) {
            return;
          }
          layoutStore.setWindowBounds({ width, height }, { commit: false });
          scheduleNativeBoundsCommit();
        })
        .then(registerNativeUnlisten)
        .catch(() => {});

      void activeBridge
        .onMoved(({ x, y }) => {
          const expectedRepoId = repoStore.activeRepoId;
          const expectedEpoch = repoStore.selectionGeneration;
          if (
            !mounted ||
            isApplyingRestoredBounds ||
            !isCurrentRepoAndLayoutScope(expectedRepoId, expectedEpoch)
          ) {
            return;
          }
          layoutStore.setWindowBounds({ x, y }, { commit: false });
          void activeBridge
            .readGeometry()
            .then((geom) => {
              if (
                !mounted ||
                isApplyingRestoredBounds ||
                !isCurrentRepoAndLayoutScope(expectedRepoId, expectedEpoch) ||
                geom === null ||
                geom.displayId === layoutStore.layout.displayId
              ) {
                return;
              }
              layoutStore.setWindowBounds({ displayId: geom.displayId }, { commit: false });
            })
            .catch(() => {});
          scheduleNativeBoundsCommit();
        })
        .then(registerNativeUnlisten)
        .catch(() => {});

      void activeBridge
        .onScaleChanged(({ width, height }) => {
          if (!mounted) {
            return;
          }
          const expectedRepoId = repoStore.activeRepoId;
          const expectedEpoch = repoStore.selectionGeneration;
          if (
            isApplyingRestoredBounds ||
            !isCurrentRepoAndLayoutScope(expectedRepoId, expectedEpoch)
          ) {
            return;
          }
          void activeBridge
            .listMonitors()
            .then((monitors) => {
              if (
                !mounted ||
                isApplyingRestoredBounds ||
                !isCurrentRepoAndLayoutScope(expectedRepoId, expectedEpoch)
              ) {
                return;
              }
              // onScaleChanged 收到的 width/height 已由底层按新 DPI 换算为逻辑尺寸，仅做一次可见屏边界钳位，绝不重复缩放
              layoutStore.setWindowBounds(
                { width, height },
                {
                  displays: monitors.length > 0 ? monitors : undefined,
                  commit: false,
                },
              );
              layoutStore.setViewportWidth(resolveWorkspaceViewportWidth());
              scheduleNativeBoundsCommit();
            })
            .catch(() => {
              if (
                !mounted ||
                isApplyingRestoredBounds ||
                !isCurrentRepoAndLayoutScope(expectedRepoId, expectedEpoch)
              ) {
                return;
              }
              layoutStore.setWindowBounds({ width, height }, { commit: false });
              scheduleNativeBoundsCommit();
            });
        })
        .then(registerNativeUnlisten)
        .catch(() => {});

      void activeBridge
        .onCloseRequested(async (event) => {
          if (nativeCloseController === null) {
            return;
          }
          await nativeCloseController.handleCloseRequested(event);
        })
        .then(registerNativeUnlisten)
        .catch(() => {});
    }

    let unlistenSnapshotBroadcast: UnlistenFn | null = null;
    void listenIpcEvent<unknown>(REPO_SNAPSHOT_UPDATED_EVENT, (envelope) => {
      if (!mounted) {
        return;
      }
      const nextSnap = extractBroadcastSnapshot(envelope);
      if (!nextSnap) {
        return;
      }
      if (repoStore.activeRepoId !== nextSnap.repoId) {
        return;
      }
      const currentGen = repoStore.selectionGeneration;
      if (repoStore.applySnapshot(nextSnap, { generation: currentGen })) {
        syncStoresAfterSnapshotApplied(nextSnap, false);
      }
    })
      .then((unlisten) => {
        if (!mounted) {
          unlisten();
          return;
        }
        unlistenSnapshotBroadcast = unlisten;
      })
      .catch(() => {
        // 非 Tauri 预览或监听异常时安全兜底
      });

    void bootstrapWindowRepositoryOnStartup({
      windowLabel: currentWindowLabel,
      isMounted: () => mounted,
      repo: repoStore,
      onBoundSnapshotLoaded: (boundSnap) => {
        syncStoresAfterSnapshotApplied(boundSnap, true);
      },
      onFallbackNoRepoLayout: (selectionEpoch) =>
        loadAndRestoreRepoLayout(null, selectionEpoch),
    });
    void aiConfigController.bootstrap({ isMounted: () => mounted });

    return () => {
      mounted = false;
      isShellMounted = false;
      nativeCloseController?.reset();
      clearNativeBoundsCommitTimer();
      verticalDragController.dispose();
      if (typeof window !== 'undefined') {
        window.removeEventListener('resize', handleWindowResize);
        window.removeEventListener('beforeunload', handleBeforeUnload);
      }
      mediaQuery?.removeEventListener?.('change', handleColorSchemeChange);
      unlistenSnapshotBroadcast?.();
      unlistenSnapshotBroadcast = null;
      for (const unlisten of nativeWindowUnlistens) {
        try {
          unlisten();
        } catch {
          // 忽略单次解绑异常
        }
      }
      nativeWindowUnlistens.length = 0;
      actionRegistration.dispose();
    };
  });

  $effect(() => {
    if (typeof window === 'undefined' || typeof window.addEventListener !== 'function') {
      return;
    }
    const onKeyDown = (event: KeyboardEvent) => {
      void handleGlobalKeyDown(event);
    };
    const onFocusChange = () => {
      syncFocusFromDom();
    };
    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('focusin', onFocusChange);
    window.addEventListener('focusout', onFocusChange);
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('focusin', onFocusChange);
      window.removeEventListener('focusout', onFocusChange);
    };
  });
</script>



<div
  class="turret-shell"
  style={shellLayoutStyle}
  data-diff-view-mode={diffViewMode}
  data-sidebar-visible={sidebarVisible ? 'true' : 'false'}
  data-window-label={currentWindowLabel}
  data-layout-stale-conflict={layoutStore.isWritePaused ? 'true' : 'false'}
  data-ai-config-latest-version={aiConfigState.latestConfigVersion}
  data-ai-config-confirmed-version={aiConfigState.confirmedConfigVersion}
  data-ai-config-confirmed={aiConfigConfirmed ? 'true' : 'false'}
  data-ai-recovery-blocked={aiRecoveryBlocked ? 'true' : 'false'}
>
  <!-- 顶部工具栏：正式接入 Toolbar.svelte（本地打开仓库、手动刷新、同源菜单/快捷键防重与活动切换） -->
  <div class="turret-toolbar-slot" data-testid="toolbar-slot">
    <Toolbar
      snapshot={repoStore.snapshot}
      windowLabel={currentWindowLabel}
      selectionEpoch={repoStore.selectionGeneration}
      repoGeneration={repoStore.selectionGeneration}
      actions={actionsStore}
      focusScope={actionsStore.activeFocusScope}
      isTextInputFocused={actionsStore.isTextInputFocused}
      hasSelection={selectedFileEntry !== null}
      isBusy={repoStore.isBusy}
      platform={keyboardPlatform}
      deliveredWaves={PRODUCTION_DELIVERED_WAVES}
      {activityOpen}
      activitySummary={toolbarActivitySummary}
      nativeMenuActionIds={PRODUCTION_NATIVE_MENU_ACTION_IDS}
      onOpenQuickly={openOpenQuicklyPanel}
      onRefreshRepo={handleRefreshRepo}
      onSnapshotUpdated={handleIncomingSnapshot}
      onToggleActivity={(nextOpen) => {
        activityOpen = nextOpen;
      }}
    />
  </div>

  {#if openQuicklyOpen}
    <section
      class="open-quickly-panel"
      data-testid="open-quickly-panel"
      data-focus-scope="global"
      aria-label="快速打开仓库"
    >
      <form
        class="open-quickly-form"
        data-testid="open-quickly-form"
        onsubmit={handleOpenQuicklySubmit}
      >
        <span class="open-quickly-title">Open Quickly</span>
        <input
          type="text"
          class="open-quickly-input"
          data-testid="open-quickly-input"
          aria-label="输入本地仓库路径以聚焦或新窗打开"
          placeholder="输入本地 Git 仓库路径，按 Enter 聚焦或新窗打开，按 Esc 取消"
          value={openQuicklyQuery}
          disabled={openQuicklySubmitting}
          {@attach (node) => { openQuicklyInputEl = node; return () => { openQuicklyInputEl = null; }; }}
          onkeydown={handleOpenQuicklyKeyDown}
          oninput={(event) => {
            openQuicklyQuery = event.currentTarget.value;
            if (openQuicklyError !== null) {
              openQuicklyError = null;
            }
          }}
        />
        <button
          type="submit"
          class="open-quickly-btn open-quickly-btn-primary"
          data-testid="open-quickly-submit"
          disabled={openQuicklySubmitting || openQuicklyQuery.trim().length === 0}
        >
          {openQuicklySubmitting ? '打开中…' : '打开'}
        </button>
        <button
          type="button"
          class="open-quickly-btn"
          data-testid="open-quickly-cancel"
          onclick={() => closeOpenQuicklyPanel(true)}
        >
          取消
        </button>
      </form>
      {#if openQuicklyError}
        <div
          class="open-quickly-error"
          role="alert"
          data-testid="open-quickly-error"
        >
          {openQuicklyError}
        </div>
      {/if}
    </section>
  {/if}

  {#if activeShellNotice}
    <div class="shell-notice-bar" role="status">
      <span>{activeShellNotice}</span>
      <button
        type="button"
        class="notice-close-btn"
        onclick={() => {
          activeShellNotice = null;
        }}
      >
        Dismiss
      </button>
    </div>
  {/if}

  {#if settingsOpen}
    <section
      class="settings-drawer"
      data-testid="settings-drawer"
      aria-label="应用与 AI 设置面板"
    >
      <div class="settings-drawer-header">
        <div class="settings-tabs" role="tablist" aria-label="设置分类">
          <button
            type="button"
            role="tab"
            class={['settings-tab-btn', settingsTab === 'ai' && 'settings-tab-btn-active']}
            aria-selected={settingsTab === 'ai'}
            onclick={() => {
              settingsTab = 'ai';
            }}
          >
            AI Settings
          </button>
          <button
            type="button"
            role="tab"
            class={[
              'settings-tab-btn',
              settingsTab === 'general' && 'settings-tab-btn-active',
            ]}
            aria-selected={settingsTab === 'general'}
            onclick={() => {
              settingsTab = 'general';
            }}
          >
            General Settings
          </button>
        </div>
        <button
          type="button"
          class="notice-close-btn"
          onclick={() => {
            settingsOpen = false;
          }}
        >
          关闭设置
        </button>
      </div>
      <div class="settings-drawer-body">
        {#if settingsTab === 'ai'}
          {#if settingsStore.endpointBindingRequired && !settingsStore.endpointConfirmationRequired && (settingsStore.recoveryBlockCode === null || settingsStore.recoveryBlockCode === 'unbound_endpoint_credential')}
            <div
              class="error-banner"
              role="alert"
              data-testid="settings-endpoint-binding-required-banner"
            >
              已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点），请核对 Base URL 并重新保存 API Key 以建立端点绑定。
            </div>
          {:else if aiRecoveryBlocked}
            <div
              class="error-banner"
              role="alert"
              data-testid="settings-endpoint-confirmation-banner"
            >
              {settingsStore.recoveryBlockReason ??
                aiConfigState.recoveryBlockReason ??
                '本地 AI 设置未能安全恢复，已阻止自动同步默认端点，请核对 Base URL 并点击「保存 AI 配置」重新确认。'}
            </div>
          {:else if settingsStore.endpointBindingMismatch}
            <div
              class="error-banner"
              role="alert"
              data-testid="settings-endpoint-binding-mismatch-banner"
            >
              当前 AI Base URL 与已保存凭据绑定的端点不一致，请重新保存对应端点的 API Key 后再生成。
            </div>
          {/if}
          <AiSettings
            store={settingsStore}
            autoLoad={false}
            onSaved={(savedAi) => {
              void aiConfigController.handleUserExplicitAiSave(savedAi);
            }}
            onReset={(resetAi) => {
              void aiConfigController.handleUserResetAi(resetAi);
            }}
            onApiKeyChange={() => {
              void aiConfigController.handleUserApiKeyChange();
            }}
          />
        {:else}
          <GeneralSettings store={settingsStore} autoLoad={false} />
        {/if}
      </div>
    </section>
  {/if}

  <!-- Tower 经典三栏主体区 -->
  <div
    class="workspace-columns"
    data-testid="workspace-columns"
    data-sidebar-visible={sidebarVisible ? 'true' : 'false'}
    {@attach (node) => { workspaceColumnsEl = node; return () => { workspaceColumnsEl = null; }; }}
  >
    {#if sidebarVisible}
      <!-- 左栏：严格按 Tower 五分区顺序组织（WORKSPACE / BRANCHES / REMOTES / TAGS / SUBMODULES） -->
      <div
        class="sidebar-column"
        data-testid="sidebar-slot"
        data-focus-scope="sidebar"
        data-sidebar-sections={TOWER_SIDEBAR_SECTIONS.join(',')}
      >
        <Sidebar
          workingCopyChangeCount={repoStore.snapshot?.files.length ?? 0}
          branches={sidebarBranches}
          selectedId={activeView === 'working_copy' ? 'workspace:working_copy' : null}
          deliveredWaves={PRODUCTION_DELIVERED_WAVES}
          focus={appFocusStore}
          platform={keyboardPlatform}
          onSelect={handleSidebarSelect}
        />
      </div>

      <!-- 左-中栏垂直可调分隔线（拖动实时更新、释放落盘、键盘微调与动态 ARIA 边界同步） -->
      <div
        class={[
          'splitter-vertical',
          activeVerticalSplitter === 'left-center' && 'splitter-vertical-active',
        ]}
        data-testid="splitter-left-center"
        role="separator"
        aria-orientation="vertical"
        aria-label="左侧栏与中栏分隔线"
        aria-valuenow={leftCenterAria.valueNow}
        aria-valuemin={leftCenterAria.valueMin}
        aria-valuemax={leftCenterAria.valueMax}
        tabindex="0"
        onpointerdown={(event) => handleVerticalSplitterPointerDown('left-center', event)}
        onkeydown={(event) => handleVerticalSplitterKeyDown('left-center', event)}
        ondblclick={handleVerticalSplitterDoubleClick}
      ></div>
    {/if}

    <!-- 中栏：Working Copy 垂直分栏（由 WorkingCopySplit 管理上下可调比例与跨仓会话隔离） -->
    <main
      class="center-column"
      data-testid="center-slot"
      data-focus-scope="working_copy"
    >
      <div class="working-copy-split" data-testid="working-copy-split">
        <WorkingCopySplit
          ratio={activeLayout.workingCopyComposerRatio}
          repoId={repoStore.activeRepoId}
          selectionGeneration={repoStore.selectionGeneration}
          onRatioChange={handleWorkingCopyRatioChange}
          onCommitRatio={handleWorkingCopyCommitRatio}
          onCancelDrag={handleWorkingCopyCancelDrag}
        >
          {#snippet banner()}
            <section
              class="status-banner-slot"
              data-testid="status-banner-slot"
              aria-label="仓库状态横幅"
            >
              {#if repoStore.snapshot || repoStore.lastError}
                <StatusBanner
                  snapshot={repoStore.snapshot}
                  lastError={repoStore.lastError}
                  isBusy={repoStore.isBusy}
                  onContinueOperation={() => runRepoOperationExit('continue')}
                  onSkipOperation={() => runRepoOperationExit('skip')}
                  onAbortOperation={() => runRepoOperationExit('abort')}
                  onRetryError={async () => {
                    if (repoStore.activeRepoId !== null) {
                      await rescanRepoSnapshot(repoStore.activeRepoId);
                    }
                  }}
                  onDismissError={() => repoStore.setError(null)}
                />
              {:else}
                <span class="muted-text">
                  Working Copy — Open a local repository to inspect status.
                </span>
              {/if}
            </section>
          {/snippet}

          {#snippet composer()}
            <section
              class="composer-slot"
              data-testid="composer-slot"
              data-focus-scope="composer"
              aria-label="提交信息与 AI 生成面板"
            >
              <AiControls
                store={draftStore}
                actions={actionsStore}
                snapshot={repoStore.snapshot}
                aiConfigured={aiReadiness.configured}
                aiUnconfiguredReason={aiReadiness.reason ?? undefined}
                isBusy={repoStore.isBusy}
                platform={keyboardPlatform}
                listenGlobalShortcut={false}
                disableLocalShortcutListener={true}
                onGenerateStart={handleAiGenerateStart}
                onOpenAiSettings={() => {
                  settingsTab = 'ai';
                  settingsOpen = true;
                }}
              />
              <Composer
                store={draftStore}
                snapshot={repoStore.snapshot}
                isBusy={repoStore.isBusy}
                commitExecutor={executeRepoCommit}
                refreshSnapshot={rescanRepoSnapshot}
                onCommitSuccess={handleIncomingSnapshot}
                onSnapshotRefreshed={handleIncomingSnapshot}
              />
            </section>
          {/snippet}

          {#snippet splitterGrip()}
            <span
              class="splitter-grip"
              data-testid="splitter-working-copy"
              aria-hidden="true"
            ></span>
          {/snippet}

          {#snippet files()}
            <section
              class="file-list-slot"
              data-testid="file-list-slot"
              data-focus-scope="file_list"
              aria-label="变更文件列表"
            >
              <FileList
                repoId={repoStore.activeRepoId}
                files={repoStore.snapshot?.files ?? []}
                allowedActions={repoStore.snapshot?.allowedActions}
                isBusy={repoStore.isBusy}
                selectedPath={selectedFilePath}
                focus={appFocusStore}
                onSelectFile={handleSelectFile}
                onStagePaths={(paths) => runStageOrUnstagePaths('stage', paths)}
                onUnstagePaths={(paths) => runStageOrUnstagePaths('unstage', paths)}
                onStageAll={(paths) => runStageOrUnstagePaths('stage', paths)}
                onUnstageAll={(paths) => runStageOrUnstagePaths('unstage', paths)}
              />
            </section>
          {/snippet}
        </WorkingCopySplit>
      </div>
    </main>

    <!-- 中-右栏垂直可调分隔线（拖动实时更新、释放落盘、键盘微调与动态 ARIA 边界同步） -->
    <div
      class={[
        'splitter-vertical',
        activeVerticalSplitter === 'center-right' && 'splitter-vertical-active',
      ]}
      data-testid="splitter-center-right"
      role="separator"
      aria-orientation="vertical"
      aria-label="中栏与右栏分隔线"
      aria-valuenow={centerRightAria.valueNow}
      aria-valuemin={centerRightAria.valueMin}
      aria-valuemax={centerRightAria.valueMax}
      tabindex="0"
      onpointerdown={(event) => handleVerticalSplitterPointerDown('center-right', event)}
      onkeydown={(event) => handleVerticalSplitterKeyDown('center-right', event)}
      ondblclick={handleVerticalSplitterDoubleClick}
    ></div>

    <!-- 右栏：正式接入 DiffViewer + ImageDiff（经 turret-preview 协议解析实际字节与审计） / MetadataDiff 与 Bootstrap 状态概览 -->
    <section
      class="right-column"
      data-testid="right-slot"
      data-focus-scope="diff_viewer"
      aria-label="Diff 与详情检视区"
    >
      <div class="diff-viewer-slot" data-testid="diff-viewer-slot">
        <div class="diff-viewer-surface">
          <DiffViewer
            target={diffTarget}
            basis={diffBasis}
            viewMode={diffViewMode}
            ignoreWhitespace={ignoreWhitespace}
            theme={resolvedDiffTheme}
            resolvePreview={effectiveResolvePreview}
            releasePreview={effectiveReleasePreview}
            onBasisChange={(nextBasis) => {
              diffBasis = nextBasis;
            }}
            onViewModeChange={(nextMode) => {
              diffViewMode = nextMode;
              actionsStore.setChecked('view.diff_unified', nextMode === 'unified');
              actionsStore.setChecked('view.diff_split', nextMode === 'split');
            }}
            onIgnoreWhitespaceChange={(nextIgnore) => {
              ignoreWhitespace = nextIgnore;
              actionsStore.setChecked('view.ignore_whitespace', nextIgnore);
            }}
          >
            {#snippet imageSlot(imageDiff)}
              <ImageDiff
                diff={imageDiff}
                resolvePreview={effectiveResolvePreview}
                releasePreview={effectiveReleasePreview}
              />
            {/snippet}
            {#snippet metadataSlot(metadataDiff)}
              <MetadataDiff diff={metadataDiff} />
            {/snippet}
          </DiffViewer>
        </div>

        {#if !repoStore.hasRepo}
          <div class="bootstrap-card">
            <h2 class="panel-heading">Bootstrap &amp; Diff Inspector</h2>
            {#if repoStore.bootstrap}
              <dl class="meta-grid">
                <dt>App</dt>
                <dd>
                  {repoStore.bootstrap.appName} v{repoStore.bootstrap.appVersion}
                </dd>
                <dt>Platform</dt>
                <dd>
                  {repoStore.bootstrap.platform} ({repoStore.bootstrap.arch})
                </dd>
                <dt>Git</dt>
                <dd>
                  {repoStore.bootstrap.gitAvailable
                    ? repoStore.bootstrap.gitVersion ?? 'Available'
                    : 'Unavailable'}
                </dd>
                <dt>Diff Limits</dt>
                <dd>
                  {repoStore.bootstrap.diffThresholds.maxDiffLines} lines /
                  {repoStore.bootstrap.diffThresholds.maxDiffBytes} bytes /
                  {repoStore.bootstrap.diffThresholds.maxDiffLineChars} chars
                </dd>
              </dl>
            {:else if repoStore.lastError}
              <p class="error-banner">
                [{repoStore.lastError.code}] {repoStore.lastError.message}
              </p>
            {:else}
              <p class="muted-text">
                {repoStore.isNonTauriFallback
                  ? 'Running outside Tauri desktop shell. IPC runtime checks are in preview mode.'
                  : 'Waiting for Tauri app_bootstrap response...'}
              </p>
            {/if}
          </div>
        {/if}
      </div>
    </section>
  </div>

  <!-- 非模态活动输出与取消抽屉（操作期间不锁死工作区文件列表与 Diff 浏览） -->
  <section class="activity-slot" data-testid="activity-slot" aria-live="polite">
    <Activity
      controller={activityController}
      open={activityOpen}
      listenCommitHookEvents={true}
      disposeOnUnmount={false}
      onClose={() => {
        activityOpen = false;
      }}
    />
  </section>

  <!-- 底部状态栏与明暗主题切换器 -->
  <footer class="turret-statusbar" data-testid="statusbar-slot">
    <div class="statusbar-left">
      <span>{bootstrapHealthText}</span>
      <span class="statusbar-divider">|</span>
      <span>focusScope: {actionsStore.activeFocusScope}</span>
      <span class="statusbar-divider">|</span>
      <span>textInput: {actionsStore.isTextInputFocused ? 'true' : 'false'}</span>
      <span class="statusbar-divider">|</span>
      <span>stateVersion: {repoStore.stateVersion}</span>
    </div>

    <div class="theme-switcher" role="group" aria-label="界面主题切换">
      {#each ['auto', 'light', 'dark'] as mode (mode)}
        <button
          type="button"
          class={['theme-btn', themeMode === mode && 'theme-btn-active']}
          aria-pressed={themeMode === mode}
          onclick={() => setThemeMode(mode as ThemeMode)}
        >
          {mode}
        </button>
      {/each}
    </div>
  </footer>
</div>

<style>
  .turret-shell {
    display: flex;
    flex-direction: column;
    height: 100%;
    width: 100%;
    background: var(--bg-app);
    color: var(--text-primary);
  }

  .turret-toolbar-slot {
    flex-shrink: 0;
  }

  .open-quickly-panel {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2) var(--space-3);
    background: var(--bg-surface);
    border-bottom: var(--space-hairline) solid var(--border-strong);
    flex-shrink: 0;
  }

  .open-quickly-form {
    display: flex;
    align-items: center;
    gap: var(--space-2);
  }

  .open-quickly-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
    white-space: nowrap;
  }

  .open-quickly-input {
    flex: 1;
    min-width: 0;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    user-select: text;
    -webkit-user-select: text;
  }

  .open-quickly-input:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .open-quickly-btn {
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .open-quickly-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .open-quickly-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .open-quickly-error {
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
  }

  .shell-notice-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--space-1) var(--space-3);
    background: var(--bg-selected);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-sm);
  }

  .notice-close-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .settings-drawer {
    display: flex;
    flex-direction: column;
    max-height: 45%;
    border-bottom: var(--space-hairline) solid var(--border-strong);
    background: var(--bg-panel);
    overflow: hidden;
    flex-shrink: 0;
  }

  .settings-drawer-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .settings-tabs {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }

  .settings-tab-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .settings-tab-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
    color: var(--text-primary);
    font-weight: 600;
  }

  .settings-drawer-body {
    overflow-y: auto;
    padding: var(--space-2) var(--space-3);
  }

  .workspace-columns {
    display: flex;
    flex: 1;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
  }

  .sidebar-column {
    flex: var(--sidebar-ratio) 1 0%;
    min-width: var(--sidebar-min-width);
    background: var(--bg-sidebar);
    display: flex;
    flex-direction: column;
    overflow-y: auto;
  }

  .splitter-vertical {
    position: relative;
    width: var(--splitter-size);
    background: var(--splitter-color);
    flex-shrink: 0;
    cursor: col-resize;
    touch-action: none;
    z-index: 2;
  }

  .splitter-vertical::after {
    content: '';
    position: absolute;
    top: 0;
    bottom: 0;
    left: calc(var(--splitter-hit-area) * -0.5);
    right: calc(var(--splitter-hit-area) * -0.5);
  }

  .splitter-vertical:hover,
  .splitter-vertical:focus-visible,
  .splitter-vertical-active {
    background: var(--splitter-hover-color);
    outline: none;
  }

  .splitter-vertical:focus-visible {
    box-shadow: var(--focus-ring);
  }

  .splitter-grip {
    display: block;
    width: var(--splitter-grip-length);
    height: var(--splitter-grip-thickness);
    border-radius: var(--radius-pill);
    background: var(--border-strong);
  }

  .center-column {
    flex: var(--middle-ratio) 1 0%;
    min-width: var(--center-min-width);
    display: flex;
    flex-direction: column;
    background: var(--bg-panel);
    overflow: hidden;
  }

  .working-copy-split {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }

  .status-banner-slot {
    padding: var(--space-1) var(--space-2);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    font-size: var(--font-size-sm);
    flex-shrink: 0;
  }

  .composer-slot {
    flex: 1;
    height: 100%;
    min-height: 0;
    padding: var(--space-2);
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    background: var(--bg-panel);
    overflow-y: auto;
    box-sizing: border-box;
  }

  .file-list-slot {
    flex: 1;
    height: 100%;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .right-column {
    flex: var(--right-ratio) 1 0%;
    min-width: var(--right-panel-min-width);
    background: var(--bg-panel);
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .diff-viewer-slot {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    gap: var(--space-2);
    padding: var(--space-2);
    overflow-y: auto;
  }

  .diff-viewer-surface {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
  }

  .panel-heading {
    margin: 0 0 var(--space-2) 0;
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .bootstrap-card {
    padding: var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    font-size: var(--font-size-sm);
    flex-shrink: 0;
  }

  .meta-grid {
    display: grid;
    grid-template-columns: var(--meta-label-width) 1fr;
    gap: var(--space-1) var(--space-3);
    margin: 0;
  }

  .meta-grid dt {
    color: var(--text-muted);
    font-weight: 500;
  }

  .meta-grid dd {
    margin: 0;
    font-family: var(--font-mono);
    word-break: break-word;
  }

  .error-banner {
    margin: 0;
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .muted-text {
    margin: 0;
    color: var(--text-muted);
    font-size: var(--font-size-sm);
  }

  .activity-slot {
    flex-shrink: 0;
  }

  .turret-statusbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    height: var(--statusbar-height);
    padding: 0 var(--space-3);
    background: var(--bg-toolbar);
    border-top: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .statusbar-left {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    overflow: hidden;
    white-space: nowrap;
  }

  .statusbar-divider {
    color: var(--border-strong);
  }

  .theme-switcher {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }

  .theme-btn {
    padding: var(--space-hairline) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    cursor: pointer;
    text-transform: capitalize;
  }

  .theme-btn-active {
    background: var(--accent-primary);
    color: var(--accent-contrast);
    border-color: var(--accent-primary);
  }
</style>
