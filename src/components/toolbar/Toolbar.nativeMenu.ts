import { TAURI_ACTION_EVENT_NAME, getActionById } from '$lib/actions';
import {
  normalizeCommandError,
  type CommandError,
  type IpcEventEnvelope,
  type UnlistenFn,
} from '$lib/ipc';
import {
  extractPayloadRepoGeneration,
  parseNativeMenuActionPayload,
} from './Toolbar.capability';
import {
  TOOLBAR_ACTION_IDS,
  sanitizeToolbarError,
  type ToolbarActionSkipReason,
  type ToolbarControllerOptions,
  type ToolbarDispatchMeta,
  type ToolbarDispatchOutcome,
  type ToolbarNativeMenuEventOptions,
} from './Toolbar.types';

/** 原生菜单事件定向校验结果：要么被守卫拒绝产出结构化结果，要么通过校验继续分发 */
export type NativeMenuEnvelopeResolution =
  | { kind: 'rejected'; outcome: ToolbarDispatchOutcome }
  | { kind: 'ready'; actionId: string; meta: ToolbarDispatchMeta };

/**
 * 统一校验原生菜单动作的窗口标签、活动窗口、目标仓库与选择代次守卫（10F P0-07）：
 * 严格保持 window_mismatch -> inactive_window -> repo_mismatch -> stale_generation 短路顺序。
 */
export function validateNativeMenuGuards(params: {
  targetWindowLabel: string | null;
  currentWindowLabel: string | null;
  isWindowActive: boolean;
  checkRepoMatch: boolean;
  targetRepoId: string | null;
  currentRepoId: string | null;
  expectedEpoch: number | null;
  currentEpoch: number | null;
}): ToolbarActionSkipReason | null {
  const normalizedTargetWindow =
    typeof params.targetWindowLabel === 'string' &&
    params.targetWindowLabel.trim().length > 0
      ? params.targetWindowLabel.trim()
      : null;

  if (
    normalizedTargetWindow !== null &&
    typeof params.currentWindowLabel === 'string' &&
    params.currentWindowLabel.trim().length > 0 &&
    params.currentWindowLabel.trim() !== normalizedTargetWindow
  ) {
    return 'window_mismatch';
  }

  if (!params.isWindowActive) {
    return 'inactive_window';
  }

  if (
    params.checkRepoMatch &&
    params.targetRepoId !== null &&
    params.currentRepoId !== params.targetRepoId
  ) {
    return 'repo_mismatch';
  }

  if (
    params.expectedEpoch !== null &&
    params.currentEpoch !== null &&
    params.currentEpoch !== params.expectedEpoch
  ) {
    return 'stale_generation';
  }

  return null;
}

/** 针对直接调用 dispatch(..., 'native_menu', meta) 时的原生菜单前置守卫校验 */
export function validateNativeMenuDispatchMeta(
  meta: ToolbarDispatchMeta | undefined,
  options: Pick<
    ToolbarControllerOptions,
    | 'getWindowLabel'
    | 'isWindowActive'
    | 'getActiveRepoId'
    | 'getSelectionEpoch'
    | 'getRepoGeneration'
  >,
): ToolbarActionSkipReason | null {
  const targetWindowLabel =
    typeof meta?.targetWindowLabel === 'string' &&
    meta.targetWindowLabel.trim().length > 0
      ? meta.targetWindowLabel.trim()
      : null;
  const currentWindowLabel =
    meta?.currentWindowLabel !== undefined
      ? meta.currentWindowLabel
      : options.getWindowLabel
        ? options.getWindowLabel()
        : null;
  const isWindowActive =
    meta?.isWindowActive ?? (options.isWindowActive ? options.isWindowActive() : true);
  const checkRepoMatch = options.getActiveRepoId !== undefined;
  const targetRepoId =
    meta?.targetRepoId !== undefined ? meta.targetRepoId : null;
  const currentRepoId = options.getActiveRepoId ? options.getActiveRepoId() : null;
  const expectedEpoch =
    meta?.expectedSelectionEpoch ?? meta?.expectedGeneration ?? null;
  const currentEpochGetter =
    options.getSelectionEpoch ?? options.getRepoGeneration;
  const currentEpoch = currentEpochGetter !== undefined ? currentEpochGetter() : null;

  return validateNativeMenuGuards({
    targetWindowLabel,
    currentWindowLabel,
    isWindowActive,
    checkRepoMatch,
    targetRepoId,
    currentRepoId,
    expectedEpoch,
    currentEpoch,
  });
}

/**
 * 解析 Tauri 原生菜单 IPC 事件信封并执行窗口/活动态/仓库/选择代次四重隔离校验：
 * 若信封非受支持的动作事件返回 null；守卫命中返回 rejected；全部通过返回 ready 分发参数。
 */
