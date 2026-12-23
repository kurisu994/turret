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
    type BookmarkStoreSnapshot,
    type CommandError,
    type DiffBasis,
    type FileStatusEntry,
    type NativeWindowBridge,
    type NativeWindowCloseEvent,
    type PlatformTarget,
    type RefTreeSnapshot,
    type RepoSnapshot,
    type WindowFocusResponse,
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

  /** 原生窗口关闭生命周期结果类型（11A P1-06 / 11D P1-07） */
  export type NativeWindowCloseOutcomeKind =
    | 'destroyed'
    | 'closed_fallback'
    | 'passthrough'
    | 'ignored_in_flight'
    | 'aborted'
    | 'failed';

  /** 原生窗口关闭生命周期结构化执行结果 */
  export interface NativeWindowCloseOutcome {
    outcome: NativeWindowCloseOutcomeKind;
    layoutFlushed: boolean;
    error: CommandError | null;
  }

  /** 原生窗口关闭防重入与失败恢复控制器选项（11A P1-06 / 11D P1-07） */
  export interface NativeWindowCloseControllerOptions {
    bridge: Pick<NativeWindowBridge, 'destroy' | 'close'>;
    prepareAndFlushLayout: () => Promise<void>;
    /** 落盘与销毁前异步协调钩子（如等待在途 Clone 取消并确认清理终态）；返回 false 时中止关闭并保持窗口打开 */
    beforeClose?: () => Promise<boolean>;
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

      if (options.beforeClose !== undefined) {
        let shouldProceed = true;
        try {
          shouldProceed = await options.beforeClose();
        } catch {
          shouldProceed = false;
        }
        if (!shouldProceed) {
          isClosing = false;
          return {
            outcome: 'aborted',
            layoutFlushed: false,
            error: null,
          };
        }
      }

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

      if (options.beforeClose !== undefined) {
        let shouldProceed = true;
        try {
          shouldProceed = await options.beforeClose();
        } catch {
          shouldProceed = false;
        }
        if (!shouldProceed) {
          isClosing = false;
          return {
            outcome: 'aborted',
            layoutFlushed: false,
            error: null,
          };
        }
      }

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

  // ==========================================================================
  // M1.1 11B R2 主应用壳纯生产逻辑辅助（同步活动态、上游推导、Amend 就绪门控、引用指纹与外部窗口映射治理）
  // ==========================================================================

  /** 生产同步操作类型（11B.4 / R1-P1-03） */
  export type SyncOperationKind = 'fetch' | 'pull' | 'push';

  /** 主壳实时同步活动状态（含进行中操作 ID、阶段、进度、前台认证提示、取消态与写后刷新失败标记） */
  export interface SyncActivityState {
    active: boolean;
    operationId: string | null;
    repoId: string | null;
    kind: SyncOperationKind | null;
    phase: string | null;
    percent: number | null;
    message: string | null;
    authWaiting: boolean;
    authPromptHint: string | null;
    cancelling: boolean;
    refreshFailed: boolean;
    refreshError: string | null;
    lastError: CommandError | null;
    lastNotice: string | null;
  }

  /** 创建初始空闲同步活动状态 */
  export function createIdleSyncActivityState(): SyncActivityState {
    return {
      active: false,
      operationId: null,
      repoId: null,
      kind: null,
      phase: null,
      percent: null,
      message: null,
      authWaiting: false,
      authPromptHint: null,
      cancelling: false,
      refreshFailed: false,
      refreshError: null,
      lastError: null,
      lastNotice: null,
    };
  }

  /** 仓库当前分支上游跟踪明确三态（修复 R2-P1-01：严禁将未知态折叠为无上游） */
  export type RepoUpstreamStatus = 'unknown' | 'configured' | 'none';

  /** 同步业务终态分类（修复 R2-P1-03：先裁定业务终态，再叠加刷新失败告警） */
  export type SyncBusinessOutcomeKind =
    | 'rejected_non_fast_forward'
    | 'conflict'
    | 'success';

  /** 同步终态裁决结果 */
  export interface SyncOutcomeResolution {
    businessOutcome: SyncBusinessOutcomeKind;
    hasRefreshFailure: boolean;
    shouldSwitchToWorkingCopy: boolean;
    noticeText: string;
    activityMessage: string;
    markActivityAsFailed: boolean;
  }

  /** 判断同步阶段名是否表示前台认证等待（兼容 AuthWaiting / authWaiting / auth_waiting） */
  export function isSyncAuthWaitingPhaseName(
    phase: string | null | undefined,
  ): boolean {
    if (typeof phase !== 'string') {
      return false;
    }
    const normalized = phase.trim().toLowerCase().replace(/[\s_-]+/g, '');
    return normalized === 'authwaiting';
  }

  /** 判断快照是否处于进行中操作或冲突态（同时兼容标准 operationKind/conflictCount 与防御性 operationState） */
  export function isSnapshotInConflictOrOperation(snapshot: RepoSnapshot): boolean {
    if (
      snapshot.operationKind !== 'None' ||
      snapshot.conflictCount > 0 ||
      snapshot.conflictedPaths.length > 0
    ) {
      return true;
    }
    const rawOpState: unknown = Reflect.get(snapshot, 'operationState');
    return (
      typeof rawOpState === 'string' &&
      rawOpState.trim().length > 0 &&
      rawOpState !== 'Normal' &&
      rawOpState !== 'None'
    );
  }

  /** 判断分支写操作错误是否表示冲突或脏工作区冲突（兼容后端标准 RepoConflict 与模拟 Conflict 码） */
  export function isBranchConflictError(
    rawError: unknown,
    normalized: CommandError,
  ): boolean {
    if (normalized.code === 'RepoConflict') {
      return true;
    }
    if (rawError !== null && typeof rawError === 'object') {
      const rawCode: unknown = Reflect.get(rawError, 'code');
      if (rawCode === 'RepoConflict' || rawCode === 'Conflict') {
        return true;
      }
    }
    return false;
  }

  /** 判断冲突错误是否为「本地未提交改动将被覆盖」（原字节已保留，未进入 Merge/Rebase 冲突现场） */
  export function isLocalChangesOverwrittenConflict(error: CommandError): boolean {
    if (error.details === null || typeof error.details !== 'object') {
      return false;
    }
    return Reflect.get(error.details, 'reason') === 'local_changes_would_be_overwritten';
  }

  let fallbackUniqueOperationSeq = 0;

  /**
   * 生成全局唯一操作 ID（C-R1-P1-08）：
   * 优先使用 Web Crypto `crypto.randomUUID()`，杜绝多窗口同毫秒操作 ID 碰撞与跨窗提前取消误消费；
   * 仅在无 `randomUUID` 环境下使用高熵随机串与单调序号兜底。
   */
  export function generateUniqueOperationId(prefix: string): string {
    const cleanPrefix = prefix.trim().replace(/[^A-Za-z0-9_-]+/g, '-') || 'op';
    const uuid = globalThis.crypto?.randomUUID?.();
    if (typeof uuid === 'string' && uuid.length > 0) {
      return `op-${cleanPrefix}-${uuid}`;
    }
    fallbackUniqueOperationSeq += 1;
    const randA = Math.random().toString(36).slice(2, 10);
    const randB = Math.random().toString(36).slice(2, 10);
    return `op-${cleanPrefix}-${Date.now().toString(36)}-${fallbackUniqueOperationSeq.toString(36)}-${randA}${randB}`;
  }

  /** 分支写操作部分成功语义解析结果（C-R1-P1-04） */
  export interface BranchWritePartialOutcome {
    writeSucceeded: boolean;
    needsRecovery: boolean;
    hookFailed: boolean;
    hookName: string | null;
    reason: string | null;
  }

  /** 解析后端分支写操作错误详情中的 `writeSucceeded` / `needsRecovery` / `hookFailed` / `hookName`（C-R1-P1-04） */
  export function parseBranchWritePartialOutcome(
    error: CommandError,
  ): BranchWritePartialOutcome {
    if (error.details === null || typeof error.details !== 'object') {
      return {
        writeSucceeded: false,
        needsRecovery: false,
        hookFailed: false,
        hookName: null,
        reason: null,
      };
    }
    const writeSucceeded = Reflect.get(error.details, 'writeSucceeded') === true;
    const needsRecovery = Reflect.get(error.details, 'needsRecovery') === true;
    const hookFailed =
      Reflect.get(error.details, 'hookFailed') === true ||
      (writeSucceeded && error.code === 'HookFailed');
    const rawHookName: unknown = Reflect.get(error.details, 'hookName');
    const hookName =
      typeof rawHookName === 'string' && rawHookName.trim().length > 0
        ? rawHookName.trim()
        : null;
    const rawReason: unknown = Reflect.get(error.details, 'reason');
    const reason =
      typeof rawReason === 'string' && rawReason.trim().length > 0
        ? rawReason.trim()
        : null;
    return {
      writeSucceeded,
      needsRecovery,
      hookFailed,
      hookName,
      reason,
    };
  }

  /** 判断 StaleState 错误是否属于删除目标 OID 变化且要求重新确认（C-R1-P0-02） */
  export function isBranchTargetOidChangedError(error: CommandError): boolean {
    if (error.code !== 'StaleState') {
      return false;
    }
    if (error.details === null || typeof error.details !== 'object') {
      return false;
    }
    return (
      Reflect.get(error.details, 'reason') === 'branch_target_oid_changed' ||
      Reflect.get(error.details, 'requiresReconfirmation') === true
    );
  }

  /** 规范化可选提交 OID（仅合法 40/64 位十六进制返回小写串，否则返回 null） */
  export function normalizeOptionalCommitOid(
    rawOid: string | null | undefined,
  ): string | null {
    if (typeof rawOid !== 'string') {
      return null;
    }
    const trimmed = rawOid.trim();
    if (!/^[0-9a-fA-F]{40}([0-9a-fA-F]{24})?$/.test(trimmed)) {
      return null;
    }
    return trimmed.toLowerCase();
  }

  /** 为引用条目解析完整 Git 引用名（refs/heads/...、refs/remotes/...、refs/tags/...），杜绝同名标签歧义（C-R1-P1-02） */
  export function resolveFullRefNameForEntry(entry: {
    fullName: string;
    shortName: string;
    kind: 'LocalBranch' | 'RemoteBranch' | 'Tag';
  }): string {
    const full = entry.fullName.trim();
    if (full.startsWith('refs/')) {
      return full;
    }
    const short = entry.shortName.trim();
    if (short.startsWith('refs/')) {
      return short;
    }
    if (entry.kind === 'RemoteBranch') {
      return `refs/remotes/${short}`;
    }
    if (entry.kind === 'Tag') {
      return `refs/tags/${short}`;
    }
    return `refs/heads/${short}`;
  }

  /**
   * 判断引用树是否为写后刷新失败产生的占位/降级快照（修复 R2-P1-06 & C-R1-P1-14）：
   * - 全部列表为空且 `headRef`/`headOid` 为空；
   * - 或即使 `headRef`/`headOid` 非空且 `stateVersion` 相同，当 `snapshot.headKind === 'Normal'`（或 `refs.headRef` 指向本地分支且非 Unborn）
   *   却出现 `refs.localBranches.length === 0` 时，必然为 Rust `build_fallback_ref_tree_for_snapshot` 生成的降级占位树。
   */
  export function isEmptyPlaceholderRefTree(
    refs: RefTreeSnapshot,
    snapshot?: RepoSnapshot | null,
  ): boolean {
    const allListsEmpty =
      refs.localBranches.length === 0 &&
      refs.remoteBranches.length === 0 &&
      refs.tags.length === 0;
    if (allListsEmpty && refs.headRef === null && refs.headOid === null) {
      return true;
    }
    if (
      snapshot !== undefined &&
      snapshot !== null &&
      snapshot.headKind === 'Normal' &&
      refs.localBranches.length === 0
    ) {
      return true;
    }
    if (
      (snapshot === undefined ||
        snapshot === null ||
        snapshot.headKind === 'Normal') &&
      refs.headRef !== null &&
      refs.headRef.trim().startsWith('refs/heads/') &&
      refs.localBranches.length === 0
    ) {
      return true;
    }
    return false;
  }

  /**
   * 严格校验引用树快照与当前仓库快照的事务一致性（C-R1-P1-13 & C-R1-P1-14）：
   * - `repoId` 与 `stateVersion` 必须完全一致；
   * - `Normal` 分支下 `refs.headRef` 必须匹配 `refs/heads/<headBranch>` 且 `localBranches` 非空；
   * - `Detached` 下 `refs.headRef` 不得指向本地分支；
   * - 双方均携带非空 `headOid` 时必须严格相等。
   */
  export function isRefTreeConsistentWithSnapshot(
    snapshot: RepoSnapshot,
    refs: RefTreeSnapshot | null,
  ): refs is RefTreeSnapshot {
    if (refs === null) {
      return false;
    }
    if (refs.repoId !== snapshot.repoId) {
      return false;
    }
    if (refs.stateVersion !== snapshot.stateVersion) {
      return false;
    }
    if (snapshot.headKind === 'Normal') {
      const expectedBranch = snapshot.headBranch?.trim() ?? '';
      if (expectedBranch.length === 0) {
        return false;
      }
      const expectedFullRef = expectedBranch.startsWith('refs/heads/')
        ? expectedBranch
        : `refs/heads/${expectedBranch}`;
      if (refs.headRef === null || refs.headRef.trim() !== expectedFullRef) {
        return false;
      }
      if (refs.localBranches.length === 0) {
        return false;
      }
    } else if (snapshot.headKind === 'Detached') {
      if (refs.headRef !== null && refs.headRef.trim().length > 0) {
        return false;
      }
    }
    const snapOid = snapshot.headOid?.trim().toLowerCase() ?? '';
    const refsOid = refs.headOid?.trim().toLowerCase() ?? '';
    if (snapOid.length > 0 && refsOid.length > 0 && snapOid !== refsOid) {
      return false;
    }
    if (snapshot.headKind === 'Normal' && snapOid.length > 0) {
      if (refsOid.length === 0 || refsOid !== snapOid) {
        return false;
      }
      const expectedBranch = snapshot.headBranch?.trim() ?? '';
      const expectedFullRef = expectedBranch.startsWith('refs/heads/')
        ? expectedBranch
        : `refs/heads/${expectedBranch}`;
      const currentBranchRef = refs.localBranches.find(
        (branch) =>
          branch.fullName.trim() === expectedFullRef || branch.isHead,
      );
      if (
        currentBranchRef === undefined ||
        currentBranchRef.targetOid.trim().toLowerCase() !== snapOid
      ) {
        return false;
      }
    }
    return true;
  }

  /**
   * 同步/分支响应中 `snapshot` 与 `refs` 作为同一事务结果的接收判定（修复 R2-P1-06 & C-R1-P1-14）：
   * - `repoStore.applySnapshot()` 拒绝旧版本快照时，同步拒绝其附带的 `refs`；
   * - `refreshFailed === true` 直接拒绝覆盖有效 refs（绝不把降级占位树写入 `repoRefs` 或 `draftStore.syncRepoRefs()`）；
   * - 识别 Rust 真实降级占位树（含 `headRef` 非空但 `Normal` 仓 `localBranches` 为空）并严格校验 `stateVersion` 与 HEAD 一致。
   */
  export function shouldAcceptTransactionalRefs(params: {
    snapshotApplied: boolean;
    expectedRepoId: string;
    incomingSnapshot: RepoSnapshot;
    incomingRefs: RefTreeSnapshot;
    currentRefs: RefTreeSnapshot | null;
    refreshFailed?: boolean;
  }): boolean {
    if (!params.snapshotApplied) {
      return false;
    }
    if (
      params.incomingSnapshot.repoId !== params.expectedRepoId ||
      params.incomingRefs.repoId !== params.expectedRepoId
    ) {
      return false;
    }
    if (params.refreshFailed === true) {
      return false;
    }
    if (isEmptyPlaceholderRefTree(params.incomingRefs, params.incomingSnapshot)) {
      return false;
    }
    if (!isRefTreeConsistentWithSnapshot(params.incomingSnapshot, params.incomingRefs)) {
      return false;
    }
    if (
      params.currentRefs !== null &&
      params.currentRefs.repoId === params.expectedRepoId &&
      params.incomingRefs.stateVersion < params.currentRefs.stateVersion
    ) {
      return false;
    }
    return true;
  }

  /**
   * 同步响应业务终态裁决（修复 R2-P1-03 & C-R1-P1-15）：
   * - 先判定 `rejectedNonFastForward` / 本次同步造成的冲突 / 成功三类业务终态，再叠加 `refreshFailed` 告警；
   * - 严格区分「本次同步操作造成的冲突（`response.hasConflicts`）」与「仓库既有冲突态」：
   *   Fetch / Push 成功遇到仓库既有 Merge/Rebase 冲突态绝不误报失败或强行接管视图。
   */
  export function classifySyncOperationOutcome(params: {
    kind: SyncOperationKind;
    title: string;
    response: SyncOperationResponse;
    safeRefreshError: string | null;
  }): SyncOutcomeResolution {
    const { kind, title, response, safeRefreshError } = params;
    const hasRefreshFailure = response.refreshFailed === true;
    const refreshSuffix = hasRefreshFailure
      ? safeRefreshError !== null
        ? `（同时写后状态刷新失败：${safeRefreshError}，正在尝试补偿刷新。）`
        : '（同时写后状态刷新失败，正在尝试补偿刷新。）'
      : '';

    if (response.rejectedNonFastForward) {
      const baseNotice =
        '推送被远端拒绝（非快进，远端包含本地尚未同步的新提交）。已按安全策略中止且绝不自动强推，请先执行 Pull 整合后再推送。';
      return {
        businessOutcome: 'rejected_non_fast_forward',
        hasRefreshFailure,
        shouldSwitchToWorkingCopy: false,
        noticeText: `${baseNotice}${refreshSuffix}`,
        activityMessage: hasRefreshFailure
          ? `${title} 被远端非快进拒绝（且写后状态刷新失败，已触发补偿刷新）`
          : `${title} 被远端非快进拒绝`,
        markActivityAsFailed: true,
      };
    }

    // C-R1-P1-15：Fetch / Push 不会制造工作区冲突，绝不将仓库既有 Merging/Rebasing 状态混算为本次同步冲突；
    // 仅以 response.hasConflicts（以及 Pull 写前已排除既有冲突态后的快照冲突兜底）判定本次同步冲突。
    const causedConflict =
      kind === 'pull'
        ? response.hasConflicts === true ||
          isSnapshotInConflictOrOperation(response.snapshot)
        : response.hasConflicts === true;

    if (causedConflict) {
      const conflictCount = Math.max(
        response.snapshot.conflictCount,
        response.snapshot.conflictedPaths.length,
      );
      const baseNotice =
        conflictCount > 0
          ? `${title} 检测到 ${conflictCount} 处冲突，已切回 Working Copy 并交由状态横幅接管，请解决冲突后继续或中止操作。`
          : `${title} 进入 ${response.snapshot.operationKind} 状态，已切回 Working Copy 并交由状态横幅接管。`;
      return {
        businessOutcome: 'conflict',
        hasRefreshFailure,
        shouldSwitchToWorkingCopy: true,
        noticeText: `${baseNotice}${refreshSuffix}`,
        activityMessage: hasRefreshFailure
          ? `${title} 触发合并/变基冲突（且写后状态刷新失败，已触发补偿刷新）`
          : `${title} 触发合并/变基冲突，已交由状态横幅接管`,
        markActivityAsFailed: true,
      };
    }

    if (hasRefreshFailure) {
      const refreshNotice =
        safeRefreshError !== null
          ? `${title} 写入已成功，但状态刷新失败（${safeRefreshError}），正在尝试补偿刷新。`
          : `${title} 写入已成功，但状态刷新失败，正在尝试补偿刷新。`;
      return {
        businessOutcome: 'success',
        hasRefreshFailure: true,
        shouldSwitchToWorkingCopy: false,
        noticeText: refreshNotice,
        activityMessage: `${title} 已写入成功（写后刷新失败，已触发补偿刷新）`,
        markActivityAsFailed: false,
      };
    }

    return {
      businessOutcome: 'success',
      hasRefreshFailure: false,
      shouldSwitchToWorkingCopy: false,
      noticeText: `${title} 完成 (state v${response.snapshot.stateVersion})。`,
      activityMessage: `${title} 完成 (state v${response.snapshot.stateVersion})`,
      markActivityAsFailed: false,
    };
  }

  /** 客户端本地分支短名合法性校验（与 ipc_m11.rs / Branch.svelte 严格一致，供重命名对话框本地校验使用） */
  export function validatePlainBranchNameInput(
    rawName: string,
    existingLocalBranches?: readonly string[],
  ): { valid: boolean; error: string | null } {
    if (rawName.length === 0 || rawName.trim().length === 0) {
      return { valid: false, error: '分支名称不能为空。' };
    }
    for (let i = 0; i < rawName.length; i += 1) {
      const code = rawName.charCodeAt(i);
      if (code <= 0x1f || code === 0x7f) {
        return { valid: false, error: '分支名称不能包含换行或控制字符。' };
      }
    }
    if (/\s/.test(rawName)) {
      return { valid: false, error: '分支名称不能包含空格或空白字符。' };
    }
    if (rawName.startsWith('-')) {
      return { valid: false, error: '分支名称不能以 "-" 开头（防止 Git 选项注入）。' };
    }
    if (rawName.includes(':')) {
      return { valid: false, error: '分支名称不能包含 ":" 字符。' };
    }
    if (rawName.startsWith('refs/')) {
      return { valid: false, error: '请输入分支短名，不能以 "refs/" 开头。' };
    }
    if (rawName === 'HEAD' || rawName === '@') {
      return { valid: false, error: `分支名称不能使用 Git 保留名 "${rawName}"。` };
    }
    if (rawName.startsWith('/') || rawName.endsWith('/')) {
      return { valid: false, error: '分支名称不能以 "/" 开头或结尾。' };
    }
    if (rawName.endsWith('.')) {
      return { valid: false, error: '分支名称不能以 "." 结尾。' };
    }
    if (rawName.includes('..') || rawName.includes('//') || rawName.includes('@{')) {
      return { valid: false, error: '分支名称包含非法的 Git 引用序列（.. / // / @{）。' };
    }
    if (/[~^?*[\\]/.test(rawName)) {
      return { valid: false, error: '分支名称包含 Git 禁止字符（~ ^ ? * [ \\）。' };
    }
    for (const seg of rawName.split('/')) {
      if (seg.length === 0 || seg === '.' || seg === '..' || seg.startsWith('.')) {
        return { valid: false, error: `分支路径段 "${seg}" 非法：不能空段或以 "." 开头。` };
      }
      if (seg.endsWith('.lock')) {
        return { valid: false, error: '分支名称或路径段不能以 ".lock" 结尾。' };
      }
    }
    if (existingLocalBranches !== undefined && existingLocalBranches.includes(rawName)) {
      return { valid: false, error: `本地已存在同名分支 "${rawName}"。` };
    }
    return { valid: true, error: null };
  }

  /**
   * 严格按三态推导当前仓库上游跟踪状态（修复 R2-P1-01 & C-R1-P1-13）：
   * - 无仓库：返回 `'unknown'`；
   * - Unborn / Detached HEAD：返回 `'none'`；
   * - Normal 分支：仅当 `refs` 与当前 `snapshot` 同 repoId、同 stateVersion、HEAD 分支名与 HEAD OID 均严格一致，
   *   且精确命中当前 HEAD 本地分支条目（目标 OID 一致）时，才按 `upstreamFullName` 裁定 `'configured'` 或 `'none'`；
   *   任一不一致时一律判定 `'unknown'`（或由同仓同 HEAD 的非空 `amendBaseline.upstreamRef` 补证 `'configured'`），
   *   绝不让旧 refs 诱导错误 `publish: true`。
   */
  export function deriveRepoUpstreamStatus(
    snapshot: RepoSnapshot | null,
    refs: RefTreeSnapshot | null,
    amendBaseline?: {
      repoId: string;
      headOid: string;
      upstreamRef: string | null;
    } | null,
  ): RepoUpstreamStatus {
    if (snapshot === null) {
      return 'unknown';
    }
    if (snapshot.headKind === 'Detached' || snapshot.headKind === 'Unborn') {
      return 'none';
    }

    if (isRefTreeConsistentWithSnapshot(snapshot, refs)) {
      const expectedShort = snapshot.headBranch?.trim() ?? '';
      const expectedFull = expectedShort.startsWith('refs/heads/')
        ? expectedShort
        : `refs/heads/${expectedShort}`;
      const snapOid = snapshot.headOid?.trim().toLowerCase() ?? '';

      // 优先按当前快照 HEAD 分支名精确匹配，绝不盲信旧 refs 上另一分支的 isHead: true
      let headBranchEntry = refs.localBranches.find(
        (branch) =>
          branch.shortName === expectedShort || branch.fullName === expectedFull,
      );
      if (headBranchEntry === undefined) {
        const flagged = refs.localBranches.find((branch) => branch.isHead);
        if (
          flagged !== undefined &&
          (flagged.shortName === expectedShort || flagged.fullName === expectedFull)
        ) {
          headBranchEntry = flagged;
        }
      }
      if (headBranchEntry !== undefined) {
        const entryOid = headBranchEntry.targetOid.trim().toLowerCase();
        if (snapOid.length > 0 && entryOid.length > 0 && entryOid !== snapOid) {
          return 'unknown';
        }
        return headBranchEntry.upstreamFullName !== null &&
          headBranchEntry.upstreamFullName.trim().length > 0
          ? 'configured'
          : 'none';
      }
    }

    if (
      amendBaseline !== undefined &&
      amendBaseline !== null &&
      amendBaseline.repoId === snapshot.repoId &&
      snapshot.headOid !== null &&
      amendBaseline.headOid === snapshot.headOid &&
      amendBaseline.upstreamRef !== null &&
      amendBaseline.upstreamRef.trim().length > 0
    ) {
      return 'configured';
    }

    return 'unknown';
  }

  /**
   * 从当前仓库快照与权威引用树真实推导 `hasUpstream`（兼容既有布尔签名，底层严格复用三态推导）：
   * 仅当上游状态明确为 `'configured'` 时返回 `true`。
   */
  export function deriveRepoHasUpstream(
    snapshot: RepoSnapshot | null,
    refs: RefTreeSnapshot | null,
    amendBaseline?: {
      repoId: string;
      headOid: string;
      upstreamRef: string | null;
    } | null,
  ): boolean {
    return deriveRepoUpstreamStatus(snapshot, refs, amendBaseline) === 'configured';
  }

  /**
   * 计算引用树确定性指纹（R1-P1-15 / R1-P2-05）：
   * 即使 HEAD OID 未变，外部 Fetch/Push/Upstream 或分支/标签变化也能精确触发定向失效与已推送风险重验。
   */
  export function computeRefsFingerprint(refs: RefTreeSnapshot | null): string {
    if (refs === null) {
      return '';
    }
    const localSig = refs.localBranches
      .map(
        (b) =>
          `${b.fullName}=${b.targetOid}|h:${b.isHead ? 1 : 0}|u:${b.upstreamFullName ?? ''}|ab:${b.aheadBehind ? `${b.aheadBehind.ahead}/${b.aheadBehind.behind}/${b.aheadBehind.diverged ? 1 : 0}` : ''}`,
      )
      .sort()
      .join(';');
    const remoteSig = refs.remoteBranches
      .map((b) => `${b.fullName}=${b.targetOid}`)
      .sort()
      .join(';');
    const tagSig = refs.tags
      .map((t) => `${t.fullName}=${t.targetOid}`)
      .sort()
      .join(';');
    return `${refs.repoId}|${refs.headRef ?? ''}|${refs.headOid ?? ''}|L:${localSig}|R:${remoteSig}|T:${tagSig}`;
  }

  /**
   * 统一判定当前仓库是否处于“已就绪且允许仅修改提交说明的 Amend”状态（R1-P1-01 & R1-P1-04）：
   * 严禁对空基准、HEAD 漂移未确认或仓库不匹配的状态放行，供 App 提交/AI/快捷键/菜单与 Toolbar 共用。
   */
  export function isAmendMessageOnlyReady(
    draft: Pick<
      DraftStore,
      | 'amend'
      | 'canAmendCurrentRepo'
      | 'canAmendMessageOnlyNow'
      | 'amendBaselineLoading'
      | 'isAmendBaselineReadyFor'
    >,
    snapshot: RepoSnapshot | null,
  ): boolean {
    if (
      snapshot === null ||
      !draft.amend ||
      !draft.canAmendCurrentRepo ||
      draft.amendBaselineLoading
    ) {
      return false;
    }
    return draft.canAmendMessageOnlyNow && draft.isAmendBaselineReadyFor(snapshot);
  }

  /**
   * 统一判定当前仓库是否满足提交门控（R1-P1-01 & R1-P1-04）：
   * - 非 Amend：遵循后端 `allowedActions.canCommit`；
   * - Amend：强制要求 `isAmendBaselineReadyFor(snapshot)`，且具备暂存变更（无冲突）或允许仅修改说明。
   */
  export function isRepoCommitReady(
    draft: Pick<
      DraftStore,
      | 'repoId'
      | 'amend'
      | 'canAmendCurrentRepo'
      | 'canAmendMessageOnlyNow'
      | 'amendBaselineLoading'
      | 'isAmendBaselineReadyFor'
    >,
    snapshot: RepoSnapshot | null,
  ): boolean {
    if (snapshot === null || draft.repoId !== snapshot.repoId) {
      return false;
    }
    if (!draft.amend) {
      return snapshot.allowedActions.canCommit;
    }
    if (draft.amendBaselineLoading || !draft.isAmendBaselineReadyFor(snapshot)) {
      return false;
    }
    if (snapshot.conflictCount > 0) {
      return false;
    }
    return (
      snapshot.allowedActions.canCommit ||
      (draft.canAmendCurrentRepo && draft.canAmendMessageOnlyNow)
    );
  }

  /** 运行期外部已打开仓库窗口映射表（R1-P2-03：排除 ReservedConcurrent，支持按关闭/失败/切仓清理） */
  export interface ExternalOpenWindowRegistry {
    windowsByRepoId: Readonly<Record<string, string>>;
    pathsByRepoId: Readonly<Record<string, readonly string[]>>;
  }

  /** 从外部已打开窗口映射中移除指定仓库 ID（用于关仓、打开失败或归属切入当前窗口时清理） */
  export function removeRepoFromExternalWindowRegistry(
    registry: ExternalOpenWindowRegistry,
    repoId: string,
  ): ExternalOpenWindowRegistry {
    const trimmed = repoId.trim();
    if (
      trimmed.length === 0 ||
      (!(trimmed in registry.windowsByRepoId) && !(trimmed in registry.pathsByRepoId))
    ) {
      return registry;
    }
    const nextWindows = { ...registry.windowsByRepoId };
    const nextPaths = { ...registry.pathsByRepoId };
    delete nextWindows[trimmed];
    delete nextPaths[trimmed];
    return { windowsByRepoId: nextWindows, pathsByRepoId: nextPaths };
  }

  /** 从外部已打开窗口映射中移除指定已关闭窗口标签关联的全部仓库（R1-P2-03） */
  export function removeWindowFromExternalWindowRegistry(
    registry: ExternalOpenWindowRegistry,
    windowLabel: string,
  ): ExternalOpenWindowRegistry {
    const trimmedLabel = windowLabel.trim();
    if (trimmedLabel.length === 0) {
      return registry;
    }
    let changed = false;
    const nextWindows = { ...registry.windowsByRepoId };
    const nextPaths = { ...registry.pathsByRepoId };
    for (const [repoId, ownerLabel] of Object.entries(nextWindows)) {
      if (ownerLabel.trim() === trimmedLabel) {
        delete nextWindows[repoId];
        delete nextPaths[repoId];
        changed = true;
      }
    }
    return changed ? { windowsByRepoId: nextWindows, pathsByRepoId: nextPaths } : registry;
  }

  /**
   * 依据 `WindowFocusResponse` 同步外部已打开窗口映射（R1-P2-03）：
   * - `ReservedConcurrent` 绝不计入已打开集合（若存在同名过期占位记录不会误记为已打开）；
   * - 归属当前窗口的仓库从外部映射剔除（由 `repoStore` 实时派生）；
   * - 归属其他窗口（`FocusedExisting` / `OpenedNew`）时先清除该窗口标签原先绑定的旧仓库，再写入新映射。
   */
  export function applyWindowFocusToExternalRegistry(
    registry: ExternalOpenWindowRegistry,
    response: WindowFocusResponse,
    currentWindowLabel: string,
  ): ExternalOpenWindowRegistry {
    const targetRepoId = response.repoId.trim();
    const targetLabel = response.windowLabel.trim();
    if (targetRepoId.length === 0 || targetLabel.length === 0) {
      return registry;
    }

    // 并发保留位尚未完成真实开窗提交，严禁计入已打开窗口集合，并顺带清理可能残留的旧映射
    if (response.outcome === 'ReservedConcurrent') {
      return removeRepoFromExternalWindowRegistry(registry, targetRepoId);
    }

    if (targetLabel === currentWindowLabel.trim()) {
      return removeRepoFromExternalWindowRegistry(registry, targetRepoId);
    }

    // 同一外部窗口同一时刻只绑定一个仓库，先移除该窗口标签下可能遗留的旧仓映射
    const pruned = removeWindowFromExternalWindowRegistry(registry, targetLabel);
    const nextWindows: Record<string, string> = {
      ...pruned.windowsByRepoId,
      [targetRepoId]: targetLabel,
    };
    const nextPaths: Record<string, readonly string[]> = {
      ...pruned.pathsByRepoId,
    };
    const collectedPaths: string[] = [];
    if (response.canonicalWorktreePath.trim().length > 0) {
      collectedPaths.push(response.canonicalWorktreePath.trim());
    }
    if (
      response.canonicalGitDirPath.trim().length > 0 &&
      !collectedPaths.includes(response.canonicalGitDirPath.trim())
    ) {
      collectedPaths.push(response.canonicalGitDirPath.trim());
    }
    if (collectedPaths.length > 0) {
      nextPaths[targetRepoId] = collectedPaths;
    }
    return { windowsByRepoId: nextWindows, pathsByRepoId: nextPaths };
  }

  /** 依据权威书签存储快照清理外部窗口映射中已明确不可访问的失效仓库记录（R1-P2-03） */
  export function pruneExternalRegistryWithBookmarks(
    registry: ExternalOpenWindowRegistry,
    snapshot: BookmarkStoreSnapshot,
  ): ExternalOpenWindowRegistry {
    const unavailablePathKeys = new Set<string>();
    for (const entry of snapshot.bookmarks) {
      if (entry.summary === null || entry.summary.repoId === null) {
        if (entry.worktreePath.trim().length > 0) {
          unavailablePathKeys.add(entry.worktreePath.trim());
        }
        if (entry.canonicalGitDirPath.trim().length > 0) {
          unavailablePathKeys.add(entry.canonicalGitDirPath.trim());
        }
      }
    }
    if (unavailablePathKeys.size === 0) {
      return registry;
    }
    let next = registry;
    for (const [repoId, paths] of Object.entries(registry.pathsByRepoId)) {
      if (paths.some((p) => unavailablePathKeys.has(p))) {
        next = removeRepoFromExternalWindowRegistry(next, repoId);
      }
    }
    return next;
  }
</script>

<script lang="ts">
  // Turret 生产主应用壳：Tower 经典三栏可调布局、M1.0/M1.1 全组件生产接线（Toolbar/Activity/Sidebar/OpenQuickly/Bookmarks/CloneDialog/CommitList/CommitDetails/WorkingCopySplit/StatusBanner/AiControls/Composer/FileList/DiffViewer/ImageDiff/MetadataDiff/Settings/RepoIdentity）、双端动作路由、原生窗口几何同步与后端事件订阅
  import { onDestroy, onMount, untrack } from 'svelte';
  import {
    M11B_NATIVE_MENU_ACTION_IDS,
    M11B_SHELL_DELIVERED_ACTION_IDS,
    buildNativeMenuSyncItems,
    type FocusScope,
    type NativeMenuSyncPayload,
  } from '$lib/actions';
  import {
    IPC_COMMANDS,
    createOperationIpcChannel,
    getNativeWindowBridge,
    invokeCommand,
    invokeRepoOperationExit,
    listenIpcEvent,
    repoBranchCreate,
    repoBranchDelete,
    repoBranchRename,
    repoCheckoutRef,
    repoFetch,
    repoListRefs,
    repoMergeBranch,
    repoPull,
    repoPush,
    repoRebaseBranch,
    type BranchOperationResponse,
    type CommitRequest,
    type CommitSummaryEntry,
    type InitRepoResponse,
    type LayoutSnapshot,
    type NativeMonitorInfo,
    type OperationIpcChannel,
    type PullStrategy,
    type RefEntry,
    type RepoOperationExitActionKind,
    type SyncOperationResponse,
    type SyncStreamFrame,
    type UnlistenFn,
  } from '$lib/ipc';
  import {
    bookmarksList,
    bookmarksMutate,
    windowFocusOrOpenRepo,
    type RepoIdentityUpdateResponse,
  } from '$lib/ipc_m11';
  import {
    PRODUCTION_DELIVERED_WAVES,
    actionsStore,
    registerProductionShellActions,
    type ProductionDiffViewMode,
  } from '$stores/actions.svelte';
  import {
    draftStore,
    resolveDomFocusContext,
    type AmendToggleResult,
  } from '$stores/draft.svelte';
  import {
    createFocusStore,
    detectKeyboardPlatform,
    type KeyboardPlatform,
    type SidebarBranchInput,
    type SidebarRemoteInput,
    type SidebarSelectionItem,
    type SidebarTagInput,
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
  import Bookmarks, {
    deriveDefaultBookmarkName,
    type BookmarksCloneRequest,
    type BookmarksOpenRepoResult,
  } from './components/bookmarks/Bookmarks.svelte';
  import CloneDialog, {
    type CloneDialogCloseCoordinator,
  } from './components/bookmarks/CloneDialog.svelte';
  import OpenQuickly, {
    type OpenQuicklyOpenResult,
  } from './components/bookmarks/OpenQuickly.svelte';
  import CommitList from './components/commit-list/CommitList.svelte';
  import CommitDetails from './components/commit-list/CommitDetails.svelte';
  import Sidebar from './components/sidebar/Sidebar.svelte';
  import type { BranchSelectionEvent } from './components/sidebar/Branches.svelte';
  import Toolbar, {
    invokeRefreshRepoSnapshot,
    sanitizeToolbarError,
    type ToolbarActivitySummary,
    type ToolbarController,
  } from './components/toolbar/Toolbar.svelte';
  import type {
    BranchCheckoutTriggerPayload,
    BranchCreateTriggerPayload,
  } from './components/toolbar/Branch.svelte';
  import type {
    SyncFetchTriggerPayload,
    SyncPullTriggerPayload,
  } from './components/toolbar/Sync.svelte';
  import type { PushTriggerPayload } from './components/toolbar/Push.svelte';
  import Activity, {
    createActivityController,
    invokeCancelBackendOperation,
    redactActivityText,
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
  import RepoIdentity from './components/settings/RepoIdentity.svelte';

  let {
    resolvePreview,
    releasePreview,
    windowBridge,
    windowLabel,
  }: AppProps = $props();

  type ThemeMode = 'auto' | 'light' | 'dark';
  type ShellActiveView = 'working_copy' | 'history' | 'bookmarks';

  /** Tower 侧边栏严格五分区标识常量 */
  const TOWER_SIDEBAR_SECTIONS = [
    'WORKSPACE',
    'BRANCHES',
    'REMOTES',
    'TAGS',
    'SUBMODULES',
  ] as const;

  /** 主应用壳当前已交付波次集合（在 10F/11B/11C 基线上正式纳入 11D.1 Clone 原生菜单与快捷键） */
  const APP_SHELL_DELIVERED_WAVES: ReadonlySet<string> = new Set([
    ...PRODUCTION_DELIVERED_WAVES,
    '11B.1',
    '11B.2',
    '11B.3',
    '11C.1',
    '11C.2',
    '11C.3',
    '11D.1',
  ]);

  /** 主壳放行动作白名单（统一包含 11B 动作、11C branch.new / branch.checkout 与 11D file.clone_repo） */
  const APP_SHELL_DELIVERED_ACTION_IDS: ReadonlySet<string> = new Set([
    ...M11B_SHELL_DELIVERED_ACTION_IDS,
    'branch.new',
    'branch.checkout',
    'file.clone_repo',
  ]);

  /** 原生菜单状态同步与唯一监听清单（纳入 file.clone_repo、branch.new / branch.checkout，与工具栏及按钮能力判断完全一致） */
  const APP_SHELL_NATIVE_MENU_ACTION_IDS: readonly string[] = [
    ...M11B_NATIVE_MENU_ACTION_IDS,
    'branch.new',
    'branch.checkout',
    'file.clone_repo',
  ];

  /** 分支右键菜单与 Checkout... 轻量操作对话框联合态（严格绑定 repoId + generation，切仓自动清空） */
  type BranchOpDialogState =
    | {
        kind: 'rename';
        repoId: string;
        generation: number;
        entry: RefEntry;
        newName: string;
        touched: boolean;
        submitting: boolean;
        error: CommandError | null;
      }
    | {
        kind: 'delete';
        repoId: string;
        generation: number;
        entry: RefEntry;
        /** 打开对话框时冻结的完整本地引用名（refs/heads/...，C-R1-P0-02） */
        fullRefName: string;
        /** 打开对话框时冻结的目标提交 OID（C-R1-P0-02） */
        expectedOid: string | null;
        /** 目标分支在确认后发生变化，要求用户刷新并重新打开对话框确认 */
        requiresReconfirmation: boolean;
        force: boolean;
        submitting: boolean;
        error: CommandError | null;
      }
    | {
        kind: 'merge';
        repoId: string;
        generation: number;
        entry: RefEntry;
        noFastForward: boolean;
        submitting: boolean;
        error: CommandError | null;
      }
    | {
        kind: 'rebase';
        repoId: string;
        generation: number;
        entry: RefEntry;
        submitting: boolean;
        error: CommandError | null;
      }
    | {
        kind: 'checkout';
        repoId: string;
        generation: number;
        targetRef: string;
        submitting: boolean;
        error: CommandError | null;
      };

  /** 后端仓库快照版本广播事件名（与 Rust REPO_SNAPSHOT_UPDATED_EVENT 对齐） */
  const REPO_SNAPSHOT_UPDATED_EVENT = 'turret:repo-snapshot-updated';

  /** 后端窗口关闭/仓库关闭可选通知事件名（用于运行期清理外部已打开窗口映射） */
  const WINDOW_CLOSED_EVENT = 'turret:window-closed';
  const REPO_CLOSED_EVENT = 'turret:repo-closed';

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
    deliveredWaves: APP_SHELL_DELIVERED_WAVES,
  });

  const activityController = createActivityController();
  const defaultProductionPreviewResolver = createProductionImagePreviewResolver();

  let themeMode = $state<ThemeMode>('auto');
  let systemPrefersDark = $state<boolean>(false);
  let activeView = $state<ShellActiveView>('working_copy');
  let activeShellNotice = $state<string | null>(null);
  let openQuicklyOpen = $state<boolean>(false);
  let openQuicklyGeneration = $state<number>(0);
  let bookmarksSnapshot = $state<BookmarkStoreSnapshot | null>(null);
  /** 由主壳外部变更（如 Clone 完成后）单向推送给 Bookmarks 的最新快照，避免回流触发多余重置 */
  let externalBookmarksSnapshot = $state<BookmarkStoreSnapshot | null>(null);
  let externalOpenWindowRegistry = $state<ExternalOpenWindowRegistry>({
    windowsByRepoId: {},
    pathsByRepoId: {},
  });
  let pendingCloneRequest = $state<BookmarksCloneRequest | null>(null);
  let activeCloneCloseCoordinator: CloneDialogCloseCoordinator | null = null;
  let cloneBookmarksRefreshSeq = 0;
  let repoIdentitySaving = $state<boolean>(false);
  /** 按仓库、分支与 HEAD OID 绑定的非快进拒推状态（P2-03：Pull 成功、切分支或切仓时失效） */
  interface RepoNonFastForwardNotice {
    repoId: string;
    branchName: string | null;
    headOid: string | null;
    rejected: boolean;
    detail: string | null;
  }

  let repoRefs = $state<RefTreeSnapshot | null>(null);
  let historyRefName = $state<string | null>(null);
  let selectedCommitOid = $state<string | null>(null);
  let historyRefreshSeq = $state<number>(0);
  /** 按仓库隔离的同步活动状态（A 仓在途同步/错误/进度绝不串显或阻塞 B 仓，C-R1-P1-09） */
  let syncActivityByRepo = $state<Record<string, SyncActivityState>>({});
  /** 按仓库隔离的在途同步操作 ID 映射（C-R1-P1-09） */
  let inFlightSyncOpByRepo = $state<Record<string, string>>({});
  /** 按仓库隔离的在途分支写操作 ID 映射（C-R1-P1-09） */
  let inFlightBranchOpByRepo = $state<Record<string, string>>({});
  /** 按仓库隔离的在途常规写操作 ID 映射（Stage/Unstage/Commit/OperationExit，C-R1-P1-09） */
  let inFlightWriteOpByRepo = $state<Record<string, string>>({});
  /** 按仓库隔离的分支写后刷新失败恢复阻断表（恢复前阻止重复分支写入，C-R1-P1-04） */
  let branchRecoveryRequiredByRepo = $state<Record<string, string>>({});
  let pullStrategyByRepoId = $state<Record<string, PullStrategy>>({});
  let nffNoticeByRepoId = $state<Record<string, RepoNonFastForwardNotice>>({});
  let branchCreateDialogOpen = $state<boolean>(false);
  let branchDefaultStartPoint = $state<string | null>(null);
  let branchOpDialog = $state<BranchOpDialogState | null>(null);
  let branchOpDialogInputEl = $state<HTMLInputElement | null>(null);
  let activityOpen = $state<boolean>(false);
  let settingsOpen = $state<boolean>(false);
  let settingsTab = $state<'ai' | 'general' | 'identity'>('ai');
  let selectedFilePath = $state<string | null>(null);
  let diffBasis = $state<DiffBasis>('Unstaged');
  let diffViewMode = $state<DiffViewMode>('unified');
  let ignoreWhitespace = $state<boolean>(false);
  let sidebarVisible = $state<boolean>(true);
  let activityStateTick = $state<number>(0);
  let workspaceColumnsEl = $state<HTMLDivElement | null>(null);
  let activeVerticalSplitter = $state<VerticalSplitterKind | null>(null);
  let refsFetchSeq = 0;
  let lastRepoRefsFingerprint: string | null = null;
  let lastAppliedRepoMeta: {
    repoId: string;
    headKind: RepoSnapshot['headKind'];
    headBranch: string | null;
    headOid: string | null;
    stateVersion: number;
  } | null = null;
  const activeSyncChannelByRepo = new Map<
    string,
    { operationId: string; channel: OperationIpcChannel<SyncStreamFrame> }
  >();
  const activeSyncTaskIdByRepo = new Map<
    string,
    { operationId: string; taskId: string }
  >();
  let activeToolbarController: ToolbarController | null = null;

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

  const openWindowsByRepoId = $derived.by<Readonly<Record<string, string>>>(() => {
    const merged: Record<string, string> = {
      ...externalOpenWindowRegistry.windowsByRepoId,
    };
    const activeId = repoStore.activeRepoId;
    if (activeId !== null && activeId.trim().length > 0) {
      merged[activeId] = currentWindowLabel;
    }
    return merged;
  });

  const openRepoIds = $derived.by<readonly string[]>(() =>
    Object.keys(openWindowsByRepoId),
  );

  const openRepoPaths = $derived.by<readonly string[]>(() => {
    const seen = new Set<string>();
    const paths: string[] = [];
    const activePath = repoStore.snapshot?.worktreePath;
    if (activePath && activePath.trim().length > 0) {
      seen.add(activePath);
      paths.push(activePath);
    }
    for (const repoPaths of Object.values(externalOpenWindowRegistry.pathsByRepoId)) {
      for (const p of repoPaths) {
        if (p.trim().length > 0 && !seen.has(p)) {
          seen.add(p);
          paths.push(p);
        }
      }
    }
    return paths;
  });

  const activeRepoRefs = $derived<RefTreeSnapshot | null>(
    repoRefs !== null && repoRefs.repoId === repoStore.activeRepoId
      ? repoRefs
      : null,
  );

  /** 当前活跃仓库展示名称（供设置抽屉「仓库身份」页签显示，无活跃仓库时为 null） */
  const activeRepoLabel = $derived.by<string | null>(() => {
    const activeId = repoStore.activeRepoId;
    if (activeId === null) {
      return null;
    }
    const worktreePath = repoStore.snapshot?.worktreePath ?? '';
    if (worktreePath.trim().length > 0) {
      return deriveDefaultBookmarkName(worktreePath);
    }
    return activeId;
  });

  /** 按明确三态（'unknown' | 'configured' | 'none'）推导当前分支上游状态（修复 R2-P1-01） */
  const upstreamStatus = $derived<RepoUpstreamStatus>(
    deriveRepoUpstreamStatus(
      repoStore.snapshot,
      activeRepoRefs,
      draftStore.amendBaseline,
    ),
  );

  /** 从三态上游派生布尔 hasUpstream，供动作上下文与菜单同步统一消费 */
  const hasUpstream = $derived<boolean>(upstreamStatus === 'configured');

  /** 按仓库隔离的在途忙碌态：仅当当前活跃仓自身有在途操作时才判定忙碌，切仓后绝不被旧仓阻塞（C-R1-P1-09） */
  const activeRepoInFlightBusy = $derived<boolean>(
    repoStore.activeRepoId !== null &&
      (repoStore.activeRepoId in inFlightSyncOpByRepo ||
        repoStore.activeRepoId in inFlightBranchOpByRepo ||
        repoStore.activeRepoId in inFlightWriteOpByRepo),
  );

  /** 当前活跃仓是否存在写后状态刷新失败导致的分支恢复阻断（C-R1-P1-04） */
  const activeRepoNeedsRecovery = $derived<boolean>(
    repoStore.activeRepoId !== null &&
      repoStore.activeRepoId in branchRecoveryRequiredByRepo,
  );

  const activeRepoRecoveryReason = $derived<string | null>(
    repoStore.activeRepoId !== null
      ? (branchRecoveryRequiredByRepo[repoStore.activeRepoId] ?? null)
      : null,
  );

  /** 全局仓库写/同步忙碌态（按当前活跃仓严格隔离，供工具栏控件、分支右键菜单、快捷键与原生菜单共享） */
  const isAnyOperationBusy = $derived<boolean>(
    repoStore.activeRepoId !== null
      ? activeRepoInFlightBusy || repoStore.isBusy
      : repoStore.isBusy,
  );

  /** 按仓库隔离的 Pull 策略（缺省 'merge'） */
  const activePullStrategy = $derived<PullStrategy>(
    repoStore.activeRepoId !== null
      ? (pullStrategyByRepoId[repoStore.activeRepoId] ?? 'merge')
      : 'merge',
  );

  /** 按 (repoId, branchName, headOid) 绑定的非快进拒推状态（Pull 成功、切分支或切仓时自动失效，P2-03） */
  const activePushNffEntry = $derived.by<RepoNonFastForwardNotice | null>(() => {
    const snap = repoStore.snapshot;
    if (snap === null) {
      return null;
    }
    const entry = nffNoticeByRepoId[snap.repoId];
    if (!entry || !entry.rejected) {
      return null;
    }
    if (entry.branchName !== (snap.headBranch ?? null)) {
      return null;
    }
    if (
      entry.headOid !== null &&
      snap.headOid !== null &&
      entry.headOid !== snap.headOid
    ) {
      return null;
    }
    return entry;
  });

  const activePushRejectedNff = $derived<boolean>(activePushNffEntry !== null);

  const activePushNffDetail = $derived<string | null>(
    activePushNffEntry?.detail ?? null,
  );

  /** 按当前活动仓库隔离的同步活动状态（A 仓错误/进度绝不串显到 B 仓） */
  const activeSyncActivityForCurrentRepo = $derived<SyncActivityState>(
    repoStore.activeRepoId !== null
      ? (syncActivityByRepo[repoStore.activeRepoId] ?? createIdleSyncActivityState())
      : createIdleSyncActivityState(),
  );

  /** 工具栏、原生菜单与快捷键共享的统一能力判定 */
  const canFetchNow = $derived<boolean>(
    repoStore.snapshot !== null && !isAnyOperationBusy,
  );

  const canPullNow = $derived.by<boolean>(() => {
    const snap = repoStore.snapshot;
    return (
      snap !== null &&
      !isAnyOperationBusy &&
      upstreamStatus === 'configured' &&
      snap.operationKind === 'None' &&
      snap.conflictCount === 0 &&
      snap.headKind !== 'Detached'
    );
  });

  const canPushNow = $derived.by<boolean>(() => {
    const snap = repoStore.snapshot;
    // P2-04：Detached HEAD 下普通 Push 必然被后端拒绝，提前在主壳与原生菜单同步禁用
    return (
      snap !== null &&
      !isAnyOperationBusy &&
      snap.headKind !== 'Unborn' &&
      snap.headKind !== 'Detached' &&
      snap.headOid !== null
    );
  });

  const canNewBranchNow = $derived.by<boolean>(() => {
    const snap = repoStore.snapshot;
    if (snap === null || isAnyOperationBusy || activeRepoNeedsRecovery) {
      return false;
    }
    return !(
      snap.headKind === 'Unborn' && !snap.allowedActions.canCreateBranchAtHead
    );
  });

  const canCheckoutBranchNow = $derived<boolean>(
    repoStore.snapshot !== null && !isAnyOperationBusy && !activeRepoNeedsRecovery,
  );

  /** 当前仓库本地分支短名列表（用于重命名重名校验） */
  const activeLocalBranchNames = $derived.by<readonly string[]>(() => {
    if (activeRepoRefs !== null && activeRepoRefs.localBranches.length > 0) {
      return activeRepoRefs.localBranches.map((entry) => entry.shortName);
    }
    const snap = repoStore.snapshot;
    if (snap !== null && snap.headKind === 'Normal' && snap.headBranch !== null) {
      return [snap.headBranch];
    }
    return [];
  });

  /** Checkout... 对话框可选引用列表（本地分支、远端分支与标签） */
  const checkoutDialogOptions = $derived.by<
    readonly { value: string; label: string; isHead: boolean; group: string }[]
  >(() => {
    const list: { value: string; label: string; isHead: boolean; group: string }[] = [];
    if (activeRepoRefs !== null) {
      for (const b of activeRepoRefs.localBranches) {
        list.push({
          value: b.fullName,
          label: b.isHead ? `${b.shortName} (当前 HEAD)` : b.shortName,
          isHead: b.isHead,
          group: '本地分支',
        });
      }
      for (const r of activeRepoRefs.remoteBranches) {
        list.push({
          value: r.fullName,
          label: `${r.shortName} [远端]`,
          isHead: false,
          group: '远端分支',
        });
      }
      for (const t of activeRepoRefs.tags) {
        list.push({
          value: t.fullName,
          label: `${t.shortName} [标签]`,
          isHead: false,
          group: '标签',
        });
      }
    }
    return list;
  });

  /** 重命名对话框实时校验结论 */
  const renameDialogValidation = $derived.by<{
    valid: boolean;
    error: string | null;
  }>(() => {
    if (branchOpDialog === null || branchOpDialog.kind !== 'rename') {
      return { valid: true, error: null };
    }
    // 局部常量快照：闭包内不保留对 $state 的判别收窄
    const dialog = branchOpDialog;
    if (dialog.kind !== 'rename') {
      return { valid: true, error: null };
    }
    if (dialog.newName === dialog.entry.shortName) {
      return { valid: false, error: '新分支名称与当前名称相同，请输入不同名称。' };
    }
    const others = activeLocalBranchNames.filter(
      (name) => name !== dialog.entry.shortName,
    );
    return validatePlainBranchNameInput(dialog.newName, others);
  });

  /** 侧边栏 Branches / RefTree 当前高亮的引用标识（仅在历史视图时同步高亮浏览目标） */
  const sidebarSelectedRef = $derived<string | null>(
    activeView === 'history' ? historyRefName : null,
  );

  /** 侧边栏 BRANCHES 区块工作区脏标记（合并权威 refTree.dirty 与当前快照未提交文件数） */
  const sidebarBranchesDirty = $derived<boolean | undefined>(
    activeRepoRefs !== null
      ? activeRepoRefs.dirty || (repoStore.snapshot?.files.length ?? 0) > 0
      : repoStore.snapshot !== null
        ? repoStore.snapshot.files.length > 0
        : undefined,
  );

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

  /** 统一判定当前仓库是否处于就绪且允许仅修改提交说明的 Amend 模式（R1-P1-01 / R1-P1-04） */
  const allowMessageOnlyAmendNow = $derived<boolean>(
    isAmendMessageOnlyReady(draftStore, repoStore.snapshot),
  );

  /** 统一判定当前仓库是否允许提交（与 Toolbar / 原生菜单 / Composer 保持 100% 一致） */
  const canCommitNow = $derived<boolean>(
    isRepoCommitReady(draftStore, repoStore.snapshot),
  );

  /** 统一判定当前仓库是否允许发起 AI 提交信息生成（Amend 下强制校验基准匹配且未待确认） */
  const canAiGenerateNow = $derived.by<boolean>(() => {
    const snap = repoStore.snapshot;
    if (!snap || !aiReadiness.configured) {
      return false;
    }
    if (draftStore.amend) {
      return (
        !draftStore.amendBaselineLoading &&
        draftStore.isAmendBaselineReadyFor(snap) &&
        (snap.allowedActions.hasStagedChanges || draftStore.canAmendMessageOnlyNow)
      );
    }
    return snap.allowedActions.hasStagedChanges;
  });

  /** 绑定当前 OpenQuickly 会话代次的关闭回调（旧代次迟到回调绝不误关新打开面板，R1-P2-02） */
  const activeOpenQuicklyCloseHandler = $derived.by<() => void>(() => {
    const capturedGen = openQuicklyGeneration;
    return () => {
      closeOpenQuicklyPanel(capturedGen);
    };
  });

  /** 绑定当前 OpenQuickly 会话代次的选仓回调（隔离跨代次迟到响应，R1-P2-02） */
  const activeOpenQuicklyRepoHandler = $derived.by<(result: OpenQuicklyOpenResult) => void>(() => {
    const capturedGen = openQuicklyGeneration;
    return (result: OpenQuicklyOpenResult) => {
      handleOpenQuicklyRepoResult(result, capturedGen);
    };
  });

  const sidebarBranches = $derived.by<SidebarBranchInput[]>(() => {
    if (activeRepoRefs !== null && activeRepoRefs.localBranches.length > 0) {
      return activeRepoRefs.localBranches.map((branch) => ({
        name: branch.shortName,
        isHead: branch.isHead,
        ahead: branch.aheadBehind?.ahead,
        behind: branch.aheadBehind?.behind,
      }));
    }
    const snap = repoStore.snapshot;
    if (!snap || !snap.headBranch) {
      return [];
    }
    return [{ name: snap.headBranch, isHead: true }];
  });

  const sidebarRemotes = $derived.by<SidebarRemoteInput[]>(() => {
    if (activeRepoRefs === null || activeRepoRefs.remoteBranches.length === 0) {
      return [];
    }
    const grouped = new Map<string, string[]>();
    for (const entry of activeRepoRefs.remoteBranches) {
      const inferredRemote =
        entry.remoteName && entry.remoteName.trim().length > 0
          ? entry.remoteName.trim()
          : entry.shortName.includes('/')
            ? entry.shortName.split('/')[0]
            : 'origin';
      const existing = grouped.get(inferredRemote) ?? [];
      existing.push(entry.shortName);
      grouped.set(inferredRemote, existing);
    }
    return Array.from(grouped.entries()).map(([name, branches]) => ({
      name,
      branches,
    }));
  });

  const sidebarTags = $derived.by<SidebarTagInput[]>(() => {
    if (activeRepoRefs === null || activeRepoRefs.tags.length === 0) {
      return [];
    }
    return activeRepoRefs.tags.map((tag) => ({
      name: tag.shortName,
      targetOid: tag.targetOid,
    }));
  });

  const sidebarSelectedId = $derived.by<string | null>(() => {
    if (activeView === 'working_copy') {
      return 'workspace:working_copy';
    }
    if (activeView === 'bookmarks') {
      return null;
    }
    if (historyRefName !== null) {
      if (historyRefName.startsWith('refs/heads/')) {
        return `branch:${historyRefName.slice('refs/heads/'.length)}`;
      }
      if (historyRefName.startsWith('refs/remotes/')) {
        return `remote-branch:${historyRefName.slice('refs/remotes/'.length)}`;
      }
      if (historyRefName.startsWith('refs/tags/')) {
        return `tag:${historyRefName.slice('refs/tags/'.length)}`;
      }
    }
    return 'workspace:history';
  });

  const activeHistoryRefLabel = $derived.by<string>(() => {
    if (historyRefName === null) {
      return repoStore.snapshot?.headBranch ?? 'HEAD';
    }
    if (historyRefName.startsWith('refs/heads/')) {
      return historyRefName.slice('refs/heads/'.length);
    }
    if (historyRefName.startsWith('refs/remotes/')) {
      return historyRefName.slice('refs/remotes/'.length);
    }
    if (historyRefName.startsWith('refs/tags/')) {
      return historyRefName.slice('refs/tags/'.length);
    }
    return historyRefName;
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
    return generateUniqueOperationId(prefix);
  }

  /** 在每一次异步 await 返回后重验组件挂载、活跃仓库与会话代次，彻底拦截切仓迟到结果（C-R1-P1-09） */
  function isSameActiveRepoSession(
    targetRepoId: string,
    capturedGen: number,
  ): boolean {
    return (
      isShellMounted &&
      repoStore.activeRepoId === targetRepoId &&
      repoStore.selectionGeneration === capturedGen
    );
  }

  /** 判断指定仓库当前是否有任意在途写/同步操作（按仓隔离，绝不跨仓互斥） */
  function isRepoBusyNow(repoId: string): boolean {
    return (
      repoId in inFlightSyncOpByRepo ||
      repoId in inFlightBranchOpByRepo ||
      repoId in inFlightWriteOpByRepo
    );
  }

  /** 将当前活跃仓库的按仓忙碌状态同步到 repoStore.isBusy 与 appFocusStore.isBusy，切仓与写后收口时立即释放旧仓阻塞 */
  function syncRepoStoreBusyForActiveRepo(): void {
    const activeId = repoStore.activeRepoId;
    if (activeId === null) {
      repoStore.setBusy(false);
      appFocusStore.setBusy(false);
      return;
    }
    const busy = isRepoBusyNow(activeId);
    repoStore.setBusy(busy);
    appFocusStore.setBusy(busy);
  }

  function setInFlightSyncOp(repoId: string, operationId: string): void {
    inFlightSyncOpByRepo = {
      ...inFlightSyncOpByRepo,
      [repoId]: operationId,
    };
    syncRepoStoreBusyForActiveRepo();
  }

  function clearInFlightSyncOp(repoId: string, operationId: string): void {
    if (inFlightSyncOpByRepo[repoId] !== operationId) {
      return;
    }
    const next = { ...inFlightSyncOpByRepo };
    delete next[repoId];
    inFlightSyncOpByRepo = next;
    syncRepoStoreBusyForActiveRepo();
  }

  function setInFlightBranchOp(repoId: string, operationId: string): void {
    inFlightBranchOpByRepo = {
      ...inFlightBranchOpByRepo,
      [repoId]: operationId,
    };
    syncRepoStoreBusyForActiveRepo();
  }

  function clearInFlightBranchOp(repoId: string, operationId: string): void {
    if (inFlightBranchOpByRepo[repoId] !== operationId) {
      return;
    }
    const next = { ...inFlightBranchOpByRepo };
    delete next[repoId];
    inFlightBranchOpByRepo = next;
    syncRepoStoreBusyForActiveRepo();
  }

  function setInFlightWriteOp(repoId: string, operationId: string): void {
    inFlightWriteOpByRepo = {
      ...inFlightWriteOpByRepo,
      [repoId]: operationId,
    };
    syncRepoStoreBusyForActiveRepo();
  }

  function clearInFlightWriteOp(repoId: string, operationId: string): void {
    if (inFlightWriteOpByRepo[repoId] !== operationId) {
      return;
    }
    const next = { ...inFlightWriteOpByRepo };
    delete next[repoId];
    inFlightWriteOpByRepo = next;
    syncRepoStoreBusyForActiveRepo();
  }

  /** 按仓库原子更新同步活动状态，杜绝 A 仓帧或终态覆盖 B 仓进度与错误 */
  function updateRepoSyncActivity(
    repoId: string,
    updater: (current: SyncActivityState) => SyncActivityState,
  ): void {
    const current = syncActivityByRepo[repoId] ?? createIdleSyncActivityState();
    const updated = updater(current);
    syncActivityByRepo = {
      ...syncActivityByRepo,
      [repoId]: updated,
    };
  }

  /** 按仓库登记写后状态刷新失败的恢复阻断，恢复前阻止重复分支写入（C-R1-P1-04） */
  function markRepoNeedsRecovery(repoId: string, reason: string): void {
    branchRecoveryRequiredByRepo = {
      ...branchRecoveryRequiredByRepo,
      [repoId]: reason,
    };
  }

  /** 清除指定仓库的分支恢复阻断标记 */
  function clearRepoNeedsRecovery(repoId: string): void {
    if (!(repoId in branchRecoveryRequiredByRepo)) {
      return;
    }
    const next = { ...branchRecoveryRequiredByRepo };
    delete next[repoId];
    branchRecoveryRequiredByRepo = next;
  }

  /** 刷新并恢复指定仓库在写后刷新失败后的状态与引用树（C-R1-P1-04） */
  async function recoverRepoAfterBranchRefreshFailure(
    repoId: string,
  ): Promise<boolean> {
    const capturedGen = repoStore.selectionGeneration;
    if (!isSameActiveRepoSession(repoId, capturedGen)) {
      return false;
    }
    try {
      const refreshedSnap = await rescanRepoSnapshot(repoId);
      if (!isSameActiveRepoSession(repoId, capturedGen)) {
        return false;
      }
      const freshRefs = await loadRefsForActiveRepo(repoId, capturedGen, {
        invalidateHistoryOnRefChange: true,
        snapshotOverride: refreshedSnap,
      });
      if (
        freshRefs !== null &&
        isSameActiveRepoSession(repoId, capturedGen) &&
        isRefTreeConsistentWithSnapshot(refreshedSnap, freshRefs)
      ) {
        clearRepoNeedsRecovery(repoId);
        repoStore.setError(null);
        activeShellNotice = `仓库状态与引用树已刷新恢复 (state v${refreshedSnap.stateVersion})，可继续执行分支操作。`;
        return true;
      }
      return false;
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));
      if (isSameActiveRepoSession(repoId, capturedGen)) {
        repoStore.setError(normalized);
        activeShellNotice = `刷新恢复失败 [${normalized.code}]：${normalized.message}`;
      }
      return false;
    }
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
      hasUpstream,
      isBusy: isAnyOperationBusy,
      allowMessageOnlyAmend: allowMessageOnlyAmendNow,
    };
  }

  /**
   * 处理 M1.1 壳级快捷键兜底（仅当 ToolbarController 尚未挂载时启用，防止与原生菜单重复执行）：
   * 文本输入聚焦时，所有 `disabled_in_text_input` 动作（Fetch / Pull / Push / New Branch / Checkout / History）绝不误触。
   */
  function handleM11ShellShortcutFallback(
    event: KeyboardEvent,
    scope: FocusScope,
    isTextInput: boolean,
  ): boolean {
    if (event.defaultPrevented || event.repeat) {
      return false;
    }
    const primaryMod =
      keyboardPlatform === 'macos'
        ? event.metaKey && !event.ctrlKey
        : event.ctrlKey && !event.metaKey;
    if (!primaryMod) {
      return false;
    }

    const lowerKey = event.key.toLowerCase();

    // Cmd/Ctrl+Alt+F：执行远端 Fetch（disabled_in_text_input，默认 prune: false）
    if (
      event.altKey &&
      !event.shiftKey &&
      (event.code === 'KeyF' || lowerKey === 'f')
    ) {
      if (isTextInput || !canFetchNow) {
        return false;
      }
      event.preventDefault();
      void runSyncFetch().catch(() => {});
      return true;
    }

    if (event.altKey) {
      return false;
    }

    // Cmd/Ctrl+Shift+N：打开 Clone Repository 对话框（app_handles，未打开仓库与文本输入态亦可直达）
    if (event.shiftKey && (lowerKey === 'n' || event.code === 'KeyN')) {
      event.preventDefault();
      openCloneDialogFromAction();
      return true;
    }

    // Cmd/Ctrl+0：切换书签管理视图（app_handles，输入态亦可直达）
    if (!event.shiftKey && (lowerKey === '0' || event.code === 'Digit0')) {
      event.preventDefault();
      if (activeView === 'bookmarks' && repoStore.hasRepo) {
        switchToWorkingCopyView();
      } else {
        switchToBookmarksView();
      }
      return true;
    }

    // Cmd/Ctrl+2：切换提交历史视图（disabled_in_text_input，需已打开仓库）
    if (!event.shiftKey && (lowerKey === '2' || event.code === 'Digit2')) {
      if (isTextInput || !repoStore.hasRepo) {
        return false;
      }
      event.preventDefault();
      switchToHistoryView();
      return true;
    }

    // Cmd/Ctrl+B：打开新建分支对话框（disabled_in_text_input）
    if (!event.shiftKey && (lowerKey === 'b' || event.code === 'KeyB')) {
      if (isTextInput || !canNewBranchNow) {
        return false;
      }
      event.preventDefault();
      openNewBranchDialog(null);
      return true;
    }

    // Cmd/Ctrl+Shift+B：打开检出引用对话框（disabled_in_text_input）
    if (event.shiftKey && (lowerKey === 'b' || event.code === 'KeyB')) {
      if (isTextInput || !canCheckoutBranchNow) {
        return false;
      }
      event.preventDefault();
      openCheckoutBranchDialog();
      return true;
    }

    // Cmd/Ctrl+Shift+L：执行远端 Pull（disabled_in_text_input，遵循当前仓策略）
    if (event.shiftKey && (lowerKey === 'l' || event.code === 'KeyL')) {
      if (isTextInput || !canPullNow) {
        return false;
      }
      event.preventDefault();
      void runSyncPull({ strategy: activePullStrategy }).catch(() => {});
      return true;
    }

    // Cmd/Ctrl+Shift+P：执行远端 Push（disabled_in_text_input，绝不自动升级为 Publish）
    if (event.shiftKey && (lowerKey === 'p' || event.code === 'KeyP')) {
      if (isTextInput || !canPushNow) {
        return false;
      }
      event.preventDefault();
      void runSyncPush().catch(() => {});
      return true;
    }

    const inCommitScope =
      activeView === 'working_copy' &&
      (scope === 'working_copy' || scope === 'composer');

    // Cmd/Ctrl+Shift+M：切换 Amend Last Commit（working_copy / composer 作用域）
    if (event.shiftKey && (lowerKey === 'm' || event.code === 'KeyM')) {
      if (!inCommitScope || !repoStore.hasRepo || isAnyOperationBusy) {
        return false;
      }
      event.preventDefault();
      void handleToggleAmendAction();
      return true;
    }

    // 仅改说明 Amend（无新增暂存变更）下放行 Cmd/Ctrl+Enter 提交与 Cmd/Ctrl+Shift+G AI 生成（严格校验基准就绪）
    const canMessageOnlyAmend =
      inCommitScope &&
      repoStore.hasRepo &&
      !repoStore.hasStagedChanges &&
      allowMessageOnlyAmendNow;

    if (canMessageOnlyAmend && !event.shiftKey && event.key === 'Enter') {
      if (isAnyOperationBusy || draftStore.amendBaselineLoading || !canCommitNow) {
        return false;
      }
      event.preventDefault();
      void handleCommitAction();
      return true;
    }

    if (canMessageOnlyAmend && event.shiftKey && (lowerKey === 'g' || event.code === 'KeyG')) {
      if (draftStore.amendBaselineLoading || !canAiGenerateNow) {
        return false;
      }
      const aiHandler = actionsStore.getHandler('composer.ai_generate');
      if (!aiHandler) {
        return false;
      }
      event.preventDefault();
      void Promise.resolve(aiHandler(buildActionContext(scope, isTextInput))).catch(() => {});
      return true;
    }

    return false;
  }

  function handleGlobalKeyDown(event: KeyboardEvent): void {
    if (event.defaultPrevented) {
      return;
    }
    // 模态面板、Clone 对话框或分支操作对话框打开期间由其内部接管输入、Enter 确认与 Escape 关闭
    if (
      openQuicklyOpen ||
      pendingCloneRequest !== null ||
      branchCreateDialogOpen ||
      branchOpDialog !== null
    ) {
      return;
    }
    const { scope, isTextInput } = syncFocusFromDom();
    const ctx = buildActionContext(scope, isTextInput);
    void actionsStore.handleKeyDown(event, ctx);
    if (event.defaultPrevented) {
      return;
    }
    // 统一经 ToolbarController 路由 11B/11C 快捷键（branch.new / branch.checkout / remote.fetch / remote.pull / remote.push 等），
    // 与原生菜单和工具栏按钮共用同一防双触发窗口、in-flight 互斥锁与文本输入保护策略。
    if (activeToolbarController !== null) {
      void activeToolbarController.handleKeyDown(event, {
        platform: keyboardPlatform,
        contextOverride: ctx,
      });
      return;
    }
    handleM11ShellShortcutFallback(event, scope, isTextInput);
  }

  /** 打开 Open Quickly 快速切换仓库模态面板（递增会话代次以隔离旧关闭/打开回调，R1-P2-02） */
  function openOpenQuicklyPanel(): void {
    openQuicklyGeneration += 1;
    openQuicklyOpen = true;
  }

  /** 关闭 Open Quickly 快速切换仓库模态面板（校验会话代次，避免迟到旧回调误关新打开面板，R1-P2-02） */
  function closeOpenQuicklyPanel(expectedGeneration?: number): void {
    if (
      expectedGeneration !== undefined &&
      expectedGeneration !== openQuicklyGeneration
    ) {
      return;
    }
    openQuicklyGeneration += 1;
    openQuicklyOpen = false;
  }

  /** 按需拉取当前活动仓库的引用树快照（带代数与请求序号防竞态、拒收降级占位树、并在恢复成功后解除分支恢复阻断） */
  async function loadRefsForActiveRepo(
    targetRepoId: string,
    expectedGen: number,
    options?: {
      invalidateHistoryOnRefChange?: boolean;
      snapshotOverride?: RepoSnapshot;
    },
  ): Promise<RefTreeSnapshot | null> {
    if (
      !isSameActiveRepoSession(targetRepoId, expectedGen) ||
      targetRepoId.trim().length === 0 ||
      (!isTauriRuntime() && getIpcTransportAdapter() === null)
    ) {
      return null;
    }
    const reqSeq = ++refsFetchSeq;
    try {
      const freshRefs = await repoListRefs({ repoId: targetRepoId });
      if (
        !isSameActiveRepoSession(targetRepoId, expectedGen) ||
        reqSeq !== refsFetchSeq ||
        freshRefs.repoId !== targetRepoId
      ) {
        return null;
      }
      const referenceSnap =
        options?.snapshotOverride && options.snapshotOverride.repoId === targetRepoId
          ? options.snapshotOverride
          : repoStore.snapshot?.repoId === targetRepoId
            ? repoStore.snapshot
            : null;
      const minExpectedVersion = Math.max(
        repoStore.stateVersion,
        referenceSnap?.stateVersion ?? 0,
      );
      // C-R1-P1-14：绝不允许降级占位树（含 Normal 仓零本地分支）覆盖已有有效引用树
      if (isEmptyPlaceholderRefTree(freshRefs, referenceSnap)) {
        return null;
      }
      // R2-P1-06 / C-R1-P1-13：拒绝迟到或落后于当前快照/已生效引用树版本的引用响应，绝不倒退 HEAD/上游状态
      if (
        minExpectedVersion > 0 &&
        freshRefs.stateVersion > 0 &&
        freshRefs.stateVersion < minExpectedVersion
      ) {
        return null;
      }
      if (
        referenceSnap !== null &&
        freshRefs.stateVersion === referenceSnap.stateVersion &&
        !isRefTreeConsistentWithSnapshot(referenceSnap, freshRefs)
      ) {
        return null;
      }
      if (
        repoRefs !== null &&
        repoRefs.repoId === targetRepoId &&
        freshRefs.stateVersion < repoRefs.stateVersion
      ) {
        return null;
      }
      const nextFingerprint = computeRefsFingerprint(freshRefs);
      const refsChanged =
        lastRepoRefsFingerprint !== null &&
        nextFingerprint !== lastRepoRefsFingerprint;
      lastRepoRefsFingerprint = nextFingerprint;
      repoRefs = freshRefs;

      // C-R1-P1-04：若该仓库处于写后刷新失败恢复阻断态，取得与最新快照一致的权威引用树后解除阻断
      if (
        targetRepoId in branchRecoveryRequiredByRepo &&
        (referenceSnap === null ||
          isRefTreeConsistentWithSnapshot(referenceSnap, freshRefs))
      ) {
        clearRepoNeedsRecovery(targetRepoId);
      }

      // R1-P2-05：同步远端引用与上游映射至 DraftStore，HEAD OID 不变时也能及时重验 Amend 已推送风险
      void draftStore.syncRepoRefs(freshRefs).catch(() => {});

      // R1-P1-15：同仓外部引用/远端分支/标签变化时定向刷新 CommitList（保留仍然有效的提交选择）
      if (refsChanged && options?.invalidateHistoryOnRefChange === true) {
        historyRefreshSeq += 1;
      }
      return freshRefs;
    } catch {
      // 引用树查询失败时保留既有有效引用或降级展示，不阻断主工作区或历史列表渲染
      return null;
    }
  }

  /** 将最新权威书签快照同步至主壳并清理外部窗口映射中已明确不可访问的陈旧记录（R1-P2-03） */
  function handleBookmarksSnapshotUpdated(nextSnapshot: BookmarkStoreSnapshot): void {
    bookmarksSnapshot = nextSnapshot;
    externalOpenWindowRegistry = pruneExternalRegistryWithBookmarks(
      externalOpenWindowRegistry,
      nextSnapshot,
    );
  }

  /** 记录后端返回的其他窗口仓库打开态映射（严格排除 ReservedConcurrent，并按窗口标签淘汰旧仓映射，R1-P2-03） */
  function recordWindowFocusMapping(response: WindowFocusResponse): void {
    externalOpenWindowRegistry = applyWindowFocusToExternalRegistry(
      externalOpenWindowRegistry,
      response,
      currentWindowLabel,
    );
  }

  /** 统一消费 OpenQuickly / Bookmarks / Toolbar 普通打开返回的聚焦/开窗结果：绝不串仓，仅当前窗归属且非并发保留位时切换快照 */
  function applyWindowFocusRepoResult(
    response: WindowFocusResponse,
    flags: {
      focusedExistingWindow: boolean;
      openedNewWindow: boolean;
      reservedConcurrent: boolean;
    },
  ): void {
    recordWindowFocusMapping(response);

    if (flags.reservedConcurrent || response.outcome === 'ReservedConcurrent') {
      activeShellNotice = `仓库正在窗口 ${response.windowLabel} 打开中，请稍候。`;
      return;
    }

    if (flags.focusedExistingWindow || response.outcome === 'FocusedExisting') {
      if (response.windowLabel.trim() === currentWindowLabel) {
        if (repoStore.activeRepoId !== response.repoId && response.snapshot !== null) {
          handleIncomingSnapshot(response.snapshot, { verifiedCurrentWindowOwner: true });
        }
        if (activeView === 'bookmarks') {
          switchToWorkingCopyView();
        }
        activeShellNotice = `当前窗口已打开该仓库：${response.canonicalWorktreePath}`;
      } else {
        activeShellNotice = `已聚焦已有仓库窗口 ${response.windowLabel}：${response.canonicalWorktreePath}`;
      }
      return;
    }

    if (
      response.windowLabel.trim() === currentWindowLabel &&
      response.snapshot !== null
    ) {
      handleIncomingSnapshot(response.snapshot, { verifiedCurrentWindowOwner: true });
      switchToWorkingCopyView();
      return;
    }

    if (flags.openedNewWindow || response.outcome === 'OpenedNew') {
      activeShellNotice = `已在窗口 ${response.windowLabel} 打开仓库：${response.canonicalWorktreePath}`;
    }
  }

  /** Toolbar 普通打开入口经 windowFocusOrOpenRepo 返回后的统一归属处理（5.3 节修复） */
  function handleToolbarWindowFocusResult(response: WindowFocusResponse): void {
    applyWindowFocusRepoResult(response, {
      focusedExistingWindow: response.outcome === 'FocusedExisting',
      openedNewWindow: response.outcome === 'OpenedNew',
      reservedConcurrent: response.outcome === 'ReservedConcurrent',
    });
  }

  /** OpenQuickly 选中并完成 windowFocusOrOpenRepo 后的主壳回调（按打开代次隔离旧回调并清理失败映射） */
  function handleOpenQuicklyRepoResult(
    result: OpenQuicklyOpenResult,
    expectedGeneration?: number,
  ): void {
    if (
      expectedGeneration !== undefined &&
      expectedGeneration !== openQuicklyGeneration
    ) {
      return;
    }
    if (!result.ok || result.response === null) {
      // 打开失败时若候选曾记录在外部窗口映射且非当前窗口仓，同步清理失效的「已打开」标记（R1-P2-03）
      const failedRepoId = result.candidate.repoId?.trim() ?? '';
      if (failedRepoId.length > 0 && failedRepoId !== repoStore.activeRepoId) {
        externalOpenWindowRegistry = removeRepoFromExternalWindowRegistry(
          externalOpenWindowRegistry,
          failedRepoId,
        );
      }
      return;
    }
    applyWindowFocusRepoResult(result.response, {
      focusedExistingWindow: result.focusedExistingWindow,
      openedNewWindow: result.openedNewWindow,
      reservedConcurrent: result.reservedConcurrent,
    });
  }

  /** Bookmarks 面板打开或聚焦仓库完成后的主壳回调（R1-P2-03：失败或保留位绝不计入已打开集合） */
  function handleBookmarksOpenRepoResult(result: BookmarksOpenRepoResult): void {
    if (!result.ok || result.response === null) {
      return;
    }
    applyWindowFocusRepoResult(result.response, {
      focusedExistingWindow: result.focusedExistingWindow,
      openedNewWindow: result.openedNewWindow,
      reservedConcurrent: result.reservedConcurrent,
    });
  }

  /** Bookmarks 面板初始化新本地仓库完成后的回调 */
  function handleBookmarksRepoInitialized(response: InitRepoResponse): void {
    activeShellNotice = `已初始化本地仓库：${response.worktreePath}（默认分支 ${response.defaultBranch}）`;
  }

  /** Bookmarks 面板或原生菜单 / 快捷键触发 Clone 仓库入口时的统一回调（进行中不重复覆盖重置） */
  function handleBookmarksRequestClone(request: BookmarksCloneRequest): void {
    if (activeCloneCloseCoordinator?.isActive()) {
      return;
    }
    if (pendingCloneRequest !== null) {
      return;
    }
    pendingCloneRequest = request;
    activeShellNotice = null;
  }

  /** 原生菜单 File → Clone Repository 与双端快捷键（Cmd+Shift+N / Ctrl+Shift+N）统一入口 */
  function openCloneDialogFromAction(): void {
    handleBookmarksRequestClone({
      folderId: null,
      suggestedTargetPath: null,
    });
  }

  /** 原生窗口关闭前协调在途 Clone：自动发起取消并等待终态；若产生需人工核查的保留路径则中止关窗 */
  async function coordinateInFlightCloneBeforeWindowClose(): Promise<boolean> {
    const coordinator = activeCloneCloseCoordinator;
    if (coordinator === null || !coordinator.isActive()) {
      return true;
    }
    const waitResult = await coordinator.cancelAndWaitForTerminal();
    if (
      waitResult.cleanupStatus === 'RetainedUncertain' ||
      waitResult.cleanupStatus === 'CleanupFailed'
    ) {
      activeShellNotice =
        waitResult.retainedTempPath !== null
          ? `克隆已取消，但临时目录保留在 ${waitResult.retainedTempPath}，已暂缓关闭窗口以便核查。`
          : '克隆已取消，但临时目录清理状态需人工核查，已暂缓关闭窗口。';
      return false;
    }
    return true;
  }

  /** 关闭 CloneDialog（取消或关闭时仅清理请求状态，保留当前 Bookmarks 视图与焦点，绝不打开仓库） */
  function handleCloneDialogClose(): void {
    pendingCloneRequest = null;
  }

  /**
   * CloneDialog 克隆成功回调：
   * - 关闭对话框；
   * - 优先复核打开目标路径返回的规范 repoId 与交付 repoId 严格一致，拒绝身份漂移的错位仓库；
   * - 仅在身份匹配后应用窗口结果，按需登记分组书签（失败明确提示而非静默吞错）并按单调序号刷新权威书签列表。
   */
  async function handleCloneDialogCloned(result: {
    repoId: string;
    worktreePath: string;
    folderId: string | null;
  }): Promise<void> {
    pendingCloneRequest = null;

    const worktreePath = result.worktreePath;
    if (worktreePath.trim().length === 0) {
      return;
    }

    const canDispatchIpc =
      isTauriRuntime() || getIpcTransportAdapter() !== null;
    if (!canDispatchIpc) {
      activeShellNotice = `已完成仓库克隆：${worktreePath}`;
      return;
    }

    const targetFolderId =
      typeof result.folderId === 'string' && result.folderId.trim().length > 0
        ? result.folderId.trim()
        : null;
    const myRefreshSeq = ++cloneBookmarksRefreshSeq;

    // 1. 先按交付路径执行打开/聚焦，保持 requestId 纯净语义，由后端已登记的物理交付上下文在原生开窗副作用前核验身份，同时保留前端兜底防线
    let openedResponse: WindowFocusResponse | null = null;
    try {
      const response = await windowFocusOrOpenRepo({
        path: worktreePath,
        preferredWindowLabel:
          repoStore.snapshot === null ? currentWindowLabel : null,
        requestId: nextOperationId('clone-open'),
      });
      if (!isShellMounted) {
        return;
      }
      if (response.repoId !== result.repoId) {
        activeShellNotice = `克隆已完成（预期仓库 ${result.repoId}），但目标路径打开时返回了不同仓库（${response.repoId}），已中止自动打开与书签分组登记以防误操作。`;
        return;
      }
      // RES-R1-P1-02：仅在实际打开或聚焦提交成功时登记书签分组；ReservedConcurrent 不得提前写入书签分组
      if (
        response.outcome === 'OpenedNew' ||
        response.outcome === 'FocusedExisting'
      ) {
        openedResponse = response;
      }
      applyWindowFocusRepoResult(response, {
        focusedExistingWindow: response.outcome === 'FocusedExisting',
        openedNewWindow: response.outcome === 'OpenedNew',
        reservedConcurrent: response.outcome === 'ReservedConcurrent',
      });
    } catch (err) {
      if (!isShellMounted) {
        return;
      }
      const normalized = sanitizeToolbarError(normalizeCommandError(err));
      const detailRecord =
        normalized.details !== null && typeof normalized.details === 'object'
          ? normalized.details
          : null;
      const driftReason =
        detailRecord !== null ? Reflect.get(detailRecord, 'reason') : null;
      const actualRepoId =
        detailRecord !== null ? Reflect.get(detailRecord, 'actualRepoId') : null;
      const physicalIdentityDrifted =
        detailRecord !== null
          ? Reflect.get(detailRecord, 'physicalIdentityDrifted') === true
          : false;
      if (driftReason === 'clone_delivery_repo_id_mismatch') {
        const actualLabel =
          typeof actualRepoId === 'string' && actualRepoId.length > 0
            ? actualRepoId
            : '未知仓库';
        activeShellNotice =
          physicalIdentityDrifted && actualLabel === result.repoId
            ? `克隆已完成（预期仓库 ${result.repoId}），但开窗前检测到目标路径底层物理目录已发生替换漂移（${actualLabel}），已中止原生开窗与书签分组登记以防误操作。`
            : `克隆已完成（预期仓库 ${result.repoId}），但开窗前检测到目标路径已漂移为不同仓库（${actualLabel}），已中止原生开窗与书签分组登记以防误操作。`;
        return;
      }
      activeShellNotice = `克隆已完成，但打开仓库失败 [${normalized.code}]：${normalized.message}`;
    }

    // 2. 后端 Completed 帧发出前已完成最近仓库登记；此处仅在身份确认未漂移时按需保存书签分组并刷新权威书签快照
    let updatedBookmarks: BookmarkStoreSnapshot | null = null;
    let folderSaveErrorMessage: string | null = null;
    if (openedResponse !== null && targetFolderId !== null) {
      try {
        updatedBookmarks = await bookmarksMutate({
          kind: 'addBookmark',
          name: deriveDefaultBookmarkName(worktreePath),
          worktreePath,
          folderId: targetFolderId,
        });
      } catch (err) {
        const normalized = sanitizeToolbarError(normalizeCommandError(err));
        folderSaveErrorMessage = `克隆已完成，但保存到指定书签分组失败 [${normalized.code}]：${normalized.message}`;
      }
    }
    if (updatedBookmarks === null) {
      try {
        updatedBookmarks = await bookmarksList();
      } catch {
        // 列表刷新失败时不覆盖已有打开状态
      }
    }
    if (!isShellMounted) {
      return;
    }
    if (updatedBookmarks !== null && myRefreshSeq === cloneBookmarksRefreshSeq) {
      handleBookmarksSnapshotUpdated(updatedBookmarks);
      externalBookmarksSnapshot = updatedBookmarks;
    }
    if (folderSaveErrorMessage !== null) {
      activeShellNotice = folderSaveErrorMessage;
    }
  }

  /** 单仓身份设置触发仓库恢复重扫：经由冻结 `repo_get_snapshot` 触发后端 `recover_snapshot` 并同步最新快照（RES-R1-P1-01） */
  async function handleRepoIdentityRecover(targetRepoId: string): Promise<void> {
    const recovered = await invokeCommand(IPC_COMMANDS.REPO_GET_SNAPSHOT, {
      repoId: targetRepoId,
    });
    if (!isShellMounted || repoStore.activeRepoId !== targetRepoId) {
      return;
    }
    handleIncomingSnapshot(recovered, { verifiedCurrentWindowOwner: true });
  }

  /** 单仓身份配置保存回调：仅展示轻量状态提示，绝不修改书签、布局或干扰 Working Copy 状态 */
  function handleRepoIdentitySaved(response: RepoIdentityUpdateResponse): void {
    if (
      repoStore.activeRepoId === null ||
      response.repoId !== repoStore.activeRepoId
    ) {
      return;
    }
    if (response.allSucceeded) {
      const label = activeRepoLabel ?? response.repoId;
      activeShellNotice = `已保存仓库「${label}」的本地 Git 身份配置。`;
      return;
    }
    const failedKeys = response.results
      .filter((item) => !item.succeeded)
      .map((item) => item.gitConfigKey);
    activeShellNotice =
      failedKeys.length > 0
        ? `仓库本地身份配置部分保存失败（${failedKeys.join('、')}），请查看设置面板逐项结果。`
        : '仓库本地身份配置存在部分失败项，请查看设置面板逐项结果。';
  }

  /** 切换至 Working Copy 视图并同步动作勾选态 */
  function switchToWorkingCopyView(): void {
    activeView = 'working_copy';
    activeShellNotice = null;
    actionsStore.setChecked('view.working_copy', true);
  }

  /** 切换至提交历史视图（可选按指定 Git 引用筛选），按需拉取当前仓库引用树 */
  function switchToHistoryView(targetRef?: string | null): void {
    const activeRepoId = repoStore.activeRepoId;
    if (activeRepoId === null) {
      activeShellNotice = '请先打开本地仓库再查看提交历史。';
      return;
    }
    activeView = 'history';
    activeShellNotice = null;
    if (targetRef !== undefined && targetRef !== historyRefName) {
      historyRefName = targetRef;
      selectedCommitOid = null;
    }
    actionsStore.setChecked('view.history', true);
    if (repoRefs === null || repoRefs.repoId !== activeRepoId) {
      void loadRefsForActiveRepo(activeRepoId, repoStore.selectionGeneration);
    }
  }

  /** 切换至 Bookmarks 书签管理视图 */
  function switchToBookmarksView(): void {
    activeView = 'bookmarks';
    activeShellNotice = null;
  }

  /** 将侧边栏选中的本地分支 / 远端分支 / 标签解析为后端可筛选的完整 Git 引用名（仅浏览历史，不触发检出） */
  function resolveSidebarItemRefName(
    item: SidebarSelectionItem,
    refs: RefTreeSnapshot | null,
  ): string | null {
    const rawName = item.fullName.trim();
    if (rawName.length === 0) {
      return null;
    }
    if (item.kind === 'branch') {
      const matched = refs?.localBranches.find(
        (entry) => entry.shortName === rawName || entry.fullName === rawName,
      );
      return matched?.fullName ?? (rawName.startsWith('refs/') ? rawName : `refs/heads/${rawName}`);
    }
    if (item.kind === 'remote_branch') {
      const matched = refs?.remoteBranches.find(
        (entry) => entry.shortName === rawName || entry.fullName === rawName,
      );
      return matched?.fullName ?? (rawName.startsWith('refs/') ? rawName : `refs/remotes/${rawName}`);
    }
    if (item.kind === 'tag') {
      const matched = refs?.tags.find(
        (entry) => entry.shortName === rawName || entry.fullName === rawName,
      );
      return matched?.fullName ?? (rawName.startsWith('refs/') ? rawName : `refs/tags/${rawName}`);
    }
    return null;
  }

  function handleSelectHistoryCommit(entry: CommitSummaryEntry | null): void {
    selectedCommitOid = entry?.oid ?? null;
  }

  function handleHistoryRefChange(nextRef: string | null): void {
    historyRefName = nextRef;
    selectedCommitOid = null;
  }

  /** 消费 Composer Amend 模式切换结果并同步动作勾选态与错误反馈 */
  function handleComposerAmendChange(result: AmendToggleResult): void {
    actionsStore.setChecked('repo.amend_toggle', draftStore.amend);
    if (!result.stale && result.error !== null) {
      const sanitized = sanitizeToolbarError(result.error);
      activeShellNotice = `加载 Amend 基准失败 [${sanitized.code}]：${sanitized.message}`;
    }
  }

  /** 通过快捷键或原生菜单切换 Amend Last Commit 模式 */
  async function handleToggleAmendAction(): Promise<void> {
    const snap = repoStore.snapshot;
    if (!snap || isAnyOperationBusy || draftStore.submitting) {
      return;
    }
    if (draftStore.repoId !== snap.repoId) {
      draftStore.syncRepoSnapshot(snap);
    } else {
      draftStore.syncRepoMetadata(snap);
    }
    if (!draftStore.amend && !draftStore.canAmendCurrentRepo) {
      if (draftStore.amendDisabledReason) {
        activeShellNotice = draftStore.amendDisabledReason;
      }
      actionsStore.setChecked('repo.amend_toggle', false);
      return;
    }
    const result = await draftStore.toggleAmend();
    handleComposerAmendChange(result);
  }

  /** 提交成功后统一刷新仓库快照、Amend 勾选态、引用树与历史列表（保留仍有效的历史选择并同步远端风险） */
  function handleCommitSuccess(committedSnap: RepoSnapshot): void {
    handleIncomingSnapshot(committedSnap, { verifiedCurrentWindowOwner: true });
    actionsStore.setChecked('repo.amend_toggle', draftStore.amend);
    historyRefreshSeq += 1;
    void loadRefsForActiveRepo(
      committedSnap.repoId,
      repoStore.selectionGeneration,
      { invalidateHistoryOnRefChange: false },
    );
  }

  /** 统一执行主壳提交动作（R1-P1-01：严格拒绝空基准或与当前 repo/HEAD 不匹配或未确认漂移目标的 Amend 提交） */
  async function handleCommitAction(): Promise<void> {
    const snap = repoStore.snapshot;
    if (
      !snap ||
      isAnyOperationBusy ||
      draftStore.submitting ||
      draftStore.amendBaselineLoading ||
      draftStore.repoId !== snap.repoId ||
      draftStore.subject.trim().length === 0
    ) {
      return;
    }
    if (draftStore.amend && !draftStore.isAmendBaselineReadyFor(snap)) {
      activeShellNotice =
        draftStore.amendNotReadyReason ??
        'Amend 基准尚未就绪或 HEAD 已变化，请重新确认目标后再提交。';
      return;
    }
    if (!isRepoCommitReady(draftStore, snap)) {
      return;
    }
    const res = await draftStore.commit(
      {
        repoId: snap.repoId,
        stateVersion: snap.stateVersion,
        indexVersion: snap.indexVersion,
        expectedHeadOid: snap.headOid,
      },
      executeRepoCommit,
      {
        refreshSnapshot: rescanRepoSnapshot,
        onSnapshotRefreshed: handleIncomingSnapshot,
      },
    );
    if (res.ok && res.snapshot !== null) {
      handleCommitSuccess(res.snapshot);
    }
  }

  /**
   * 壳级后端操作取消封装（P2-02）：
   * 拒绝或异常时统一返回 `false`，成功发出取消请求返回 `true`，与 Sync.svelte / Push.svelte 取消失败回执严格对齐。
   */
  async function requestCancelBackendOperation(
    operationId: string,
    repoId: string | null = null,
  ): Promise<{ ok: boolean; error: CommandError | null }> {
    try {
      const result: unknown = await invokeCancelBackendOperation(operationId, repoId);
      if (result === false) {
        return { ok: false, error: null };
      }
      return { ok: true, error: null };
    } catch (err) {
      return {
        ok: false,
        error: sanitizeToolbarError(normalizeCommandError(err)),
      };
    }
  }

  /**
   * 取消当前进行中的远端同步操作（R1-P1-03 / C-R1-P1-09 / P2-02）：
   * 经既有 `operation.cancel:<operationId>` 通知后端取消；按仓库隔离定位目标操作，
   * 绝不提前伪造已取消终态，拒绝或异常时复位 `cancelling` 并明确返回 `false`。
   */
  async function cancelActiveSyncOperation(
    requestedOperationId?: string | null,
    explicitRepoId?: string | null,
  ): Promise<boolean> {
    const targetRepoId = explicitRepoId ?? repoStore.activeRepoId;
    if (targetRepoId === null) {
      return false;
    }
    const currentSync = syncActivityByRepo[targetRepoId];
    if (!currentSync || !currentSync.active || currentSync.operationId === null || currentSync.cancelling) {
      return false;
    }
    const targetOpId = currentSync.operationId;
    if (
      typeof requestedOperationId === 'string' &&
      requestedOperationId.trim().length > 0 &&
      requestedOperationId.trim() !== targetOpId
    ) {
      return false;
    }
    const taskBinding = activeSyncTaskIdByRepo.get(targetRepoId);
    const targetTaskId =
      taskBinding !== undefined && taskBinding.operationId === targetOpId
        ? taskBinding.taskId
        : null;

    updateRepoSyncActivity(targetRepoId, (prev) =>
      prev.operationId === targetOpId
        ? {
            ...prev,
            cancelling: true,
            phase: 'Cancelling',
            message: '正在取消远端同步操作，等待底层退出与状态重扫...',
          }
        : prev,
    );
    if (targetTaskId !== null) {
      activityController.updateProgress(targetTaskId, {
        phase: 'cancelling',
        message: '正在请求取消远端同步操作...',
      });
    }

    const cancelResult = await requestCancelBackendOperation(targetOpId, targetRepoId);
    if (cancelResult.ok) {
      return true;
    }

    const normalized = cancelResult.error ?? {
      code: 'Internal',
      message: '取消远端同步请求未能生效，请重试。',
      retryable: true,
      details: null,
    };
    updateRepoSyncActivity(targetRepoId, (prev) =>
      prev.operationId === targetOpId
        ? {
            ...prev,
            cancelling: false,
            lastError: normalized,
          }
        : prev,
    );
    if (targetTaskId !== null) {
      activityController.appendOutput(targetTaskId, {
        stream: 'stderr',
        text: `取消同步请求失败 [${normalized.code}]：${normalized.message}`,
      });
    }
    return false;
  }

  /**
   * 将同步或分支写操作返回的 `(snapshot, refs)` 作为同一事务结果消费（修复 R2-P1-06 & C-R1-P1-14）：
   * 校验挂载态、仓库 ID、会话代次与单调状态版本；当 `repoStore.applySnapshot()` 拒绝旧快照、
   * 响应标记 `refreshFailed === true` 或检测到降级占位树时，绝不覆盖已有有效 `repoRefs` 且绝不传空列表给 `draftStore.syncRepoRefs()`。
   */
  function applyTransactionalRepoAndRefs(params: {
    targetRepoId: string;
    capturedGen: number;
    snapshot: RepoSnapshot;
    refs: RefTreeSnapshot;
    refreshFailed?: boolean;
    invalidateHistory?: boolean;
  }): { snapshotApplied: boolean; refsApplied: boolean } {
    const { targetRepoId, capturedGen, snapshot, refs } = params;
    const hasRefreshFailure = params.refreshFailed === true;
    if (
      !isSameActiveRepoSession(targetRepoId, capturedGen) ||
      snapshot.repoId !== targetRepoId
    ) {
      return { snapshotApplied: false, refsApplied: false };
    }

    const reloadToken =
      !hasRefreshFailure &&
      snapshot.stateVersion === repoStore.stateVersion &&
      snapshot.indexVersion === repoStore.indexVersion
        ? repoStore.issueReloadToken(targetRepoId)
        : undefined;

    const snapshotApplied = repoStore.applySnapshot(snapshot, {
      generation: capturedGen,
      reloadToken,
    });
    if (!snapshotApplied) {
      return { snapshotApplied: false, refsApplied: false };
    }

    const refsAcceptable = shouldAcceptTransactionalRefs({
      snapshotApplied,
      expectedRepoId: targetRepoId,
      incomingSnapshot: snapshot,
      incomingRefs: refs,
      currentRefs: repoRefs,
      refreshFailed: hasRefreshFailure,
    });

    // 若本次未接收降级占位 refs 且调用方已触发刷新失败补偿链路，则跳过重复并发重载
    syncStoresAfterSnapshotApplied(snapshot, false, {
      skipRefsReload: refsAcceptable || hasRefreshFailure,
    });

    if (refsAcceptable) {
      lastRepoRefsFingerprint = computeRefsFingerprint(refs);
      repoRefs = refs;
      void draftStore.syncRepoRefs(refs).catch(() => {});
      if (targetRepoId in branchRecoveryRequiredByRepo) {
        clearRepoNeedsRecovery(targetRepoId);
      }
    }

    if (params.invalidateHistory !== false) {
      historyRefreshSeq += 1;
    }

    return { snapshotApplied: true, refsApplied: refsAcceptable };
  }

  /** 按 (repoId, branchName, headOid) 设置或清除非快进拒推状态（P2-03） */
  function setRepoNonFastForwardState(
    repoId: string,
    rejected: boolean,
    detail: string | null = null,
    sourceContext?: { branchName?: string | null; headOid?: string | null },
  ): void {
    if (!rejected) {
      if (!(repoId in nffNoticeByRepoId)) {
        return;
      }
      const next = { ...nffNoticeByRepoId };
      delete next[repoId];
      nffNoticeByRepoId = next;
      return;
    }
    const snap = repoStore.snapshot?.repoId === repoId ? repoStore.snapshot : null;
    nffNoticeByRepoId = {
      ...nffNoticeByRepoId,
      [repoId]: {
        repoId,
        branchName:
          sourceContext?.branchName !== undefined
            ? sourceContext.branchName
            : (snap?.headBranch ?? null),
        headOid:
          sourceContext?.headOid !== undefined
            ? sourceContext.headOid
            : (snap?.headOid ?? null),
        rejected: true,
        detail,
      },
    };
  }

  /**
   * 生产远程同步统一执行入口（11B/11C R2 收口：P0-03 / P1-01 / P1-08 / P1-09 / P1-13 / P1-14 / P1-15 / P2-02 / P2-03 / P2-04）：
   * - 普通 Fetch 严格默认 `prune: false`（遵循用户 Git 配置）；
   * - 普通 Pull 保留 `remoteName: null, branchName: null` 无参上游解析，完整尊重异名跟踪分支；
   * - 普通 Push 未经用户明确选定远端时传 `remoteName: null`，与菜单 Push 完全一致；Detached HEAD 提前拦截并给出说明；
   * - Push/Publish 写前再次核验当前快照与 refs 一致性，不一致时禁止推导 `publish: true`；
   * - 忙碌状态按 `repoId` 隔离，每一次 `await` 恢复后重验仓库与代次，切仓迟到结果绝不污染新仓；
   * - 冲突接管严格先 `switchToWorkingCopyView()` 再设置 `activeShellNotice`，避免清空通知。
   */
  async function executeSyncOperation(
    kind: SyncOperationKind,
    options?: {
      remoteName?: string | null;
      explicitRemote?: boolean;
      branchName?: string | null;
      prune?: boolean;
      strategy?: PullStrategy;
      setUpstream?: boolean;
      publish?: boolean;
    },
  ): Promise<SyncOperationResponse | null> {
    const snap = repoStore.snapshot;
    if (!snap || isRepoBusyNow(snap.repoId) || isAnyOperationBusy) {
      return null;
    }

    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const verifiedRefsConsistent = isRefTreeConsistentWithSnapshot(
      snap,
      activeRepoRefs,
    );
    const verifiedUpstreamStatus = deriveRepoUpstreamStatus(
      snap,
      activeRepoRefs,
      draftStore.amendBaseline,
    );

    if (kind === 'pull') {
      if (snap.operationKind !== 'None' || snap.conflictCount > 0) {
        switchToWorkingCopyView();
        activeShellNotice = `当前仓库处于 ${snap.operationKind} 状态（${snap.conflictCount} 处冲突），请先通过状态横幅解决冲突或中止流程后再执行 Pull。`;
        return null;
      }
      if (snap.headKind === 'Detached') {
        activeShellNotice = '当前处于分离头（Detached HEAD）状态，无法直接执行 Pull。';
        return null;
      }
      if (
        verifiedUpstreamStatus !== 'configured' &&
        !options?.remoteName &&
        !options?.branchName
      ) {
        activeShellNotice =
          verifiedUpstreamStatus === 'unknown'
            ? '正在确认上游跟踪分支状态，暂不可执行 Pull。'
            : '当前分支尚未配置上游远端跟踪分支，请先点击 Publish 发布或指定远端分支后再 Pull。';
        return null;
      }
    }

    if (kind === 'push') {
      if (snap.headKind === 'Unborn' || snap.headOid === null) {
        activeShellNotice = '当前仓库尚无提交（Unborn HEAD），无法执行 Push。';
        return null;
      }
      // P2-04：Detached HEAD 下无显式源分支禁止普通 Push 并给出清晰中文说明
      if (
        snap.headKind === 'Detached' &&
        (!options?.branchName || options.branchName.trim().length === 0)
      ) {
        activeShellNotice =
          '当前处于分离头（Detached HEAD）状态，无法直接执行普通 Push，请先创建或切换到本地分支后再推送。';
        return null;
      }
      // C-R1-P1-13：发起 Publish 写前再次核验当前快照与 refs 事务一致，禁止过期 refs 诱导错误 Publish
      if (
        options?.publish === true &&
        (!verifiedRefsConsistent || verifiedUpstreamStatus !== 'none')
      ) {
        activeShellNotice =
          '当前引用树尚未与仓库快照同步，已阻止自动 Publish，正在刷新引用状态，请稍候重试。';
        void loadRefsForActiveRepo(targetRepoId, capturedGen, {
          invalidateHistoryOnRefChange: false,
        });
        return null;
      }
    }

    const operationId = nextOperationId(`sync-${kind}`);

    // C-R1-P1-13 严格三态与一致性门控：仅当快照与 refs 一致、明确无上游 ('none')、正常分支且显式请求 publish 时才执行 Publish
    const canExplicitPublish =
      verifiedRefsConsistent &&
      verifiedUpstreamStatus === 'none' &&
      snap.headKind === 'Normal' &&
      snap.headBranch !== null &&
      snap.headBranch.trim().length > 0;
    const shouldPublish =
      kind === 'push' && options?.publish === true && canExplicitPublish;
    const shouldSetUpstream =
      kind === 'push'
        ? options?.setUpstream !== undefined
          ? options.setUpstream && (shouldPublish || canExplicitPublish)
          : shouldPublish
        : false;
    const effectivePullStrategy: PullStrategy =
      options?.strategy ?? activePullStrategy;

    const titleMap: Record<SyncOperationKind, string> = {
      fetch: 'Git Fetch',
      pull:
        effectivePullStrategy === 'rebase'
          ? 'Git Pull (Rebase)'
          : 'Git Pull (Merge)',
      push: shouldPublish ? 'Git Push (Publish)' : 'Git Push',
    };
    const initialPhaseMap: Record<SyncOperationKind, string> = {
      fetch: 'Fetching',
      pull: 'Pulling',
      push: 'Pushing',
    };

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: titleMap[kind],
      operationType: `sync_${kind}`,
      cancellable: true,
      backendCancellable: true,
      phase: initialPhaseMap[kind],
      onCancel: async () => {
        const accepted = await cancelActiveSyncOperation(operationId, targetRepoId);
        if (!accepted) {
          const latestErr = syncActivityByRepo[targetRepoId]?.lastError;
          if (latestErr !== null && latestErr !== undefined) {
            throw latestErr;
          }
          throw {
            code: 'Internal',
            message: '取消远端同步请求未能生效，请重试。',
            retryable: true,
            details: null,
          } satisfies CommandError;
        }
      },
      select: true,
    });

    activeSyncTaskIdByRepo.set(targetRepoId, {
      operationId,
      taskId: task.taskId,
    });
    updateRepoSyncActivity(targetRepoId, () => ({
      active: true,
      operationId,
      repoId: targetRepoId,
      kind,
      phase: initialPhaseMap[kind],
      percent: null,
      message: null,
      authWaiting: false,
      authPromptHint: null,
      cancelling: false,
      refreshFailed: false,
      refreshError: null,
      lastError: null,
      lastNotice: null,
    }));

    if (kind === 'push' || kind === 'pull') {
      setRepoNonFastForwardState(targetRepoId, false);
    }

    let channel: OperationIpcChannel<SyncStreamFrame> | null = null;
    setInFlightSyncOp(targetRepoId, operationId);
    try {
      // R2-P2-01：将事件通道初始化与清理绑定纳入同一 try/catch/finally，避免通道初始化抛错残留永久忙碌态
      channel = await createOperationIpcChannel<SyncStreamFrame>(
        operationId,
        (frame) => {
          if (frame.operationId !== operationId) {
            return;
          }
          switch (frame.kind) {
            case 'progress': {
              const waiting = isSyncAuthWaitingPhaseName(frame.phase);
              const safeMsg =
                frame.message !== null ? redactActivityText(frame.message) : null;
              updateRepoSyncActivity(targetRepoId, (prev) =>
                prev.operationId === operationId
                  ? {
                      ...prev,
                      phase: frame.phase,
                      percent: frame.percent,
                      message: safeMsg,
                      authWaiting: waiting,
                      authPromptHint: waiting
                        ? (safeMsg ?? '正在等待系统凭据助手或 SSH 交互认证完成...')
                        : null,
                    }
                  : prev,
              );
              activityController.updateProgress(task.taskId, {
                phase: frame.phase,
                percent: frame.percent,
                message: safeMsg,
                seq: frame.seq,
              });
              break;
            }
            case 'authWaiting': {
              const safeHint = redactActivityText(
                frame.promptHint && frame.promptHint.trim().length > 0
                  ? frame.promptHint
                  : '正在等待系统凭据助手或 SSH 交互认证完成...',
              );
              updateRepoSyncActivity(targetRepoId, (prev) =>
                prev.operationId === operationId
                  ? {
                      ...prev,
                      phase: 'AuthWaiting',
                      authWaiting: true,
                      authPromptHint: safeHint,
                      message: safeHint,
                    }
                  : prev,
              );
              activityController.updateProgress(task.taskId, {
                phase: 'AuthWaiting',
                message: safeHint,
                seq: frame.seq,
              });
              break;
            }
            case 'completed': {
              updateRepoSyncActivity(targetRepoId, (prev) =>
                prev.operationId === operationId
                  ? {
                      ...prev,
                      phase: 'Completed',
                      percent: 100,
                      authWaiting: false,
                      authPromptHint: null,
                    }
                  : prev,
              );
              break;
            }
            case 'failed': {
              const safeErr = sanitizeToolbarError(frame.error);
              updateRepoSyncActivity(targetRepoId, (prev) =>
                prev.operationId === operationId
                  ? {
                      ...prev,
                      authWaiting: false,
                      authPromptHint: null,
                      lastError: safeErr,
                    }
                  : prev,
              );
              break;
            }
            case 'cancelled': {
              updateRepoSyncActivity(targetRepoId, (prev) =>
                prev.operationId === operationId
                  ? {
                      ...prev,
                      phase: 'Cancelled',
                      authWaiting: false,
                      authPromptHint: null,
                    }
                  : prev,
              );
              break;
            }
          }
        },
      );
      activeSyncChannelByRepo.set(targetRepoId, { operationId, channel });
      const boundChannel = channel;
      activityController.bindTaskCleanup(task.taskId, () => {
        boundChannel.close();
      });

      let response: SyncOperationResponse;
      if (kind === 'fetch') {
        response = await repoFetch(
          {
            repoId: targetRepoId,
            remoteName: options?.remoteName ?? null,
            // R2-P0-01：普通 Fetch 严禁默认强制 prune: true，遵循用户 Git 配置
            prune: options?.prune === true,
            authMode: 'foregroundInteractive',
            operationId,
            expectedStateVersion: snap.stateVersion,
          },
          channel,
        );
      } else if (kind === 'pull') {
        response = await repoPull(
          {
            repoId: targetRepoId,
            // C-R1-P1-01：普通 Pull 保留无参上游解析，仅用户显式选定目标时才传远端与分支名
            remoteName: options?.remoteName ?? null,
            branchName: options?.branchName ?? null,
            strategy: effectivePullStrategy,
            authMode: 'foregroundInteractive',
            operationId,
            expectedStateVersion: snap.stateVersion,
          },
          channel,
        );
      } else {
        // C-R1-P0-03：普通 Push 未经用户显式选定远端时必须传 remoteName: null，交由后端按 pushRemote/pushDefault/remote 解析
        const effectivePushRemote =
          options?.explicitRemote === true ? (options.remoteName ?? null) : null;
        response = await repoPush(
          {
            repoId: targetRepoId,
            remoteName: effectivePushRemote,
            branchName: shouldPublish
              ? (options?.branchName ?? snap.headBranch)
              : (options?.branchName ?? null),
            setUpstream: shouldSetUpstream,
            publish: shouldPublish,
            authMode: 'foregroundInteractive',
            operationId,
            expectedStateVersion: snap.stateVersion,
          },
          channel,
        );
      }

      const safeDiagnostic = redactActivityText(response.diagnosticOutput ?? '').trim();
      if (safeDiagnostic.length > 0) {
        activityController.appendOutput(task.taskId, {
          stream: 'stdout',
          text: safeDiagnostic,
        });
      }

      const hasRefreshFailure = response.refreshFailed === true;
      const safeRefreshError =
        typeof response.refreshError === 'string' && response.refreshError.trim().length > 0
          ? redactActivityText(response.refreshError.trim())
          : null;

      // R2-P1-03 & C-R1-P1-15：先裁定业务终态（非快进拒推 / 本次同步冲突 / 成功），再叠加刷新失败告警
      const outcome = classifySyncOperationOutcome({
        kind,
        title: titleMap[kind],
        response,
        safeRefreshError,
      });

      // P2-03：Pull 成功时立即清除该仓的非快进拒推标记
      if (kind === 'pull' && outcome.businessOutcome === 'success') {
        setRepoNonFastForwardState(targetRepoId, false);
      }

      // C-R1-P1-09：在 await 返回后实时重验当前活跃仓与代次，切仓后迟到结果绝不接管新仓视图或写通知
      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        // R2-P1-06 & C-R1-P1-14：快照与引用树作为同一事务结果消费，刷新失败占位树绝不覆盖有效引用
        applyTransactionalRepoAndRefs({
          targetRepoId,
          capturedGen,
          snapshot: response.snapshot,
          refs: response.refs,
          refreshFailed: hasRefreshFailure,
          invalidateHistory: true,
        });

        if (outcome.businessOutcome === 'rejected_non_fast_forward') {
          setRepoNonFastForwardState(
            targetRepoId,
            true,
            safeDiagnostic.length > 0 ? safeDiagnostic : null,
            {
              branchName: response.snapshot.headBranch,
              headOid: response.snapshot.headOid,
            },
          );
          activeShellNotice = outcome.noticeText;
          activityController.appendOutput(task.taskId, {
            stream: 'stderr',
            text: outcome.noticeText,
          });
        } else if (outcome.shouldSwitchToWorkingCopy) {
          // C-R1-P1-15：Pull 产生冲突时必须先切回 Working Copy，再设置 activeShellNotice，避免切视图清空冲突通知
          switchToWorkingCopyView();
          activeShellNotice = outcome.noticeText;
          activityController.appendOutput(task.taskId, {
            stream: 'stderr',
            text: outcome.noticeText,
          });
        } else {
          activeShellNotice = outcome.noticeText;
        }

        if (hasRefreshFailure) {
          activityController.appendOutput(task.taskId, {
            stream: 'stderr',
            text:
              safeRefreshError !== null
                ? `写后状态刷新失败（${safeRefreshError}），正在尝试补偿刷新。`
                : '写后状态刷新失败，正在尝试补偿刷新。',
          });
          void rescanRepoSnapshot(targetRepoId).catch(() => {});
          void loadRefsForActiveRepo(targetRepoId, capturedGen, {
            invalidateHistoryOnRefChange: true,
          });
        }
      }

      if (outcome.markActivityAsFailed) {
        const failErr: CommandError = {
          code:
            outcome.businessOutcome === 'conflict'
              ? 'RepoConflict'
              : 'GitCliFailed',
          message: outcome.activityMessage,
          retryable: false,
          details: {
            reason: outcome.businessOutcome,
            refreshFailed: hasRefreshFailure,
          },
        };
        activityController.failTask(task.taskId, failErr);
      } else {
        activityController.completeTask(task.taskId, {
          message: outcome.activityMessage,
        });
      }

      updateRepoSyncActivity(targetRepoId, (prev) =>
        prev.operationId === operationId || prev.operationId === null
          ? {
              ...createIdleSyncActivityState(),
              repoId: targetRepoId,
              kind,
              refreshFailed: hasRefreshFailure,
              refreshError: safeRefreshError,
              lastNotice: outcome.activityMessage,
            }
          : prev,
      );
      return response;
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));

      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 重扫失败不阻断已取消终态收口
          }
          // C-R1-P1-09：await rescanRepoSnapshot 恢复后再次校验仓库与代次，绝不向新仓写通知或触发加载
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            void loadRefsForActiveRepo(targetRepoId, capturedGen, {
              invalidateHistoryOnRefChange: true,
            });
            activeShellNotice = `${titleMap[kind]} 已取消。`;
          }
        }
        activityController.markCancelled(task.taskId, {
          message: `${titleMap[kind]} 已取消`,
          stateVersion: rescannedVersion,
        });
        updateRepoSyncActivity(targetRepoId, (prev) =>
          prev.operationId === operationId || prev.operationId === null
            ? {
                ...createIdleSyncActivityState(),
                repoId: targetRepoId,
                kind,
                lastNotice: `${titleMap[kind]} 已取消`,
              }
            : prev,
        );
        return null;
      }

      // 识别 R1-P1-09 进程树退出未确认错误，绝不伪装成已取消或完成
      const isExitUnconfirmed =
        normalized.details !== null &&
        typeof normalized.details === 'object' &&
        Reflect.get(normalized.details, 'reason') === 'process_exit_unconfirmed';

      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.setError(normalized);
        activeShellNotice = isExitUnconfirmed
          ? `${titleMap[kind]} 进程树退出尚未确认 [${normalized.code}]：${normalized.message}`
          : `${titleMap[kind]} 失败 [${normalized.code}]：${normalized.message}`;
      }
      activityController.failTask(task.taskId, normalized);
      updateRepoSyncActivity(targetRepoId, (prev) =>
        prev.operationId === operationId || prev.operationId === null
          ? {
              ...createIdleSyncActivityState(),
              repoId: targetRepoId,
              kind,
              lastError: normalized,
            }
          : prev,
      );
      throw normalized;
    } finally {
      channel?.close();
      const recordedChannel = activeSyncChannelByRepo.get(targetRepoId);
      if (recordedChannel !== undefined && recordedChannel.operationId === operationId) {
        activeSyncChannelByRepo.delete(targetRepoId);
      }
      const recordedTask = activeSyncTaskIdByRepo.get(targetRepoId);
      if (recordedTask !== undefined && recordedTask.operationId === operationId) {
        activeSyncTaskIdByRepo.delete(targetRepoId);
      }
      updateRepoSyncActivity(targetRepoId, (prev) =>
        prev.operationId === operationId
          ? {
              ...prev,
              active: false,
              operationId: null,
              cancelling: false,
              authWaiting: false,
              authPromptHint: null,
            }
          : prev,
      );
      clearInFlightSyncOp(targetRepoId, operationId);
    }
  }

  /** 执行远端 Fetch（供工具栏 Sync 控件、原生菜单与快捷键同源调用；默认 prune: false，修复 R2-P0-01） */
  async function runSyncFetch(options?: {
    remoteName?: string | null;
    prune?: boolean;
  }): Promise<SyncOperationResponse | null> {
    return await executeSyncOperation('fetch', {
      remoteName: options?.remoteName ?? null,
      prune: options?.prune === true,
    });
  }

  /** 执行远端 Pull（供工具栏 Sync 控件、原生菜单与快捷键同源调用，默认保留无参上游解析并沿用当前仓库所选策略） */
  async function runSyncPull(options?: {
    remoteName?: string | null;
    branchName?: string | null;
    strategy?: PullStrategy;
  }): Promise<SyncOperationResponse | null> {
    return await executeSyncOperation('pull', {
      remoteName: options?.remoteName ?? null,
      branchName: options?.branchName ?? null,
      strategy: options?.strategy ?? activePullStrategy,
    });
  }

  /** 执行远端 Push / 显式 Publish（普通调用传 remoteName: null 且绝不自动升级为 Publish，修复 C-R1-P0-03 & P1-13） */
  async function runSyncPush(options?: {
    remoteName?: string | null;
    explicitRemote?: boolean;
    branchName?: string | null;
    setUpstream?: boolean;
    publish?: boolean;
  }): Promise<SyncOperationResponse | null> {
    return await executeSyncOperation('push', {
      remoteName: options?.explicitRemote === true ? (options.remoteName ?? null) : null,
      explicitRemote: options?.explicitRemote === true,
      branchName: options?.branchName ?? null,
      setUpstream: options?.setUpstream,
      publish: options?.publish === true,
    });
  }

  /** 切换当前仓库的 Pull 整合策略（按 repoId 独立持久化在内存中，切仓互不干扰） */
  function handlePullStrategyChange(strategy: PullStrategy): void {
    const repoId = repoStore.activeRepoId;
    if (repoId === null) {
      return;
    }
    pullStrategyByRepoId = {
      ...pullStrategyByRepoId,
      [repoId]: strategy,
    };
  }

  /** 关闭当前仓库的同步错误或非快进拒推横幅 */
  function handleDismissSyncError(): void {
    const repoId = repoStore.activeRepoId;
    if (repoId !== null) {
      setRepoNonFastForwardState(repoId, false);
      updateRepoSyncActivity(repoId, (prev) => ({
        ...prev,
        lastError: null,
      }));
    }
  }

  /** 非快进拒推提示内点击「先 Pull 整合」的快捷入口 */
  async function handleRequestPullAfterNff(): Promise<void> {
    const repoId = repoStore.activeRepoId;
    if (repoId !== null) {
      setRepoNonFastForwardState(repoId, false);
    }
    await runSyncPull({ strategy: activePullStrategy }).catch(() => {});
  }

  /** Sync.svelte Fetch 按钮触发回调（严格透传 payload.prune === false） */
  async function handleToolbarSyncFetch(
    payload: SyncFetchTriggerPayload,
  ): Promise<SyncOperationResponse | null> {
    return await runSyncFetch({
      remoteName: payload.remoteName,
      prune: payload.prune,
    });
  }

  /** Sync.svelte Pull 按钮触发回调（C-R1-P1-01：普通 Pull 保持 remoteName/branchName 为 null 尊重异名上游，仅显式选定时才传目标） */
  async function handleToolbarSyncPull(
    payload: SyncPullTriggerPayload,
  ): Promise<SyncOperationResponse | null> {
    handlePullStrategyChange(payload.strategy);
    return await runSyncPull({
      remoteName: payload.remoteName ?? null,
      branchName: payload.branchName ?? null,
      strategy: payload.strategy,
    });
  }

  /** Push.svelte Push / 显式 Publish 按钮触发回调（C-R1-P0-03：普通 Push 恒传 remoteName: null，绝不从上游推导覆盖） */
  async function handleToolbarSyncPush(
    payload: PushTriggerPayload,
  ): Promise<SyncOperationResponse | null> {
    return await runSyncPush({
      remoteName: null,
      explicitRemote: false,
      branchName: payload.publish ? (payload.branchName ?? null) : null,
      setUpstream: payload.setUpstream,
      publish: payload.publish,
    });
  }

  // ==========================================================================
  // 11C 分支写操作统一执行与对话框协同（Create / Rename / Delete / Checkout / Merge / Rebase）
  // ==========================================================================

  /**
   * 统一处理分支写操作的「实际已写入成功但后续状态刷新/Hook 失败」语义（C-R1-P1-04）：
   * - `writeSucceeded && needsRecovery`：按仓库登记恢复阻断（阻止重复分支写入直到手动/恢复刷新成功）、关闭弹窗并明确提示；
   * - `writeSucceeded && hookFailed`（如 `post-checkout` 非零退出但 HEAD 已切换）：关闭弹窗、立即刷新快照与 refs 并明确提示实际已写入成功但 Hook 失败；
   * 返回 `true` 表示已按部分成功收口，调用方不再伪装成普通未写入失败。
   */
  function handleBranchWritePartialOutcomeError(params: {
    targetRepoId: string;
    capturedGen: number;
    taskId: string;
    actionLabel: string;
    error: CommandError;
  }): boolean {
    const partial = parseBranchWritePartialOutcome(params.error);
    if (!partial.writeSucceeded) {
      return false;
    }

    if (partial.needsRecovery) {
      const recoveryNotice =
        '分支写入已成功，但后续状态刷新失败，请先刷新恢复后再继续操作。';
      markRepoNeedsRecovery(params.targetRepoId, recoveryNotice);
      activityController.failTask(params.taskId, params.error);
      if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
        branchCreateDialogOpen = false;
        branchDefaultStartPoint = null;
        branchOpDialog = null;
        repoStore.setError(params.error);
        activeShellNotice = recoveryNotice;
      }
      return true;
    }

    if (partial.hookFailed) {
      const hookLabel = partial.hookName ?? 'Git Hook';
      const hookNotice = `${params.actionLabel}分支写入已成功，但 ${hookLabel} Hook 执行失败（${params.error.message}），已刷新最新仓库状态。`;
      activityController.failTask(params.taskId, params.error);
      if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
        branchCreateDialogOpen = false;
        branchDefaultStartPoint = null;
        branchOpDialog = null;
        void rescanRepoSnapshot(params.targetRepoId).catch(() => {});
        void loadRefsForActiveRepo(params.targetRepoId, params.capturedGen, {
          invalidateHistoryOnRefChange: true,
        });
        activeShellNotice = hookNotice;
      }
      return true;
    }

    return false;
  }

  /** 若当前仓库因写后刷新失败处于恢复阻断态，拦截重复分支写操作并提示用户先刷新恢复（C-R1-P1-04） */
  function guardBranchRecoveryBlocked(repoId: string): boolean {
    const reason = branchRecoveryRequiredByRepo[repoId];
    if (reason === undefined) {
      return false;
    }
    if (repoStore.activeRepoId === repoId) {
      activeShellNotice = reason;
    }
    return true;
  }

  /** 打开工具栏 Branch.svelte 新建分支对话框（可预填完整引用起点，如侧边栏右键 New Branch from…） */
  function openNewBranchDialog(startPoint: string | null = null): void {
    const snap = repoStore.snapshot;
    if (snap !== null && guardBranchRecoveryBlocked(snap.repoId)) {
      return;
    }
    if (!canNewBranchNow) {
      if (snap !== null && snap.headKind === 'Unborn' && !snap.allowedActions.canCreateBranchAtHead) {
        activeShellNotice = '空仓库尚无提交，无法基于当前 HEAD 创建新分支。';
      }
      return;
    }
    branchOpDialog = null;
    branchDefaultStartPoint = startPoint;
    branchCreateDialogOpen = true;
  }

  function handleBranchCreateDialogOpenChange(open: boolean): void {
    branchCreateDialogOpen = open;
    if (!open) {
      branchDefaultStartPoint = null;
    }
  }

  /** 打开轻量 Checkout... 对话框（供原生菜单 Branch -> Checkout... 与 Cmd/Ctrl+Shift+B 调用） */
  function openCheckoutBranchDialog(): void {
    const snap = repoStore.snapshot;
    if (!snap || guardBranchRecoveryBlocked(snap.repoId) || !canCheckoutBranchNow) {
      return;
    }
    branchCreateDialogOpen = false;
    const firstNonHead = checkoutDialogOptions.find((opt) => !opt.isHead);
    branchOpDialog = {
      kind: 'checkout',
      repoId: snap.repoId,
      generation: repoStore.selectionGeneration,
      targetRef: firstNonHead?.value ?? '',
      submitting: false,
      error: null,
    };
  }

  function openRenameBranchDialog(entry: RefEntry): void {
    const snap = repoStore.snapshot;
    if (
      !snap ||
      guardBranchRecoveryBlocked(snap.repoId) ||
      isAnyOperationBusy ||
      entry.kind !== 'LocalBranch'
    ) {
      return;
    }
    branchCreateDialogOpen = false;
    branchOpDialog = {
      kind: 'rename',
      repoId: snap.repoId,
      generation: repoStore.selectionGeneration,
      entry,
      newName: entry.shortName,
      touched: false,
      submitting: false,
      error: null,
    };
  }

  function openDeleteBranchDialog(entry: RefEntry): void {
    const snap = repoStore.snapshot;
    if (
      !snap ||
      guardBranchRecoveryBlocked(snap.repoId) ||
      isAnyOperationBusy ||
      entry.kind !== 'LocalBranch'
    ) {
      return;
    }
    if (entry.isHead) {
      activeShellNotice = '无法删除当前检出的分支（HEAD），请先切换到其他分支。';
      return;
    }
    branchCreateDialogOpen = false;
    // C-R1-P0-02：打开删除对话框时冻结完整本地引用名、目标提交 OID、仓库 ID 与会话代次
    const frozenFullRefName = resolveFullRefNameForEntry(entry);
    const frozenExpectedOid = normalizeOptionalCommitOid(entry.targetOid);
    branchOpDialog = {
      kind: 'delete',
      repoId: snap.repoId,
      generation: repoStore.selectionGeneration,
      entry,
      fullRefName: frozenFullRefName,
      expectedOid: frozenExpectedOid,
      requiresReconfirmation: false,
      force: false,
      submitting: false,
      error: null,
    };
  }

  function openMergeBranchDialog(entry: RefEntry): void {
    const snap = repoStore.snapshot;
    if (!snap || guardBranchRecoveryBlocked(snap.repoId) || isAnyOperationBusy) {
      return;
    }
    if (entry.isHead) {
      activeShellNotice = '当前分支即合并目标，无法合并到自身。';
      return;
    }
    if (snap.operationKind !== 'None' || snap.conflictCount > 0) {
      switchToWorkingCopyView();
      activeShellNotice = `仓库当前处于 ${snap.operationKind} 状态，请先通过状态横幅完成或中止后再执行合并。`;
      return;
    }
    branchCreateDialogOpen = false;
    branchOpDialog = {
      kind: 'merge',
      repoId: snap.repoId,
      generation: repoStore.selectionGeneration,
      entry,
      noFastForward: false,
      submitting: false,
      error: null,
    };
  }

  function openRebaseBranchDialog(entry: RefEntry): void {
    const snap = repoStore.snapshot;
    if (!snap || guardBranchRecoveryBlocked(snap.repoId) || isAnyOperationBusy) {
      return;
    }
    if (entry.isHead) {
      activeShellNotice = '当前分支即变基目标，无法变基到自身。';
      return;
    }
    if (snap.operationKind !== 'None' || snap.conflictCount > 0) {
      switchToWorkingCopyView();
      activeShellNotice = `仓库当前处于 ${snap.operationKind} 状态，请先通过状态横幅完成或中止后再执行变基。`;
      return;
    }
    branchCreateDialogOpen = false;
    branchOpDialog = {
      kind: 'rebase',
      repoId: snap.repoId,
      generation: repoStore.selectionGeneration,
      entry,
      submitting: false,
      error: null,
    };
  }

  function closeBranchOpDialog(): void {
    if (branchOpDialog?.submitting) {
      return;
    }
    branchOpDialog = null;
  }

  /** 执行新建分支（接入 repoBranchCreate，事务回写快照与引用树，支持 P1-04 部分成功与 P1-09 按仓隔离） */
  async function executeCreateBranch(
    payload: BranchCreateTriggerPayload,
  ): Promise<BranchOperationResponse | null> {
    const snap = repoStore.snapshot;
    if (!snap || snap.repoId !== payload.repoId) {
      return null;
    }
    if (guardBranchRecoveryBlocked(snap.repoId)) {
      throw {
        code: 'StaleState',
        message:
          branchRecoveryRequiredByRepo[snap.repoId] ??
          '分支写入已成功，但后续状态刷新失败，请先刷新恢复后再继续操作。',
        retryable: true,
        details: { needsRecovery: true },
      } satisfies CommandError;
    }
    if (isRepoBusyNow(snap.repoId) || isAnyOperationBusy) {
      return null;
    }
    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const operationId = nextOperationId('branch-create');
    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: `Create Branch ${payload.name}`,
      operationType: 'branch_create',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    setInFlightBranchOp(targetRepoId, operationId);
    try {
      const response = await repoBranchCreate({
        repoId: targetRepoId,
        name: payload.name,
        startPoint: payload.startPoint,
        checkoutAfterCreate: payload.checkoutAfterCreate,
        operationId,
        expectedStateVersion: snap.stateVersion,
      });

      const applied = applyTransactionalRepoAndRefs({
        targetRepoId,
        capturedGen,
        snapshot: response.snapshot,
        refs: response.refs,
        invalidateHistory: true,
      });

      if (applied.snapshotApplied && isSameActiveRepoSession(targetRepoId, capturedGen)) {
        if (payload.checkoutAfterCreate) {
          setRepoNonFastForwardState(targetRepoId, false);
        }
        activeShellNotice = payload.checkoutAfterCreate
          ? `已创建并检出分支 ${payload.name} (state v${response.snapshot.stateVersion})。`
          : `已创建分支 ${payload.name} (state v${response.snapshot.stateVersion})。`;
      }
      activityController.completeTask(task.taskId, {
        message: `分支 ${payload.name} 创建完成 (state v${response.snapshot.stateVersion})`,
      });
      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        branchDefaultStartPoint = null;
      }
      return response;
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));
      if (
        handleBranchWritePartialOutcomeError({
          targetRepoId,
          capturedGen,
          taskId: task.taskId,
          actionLabel: `创建分支 ${payload.name}：`,
          error: normalized,
        })
      ) {
        return null;
      }
      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 忽略取消重扫异常
          }
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            void loadRefsForActiveRepo(targetRepoId, capturedGen, {
              invalidateHistoryOnRefChange: true,
            });
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
        return null;
      }
      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.setError(normalized);
        if (normalized.code === 'StaleState') {
          void rescanRepoSnapshot(targetRepoId).catch(() => {});
          void loadRefsForActiveRepo(targetRepoId, capturedGen, {
            invalidateHistoryOnRefChange: false,
          });
        }
      }
      activityController.failTask(task.taskId, normalized);
      throw normalized;
    } finally {
      clearInFlightBranchOp(targetRepoId, operationId);
    }
  }

  /** 执行显式检出引用（严格携带完整引用与 intent: 'Checkout'，绝不自动强制丢弃脏工作区改动） */
  async function executeCheckoutRef(
    targetRef: string,
    options?: { rethrowError?: boolean },
  ): Promise<BranchOperationResponse | null> {
    const snap = repoStore.snapshot;
    const normalizedRef = targetRef.trim();
    if (!snap || normalizedRef.length === 0) {
      return null;
    }
    if (guardBranchRecoveryBlocked(snap.repoId)) {
      if (options?.rethrowError === true) {
        throw {
          code: 'StaleState',
          message:
            branchRecoveryRequiredByRepo[snap.repoId] ??
            '分支写入已成功，但后续状态刷新失败，请先刷新恢复后再继续操作。',
          retryable: true,
          details: { needsRecovery: true },
        } satisfies CommandError;
      }
      return null;
    }
    if (isRepoBusyNow(snap.repoId) || isAnyOperationBusy) {
      return null;
    }
    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const operationId = nextOperationId('branch-checkout');
    const displayRef = normalizedRef.startsWith('refs/heads/')
      ? normalizedRef.slice('refs/heads/'.length)
      : normalizedRef.startsWith('refs/remotes/')
        ? normalizedRef.slice('refs/remotes/'.length)
        : normalizedRef.startsWith('refs/tags/')
          ? normalizedRef.slice('refs/tags/'.length)
          : normalizedRef;

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: `Checkout ${displayRef}`,
      operationType: 'branch_checkout',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    setInFlightBranchOp(targetRepoId, operationId);
    try {
      const response = await repoCheckoutRef({
        repoId: targetRepoId,
        targetRef: normalizedRef,
        intent: 'Checkout',
        operationId,
        expectedStateVersion: snap.stateVersion,
      });

      const applied = applyTransactionalRepoAndRefs({
        targetRepoId,
        capturedGen,
        snapshot: response.snapshot,
        refs: response.refs,
        invalidateHistory: true,
      });
      if (applied.snapshotApplied && isSameActiveRepoSession(targetRepoId, capturedGen)) {
        setRepoNonFastForwardState(targetRepoId, false);
        activeShellNotice = `已检出 ${displayRef} (state v${response.snapshot.stateVersion})。`;
      }
      activityController.completeTask(task.taskId, {
        message: `检出 ${displayRef} 完成 (state v${response.snapshot.stateVersion})`,
      });
      return response;
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));
      if (
        handleBranchWritePartialOutcomeError({
          targetRepoId,
          capturedGen,
          taskId: task.taskId,
          actionLabel: `检出 ${displayRef}：`,
          error: normalized,
        })
      ) {
        return null;
      }

      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 忽略重扫异常
          }
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            void loadRefsForActiveRepo(targetRepoId, capturedGen, {
              invalidateHistoryOnRefChange: true,
            });
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
        return null;
      }

      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.setError(normalized);
        activeShellNotice = isLocalChangesOverwrittenConflict(normalized)
          ? `无法检出 ${displayRef}：工作区存在会被覆盖的未提交改动，已中止检出并完整保留原有改动。`
          : `检出 ${displayRef} 失败 [${normalized.code}]：${normalized.message}`;
        void rescanRepoSnapshot(targetRepoId).catch(() => {});
        void loadRefsForActiveRepo(targetRepoId, capturedGen, {
          invalidateHistoryOnRefChange: false,
        });
      }
      activityController.failTask(task.taskId, normalized);
      if (options?.rethrowError === true) {
        throw normalized;
      }
      return null;
    } finally {
      clearInFlightBranchOp(targetRepoId, operationId);
    }
  }

  /** 执行重命名本地分支（接入 repoBranchRename） */
  async function executeRenameBranch(
    oldName: string,
    newName: string,
  ): Promise<BranchOperationResponse | null> {
    const snap = repoStore.snapshot;
    if (!snap) {
      return null;
    }
    if (guardBranchRecoveryBlocked(snap.repoId)) {
      throw {
        code: 'StaleState',
        message:
          branchRecoveryRequiredByRepo[snap.repoId] ??
          '分支写入已成功，但后续状态刷新失败，请先刷新恢复后再继续操作。',
        retryable: true,
        details: { needsRecovery: true },
      } satisfies CommandError;
    }
    if (isRepoBusyNow(snap.repoId) || isAnyOperationBusy) {
      return null;
    }
    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const operationId = nextOperationId('branch-rename');
    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: `Rename Branch ${oldName} -> ${newName}`,
      operationType: 'branch_rename',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    setInFlightBranchOp(targetRepoId, operationId);
    try {
      const response = await repoBranchRename({
        repoId: targetRepoId,
        oldName,
        newName,
        operationId,
        expectedStateVersion: snap.stateVersion,
      });

      const applied = applyTransactionalRepoAndRefs({
        targetRepoId,
        capturedGen,
        snapshot: response.snapshot,
        refs: response.refs,
        invalidateHistory: true,
      });
      if (applied.snapshotApplied && isSameActiveRepoSession(targetRepoId, capturedGen)) {
        if (historyRefName === `refs/heads/${oldName}`) {
          historyRefName = `refs/heads/${newName}`;
        }
        activeShellNotice = `已将分支 ${oldName} 重命名为 ${newName} (state v${response.snapshot.stateVersion})。`;
      }
      activityController.completeTask(task.taskId, {
        message: `分支重命名完成 (state v${response.snapshot.stateVersion})`,
      });
      return response;
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));
      if (
        handleBranchWritePartialOutcomeError({
          targetRepoId,
          capturedGen,
          taskId: task.taskId,
          actionLabel: `重命名分支 ${oldName}：`,
          error: normalized,
        })
      ) {
        return null;
      }
      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 忽略取消重扫异常
          }
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            void loadRefsForActiveRepo(targetRepoId, capturedGen, {
              invalidateHistoryOnRefChange: true,
            });
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
        return null;
      }
      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.setError(normalized);
        if (normalized.code === 'StaleState') {
          void rescanRepoSnapshot(targetRepoId).catch(() => {});
          void loadRefsForActiveRepo(targetRepoId, capturedGen, {
            invalidateHistoryOnRefChange: false,
          });
        }
      }
      activityController.failTask(task.taskId, normalized);
      throw normalized;
    } finally {
      clearInFlightBranchOp(targetRepoId, operationId);
    }
  }

  /**
   * 执行删除本地分支（C-R1-P0-02 & C-R1-P1-02 & C-R1-P1-04）：
   * - 传递冻结的完整本地引用名 `fullRefName`（`refs/heads/...`）与确认目标提交 `expectedOid`；
   * - 若后端返回 `StaleState`（尤其是 `branch_target_oid_changed` / `requiresReconfirmation`），
   *   触发刷新并要求用户重新确认，绝不自动重试。
   */
  async function executeDeleteBranch(params: {
    fullRefName: string;
    shortName: string;
    expectedOid: string | null;
    force: boolean;
  }): Promise<BranchOperationResponse | null> {
    const snap = repoStore.snapshot;
    if (!snap) {
      return null;
    }
    if (guardBranchRecoveryBlocked(snap.repoId)) {
      throw {
        code: 'StaleState',
        message:
          branchRecoveryRequiredByRepo[snap.repoId] ??
          '分支写入已成功，但后续状态刷新失败，请先刷新恢复后再继续操作。',
        retryable: true,
        details: { needsRecovery: true },
      } satisfies CommandError;
    }
    if (isRepoBusyNow(snap.repoId) || isAnyOperationBusy) {
      return null;
    }
    const { fullRefName, shortName, expectedOid, force } = params;
    if (
      snap.headKind === 'Normal' &&
      snap.headBranch !== null &&
      (snap.headBranch === shortName ||
        `refs/heads/${snap.headBranch}` === fullRefName)
    ) {
      throw {
        code: 'InvalidInput',
        message: '无法删除当前检出的分支（HEAD），请先切换到其他分支。',
        retryable: false,
        details: { branch: fullRefName },
      } satisfies CommandError;
    }

    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const operationId = nextOperationId('branch-delete');
    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: force ? `Force Delete Branch ${shortName}` : `Delete Branch ${shortName}`,
      operationType: 'branch_delete',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    setInFlightBranchOp(targetRepoId, operationId);
    try {
      const response = await repoBranchDelete({
        repoId: targetRepoId,
        name: fullRefName,
        expectedOid: expectedOid || null,
        force,
        operationId,
        expectedStateVersion: snap.stateVersion,
      });

      const applied = applyTransactionalRepoAndRefs({
        targetRepoId,
        capturedGen,
        snapshot: response.snapshot,
        refs: response.refs,
        invalidateHistory: true,
      });
      if (applied.snapshotApplied && isSameActiveRepoSession(targetRepoId, capturedGen)) {
        if (
          historyRefName === fullRefName ||
          historyRefName === `refs/heads/${shortName}`
        ) {
          historyRefName = null;
          selectedCommitOid = null;
        }
        activeShellNotice = `已删除分支 ${shortName} (state v${response.snapshot.stateVersion})。`;
      }
      activityController.completeTask(task.taskId, {
        message: `分支 ${shortName} 已删除 (state v${response.snapshot.stateVersion})`,
      });
      return response;
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));
      if (
        handleBranchWritePartialOutcomeError({
          targetRepoId,
          capturedGen,
          taskId: task.taskId,
          actionLabel: `删除分支 ${shortName}：`,
          error: normalized,
        })
      ) {
        return null;
      }
      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 忽略取消重扫异常
          }
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            void loadRefsForActiveRepo(targetRepoId, capturedGen, {
              invalidateHistoryOnRefChange: true,
            });
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
        return null;
      }
      const oidChanged = isBranchTargetOidChangedError(normalized);
      const surfacedError: CommandError = oidChanged
        ? {
            ...normalized,
            message: `${normalized.message}（分支指向的提交已变化，已刷新仓库状态，请核对最新提交后重新确认删除，绝不自动重试。）`,
          }
        : normalized;
      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.setError(surfacedError);
        if (normalized.code === 'StaleState') {
          if (oidChanged) {
            activeShellNotice = `分支 ${shortName} 目标提交已变化，已中止删除并刷新状态，请核对最新提交后重新确认。`;
          }
          void rescanRepoSnapshot(targetRepoId).catch(() => {});
          void loadRefsForActiveRepo(targetRepoId, capturedGen, {
            invalidateHistoryOnRefChange: true,
          });
        }
      }
      activityController.failTask(task.taskId, surfacedError);
      throw surfacedError;
    } finally {
      clearInFlightBranchOp(targetRepoId, operationId);
    }
  }

  /**
   * 统一处理 Merge / Rebase 冲突接管（C-R1-P1-02 / P1-04 / P1-09）：
   * - 统一传递完整引用（`refs/heads/...`、`refs/remotes/...`、`refs/tags/...`）；
   * - 在每一次 `await` 恢复后重验 `isSameActiveRepoSession(targetRepoId, capturedGen)`，切仓后迟到结果绝不切换新仓视图或写入通知；
   * - 同时覆盖后端标准 `Err(AppErrorCode::RepoConflict)` 与防御性 `Ok(response)` 冲突快照。
   */
  async function executeMergeOrRebaseBranch(params: {
    mode: 'merge' | 'rebase';
    refArg: string;
    displayRef: string;
    noFastForward?: boolean;
  }): Promise<{ ok: boolean; conflictTakeover: boolean; partialHandled?: boolean }> {
    const snap = repoStore.snapshot;
    if (!snap) {
      return { ok: false, conflictTakeover: false };
    }
    if (guardBranchRecoveryBlocked(snap.repoId)) {
      throw {
        code: 'StaleState',
        message:
          branchRecoveryRequiredByRepo[snap.repoId] ??
          '分支写入已成功，但后续状态刷新失败，请先刷新恢复后再继续操作。',
        retryable: true,
        details: { needsRecovery: true },
      } satisfies CommandError;
    }
    if (isRepoBusyNow(snap.repoId) || isAnyOperationBusy) {
      return { ok: false, conflictTakeover: false };
    }
    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const isMerge = params.mode === 'merge';
    const operationId = nextOperationId(isMerge ? 'branch-merge' : 'branch-rebase');
    const actionLabel = isMerge
      ? `合并分支 ${params.displayRef}`
      : `将当前分支变基至 ${params.displayRef}`;

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: isMerge
        ? `Merge ${params.displayRef}`
        : `Rebase onto ${params.displayRef}`,
      operationType: isMerge ? 'branch_merge' : 'branch_rebase',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: true,
    });

    setInFlightBranchOp(targetRepoId, operationId);
    try {
      const response = isMerge
        ? await repoMergeBranch({
            repoId: targetRepoId,
            sourceRef: params.refArg,
            noFastForward: params.noFastForward === true,
            operationId,
            expectedStateVersion: snap.stateVersion,
          })
        : await repoRebaseBranch({
            repoId: targetRepoId,
            ontoRef: params.refArg,
            operationId,
            expectedStateVersion: snap.stateVersion,
          });

      const applied = applyTransactionalRepoAndRefs({
        targetRepoId,
        capturedGen,
        snapshot: response.snapshot,
        refs: response.refs,
        invalidateHistory: true,
      });

      // 形态 A：响应返回 Ok(BranchOperationResponse) 但快照已处于冲突或 Merging/Rebasing 状态 -> 绝不报为成功
      if (isSnapshotInConflictOrOperation(response.snapshot)) {
        const conflictCount = Math.max(
          response.snapshot.conflictCount,
          response.snapshot.conflictedPaths.length,
        );
        const conflictNotice =
          conflictCount > 0
            ? `${actionLabel} 检测到 ${conflictCount} 处冲突，已切回 Working Copy 并交由状态横幅接管，请解决冲突后继续或中止。`
            : `${actionLabel} 进入 ${response.snapshot.operationKind} 冲突/中断状态，已切回 Working Copy 并交由状态横幅接管。`;
        if (applied.snapshotApplied && isSameActiveRepoSession(targetRepoId, capturedGen)) {
          switchToWorkingCopyView();
          activeShellNotice = conflictNotice;
        }
        activityController.failTask(task.taskId, {
          code: 'RepoConflict',
          message: conflictNotice,
          retryable: false,
          details: {
            operationKind: response.snapshot.operationKind,
            conflictCount,
            conflictedPaths: response.snapshot.conflictedPaths,
          },
        });
        return { ok: false, conflictTakeover: true };
      }

      if (applied.snapshotApplied && isSameActiveRepoSession(targetRepoId, capturedGen)) {
        setRepoNonFastForwardState(targetRepoId, false);
        activeShellNotice = `${actionLabel} 完成 (state v${response.snapshot.stateVersion})。`;
      }
      activityController.completeTask(task.taskId, {
        message: `${actionLabel} 完成 (state v${response.snapshot.stateVersion})`,
      });
      return { ok: true, conflictTakeover: false };
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));
      if (
        handleBranchWritePartialOutcomeError({
          targetRepoId,
          capturedGen,
          taskId: task.taskId,
          actionLabel: `${actionLabel}：`,
          error: normalized,
        })
      ) {
        return { ok: false, conflictTakeover: false, partialHandled: true };
      }

      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 忽略取消重扫异常
          }
          // C-R1-P1-09：await 恢复后再次校验仓库与代次
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            void loadRefsForActiveRepo(targetRepoId, capturedGen, {
              invalidateHistoryOnRefChange: true,
            });
            activeShellNotice = `${actionLabel} 已取消。`;
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
        return { ok: false, conflictTakeover: false };
      }

      // 形态 B：后端返回 Err(AppError) 且 code === 'RepoConflict'（或兼容 'Conflict'）-> 绝不报为成功，刷新最新快照并按冲突态接管
      if (isBranchConflictError(err, normalized)) {
        const conflictErr: CommandError =
          normalized.code === 'RepoConflict'
            ? normalized
            : {
                ...normalized,
                code: 'RepoConflict',
              };
        let rescannedSnap: RepoSnapshot | null = null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            rescannedSnap = await rescanRepoSnapshot(targetRepoId);
          } catch {
            // 重扫失败时仍继续呈现冲突提示
          }
          // C-R1-P1-09：await rescanRepoSnapshot 恢复后必须重新校验仓库与代次，切仓后迟到结果绝不切换新仓视图或写通知
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            void loadRefsForActiveRepo(targetRepoId, capturedGen, {
              invalidateHistoryOnRefChange: true,
            });
          }
        }

        const enteredConflictState =
          !isLocalChangesOverwrittenConflict(conflictErr) &&
          (rescannedSnap === null ||
            isSnapshotInConflictOrOperation(rescannedSnap));

        activityController.failTask(task.taskId, conflictErr);

        if (enteredConflictState) {
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            switchToWorkingCopyView();
            const count = rescannedSnap
              ? Math.max(
                  rescannedSnap.conflictCount,
                  rescannedSnap.conflictedPaths.length,
                )
              : 0;
            activeShellNotice =
              count > 0
                ? `${actionLabel} 检测到 ${count} 处冲突，已切回 Working Copy 并交由状态横幅接管，请解决冲突后继续或中止。`
                : `${actionLabel} 发生冲突，已切回 Working Copy 并交由状态横幅接管。`;
          }
          return { ok: false, conflictTakeover: true };
        }

        // 脏工作区会被覆盖：原字节已完整保留，未进入冲突态，留在本对话框与提示区反馈
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          repoStore.setError(conflictErr);
          activeShellNotice = `无法${actionLabel}：工作区存在会被覆盖的未提交改动，已中止操作并完整保留原有改动。`;
        }
        throw conflictErr;
      }

      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.setError(normalized);
        if (normalized.code === 'StaleState') {
          void rescanRepoSnapshot(targetRepoId).catch(() => {});
          void loadRefsForActiveRepo(targetRepoId, capturedGen, {
            invalidateHistoryOnRefChange: false,
          });
        }
      }
      activityController.failTask(task.taskId, normalized);
      throw normalized;
    } finally {
      clearInFlightBranchOp(targetRepoId, operationId);
    }
  }

  /** 侧边栏分支/远端/标签单击（intent: 'BrowseHistory'）：仅切换历史浏览目标，绝不改 HEAD */
  function handleSidebarBrowseRef(event: BranchSelectionEvent): void {
    if (event.intent !== 'BrowseHistory') {
      return;
    }
    switchToHistoryView(event.refName);
  }

  /** 侧边栏分支/远端/标签双击或右键「Checkout」（intent: 'Checkout'）：显式调用 repoCheckoutRef（传入完整引用） */
  function handleSidebarCheckoutRef(event: BranchSelectionEvent): void {
    if (event.intent !== 'Checkout') {
      return;
    }
    const fullRef =
      event.refName.trim().startsWith('refs/')
        ? event.refName.trim()
        : resolveFullRefNameForEntry(event.entry);
    void executeCheckoutRef(fullRef, { rethrowError: false });
  }

  /** 工具栏 Branch.svelte 下拉切换本地分支回调 */
  async function handleToolbarCheckoutBranch(
    payload: BranchCheckoutTriggerPayload,
  ): Promise<BranchOperationResponse | null> {
    const targetRef =
      payload.fullRefName.trim().length > 0
        ? payload.fullRefName
        : payload.targetRef;
    return await executeCheckoutRef(targetRef, { rethrowError: true });
  }

  /** 提交轻量分支操作对话框（Rename / Delete / Merge / Rebase / Checkout，每次 await 恢复后重验仓库与代次） */
  async function handleBranchOpDialogSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const dialog = branchOpDialog;
    if (dialog === null || dialog.submitting) {
      return;
    }
    if (!isSameActiveRepoSession(dialog.repoId, dialog.generation)) {
      branchOpDialog = null;
      return;
    }

    const isSameDialogSession = (): boolean =>
      branchOpDialog !== null &&
      branchOpDialog.kind === dialog.kind &&
      branchOpDialog.repoId === dialog.repoId &&
      branchOpDialog.generation === dialog.generation &&
      isSameActiveRepoSession(dialog.repoId, dialog.generation);

    if (dialog.kind === 'rename') {
      branchOpDialog = { ...dialog, touched: true, error: null };
      if (!renameDialogValidation.valid) {
        return;
      }
      branchOpDialog = { ...dialog, touched: true, submitting: true, error: null };
      try {
        await executeRenameBranch(dialog.entry.shortName, dialog.newName);
        if (isSameDialogSession()) {
          branchOpDialog = null;
        }
      } catch (err) {
        const normalized = sanitizeToolbarError(normalizeCommandError(err));
        if (isSameDialogSession() && branchOpDialog?.kind === 'rename') {
          branchOpDialog = { ...branchOpDialog, submitting: false, error: normalized };
        }
      }
      return;
    }

    if (dialog.kind === 'delete') {
      if (dialog.requiresReconfirmation) {
        return;
      }
      branchOpDialog = { ...dialog, submitting: true, error: null };
      try {
        await executeDeleteBranch({
          fullRefName: dialog.fullRefName,
          shortName: dialog.entry.shortName,
          expectedOid: dialog.expectedOid,
          force: dialog.force,
        });
        if (isSameDialogSession()) {
          branchOpDialog = null;
        }
      } catch (err) {
        const normalized = sanitizeToolbarError(normalizeCommandError(err));
        if (isSameDialogSession() && branchOpDialog?.kind === 'delete') {
          const needsReconfirm = isBranchTargetOidChangedError(normalized);
          branchOpDialog = {
            ...branchOpDialog,
            submitting: false,
            requiresReconfirmation: needsReconfirm,
            error: normalized,
          };
        }
      }
      return;
    }

    if (dialog.kind === 'merge') {
      branchOpDialog = { ...dialog, submitting: true, error: null };
      // C-R1-P1-02：统一向后端传完整引用（refs/heads/...、refs/remotes/...、refs/tags/...），绝不降为短名
      const refArg = resolveFullRefNameForEntry(dialog.entry);
      try {
        const res = await executeMergeOrRebaseBranch({
          mode: 'merge',
          refArg,
          displayRef: dialog.entry.shortName,
          noFastForward: dialog.noFastForward,
        });
        if (
          (res.ok || res.conflictTakeover || res.partialHandled) &&
          isSameDialogSession()
        ) {
          branchOpDialog = null;
        } else if (isSameDialogSession() && branchOpDialog?.kind === 'merge') {
          branchOpDialog = { ...branchOpDialog, submitting: false };
        }
      } catch (err) {
        const normalized = sanitizeToolbarError(normalizeCommandError(err));
        if (isSameDialogSession() && branchOpDialog?.kind === 'merge') {
          branchOpDialog = { ...branchOpDialog, submitting: false, error: normalized };
        }
      }
      return;
    }

    if (dialog.kind === 'rebase') {
      branchOpDialog = { ...dialog, submitting: true, error: null };
      // C-R1-P1-02：统一向后端传完整引用（refs/heads/...、refs/remotes/...、refs/tags/...），绝不降为短名
      const refArg = resolveFullRefNameForEntry(dialog.entry);
      try {
        const res = await executeMergeOrRebaseBranch({
          mode: 'rebase',
          refArg,
          displayRef: dialog.entry.shortName,
        });
        if (
          (res.ok || res.conflictTakeover || res.partialHandled) &&
          isSameDialogSession()
        ) {
          branchOpDialog = null;
        } else if (isSameDialogSession() && branchOpDialog?.kind === 'rebase') {
          branchOpDialog = { ...branchOpDialog, submitting: false };
        }
      } catch (err) {
        const normalized = sanitizeToolbarError(normalizeCommandError(err));
        if (isSameDialogSession() && branchOpDialog?.kind === 'rebase') {
          branchOpDialog = { ...branchOpDialog, submitting: false, error: normalized };
        }
      }
      return;
    }

    // checkout
    const target = dialog.targetRef.trim();
    if (target.length === 0) {
      branchOpDialog = {
        ...dialog,
        error: {
          code: 'InvalidInput',
          message: '请选择或输入要检出的目标分支、标签或提交。',
          retryable: false,
          details: null,
        },
      };
      return;
    }
    branchOpDialog = { ...dialog, submitting: true, error: null };
    try {
      await executeCheckoutRef(target, { rethrowError: true });
      if (isSameDialogSession()) {
        branchOpDialog = null;
      }
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));
      if (isSameDialogSession() && branchOpDialog?.kind === 'checkout') {
        branchOpDialog = { ...branchOpDialog, submitting: false, error: normalized };
      }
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

  /** 将最新仓库快照统一同步至 repoStore、focusStore、draftStore（含 Amend 元数据）、历史/引用定向失效与布局（P1-04 / 11B R1-P1-15） */
  function syncStoresAfterSnapshotApplied(
    nextSnap: RepoSnapshot,
    switchedRepo: boolean,
    options?: {
      skipRefsReload?: boolean;
    },
  ): void {
    appFocusStore.syncFromRepoSnapshot(nextSnap, {
      hasUpstream,
      isBusy: isAnyOperationBusy,
    });

    const syncedSelection = resolveFileAndDiffBasisAfterSnapshot({
      files: nextSnap.files,
      currentSelectedPath: selectedFilePath,
      currentBasis: diffBasis,
      switchedRepo,
    });
    selectedFilePath = syncedSelection.selectedPath;
    diffBasis = syncedSelection.diffBasis;

    const prevMeta = lastAppliedRepoMeta;
    const headChanged =
      switchedRepo ||
      prevMeta === null ||
      prevMeta.repoId !== nextSnap.repoId ||
      prevMeta.headOid !== nextSnap.headOid ||
      prevMeta.headBranch !== nextSnap.headBranch ||
      prevMeta.headKind !== nextSnap.headKind;
    const stateVersionAdvanced =
      !switchedRepo &&
      prevMeta !== null &&
      prevMeta.repoId === nextSnap.repoId &&
      nextSnap.stateVersion > prevMeta.stateVersion;

    lastAppliedRepoMeta = {
      repoId: nextSnap.repoId,
      headKind: nextSnap.headKind,
      headBranch: nextSnap.headBranch,
      headOid: nextSnap.headOid,
      stateVersion: nextSnap.stateVersion,
    };

    if (switchedRepo) {
      verticalDragController.cancel('repo_switch');
      // C-R1-P1-09：切仓后按新活跃仓库同步忙碌态，旧仓在途同步/分支操作绝不阻塞新仓
      syncRepoStoreBusyForActiveRepo();
      draftStore.resetForRepoSwitch(
        nextSnap.repoId,
        nextSnap.indexVersion,
        nextSnap.headOid,
      );
      draftStore.syncRepoMetadata(nextSnap);
      actionsStore.setChecked('repo.amend_toggle', draftStore.amend);

      // 切换仓库时彻底清空旧仓历史列表、选中提交详情、引用缓存与分支对话框瞬态，杜绝跨仓误操作
      refsFetchSeq += 1;
      lastRepoRefsFingerprint = null;
      repoRefs = null;
      historyRefName = null;
      selectedCommitOid = null;
      historyRefreshSeq += 1;
      branchCreateDialogOpen = false;
      branchDefaultStartPoint = null;
      branchOpDialog = null;
      if (activeView !== 'bookmarks') {
        bookmarksSnapshot = null;
        externalBookmarksSnapshot = null;
      }
      externalOpenWindowRegistry = removeRepoFromExternalWindowRegistry(
        externalOpenWindowRegistry,
        nextSnap.repoId,
      );
      if (options?.skipRefsReload !== true) {
        void loadRefsForActiveRepo(nextSnap.repoId, repoStore.selectionGeneration, {
          invalidateHistoryOnRefChange: false,
        });
      }
      void loadAndRestoreRepoLayout(nextSnap.repoId, repoStore.selectionGeneration);
    } else {
      // 同仓刷新同样同步 draftStore 元数据与 HEAD OID，确保位于 History/Bookmarks 视图时也能及时作废过期 Amend 基准
      draftStore.syncRepoSnapshot(nextSnap);
      actionsStore.setChecked('repo.amend_toggle', draftStore.amend);

      // R1-P1-15 & P2-03：同仓外部 HEAD、分支或状态版本变化时定向失效历史与引用缓存，并清除失效的旧分支非快进提示
      if (headChanged) {
        setRepoNonFastForwardState(nextSnap.repoId, false);
        historyRefreshSeq += 1;
        if (options?.skipRefsReload !== true) {
          void loadRefsForActiveRepo(nextSnap.repoId, repoStore.selectionGeneration, {
            invalidateHistoryOnRefChange: false,
          });
        }
      } else if (stateVersionAdvanced && options?.skipRefsReload !== true) {
        void loadRefsForActiveRepo(nextSnap.repoId, repoStore.selectionGeneration, {
          invalidateHistoryOnRefChange: true,
        });
      }
    }
  }

  /** 执行进行中仓库操作出口（Continue / Skip / Abort）：接入后端真实 execute_operation_exit 与按仓隔离忙碌态 */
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
    const capturedGen = repoStore.selectionGeneration;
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

    setInFlightWriteOp(targetRepoId, operationId);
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
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 重扫失败不阻断已取消终态收口
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
      } else {
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          repoStore.setError(normalized);
        }
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  /** 应用经 Toolbar 或外部刷新返回的仓库快照（5.3 节防跨窗错配兜底 + 跨仓切换递增代数 + 同仓 reloadToken 保护） */
  function handleIncomingSnapshot(
    nextSnap: RepoSnapshot,
    options?: { verifiedCurrentWindowOwner?: boolean },
  ): void {
    const currentRepoId = repoStore.activeRepoId;
    if (currentRepoId !== nextSnap.repoId) {
      // 5.3 节第二层兜底：若该仓库已明确登记归属其他窗口，绝不切换当前窗口的仓库状态
      if (options?.verifiedCurrentWindowOwner !== true) {
        const knownOwner = externalOpenWindowRegistry.windowsByRepoId[nextSnap.repoId];
        if (
          typeof knownOwner === 'string' &&
          knownOwner.trim().length > 0 &&
          knownOwner.trim() !== currentWindowLabel
        ) {
          activeShellNotice = `仓库已归属窗口 ${knownOwner}，已保持当前窗口仓库状态不变。`;
          return;
        }
      }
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

  /** 手动刷新当前仓库快照（经 Activity 记录任务、通过 reloadToken 保护并定向刷新历史与引用树） */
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
      if (isSameActiveRepoSession(repoId, gen)) {
        historyRefreshSeq += 1;
        const wasRecovering = repoId in branchRecoveryRequiredByRepo;
        void loadRefsForActiveRepo(repoId, gen, {
          invalidateHistoryOnRefChange: false,
          snapshotOverride: refreshed,
        }).then((freshRefs) => {
          if (
            wasRecovering &&
            freshRefs !== null &&
            isSameActiveRepoSession(repoId, gen) &&
            !(repoId in branchRecoveryRequiredByRepo)
          ) {
            repoStore.setError(null);
            activeShellNotice = `仓库状态与引用树已刷新恢复 (state v${refreshed.stateVersion})，可继续执行分支操作。`;
          }
        });
      }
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

  /** 为 Composer 与取消后重扫提供带跨仓代数与挂载态保护的最新快照拉取 */
  async function rescanRepoSnapshot(repoId: string): Promise<RepoSnapshot> {
    const capturedGen = repoStore.selectionGeneration;
    const reloadToken = repoStore.issueReloadToken(repoId);
    const refreshed = await invokeRefreshRepoSnapshot(repoId);
    if (isSameActiveRepoSession(repoId, capturedGen)) {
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

    setInFlightWriteOp(targetRepoId, operationId);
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
        isSameActiveRepoSession(targetRepoId, capturedGen) &&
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
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 重扫失败不阻断已取消终态收口，保留后端回报版本号
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
      } else {
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  /** 执行生产提交流程：将 repo_commit 的 operationId 绑定至 Activity 真实取消路径，按仓隔离忙碌态 */
  async function executeRepoCommit(request: CommitRequest): Promise<RepoSnapshot> {
    const capturedGen = repoStore.selectionGeneration;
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

    setInFlightWriteOp(request.repoId, request.operationId);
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
        if (isSameActiveRepoSession(request.repoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(request.repoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 重扫异常时沿用后端回传的最新状态版本
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
      } else {
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      clearInFlightWriteOp(request.repoId, request.operationId);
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
      switchToWorkingCopyView();
      return;
    }
    if (item.id === 'workspace:history') {
      switchToHistoryView(null);
      return;
    }
    if (
      item.kind === 'branch' ||
      item.kind === 'remote_branch' ||
      item.kind === 'tag'
    ) {
      const targetRef = resolveSidebarItemRefName(item, activeRepoRefs);
      switchToHistoryView(targetRef);
    }
  }

  function handleAiGenerateStart(request: AiGenerateCommitRequest): void {
    const state = aiConfigController.getState();
    const expectedBinding = draftStore.confirmedAiConfigBinding;
    const currentSnap = repoStore.snapshot;
    // R1-P1-01：Amend 模式下发起 AI 生成同样必须校验基准已加载、与当前 repo/HEAD 完全匹配且无需确认漂移目标
    const amendReadyForAi =
      !draftStore.amend ||
      (currentSnap !== null &&
        request.repoId === currentSnap.repoId &&
        draftStore.isAmendBaselineReadyFor(currentSnap));
    if (
      !amendReadyForAi ||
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
      if (!amendReadyForAi) {
        activeShellNotice =
          draftStore.amendNotReadyReason ??
          'Amend 基准尚未就绪或 HEAD 已变化，已中止 AI 生成，请先确认目标。';
      }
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

  // 将当前活动仓库、selectionEpoch、忙碌态、选中文件、allowedActions 与视图/Amend/分支/同步/侧栏/忽略空白开关同步至后端原生菜单（10F/11B/11C 与工具栏完全同源）
  $effect(() => {
    const snap = repoStore.snapshot;
    const repoId = repoStore.activeRepoId;
    const selectionEpoch = repoStore.selectionGeneration;
    const isBusyNow = isAnyOperationBusy;
    const hasSel = selectedFileEntry !== null;
    const hasStaged = repoStore.hasStagedChanges;
    const hasUnstaged = snap !== null && snap.allowedActions.canStage;
    const hasActiveOp = repoStore.hasActiveOperation;
    const hasUpstreamNow = hasUpstream;
    const isTextInput = actionsStore.isTextInputFocused;
    const focusScopeNow = actionsStore.activeFocusScope;
    const winLabel = currentWindowLabel;
    const currentView = activeView;
    const currentDiffMode = diffViewMode;
    const currentIgnoreWs = ignoreWhitespace;
    const currentSidebarVisible = sidebarVisible;
    const isAmend = draftStore.amend;
    const canAmendNow = draftStore.canAmendCurrentRepo;
    const amendLoading = draftStore.amendBaselineLoading;
    const allowMsgOnlyAmend = allowMessageOnlyAmendNow;
    const commitReadyNow = canCommitNow;
    const aiReadyNow = canAiGenerateNow;
    const fetchEnabledNow = canFetchNow;
    const pullEnabledNow = canPullNow;
    const pushEnabledNow = canPushNow;
    const newBranchEnabledNow = canNewBranchNow;
    const checkoutBranchEnabledNow = canCheckoutBranchNow;

    const ctx = {
      focusScope: focusScopeNow,
      isTextInputFocused: isTextInput,
      hasRepo: snap !== null,
      hasSelection: hasSel,
      hasStagedChanges: hasStaged,
      hasUnstagedChanges: hasUnstaged,
      hasActiveOperation: hasActiveOp,
      hasUpstream: hasUpstreamNow,
      isBusy: isBusyNow,
      allowMessageOnlyAmend: allowMsgOnlyAmend,
    };

    const rawItems = buildNativeMenuSyncItems(ctx, {
      actionIds: APP_SHELL_NATIVE_MENU_ACTION_IDS,
      isChecked: (id) => {
        switch (id) {
          case 'view.working_copy':
            return currentView === 'working_copy';
          case 'view.history':
            return currentView === 'history';
          case 'repo.amend_toggle':
            return isAmend;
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
      canCommit: commitReadyNow && !amendLoading,
      canStage: snap !== null && snap.allowedActions.canStage,
      canUnstage: snap !== null && snap.allowedActions.canUnstage,
      canContinueOperation: snap !== null && snap.allowedActions.canContinueOperation,
      canSkipOperation:
        snap !== null &&
        snap.operationKind !== 'Merging' &&
        snap.allowedActions.canSkipOperation,
      canAbortOperation: snap !== null && snap.allowedActions.canAbortOperation,
      canAiGenerate: aiReadyNow,
      canAmendToggle: snap !== null && !isBusyNow && (isAmend || canAmendNow),
      canFetch: fetchEnabledNow,
      canPull: pullEnabledNow,
      canPush: pushEnabledNow,
    });

    // 与工具栏 Branch.svelte 完全对齐 branch.new / branch.checkout 启用态
    const items = rawItems.map((item) => {
      if (item.id === 'branch.new') {
        return { ...item, enabled: item.enabled && newBranchEnabledNow };
      }
      if (item.id === 'branch.checkout') {
        return { ...item, enabled: item.enabled && checkoutBranchEnabledNow };
      }
      return item;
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

  // 切仓或仓库选择代次变化时同步按仓忙碌态、取消垂直分隔线拖动会话并关闭旧仓分支操作对话框（P0-04 / C-R1-P1-09）
  let lastObservedBusyRepoId: string | null | undefined = undefined;
  $effect(() => {
    const activeId = repoStore.activeRepoId;
    const activeGen = repoStore.selectionGeneration;
    untrack(() => {
      if (lastObservedBusyRepoId !== undefined && activeId !== lastObservedBusyRepoId) {
        syncRepoStoreBusyForActiveRepo();
      }
      lastObservedBusyRepoId = activeId;
      verticalDragController.cancel('repo_switch');
      if (
        branchOpDialog !== null &&
        (branchOpDialog.repoId !== activeId || branchOpDialog.generation !== activeGen)
      ) {
        branchOpDialog = null;
      }
      if (activeId === null) {
        branchCreateDialogOpen = false;
        branchDefaultStartPoint = null;
      }
    });
  });

  // 轻量分支操作对话框打开期间监听 Escape 关闭，重命名打开时自动聚焦输入框
  $effect(() => {
    const currentDialog = branchOpDialog;
    if (currentDialog === null) {
      return;
    }
    if (currentDialog.kind === 'rename' && branchOpDialogInputEl !== null) {
      untrack(() => {
        branchOpDialogInputEl?.focus();
      });
    }
    if (typeof window === 'undefined' || typeof window.addEventListener !== 'function') {
      return;
    }
    const handleDialogEsc = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        closeBranchOpDialog();
      }
    };
    window.addEventListener('keydown', handleDialogEsc);
    return () => {
      window.removeEventListener('keydown', handleDialogEsc);
    };
  });

  // 侧边栏折叠或切入 Bookmarks 视图时取消进行中的垂直分隔线拖动，避免隐藏分隔线仍持有监听
  $effect(() => {
    const visible = sidebarVisible;
    const view = activeView;
    void visible;
    if (view === 'bookmarks' || !visible) {
      untrack(() => {
        verticalDragController.cancel('dispose');
      });
    }
  });

  onDestroy(() => {
    isShellMounted = false;
    clearNativeBoundsCommitTimer();
    for (const entry of activeSyncChannelByRepo.values()) {
      entry.channel.close();
    }
    activeSyncChannelByRepo.clear();
    activeSyncTaskIdByRepo.clear();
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
            beforeClose: coordinateInFlightCloneBeforeWindowClose,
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
      const canClose = await coordinateInFlightCloneBeforeWindowClose();
      if (!canClose) {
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
        getActiveView: () => 'working_copy',
        setActiveView: (_view) => {
          switchToWorkingCopyView();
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
          if (!open && repoIdentitySaving) {
            activeShellNotice = '正在保存单仓身份配置，请等待保存完成后再关闭设置面板。';
            return;
          }
          settingsOpen = open;
        },
        getOpenQuicklyOpen: () => openQuicklyOpen,
        setOpenQuicklyOpen: (open) => {
          if (open) {
            openOpenQuicklyPanel();
          } else {
            closeOpenQuicklyPanel();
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
          if (!snap || !entry || isAnyOperationBusy) {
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
          await handleCommitAction();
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

    // 注册 M1.1 11B/11C 视图切换、Amend 切换、分支动作与生产同步动作处理器（若 ToolbarController 已注册带防重包装的同源处理器则不覆盖）
    const unregHistoryAction = actionsStore.registerHandler('view.history', () => {
      switchToHistoryView();
    });
    const unregBookmarksAction = actionsStore.registerHandler('window.bookmarks', () => {
      switchToBookmarksView();
    });
    const unregAmendToggleAction = actionsStore.registerHandler(
      'repo.amend_toggle',
      async () => {
        await handleToggleAmendAction();
      },
    );
    const unregFetchAction = !actionsStore.hasHandler('remote.fetch')
      ? actionsStore.registerHandler('remote.fetch', async () => {
          await runSyncFetch();
        })
      : () => {};
    const unregPullAction = !actionsStore.hasHandler('remote.pull')
      ? actionsStore.registerHandler('remote.pull', async () => {
          await runSyncPull({ strategy: activePullStrategy });
        })
      : () => {};
    const unregPushAction = !actionsStore.hasHandler('remote.push')
      ? actionsStore.registerHandler('remote.push', async () => {
          await runSyncPush();
        })
      : () => {};
    const unregBranchNewAction = !actionsStore.hasHandler('branch.new')
      ? actionsStore.registerHandler('branch.new', () => {
          openNewBranchDialog(null);
        })
      : () => {};
    const unregBranchCheckoutAction = !actionsStore.hasHandler('branch.checkout')
      ? actionsStore.registerHandler('branch.checkout', () => {
          openCheckoutBranchDialog();
        })
      : () => {};
    const unregCloneRepoAction = !actionsStore.hasHandler('file.clone_repo')
      ? actionsStore.registerHandler('file.clone_repo', () => {
          openCloneDialogFromAction();
        })
      : () => {};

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

    // 监听外部窗口关闭 / 仓库关闭事件，同步清理运行期外部已打开窗口映射（R1-P2-03）
    let unlistenWindowClosed: UnlistenFn | null = null;
    void listenIpcEvent<unknown>(WINDOW_CLOSED_EVENT, (envelope) => {
      if (!mounted) {
        return;
      }
      const rawPayload = envelope.payload;
      let closedLabel: string | null = null;
      if (typeof rawPayload === 'string' && rawPayload.trim().length > 0) {
        closedLabel = rawPayload.trim();
      } else if (rawPayload !== null && typeof rawPayload === 'object') {
        const candidate: unknown = Reflect.get(rawPayload, 'windowLabel');
        if (typeof candidate === 'string' && candidate.trim().length > 0) {
          closedLabel = candidate.trim();
        }
      }
      if (closedLabel !== null) {
        externalOpenWindowRegistry = removeWindowFromExternalWindowRegistry(
          externalOpenWindowRegistry,
          closedLabel,
        );
      }
    })
      .then((unlisten) => {
        if (!mounted) {
          unlisten();
          return;
        }
        unlistenWindowClosed = unlisten;
      })
      .catch(() => {});

    let unlistenRepoClosed: UnlistenFn | null = null;
    void listenIpcEvent<unknown>(REPO_CLOSED_EVENT, (envelope) => {
      if (!mounted) {
        return;
      }
      let closedRepoId: string | null =
        typeof envelope.repoId === 'string' && envelope.repoId.trim().length > 0
          ? envelope.repoId.trim()
          : null;
      if (closedRepoId === null && envelope.payload !== null && typeof envelope.payload === 'object') {
        const candidate: unknown = Reflect.get(envelope.payload, 'repoId');
        if (typeof candidate === 'string' && candidate.trim().length > 0) {
          closedRepoId = candidate.trim();
        }
      } else if (closedRepoId === null && typeof envelope.payload === 'string' && envelope.payload.trim().length > 0) {
        closedRepoId = envelope.payload.trim();
      }
      if (closedRepoId !== null) {
        externalOpenWindowRegistry = removeRepoFromExternalWindowRegistry(
          externalOpenWindowRegistry,
          closedRepoId,
        );
      }
    })
      .then((unlisten) => {
        if (!mounted) {
          unlisten();
          return;
        }
        unlistenRepoClosed = unlisten;
      })
      .catch(() => {});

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
      unlistenWindowClosed?.();
      unlistenWindowClosed = null;
      unlistenRepoClosed?.();
      unlistenRepoClosed = null;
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
      unregHistoryAction();
      unregBookmarksAction();
      unregAmendToggleAction();
      unregFetchAction();
      unregPullAction();
      unregPushAction();
      unregBranchNewAction();
      unregBranchCheckoutAction();
      unregCloneRepoAction();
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
  data-active-view={activeView}
  data-amend-active={draftStore.amend ? 'true' : 'false'}
  data-diff-view-mode={diffViewMode}
  data-sidebar-visible={sidebarVisible ? 'true' : 'false'}
  data-window-label={currentWindowLabel}
  data-layout-stale-conflict={layoutStore.isWritePaused ? 'true' : 'false'}
  data-ai-config-latest-version={aiConfigState.latestConfigVersion}
  data-ai-config-confirmed-version={aiConfigState.confirmedConfigVersion}
  data-ai-config-confirmed={aiConfigConfirmed ? 'true' : 'false'}
  data-ai-recovery-blocked={aiRecoveryBlocked ? 'true' : 'false'}
>
  <!-- 顶部工具栏：正式接入 Toolbar.svelte（窗口归属校验打开、手动刷新、11C Branch/Sync/Push 组合控件、同源菜单/快捷键防重与活动切换） -->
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
      {hasUpstream}
      allowMessageOnlyAmend={allowMessageOnlyAmendNow}
      isBusy={isAnyOperationBusy}
      platform={keyboardPlatform}
      deliveredWaves={APP_SHELL_DELIVERED_WAVES}
      deliveredActionIds={APP_SHELL_DELIVERED_ACTION_IDS}
      {openWindowsByRepoId}
      enableM11cControls={true}
      refs={activeRepoRefs}
      {upstreamStatus}
      syncState={activeSyncActivityForCurrentRepo}
      pullStrategy={activePullStrategy}
      rejectedNonFastForward={activePushRejectedNff}
      nonFastForwardDetail={activePushNffDetail}
      {branchCreateDialogOpen}
      {branchDefaultStartPoint}
      canFetch={canFetchNow}
      canPull={canPullNow}
      canPush={canPushNow}
      canNewBranch={canNewBranchNow}
      canCheckoutBranch={canCheckoutBranchNow}
      {activityOpen}
      activitySummary={toolbarActivitySummary}
      nativeMenuActionIds={APP_SHELL_NATIVE_MENU_ACTION_IDS}
      onOpenQuickly={openOpenQuicklyPanel}
      onRefreshRepo={handleRefreshRepo}
      onFetchRepo={async () => {
        await runSyncFetch();
      }}
      onPullRepo={async () => {
        await runSyncPull({ strategy: activePullStrategy });
      }}
      onPushRepo={async () => {
        await runSyncPush();
      }}
      onNewBranchAction={() => {
        openNewBranchDialog(null);
      }}
      onCheckoutBranchAction={openCheckoutBranchDialog}
      onSyncFetch={handleToolbarSyncFetch}
      onSyncPull={handleToolbarSyncPull}
      onPullStrategyChange={handlePullStrategyChange}
      onSyncPush={handleToolbarSyncPush}
      onCancelSync={(opId) => cancelActiveSyncOperation(opId)}
      onDismissSyncError={handleDismissSyncError}
      onRequestPullAfterNff={handleRequestPullAfterNff}
      onCheckoutBranch={handleToolbarCheckoutBranch}
      onCreateBranch={executeCreateBranch}
      onBranchCreateDialogOpenChange={handleBranchCreateDialogOpenChange}
      onControllerReady={(ctrl) => {
        activeToolbarController = ctrl;
      }}
      onWindowFocusRepoResult={handleToolbarWindowFocusResult}
      onSnapshotUpdated={handleIncomingSnapshot}
      onToggleActivity={(nextOpen) => {
        activityOpen = nextOpen;
      }}
    />
  </div>

  <!-- 顶栏主视图切换条：支持 Working Copy / History / Bookmarks 快速切换（侧边栏折叠时仍可直接切换） -->
  <nav
    class="shell-view-bar"
    data-testid="shell-view-bar"
    aria-label="主视图切换"
  >
    <div class="shell-view-tabs" role="tablist" aria-label="工作区视图">
      <button
        type="button"
        role="tab"
        class={['shell-view-btn', activeView === 'working_copy' && 'shell-view-btn-active']}
        data-testid="shell-view-tab-working-copy"
        aria-selected={activeView === 'working_copy'}
        onclick={switchToWorkingCopyView}
      >
        Working Copy
      </button>
      <button
        type="button"
        role="tab"
        class={['shell-view-btn', activeView === 'history' && 'shell-view-btn-active']}
        data-testid="shell-view-tab-history"
        aria-selected={activeView === 'history'}
        disabled={!repoStore.hasRepo}
        onclick={() => switchToHistoryView()}
      >
        History
      </button>
      <button
        type="button"
        role="tab"
        class={['shell-view-btn', activeView === 'bookmarks' && 'shell-view-btn-active']}
        data-testid="shell-view-tab-bookmarks"
        aria-selected={activeView === 'bookmarks'}
        onclick={switchToBookmarksView}
      >
        Bookmarks
      </button>
    </div>

    <div class="shell-view-meta">
      {#if activeView === 'history' && repoStore.hasRepo}
        <span class="shell-view-pill" data-testid="history-active-ref-pill">
          Ref: {activeHistoryRefLabel}
        </span>
      {:else if activeView === 'working_copy' && draftStore.amend}
        <span class="shell-view-pill shell-view-pill-accent" data-testid="shell-amend-indicator">
          Amend Mode
        </span>
      {/if}
    </div>
  </nav>

  <!-- 正式接入 OpenQuickly.svelte（listenGlobalShortcut=false 避免与 actionsStore 的 repo.open_quickly 双触发，每次激活均拉取权威快照） -->
  <OpenQuickly
    open={openQuicklyOpen}
    snapshot={bookmarksSnapshot}
    activeRepoId={repoStore.activeRepoId}
    activeWorktreePath={repoStore.snapshot?.worktreePath ?? null}
    {openRepoIds}
    {openRepoPaths}
    {openWindowsByRepoId}
    preferredWindowLabel={null}
    autoLoadOnOpen={true}
    listenGlobalShortcut={false}
    platform={keyboardPlatform}
    onRequestOpen={openOpenQuicklyPanel}
    onClose={activeOpenQuicklyCloseHandler}
    onSnapshotChange={handleBookmarksSnapshotUpdated}
    onOpenRepo={activeOpenQuicklyRepoHandler}
  />

  <!-- 11C 轻量分支操作确认/输入对话框（Rename / Delete / Merge / Rebase / Checkout，按仓库与代次隔离） -->
  {#if branchOpDialog !== null}
    <div class="branch-op-dialog-layer" data-testid="branch-op-dialog-layer">
      <button
        type="button"
        class="branch-op-dialog-backdrop"
        tabindex={-1}
        aria-label="关闭分支操作对话框"
        data-testid="branch-op-dialog-backdrop"
        onclick={closeBranchOpDialog}
      ></button>

      <div
        class="branch-op-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="branch-op-dialog-title"
        data-testid="branch-op-dialog"
        data-op-kind={branchOpDialog.kind}
        data-focus-scope="text_input"
      >
        <header class="branch-op-dialog-header">
          <h2 id="branch-op-dialog-title" class="branch-op-dialog-title" data-testid="branch-op-dialog-title">
            {#if branchOpDialog.kind === 'rename'}
              重命名分支
            {:else if branchOpDialog.kind === 'delete'}
              删除分支
            {:else if branchOpDialog.kind === 'merge'}
              合并分支到当前分支
            {:else if branchOpDialog.kind === 'rebase'}
              变基当前分支
            {:else}
              检出分支或引用（Checkout）
            {/if}
          </h2>
          <button
            type="button"
            class="notice-close-btn"
            data-testid="branch-op-dialog-close-btn"
            disabled={branchOpDialog.submitting}
            onclick={closeBranchOpDialog}
          >
            Esc
          </button>
        </header>

        <form
          class="branch-op-dialog-form"
          data-testid="branch-op-dialog-form"
          onsubmit={handleBranchOpDialogSubmit}
        >
          {#if branchOpDialog.kind === 'rename'}
            <p class="branch-op-desc">
              将本地分支 <code class="branch-op-code">{branchOpDialog.entry.shortName}</code> 重命名为：
            </p>
            <div class="branch-op-field">
              <label class="branch-op-label" for="branch-op-rename-input">新分支名称</label>
              <input
                id="branch-op-rename-input"
                type="text"
                class={[
                  'branch-op-input',
                  branchOpDialog.touched && !renameDialogValidation.valid && 'branch-op-input-invalid',
                ]}
                data-testid="branch-op-rename-input"
                value={branchOpDialog.newName}
                disabled={branchOpDialog.submitting}
                {@attach (node) => {
                  branchOpDialogInputEl = node;
                  return () => {
                    branchOpDialogInputEl = null;
                  };
                }}
                oninput={(e) => {
                  if (branchOpDialog?.kind === 'rename') {
                    branchOpDialog = {
                      ...branchOpDialog,
                      newName: e.currentTarget.value,
                      touched: true,
                      error: null,
                    };
                  }
                }}
              />
              {#if branchOpDialog.touched && !renameDialogValidation.valid && renameDialogValidation.error}
                <p class="branch-op-field-error" role="alert" data-testid="branch-op-rename-error">
                  {renameDialogValidation.error}
                </p>
              {/if}
            </div>
          {:else if branchOpDialog.kind === 'delete'}
            <p class="branch-op-desc">
              确定要删除本地分支 <code class="branch-op-code">{branchOpDialog.entry.shortName}</code>{#if branchOpDialog.expectedOid}（锁定提交 <code class="branch-op-code" data-testid="branch-op-delete-expected-oid">{branchOpDialog.expectedOid.slice(0, 7)}</code>）{/if} 吗？默认仅安全删除已合并分支（<code>-d</code>）。
            </p>
            <label class="branch-op-checkbox-row" for="branch-op-delete-force-checkbox">
              <input
                id="branch-op-delete-force-checkbox"
                type="checkbox"
                data-testid="branch-op-delete-force-checkbox"
                checked={branchOpDialog.force}
                disabled={branchOpDialog.submitting || branchOpDialog.requiresReconfirmation}
                onchange={(e) => {
                  if (branchOpDialog?.kind === 'delete') {
                    branchOpDialog = {
                      ...branchOpDialog,
                      force: e.currentTarget.checked,
                      error: null,
                    };
                  }
                }}
              />
              <span>强制删除（<code>-D</code>，即使包含尚未合并的提交）</span>
            </label>
          {:else if branchOpDialog.kind === 'merge'}
            <p class="branch-op-desc">
              将 <code class="branch-op-code">{branchOpDialog.entry.shortName}</code> 合并到当前分支 <code class="branch-op-code">{repoStore.snapshot?.headBranch ?? 'HEAD'}</code>。如遇冲突将保留现场并交由 Working Copy 状态横幅处理。
            </p>
            <label class="branch-op-checkbox-row" for="branch-op-merge-noff-checkbox">
              <input
                id="branch-op-merge-noff-checkbox"
                type="checkbox"
                data-testid="branch-op-merge-noff-checkbox"
                checked={branchOpDialog.noFastForward}
                disabled={branchOpDialog.submitting}
                onchange={(e) => {
                  if (branchOpDialog?.kind === 'merge') {
                    branchOpDialog = {
                      ...branchOpDialog,
                      noFastForward: e.currentTarget.checked,
                      error: null,
                    };
                  }
                }}
              />
              <span>强制创建合并提交（<code>--no-ff</code>；未勾选时遵循仓库 <code>merge.ff</code> 配置）</span>
            </label>
          {:else if branchOpDialog.kind === 'rebase'}
            <p class="branch-op-desc">
              将当前分支 <code class="branch-op-code">{repoStore.snapshot?.headBranch ?? 'HEAD'}</code> 的提交变基至 <code class="branch-op-code">{branchOpDialog.entry.shortName}</code> 之上。该操作会重写当前分支提交历史；如遇冲突将保留现场并交由 Working Copy 状态横幅接管。
            </p>
          {:else}
            {@const currentTargetRef = branchOpDialog.targetRef}
            <div class="branch-op-field">
              <label class="branch-op-label" for="branch-op-checkout-select">选择分支或标签</label>
              <select
                id="branch-op-checkout-select"
                class="branch-op-input"
                data-testid="branch-op-checkout-select"
                value={checkoutDialogOptions.some((o) => o.value === currentTargetRef)
                  ? currentTargetRef
                  : ''}
                disabled={branchOpDialog.submitting}
                onchange={(e) => {
                  if (branchOpDialog?.kind === 'checkout' && e.currentTarget.value.length > 0) {
                    branchOpDialog = {
                      ...branchOpDialog,
                      targetRef: e.currentTarget.value,
                      error: null,
                    };
                  }
                }}
              >
                <option value="">请选择目标引用或下方直接输入…</option>
                {#each checkoutDialogOptions as opt (opt.value)}
                  <option value={opt.value} disabled={opt.isHead}>
                    {opt.label}
                  </option>
                {/each}
              </select>
            </div>
            <div class="branch-op-field">
              <label class="branch-op-label" for="branch-op-checkout-input">目标引用 / 提交 OID</label>
              <input
                id="branch-op-checkout-input"
                type="text"
                class="branch-op-input"
                data-testid="branch-op-checkout-input"
                placeholder="例如 refs/heads/main、v1.0.0 或提交 SHA"
                value={branchOpDialog.targetRef}
                disabled={branchOpDialog.submitting}
                oninput={(e) => {
                  if (branchOpDialog?.kind === 'checkout') {
                    branchOpDialog = {
                      ...branchOpDialog,
                      targetRef: e.currentTarget.value,
                      error: null,
                    };
                  }
                }}
              />
            </div>
          {/if}

          {#if branchOpDialog.error !== null}
            <div
              class="error-banner"
              role="alert"
              data-testid="branch-op-dialog-error"
              data-error-code={branchOpDialog.error.code}
            >
              [{branchOpDialog.error.code}] {branchOpDialog.error.message}
            </div>
          {/if}

          <footer class="branch-op-dialog-footer">
            <button
              type="button"
              class="branch-op-btn"
              data-testid="branch-op-cancel-btn"
              disabled={branchOpDialog.submitting}
              onclick={closeBranchOpDialog}
            >
              取消
            </button>
            <button
              type="submit"
              class={[
                'branch-op-btn',
                branchOpDialog.kind === 'delete'
                  ? 'branch-op-btn-danger'
                  : 'branch-op-btn-primary',
              ]}
              data-testid="branch-op-confirm-btn"
              disabled={branchOpDialog.submitting ||
                (branchOpDialog.kind === 'rename' && !renameDialogValidation.valid) ||
                (branchOpDialog.kind === 'delete' && branchOpDialog.requiresReconfirmation) ||
                (branchOpDialog.kind === 'checkout' && branchOpDialog.targetRef.trim().length === 0)}
              aria-busy={branchOpDialog.submitting ? 'true' : undefined}
            >
              {#if branchOpDialog.submitting}
                执行中…
              {:else if branchOpDialog.kind === 'rename'}
                确认重命名
              {:else if branchOpDialog.kind === 'delete'}
                {branchOpDialog.force ? '强制删除分支' : '删除分支'}
              {:else if branchOpDialog.kind === 'merge'}
                开始合并
              {:else if branchOpDialog.kind === 'rebase'}
                开始变基
              {:else}
                检出
              {/if}
            </button>
          </footer>
        </form>
      </div>
    </div>
  {/if}

  <!-- 11D.1 正式接入 CloneDialog（独立分组选择、原生窗口关闭协调在途 Clone 取消等待、成功校验交付身份并按单调序号刷新书签） -->
  <CloneDialog
    open={pendingCloneRequest !== null}
    folderId={pendingCloneRequest?.folderId ?? null}
    suggestedTargetPath={pendingCloneRequest?.suggestedTargetPath ?? null}
    folders={bookmarksSnapshot?.folders ?? []}
    onClose={handleCloneDialogClose}
    onCloseCoordinatorReady={(coordinator) => {
      activeCloneCloseCoordinator = coordinator;
    }}
    onCloned={(result) => {
      void handleCloneDialogCloned(result);
    }}
  />

  {#if activeRepoNeedsRecovery && repoStore.activeRepoId !== null}
    <div
      class="clone-slot-bar"
      role="alert"
      data-testid="branch-recovery-banner"
    >
      <span>
        {activeRepoRecoveryReason ??
          '分支写入已成功，但后续状态刷新失败，请先刷新恢复后再继续操作。'}
      </span>
      <button
        type="button"
        class="notice-close-btn"
        data-testid="branch-recovery-refresh-btn"
        onclick={() => {
          if (repoStore.activeRepoId !== null) {
            void recoverRepoAfterBranchRefreshFailure(repoStore.activeRepoId);
          }
        }}
      >
        刷新恢复
      </button>
    </div>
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
            disabled={repoIdentitySaving}
            onclick={() => {
              if (repoIdentitySaving) {
                activeShellNotice = '正在保存单仓身份配置，请等待保存完成后再切换设置页签。';
                return;
              }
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
            disabled={repoIdentitySaving}
            onclick={() => {
              if (repoIdentitySaving) {
                activeShellNotice = '正在保存单仓身份配置，请等待保存完成后再切换设置页签。';
                return;
              }
              settingsTab = 'general';
            }}
          >
            General Settings
          </button>
          <button
            type="button"
            role="tab"
            class={[
              'settings-tab-btn',
              settingsTab === 'identity' && 'settings-tab-btn-active',
            ]}
            data-testid="settings-tab-identity"
            aria-selected={settingsTab === 'identity'}
            onclick={() => {
              settingsTab = 'identity';
            }}
          >
            仓库身份
          </button>
        </div>
        <button
          type="button"
          class="notice-close-btn"
          data-testid="settings-close-btn"
          disabled={repoIdentitySaving}
          onclick={() => {
            if (repoIdentitySaving) {
              activeShellNotice = '正在保存单仓身份配置，请等待保存完成后再关闭设置面板。';
              return;
            }
            settingsOpen = false;
          }}
        >
          {repoIdentitySaving ? '保存中…' : '关闭设置'}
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
        {:else if settingsTab === 'general'}
          <GeneralSettings store={settingsStore} autoLoad={false} />
        {:else}
          <RepoIdentity
            repoId={repoStore.activeRepoId}
            repoLabel={activeRepoLabel}
            onClose={() => {
              if (!repoIdentitySaving) {
                settingsOpen = false;
              }
            }}
            onSaved={handleRepoIdentitySaved}
            recoverRepo={handleRepoIdentityRecover}
            onSavingChange={(saving) => {
              repoIdentitySaving = saving;
            }}
          />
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
      <!-- 左栏：严格按 Tower 五分区顺序组织（WORKSPACE / BRANCHES / REMOTES / TAGS / SUBMODULES），顶部提供 Bookmarks 视图入口 -->
      <div
        class="sidebar-column"
        data-testid="sidebar-slot"
        data-focus-scope="sidebar"
        data-sidebar-sections={TOWER_SIDEBAR_SECTIONS.join(',')}
      >
        <Sidebar
          workingCopyChangeCount={repoStore.snapshot?.files.length ?? 0}
          branches={sidebarBranches}
          remotes={sidebarRemotes}
          tags={sidebarTags}
          refTree={activeRepoRefs}
          selectedRef={sidebarSelectedRef}
          branchesDirty={sidebarBranchesDirty}
          isBusy={isAnyOperationBusy}
          branchesDisabled={activeRepoNeedsRecovery}
          selectedId={sidebarSelectedId}
          deliveredWaves={APP_SHELL_DELIVERED_WAVES}
          focus={appFocusStore}
          platform={keyboardPlatform}
          showBookmarksEntry={true}
          bookmarksSelected={activeView === 'bookmarks'}
          onSelect={handleSidebarSelect}
          onSelectBookmarks={switchToBookmarksView}
          onBrowseRef={handleSidebarBrowseRef}
          onCheckoutRef={handleSidebarCheckoutRef}
          onNewBranchFrom={(entry) =>
            openNewBranchDialog(resolveFullRefNameForEntry(entry))
          }
          onRenameBranch={openRenameBranchDialog}
          onDeleteBranch={openDeleteBranchDialog}
          onMergeIntoCurrent={openMergeBranchDialog}
          onRebaseCurrentOnto={openRebaseBranchDialog}
        />
      </div>

      {#if activeView !== 'bookmarks'}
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
    {/if}

    {#if activeView === 'bookmarks'}
      <!-- 书签与最近仓库管理视图：支持分组、差值摘要刷新、同仓聚焦、Init 新仓与 CloneDialog 入口 -->
      <main
        class="bookmarks-column"
        data-testid="bookmarks-slot"
        data-focus-scope="bookmarks"
        aria-label="仓库书签管理视图"
      >
        <Bookmarks
          active={activeView === 'bookmarks'}
          autoLoad={true}
          snapshot={externalBookmarksSnapshot}
          activeRepoId={repoStore.activeRepoId}
          activeWorktreePath={repoStore.snapshot?.worktreePath ?? null}
          {openRepoIds}
          {openRepoPaths}
          {openWindowsByRepoId}
          preferredWindowLabel={null}
          onSnapshotChange={handleBookmarksSnapshotUpdated}
          onOpenRepo={handleBookmarksOpenRepoResult}
          onRepoInitialized={handleBookmarksRepoInitialized}
          onRequestClone={handleBookmarksRequestClone}
        />
      </main>
    {:else if activeView === 'history'}
      <!-- 历史视图中栏：接入 CommitList 虚拟分页历史列表与 ref 筛选（使用 refreshSeq 定向刷新，保留有效提交选择，R1-P1-12 & R1-P1-15） -->
      <main
        class="center-column"
        data-testid="center-slot"
        data-focus-scope="commit_list"
        aria-label="提交历史列表区"
      >
        <div class="history-list-slot" data-testid="history-list-slot">
          <CommitList
            repoId={repoStore.activeRepoId}
            refName={historyRefName}
            refs={activeRepoRefs}
            refreshSeq={historyRefreshSeq}
            selectedOid={selectedCommitOid}
            autoSelectFirst={true}
            autoLoad={true}
            focus={appFocusStore}
            onSelectCommit={handleSelectHistoryCommit}
            onRefChange={handleHistoryRefChange}
          />
        </div>
      </main>

      <!-- 中-右栏垂直可调分隔线 -->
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

      <!-- 历史视图右栏：接入 CommitDetails 提交详情、多父切换与内置 DiffViewer -->
      <section
        class="right-column"
        data-testid="right-slot"
        data-focus-scope="diff_viewer"
        aria-label="提交详情与 Diff 检视区"
      >
        <div class="commit-details-slot" data-testid="commit-details-slot">
          <CommitDetails
            repoId={repoStore.activeRepoId}
            commitOid={selectedCommitOid}
            stateVersion={repoStore.stateVersion}
            indexVersion={repoStore.indexVersion}
            refs={activeRepoRefs}
            viewMode={diffViewMode}
            ignoreWhitespace={ignoreWhitespace}
            theme={resolvedDiffTheme}
            resolvePreview={effectiveResolvePreview}
            releasePreview={effectiveReleasePreview}
            focus={appFocusStore}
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
          </CommitDetails>
        </div>
      </section>
    {:else}
      <!-- 中栏：Working Copy 垂直分栏（默认视图，100% 保持既有 10F / a01-a16 DOM 结构与 testid） -->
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
                    isBusy={isAnyOperationBusy}
                    onContinueOperation={() => runRepoOperationExit('continue')}
                    onSkipOperation={() => runRepoOperationExit('skip')}
                    onAbortOperation={() => runRepoOperationExit('abort')}
                    onRetryError={async () => {
                      if (repoStore.activeRepoId !== null) {
                        if (activeRepoNeedsRecovery) {
                          await recoverRepoAfterBranchRefreshFailure(repoStore.activeRepoId);
                        } else {
                          await rescanRepoSnapshot(repoStore.activeRepoId);
                        }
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
                  allowAmendWithoutStaged={true}
                  isBusy={isAnyOperationBusy}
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
                  refs={activeRepoRefs}
                  isBusy={isAnyOperationBusy}
                  commitExecutor={executeRepoCommit}
                  refreshSnapshot={rescanRepoSnapshot}
                  onCommitSuccess={handleCommitSuccess}
                  onSnapshotRefreshed={handleIncomingSnapshot}
                  onAmendChange={handleComposerAmendChange}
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
                  isBusy={isAnyOperationBusy}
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
    {/if}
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

  .branch-op-dialog-layer {
    position: fixed;
    inset: 0;
    z-index: 65;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--space-3);
  }

  .branch-op-dialog-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: rgba(0, 0, 0, 0.42);
    cursor: default;
  }

  .branch-op-dialog {
    position: relative;
    z-index: 1;
    width: 100%;
    max-width: 27.5rem;
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    box-shadow: 0 1rem 2.5rem rgba(0, 0, 0, 0.25);
    overflow: hidden;
  }

  .branch-op-dialog-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .branch-op-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .branch-op-dialog-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding: var(--space-3);
  }

  .branch-op-desc {
    margin: 0;
    font-size: var(--font-size-sm);
    color: var(--text-secondary);
    line-height: var(--line-height-base);
  }

  .branch-op-code {
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .branch-op-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .branch-op-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .branch-op-input {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-sm);
  }

  .branch-op-input:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .branch-op-input-invalid {
    border-color: var(--status-error-text);
  }

  .branch-op-field-error {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--status-error-text);
  }

  .branch-op-checkbox-row {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    font-size: var(--font-size-sm);
    color: var(--text-primary);
    cursor: pointer;
  }

  .branch-op-dialog-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding-top: var(--space-1);
    border-top: var(--space-hairline) solid var(--border-subtle);
  }

  .branch-op-btn {
    padding: var(--space-1) var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .branch-op-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .branch-op-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .branch-op-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .branch-op-btn-danger {
    background: var(--status-error-bg);
    border-color: var(--status-error-text);
    color: var(--status-error-text);
    font-weight: 600;
  }

  .shell-view-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-surface);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .shell-view-tabs {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }

  .shell-view-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .shell-view-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    color: var(--text-primary);
  }

  .shell-view-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .shell-view-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .shell-view-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
    color: var(--text-primary);
    font-weight: 600;
  }

  .shell-view-meta {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .shell-view-pill {
    padding: var(--space-hairline) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .shell-view-pill-accent {
    border-color: var(--accent-primary);
    background: var(--bg-selected);
    color: var(--accent-primary);
    font-weight: 600;
  }

  .clone-slot-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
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

  .bookmarks-column {
    flex: 1;
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
    background: var(--bg-panel);
    overflow: hidden;
  }

  .history-list-slot {
    flex: 1;
    height: 100%;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .commit-details-slot {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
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