export function resolveNativeMenuEnvelope(
  envelope: IpcEventEnvelope<unknown>,
  menuOpts: ToolbarNativeMenuEventOptions | undefined,
  options: Pick<
    ToolbarControllerOptions,
    | 'getWindowLabel'
    | 'isWindowActive'
    | 'getActiveRepoId'
    | 'getSelectionEpoch'
    | 'getRepoGeneration'
  >,
): NativeMenuEnvelopeResolution | null {
  const parsed = parseNativeMenuActionPayload(envelope.eventName, envelope.payload);
  if (!parsed) {
    return null;
  }

  const currentWindowLabel =
    menuOpts?.currentWindowLabel !== undefined
      ? menuOpts.currentWindowLabel
      : options.getWindowLabel
        ? options.getWindowLabel()
        : null;

  const windowActive =
    menuOpts?.isWindowActive ??
    (options.isWindowActive ? options.isWindowActive() : true);

  // 目标 repoId 优先采用载荷 repoId，其次信封 repoId；不匹配当前活动仓库直接丢弃不串仓
  const targetRepoId =
    parsed.repoId ??
    (typeof envelope.repoId === 'string' && envelope.repoId.trim().length > 0
      ? envelope.repoId.trim()
      : null);
  const hasActiveRepoChecker =
    menuOpts?.activeRepoId !== undefined || options.getActiveRepoId !== undefined;
  const currentRepoId =
    menuOpts?.activeRepoId !== undefined
      ? menuOpts.activeRepoId
      : options.getActiveRepoId
        ? options.getActiveRepoId()
        : null;

  const payloadEpoch =
    parsed.selectionEpoch ??
    extractPayloadRepoGeneration(envelope.payload) ??
    menuOpts?.expectedSelectionEpoch ??
    menuOpts?.expectedGeneration ??
    null;
  const currentEpochGetter =
    options.getSelectionEpoch ?? options.getRepoGeneration;
  const currentEpoch = currentEpochGetter !== undefined ? currentEpochGetter() : null;

  const guardReason = validateNativeMenuGuards({
    targetWindowLabel: parsed.windowLabel,
    currentWindowLabel,
    isWindowActive: windowActive,
    checkRepoMatch: hasActiveRepoChecker,
    targetRepoId,
    currentRepoId,
    expectedEpoch: payloadEpoch,
    currentEpoch,
  });

  if (guardReason !== null) {
    return {
      kind: 'rejected',
      outcome: {
        actionId: parsed.actionId,
        source: 'native_menu',
        executed: false,
        deduplicated: false,
        reason: guardReason,
      },
    };
  }

  const eventKey =
    parsed.invocationId === null && Number.isFinite(envelope.seq) && envelope.seq > 0
      ? `${envelope.eventName}#${envelope.seq}`
      : null;

  return {
    kind: 'ready',
    actionId: parsed.actionId,
    meta: {
      invocationId: parsed.invocationId,
      eventKey,
      targetWindowLabel: parsed.windowLabel,
      currentWindowLabel,
      targetRepoId,
      expectedSelectionEpoch: payloadEpoch,
      expectedGeneration: payloadEpoch,
      isWindowActive: windowActive,
      contextOverride: menuOpts?.contextOverride,
    },
  };
}

/** 原生菜单 IPC 事件监听生命周期管理器 */
export interface NativeMenuBindingManager {
  isBound(): boolean;
  bind(actionIds?: readonly string[]): Promise<() => void>;
  unbind(): void;
}

/**
 * 创建原生菜单 IPC 事件监听管理器：
 * - 同时绑定全局 `turret:action` 与各动作专属 `action.eventId`，由上层控制器统一去重；
 * - 任一注册失败或等待期间控制器销毁/重绑时立即回滚并释放全部已取得 unlisten 句柄。
 */
export function createNativeMenuBindingManager(params: {
  subscribeEvent: NonNullable<ToolbarControllerOptions['subscribeEvent']>;
  isDisposed(): boolean;
  onEnvelope(envelope: IpcEventEnvelope<unknown>): void;
  onError(error: CommandError): void;
  onStateChange(): void;
}): NativeMenuBindingManager {
  let nativeMenuUnlistens: UnlistenFn[] = [];
  let nativeMenuBound = false;
  let nativeMenuBindingGeneration = 0;

  function unbind(): void {
    nativeMenuBindingGeneration += 1;
    const toRelease = nativeMenuUnlistens;
    nativeMenuUnlistens = [];
    nativeMenuBound = false;
    for (const unlisten of toRelease) {
      try {
        unlisten();
      } catch {
        // 忽略单项解绑异常
      }
    }
  }

  async function bind(
    actionIds: readonly string[] = [
      TOOLBAR_ACTION_IDS.OPEN_QUICKLY,
      TOOLBAR_ACTION_IDS.OPEN_REPO,
      TOOLBAR_ACTION_IDS.REFRESH,
    ],
  ): Promise<() => void> {
    unbind();
    if (params.isDisposed()) {
      return () => {};
    }

    const generation = nativeMenuBindingGeneration;
    const eventNames = new Set<string>([TAURI_ACTION_EVENT_NAME]);
    for (const id of actionIds) {
      const def = getActionById(id);
      if (def) {
        eventNames.add(def.eventId);
      }
    }

    const acquired: UnlistenFn[] = [];
    const rollbackAcquired = (): void => {
      for (const prev of acquired) {
        try {
          prev();
        } catch {
          // 忽略单次解绑异常，确保后续句柄全部释放
        }
      }
      acquired.length = 0;
    };

    try {
      for (const eventName of eventNames) {
        const unlisten = await params.subscribeEvent<unknown>(eventName, (envelope) => {
          if (params.isDisposed() || generation !== nativeMenuBindingGeneration) {
            return;
          }
          params.onEnvelope(envelope);
        });

        if (params.isDisposed() || generation !== nativeMenuBindingGeneration) {
          try {
            unlisten();
          } catch {
            // 忽略单次解绑异常
          }
          rollbackAcquired();
          return () => {};
        }
        acquired.push(unlisten);
      }
    } catch (err) {
      rollbackAcquired();
      if (generation === nativeMenuBindingGeneration) {
        nativeMenuBound = false;
        params.onError(sanitizeToolbarError(normalizeCommandError(err)));
        params.onStateChange();
      }
      throw err;
    }

    nativeMenuUnlistens = acquired;
    nativeMenuBound = true;
    params.onStateChange();

    return () => {
      if (generation === nativeMenuBindingGeneration) {
        unbind();
        params.onStateChange();
      }
    };
  }

  return {
    isBound(): boolean {
      return nativeMenuBound;
    },
    bind,
    unbind,
  };
}
