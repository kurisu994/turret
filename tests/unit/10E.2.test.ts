import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { render } from 'svelte/server';
import { describe, expect, it, vi } from 'vitest';
import { getActionById } from '$lib/actions';
import {
  IPC_COMMANDS,
  createIpcChannel,
  getActiveIpcChannelCount,
  setIpcTransportAdapter,
  type AiGenerateCommitRequest,
  type AllowedActions,
  type CommandError,
  type CommitRequest,
  type IpcChannelLike,
  type IpcStreamFrame,
  type RepoSnapshot,
} from '$lib/ipc';
import { createActionsStore } from '$stores/actions.svelte';
import { createFocusStore } from '$stores/focus.svelte';
import { createRepoStore } from '$stores/repo.svelte';
import {
  AI_GENERATE_ACTION_ID,
  MAX_AI_REQUEST_TERMINALS,
  createAiControlsController,
  createDraftStore,
  defaultAiGenerationTransport,
  evaluateAiConfigurationReadiness,
  getAiGenerateShortcutLabel,
  matchesAiGenerateShortcut,
  resolveDomFocusContext,
  sanitizeAiError,
  sanitizeAiErrorMessage,
  type AiCancelErrorContext,
  type AiGenerationTransport,
  type AiKeyboardEventLike,
  type AiStreamCancelReason,
  type AppError,
  type DraftStore,
} from '$stores/draft.svelte';
import AiControls from '../../src/components/working-copy/AiControls.svelte';
import Composer from '../../src/components/working-copy/Composer.svelte';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  const defaultAllowed: AllowedActions = {
    hasStagedChanges: true,
    canCommit: true,
    canStage: true,
    canUnstage: true,
    canContinueOperation: false,
    canSkipOperation: false,
    canAbortOperation: false,
    canCreateBranchAtHead: true,
  };

  return {
    repoId: 'repo-10e2',
    worktreePath: '/tmp/turret-10e2',
    gitDirPath: '/tmp/turret-10e2/.git',
    stateVersion: 5,
    indexVersion: 3,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: '11223344556677889900aabbccddeeff00112233',
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [
      {
        repoPath: 'src/app.ts',
        displayPath: 'src/app.ts',
        indexStatus: 'Modified',
        worktreeStatus: 'Modified',
        oldPath: null,
        isConflicted: false,
      },
    ],
    ...overrides,
    allowedActions: {
      ...defaultAllowed,
      ...(overrides.allowedActions ?? {}),
    },
  };
}

/** 刷新多轮微任务队列，保证异步 Channel 建立、Promise 链与队列任务完全稳定 */
async function flushMicrotasks(rounds = 6): Promise<void> {
  for (let i = 0; i < rounds; i += 1) {
    await Promise.resolve();
  }
}

interface MockActiveCall {
  request: AiGenerateCommitRequest;
  channel: IpcChannelLike<IpcStreamFrame>;
  resolveInvoke: () => void;
  rejectInvoke: (err: unknown) => void;
  emit: (frame: IpcStreamFrame) => void;
}

/**
 * 构造可控 AI 流式传输桩（底层复用真实 createIpcChannel，同时校验零 Channel 泄漏）：
 * - 支持记录每次 generateCommitMessage 与 aiCancelGeneration 调用；
 * - 支持在首帧前、流中、末帧竞争精确注入帧或异常；
 * - 支持自定义取消异常或同步/异步 Channel 行为。
 */
function createMockAiTransport(options?: {
  onCancel?: (requestId: string) => Promise<void> | void;
  onGenerate?: (call: MockActiveCall) => void;
  autoResolveInvoke?: boolean;
}) {
  const calls: MockActiveCall[] = [];
  const callsByRequestId = new Map<string, MockActiveCall>();
  const cancelledRequestIds: string[] = [];

  const generateCommitMessage = vi.fn(
    (
      request: AiGenerateCommitRequest,
      channel: IpcChannelLike<IpcStreamFrame>,
    ): Promise<void> => {
      let resolveInvoke!: () => void;
      let rejectInvoke!: (err: unknown) => void;
      const promise = new Promise<void>((resolve, reject) => {
        resolveInvoke = resolve;
        rejectInvoke = reject;
      });

      const activeCall: MockActiveCall = {
        request,
        channel,
        resolveInvoke,
        rejectInvoke,
        emit: (frame) => {
          channel.emitLocal?.(frame);
        },
      };

      calls.push(activeCall);
      callsByRequestId.set(request.requestId, activeCall);
      options?.onGenerate?.(activeCall);

      if (options?.autoResolveInvoke === true) {
        resolveInvoke();
      }
      return promise;
    },
  );

  const cancelGeneration = vi.fn((requestId: string): Promise<void> | void => {
    cancelledRequestIds.push(requestId);
    return options?.onCancel?.(requestId);
  });

  const transport: AiGenerationTransport = {
    createChannel: (onMessage, binding) =>
      createIpcChannel<IpcStreamFrame>(onMessage, binding),
    generateCommitMessage,
    cancelGeneration,
  };

  return {
    transport,
    calls,
    callsByRequestId,
    cancelledRequestIds,
    generateCommitMessage,
    cancelGeneration,
    getLastCall(): MockActiveCall {
      const last = calls[calls.length - 1];
      if (!last) {
        throw new Error('Expected at least one generateCommitMessage call');
      }
      return last;
    },
  };
}

function makeKeyEvent(
  overrides: Partial<AiKeyboardEventLike> = {},
): AiKeyboardEventLike & {
  preventDefaultCount: number;
  stopPropagationCount: number;
} {
  const event: AiKeyboardEventLike & {
    preventDefaultCount: number;
    stopPropagationCount: number;
  } = {
    key: 'G',
    code: 'KeyG',
    metaKey: false,
    ctrlKey: false,
    altKey: false,
    shiftKey: true,
    repeat: false,
    defaultPrevented: false,
    preventDefaultCount: 0,
    stopPropagationCount: 0,
    preventDefault() {
      event.defaultPrevented = true;
      event.preventDefaultCount += 1;
    },
    stopPropagation() {
      event.stopPropagationCount += 1;
    },
    ...overrides,
  };
  return event;
}

describe('10E.2 Cmd/Ctrl+Shift+G 快捷键触发、动作表联动与防重复触发（a11 / a14）', () => {
  it('严格对齐 ACTION_CATALOG 的 composer.ai_generate 定义与 macOS/Windows 双端键位', () => {
    const action = getActionById(AI_GENERATE_ACTION_ID);
    expect(action).toBeDefined();
    expect(action?.id).toBe('composer.ai_generate');
    expect(action?.macosShortcut).toBe('Cmd+Shift+G');
    expect(action?.windowsShortcut).toBe('Ctrl+Shift+G');
    expect(action?.focusScopes).toEqual(['working_copy', 'composer']);
    expect(action?.textInputPriority).toBe('app_handles');
    expect(action?.cancellable).toBe(true);
    expect(action?.implementedInWave).toBe('10E.2');

    expect(getAiGenerateShortcutLabel('macos')).toBe('Cmd+Shift+G');
    expect(getAiGenerateShortcutLabel('windows')).toBe('Ctrl+Shift+G');

    const macEvent = makeKeyEvent({ metaKey: true, shiftKey: true, key: 'g' });
    const winEvent = makeKeyEvent({ ctrlKey: true, shiftKey: true, key: 'G' });

    expect(matchesAiGenerateShortcut(macEvent, 'macos')).toBe(true);
    expect(matchesAiGenerateShortcut(winEvent, 'macos')).toBe(false);
    expect(matchesAiGenerateShortcut(winEvent, 'windows')).toBe(true);
    expect(matchesAiGenerateShortcut(macEvent, 'windows')).toBe(false);
  });

  it('Cmd+Shift+G（macOS）与 Ctrl+Shift+G（Windows）在 composer（含文本输入聚焦）与 working_copy 触发生成，异作用域拒绝，且严防按键连发、同事件双触发与进行中重复触发', async () => {
    const mock = createMockAiTransport();
    const store = createDraftStore({
      repoId: 'repo-10e2',
      indexVersion: 3,
      aiTransport: mock.transport,
    });
    const actions = createActionsStore();
    const snap = makeSnapshot({ repoId: 'repo-10e2', indexVersion: 3 });

    let platform: 'macos' | 'windows' = 'macos';
    const startedRequests: AiGenerateCommitRequest[] = [];

    const controller = createAiControlsController({
      getStore: () => store,
      getActions: () => actions,
      getSnapshot: () => snap,
      getAiConfigured: () => true,
      getPlatform: () => platform,
      getTransport: () => mock.transport,
      onGenerateStart: (req) => startedRequests.push(req),
    });

    const unregister = controller.mountActionHandler();
    expect(actions.hasHandler(AI_GENERATE_ACTION_ID)).toBe(true);

    // 1. FocusStore 在启用 10E.2 波次时识别文本输入态下的 app_handles 裁决
    const focus = createFocusStore({
      actions,
      deliveredWaves: ['10P', '10E.2'],
      initialScope: 'composer',
      platform: 'macos',
    });
    focus.syncFromRepoSnapshot(snap);
    focus.enterTextInput('composer');
    const resolved = focus.resolveKeyboardAction(
      makeKeyEvent({ metaKey: true, shiftKey: true, key: 'G' }),
    );
    expect(resolved.outcome).toBe('execute');
    expect(resolved.actionId).toBe('composer.ai_generate');

    // 2. 异作用域（sidebar / diff_viewer）不拦截、不触发
    const sidebarRes = await controller.handleKeyDown(
      makeKeyEvent({ metaKey: true, shiftKey: true, key: 'g' }),
      { focusScope: 'sidebar', isTextInputFocused: false },
    );
    expect(sidebarRes.handled).toBe(false);
    expect(sidebarRes.triggered).toBe(false);
    expect(sidebarRes.reason).toBe('scope_mismatch');
    expect(mock.generateCommitMessage).not.toHaveBeenCalled();

    // 3. 按住连发（repeat: true）被静默抑制
    const repeatEv = makeKeyEvent({
      metaKey: true,
      shiftKey: true,
      key: 'g',
      repeat: true,
    });
    const repeatRes = await controller.handleKeyDown(repeatEv, {
      focusScope: 'composer',
      isTextInputFocused: true,
    });
    expect(repeatRes.handled).toBe(true);
    expect(repeatRes.triggered).toBe(false);
    expect(repeatRes.reason).toBe('ignored_repeat');
    expect(mock.generateCommitMessage).not.toHaveBeenCalled();

    // 4. 在 composer 输入框聚焦态按 Cmd+Shift+G 精确触发一次生成
    const firstEv = makeKeyEvent({ metaKey: true, shiftKey: true, key: 'g' });
    const firstRes = await controller.handleKeyDown(firstEv, {
      focusScope: 'composer',
      isTextInputFocused: true,
    });
    expect(firstRes.handled).toBe(true);
    expect(firstRes.triggered).toBe(true);
    expect(firstEv.preventDefaultCount).toBe(1);
    expect(firstEv.stopPropagationCount).toBe(1);
    expect(store.isGenerating).toBe(true);
    expect(startedRequests).toHaveLength(1);
    expect(startedRequests[0]).toMatchObject({
      repoId: 'repo-10e2',
      indexVersion: 3,
      commitMode: 'normal',
      baseOid: snap.headOid,
      draftRevision: store.draftRevision,
    });

    // 5. 同一个事件若再次到达（模拟局部与全局监听同时存在），绝不双触发
    const dupSameEventRes = await controller.handleKeyDown(firstEv, {
      focusScope: 'composer',
      isTextInputFocused: true,
    });
    expect(dupSameEventRes.handled).toBe(false);
    expect(dupSameEventRes.triggered).toBe(false);
    expect(dupSameEventRes.reason).toBe('already_handled');

    // 6. 生成进行中再次按下新 Cmd+Shift+G 或重复调用 startGenerate，均防重入不发第二请求
    const inFlightEv = makeKeyEvent({ metaKey: true, shiftKey: true, key: 'G' });
    const inFlightRes = await controller.handleKeyDown(inFlightEv, {
      focusScope: 'working_copy',
      isTextInputFocused: false,
    });
    expect(inFlightRes.handled).toBe(true);
    expect(inFlightRes.triggered).toBe(false);
    expect(inFlightRes.reason).toBe('already_streaming');

    const dupStart = controller.startGenerate();
    expect(dupStart.started).toBe(false);
    expect(dupStart.skipReason).toBe('already_streaming');

    await flushMicrotasks();
    expect(mock.generateCommitMessage).toHaveBeenCalledTimes(1);

    // 完成第一轮请求
    const firstCall = mock.getLastCall();
    firstCall.emit({
      kind: 'delta',
      requestId: firstCall.request.requestId,
      operationId: firstCall.request.operationId,
      seq: 1,
      chunk: 'feat: trigger via macOS shortcut',
    });
    firstCall.emit({
      kind: 'completed',
      requestId: firstCall.request.requestId,
      operationId: firstCall.request.operationId,
      seq: 2,
      stateVersion: 5,
    });
    expect(store.streamPhase).toBe('completed');
    expect(getActiveIpcChannelCount()).toBe(0);

    // 7. 切换到 Windows 平台：Ctrl+Shift+G 在 working_copy 触发新生成
    platform = 'windows';
    const winEv = makeKeyEvent({ ctrlKey: true, shiftKey: true, key: 'g' });
    const winRes = await controller.handleKeyDown(winEv, {
      focusScope: 'working_copy',
      isTextInputFocused: false,
    });
    expect(winRes.handled).toBe(true);
    expect(winRes.triggered).toBe(true);
    await flushMicrotasks();
    expect(mock.generateCommitMessage).toHaveBeenCalledTimes(2);

    // 清理并验证卸载解绑动作处理器
    await controller.stop('user_cancel');
    unregister();
    expect(actions.hasHandler(AI_GENERATE_ACTION_ID)).toBe(false);
    expect(getActiveIpcChannelCount()).toBe(0);
  });

  it('无仓库、无暂存变更或 AI 未配置时禁用生成；Amend 模式下非空仓无新增暂存仍允许生成', async () => {
    const mock = createMockAiTransport();
    const store = createDraftStore({
      repoId: 'repo-10e2',
      indexVersion: 3,
      aiTransport: mock.transport,
    });

    let currentSnap: RepoSnapshot | null = null;
    let configured = true;

    const controller = createAiControlsController({
      getStore: () => store,
      getActions: () => null,
      getSnapshot: () => currentSnap,
      getAiConfigured: () => configured,
      getTransport: () => mock.transport,
    });

    // 无仓库
    expect(controller.canStartGenerate).toBe(false);
    expect(controller.generateDisabledReason).toContain('仓库');
    expect(controller.startGenerate().started).toBe(false);

    // 有仓库但未配置 AI
    currentSnap = makeSnapshot({ repoId: 'repo-10e2', indexVersion: 3 });
    configured = false;
    expect(controller.canStartGenerate).toBe(false);
    expect(controller.generateDisabledReason).toContain('配置');
    expect(controller.startGenerate().started).toBe(false);

    // 已配置但无暂存变更（normal 模式禁止）
    configured = true;
    currentSnap = makeSnapshot({
      repoId: 'repo-10e2',
      indexVersion: 3,
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: true,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: true,
      },
    });
    expect(controller.canStartGenerate).toBe(false);
    expect(controller.generateDisabledReason).toContain('暂存');

    // 切换到 Amend 模式（非 Unborn 仓库允许仅改说明生成）
    store.setAmend(true);
    expect(controller.canStartGenerate).toBe(true);
    const amendHandle = controller.startGenerate();
    expect(amendHandle.started).toBe(true);
    expect(amendHandle.request?.commitMode).toBe('amend');
    await flushMicrotasks();
    await controller.stop('user_cancel');
    expect(getActiveIpcChannelCount()).toBe(0);

    // Unborn 空仓即使勾选 Amend 也不允许无暂存生成
    currentSnap = makeSnapshot({
      repoId: 'repo-10e2',
      indexVersion: 3,
      headKind: 'Unborn',
      headOid: null,
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: false,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: false,
      },
    });
    expect(controller.canStartGenerate).toBe(false);
  });
});

type RaceScenarioKind =
  | 'stop'
  | 'manual_edit'
  | 'regenerate'
  | 'repo_switch'
  | 'index_changed'
  | 'amend_toggled';

type RaceTimingKind = 'pre_first_frame' | 'mid_stream' | 'final_frame_race';

const ALL_RACE_SCENARIOS: readonly RaceScenarioKind[] = [
  'stop',
  'manual_edit',
  'regenerate',
  'repo_switch',
  'index_changed',
  'amend_toggled',
];

const ALL_RACE_TIMINGS: readonly RaceTimingKind[] = [
  'pre_first_frame',
  'mid_stream',
  'final_frame_race',
];

const EXPECTED_CANCEL_REASON: Record<RaceScenarioKind, AiStreamCancelReason> = {
  stop: 'user_cancel',
  manual_edit: 'manual_edit',
  regenerate: 'superseded',
  repo_switch: 'repo_switch',
  index_changed: 'index_changed',
  amend_toggled: 'amend_toggled',
};

describe('10E.2 全量 6 种竞态取消场景 × 3 个时机（首帧前 / 流中 / 末帧竞争）完整矩阵（a12）', () => {
  const matrixCases: Array<{ scenario: RaceScenarioKind; timing: RaceTimingKind }> = [];
  for (const scenario of ALL_RACE_SCENARIOS) {
    for (const timing of ALL_RACE_TIMINGS) {
      matrixCases.push({ scenario, timing });
    }
  }

  it.each(matrixCases)(
    '竞态矩阵 [$scenario × $timing]：立即调用底层 aiCancelGeneration(requestId)、严格丢弃旧帧并保持唯一终态',
    async ({ scenario, timing }) => {
      const mock = createMockAiTransport();
      const origSubject = 'orig: keep user draft subject';
      const origBody = 'Original draft body line 1\nOriginal draft body line 2';

      const store = createDraftStore({
        repoId: 'repo-a',
        indexVersion: 3,
        initialSubject: origSubject,
        initialBody: origBody,
        aiTransport: mock.transport,
      });

      const firstHandle = store.startAiGeneration({
        repoId: 'repo-a',
        indexVersion: 3,
        baseOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
      });
      expect(firstHandle.started).toBe(true);
      expect(firstHandle.request).not.toBeNull();
      if (firstHandle.request === null) {
        throw new Error('Expected firstHandle.request to be non-null');
      }
      const firstRequest = firstHandle.request;

      // 等待异步 createIpcChannel 与底层 generateCommitMessage 启动
      await flushMicrotasks();
      expect(mock.generateCommitMessage).toHaveBeenCalledTimes(1);
      const firstCall = mock.callsByRequestId.get(firstRequest.requestId);
      expect(firstCall).toBeDefined();
      if (!firstCall) {
        throw new Error('Missing firstCall');
      }

      // 构造三种竞态时机
      if (timing === 'mid_stream') {
        firstCall.emit({
          kind: 'delta',
          requestId: firstRequest.requestId,
          operationId: firstRequest.operationId,
          seq: 1,
          chunk: 'feat(ai): mid-stream partial subject\n\nPartial body...',
        });
        expect(store.lastSeq).toBe(1);
        expect(store.previewSubject).toBe('feat(ai): mid-stream partial subject');
      } else if (timing === 'final_frame_race') {
        firstCall.emit({
          kind: 'delta',
          requestId: firstRequest.requestId,
          operationId: firstRequest.operationId,
          seq: 1,
          chunk: 'feat(ai): racing final subject\n\nRacing final body.',
        });
        // 末帧竞争：后端 completed 帧已在微任务队列中赶来，与取消操作同轮竞争
        queueMicrotask(() => {
          firstCall.emit({
            kind: 'completed',
            requestId: firstRequest.requestId,
            operationId: firstRequest.operationId,
            seq: 2,
            stateVersion: 5,
          });
          store.applyStreamFrame({
            kind: 'completed',
            requestId: firstRequest.requestId,
            operationId: firstRequest.operationId,
            seq: 3,
            stateVersion: 5,
          });
        });
      }

      // 执行 6 种竞态取消动作之一
      let secondRequestId: string | null = null;
      switch (scenario) {
        case 'stop':
          void store.stopAiGeneration('user_cancel');
          break;
        case 'manual_edit':
          store.setSubject('manual: user typed subject wins');
          store.setBody('Manual user body wins over AI stream');
          break;
        case 'regenerate': {
          const secondHandle = store.regenerateAiCommitMessage({
            repoId: 'repo-a',
            indexVersion: 3,
            baseOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
          });
          expect(secondHandle.started).toBe(true);
          expect(secondHandle.request).not.toBeNull();
          secondRequestId = secondHandle.request?.requestId ?? null;
          expect(secondRequestId).not.toBe(firstRequest.requestId);
          break;
        }
        case 'repo_switch':
          store.resetForRepoSwitch('repo-b', 1);
          break;
        case 'index_changed':
          store.onIndexVersionChanged(4);
          break;
        case 'amend_toggled':
          store.setAmend(true);
          break;
      }

      // 断言底层 aiCancelGeneration(firstRequest.requestId) 立即被精确调用一次
      expect(mock.cancelGeneration).toHaveBeenCalledTimes(1);
      expect(mock.cancelGeneration).toHaveBeenCalledWith(firstRequest.requestId);
      expect(mock.cancelledRequestIds).toEqual([firstRequest.requestId]);

      // 放行末帧竞争微任务与迟到旧帧
      await flushMicrotasks();

      // 注入旧请求迟到 delta / completed / failed / cancelled 残帧（同时走 Channel 与直接 applyStreamFrame）
      const lateFrames: IpcStreamFrame[] = [
        {
          kind: 'delta',
          requestId: firstRequest.requestId,
          operationId: firstRequest.operationId,
          seq: 10,
          chunk: 'POISON_LATE_DELTA',
        },
        {
          kind: 'completed',
          requestId: firstRequest.requestId,
          operationId: firstRequest.operationId,
          seq: 11,
          stateVersion: 99,
        },
        {
          kind: 'failed',
          requestId: firstRequest.requestId,
          operationId: firstRequest.operationId,
          seq: 12,
          error: {
            code: 'Internal',
            message: 'LATE_ERROR_MUST_BE_IGNORED',
            retryable: false,
            details: null,
          },
        },
        {
          kind: 'cancelled',
          requestId: firstRequest.requestId,
          operationId: firstRequest.operationId,
          seq: 13,
        },
      ];

      for (const frame of lateFrames) {
        firstCall.emit(frame);
        expect(store.applyStreamFrame(frame)).toBe(false);
      }

      // 校验第一请求的唯一终态记录（绝不发生二次终态跳变）：
      // 10I P0-09：末帧竞争中，若后端 completed 帧在取消确认前先经开放 Channel 到达，真实终态落定为 completed（同时本地保持 discardPreview/保稿且禁止采纳）
      const expectedTerminal = timing === 'final_frame_race' ? 'completed' : 'cancelled';
      const expectedReason =
        timing === 'final_frame_race' ? null : EXPECTED_CANCEL_REASON[scenario];
      const firstOutcome = await firstHandle.done;
      expect(firstOutcome.terminal).toBe(expectedTerminal);
      expect(firstOutcome.reason).toBe(expectedReason);

      const terminalRecord = store.getRequestTerminal(firstRequest.requestId);
      expect(terminalRecord).not.toBeNull();
      expect(terminalRecord?.terminal).toBe(expectedTerminal);
      expect(terminalRecord?.reason).toBe(expectedReason);
      expect(terminalRecord?.terminalTransitionCount).toBe(1);

      // 按场景分别校验草稿归属与新请求生命期
      if (scenario === 'manual_edit') {
        expect(store.subject).toBe('manual: user typed subject wins');
        expect(store.body).toBe('Manual user body wins over AI stream');
        expect(store.cancelledByManualEdit).toBe(true);
        expect(store.canAdoptPreview).toBe(false);
      } else if (scenario === 'repo_switch') {
        expect(store.repoId).toBe('repo-b');
        expect(store.subject).toBe('');
        expect(store.streamPhase).toBe('idle');
        store.resetForRepoSwitch('repo-a', 3);
        expect(store.subject).toBe(origSubject);
        expect(store.body).toBe(origBody);
      } else if (scenario === 'regenerate') {
        expect(secondRequestId).not.toBeNull();
        if (secondRequestId === null) {
          throw new Error('Expected secondRequestId to be non-null');
        }
        expect(mock.generateCommitMessage).toHaveBeenCalledTimes(2);
        const secondCall = mock.callsByRequestId.get(secondRequestId);
        expect(secondCall).toBeDefined();
        if (!secondCall) {
          throw new Error('Missing secondCall');
        }
        secondCall.emit({
          kind: 'delta',
          requestId: secondCall.request.requestId,
          operationId: secondCall.request.operationId,
          seq: 1,
          chunk: 'feat(ai): regenerated clean message\n\nFresh body.',
        });
        secondCall.emit({
          kind: 'completed',
          requestId: secondCall.request.requestId,
          operationId: secondCall.request.operationId,
          seq: 2,
          stateVersion: 5,
        });
        expect(store.streamPhase).toBe('completed');
        expect(store.previewSubject).toBe('feat(ai): regenerated clean message');
        expect(store.previewBody).toBe('Fresh body.');
        expect(store.previewSubject).not.toContain('POISON_LATE_DELTA');
        expect(store.getRequestTerminal(secondCall.request.requestId)?.terminal).toBe(
          'completed',
        );
        expect(store.subject).toBe(origSubject);
        expect(store.body).toBe(origBody);
      } else {
        expect(store.streamPhase).toBe('cancelled');
        expect(store.canAdoptPreview).toBe(false);
        expect(store.subject).toBe(origSubject);
        expect(store.body).toBe(origBody);
      }

      // 零 Channel 泄漏
      expect(getActiveIpcChannelCount()).toBe(0);
    },
  );

  it('首帧前极早期同步取消（createIpcChannel 尚未解析，uninvoked）：本地直接收口、零后端无效取消、不启动孤儿请求且零 Channel 泄漏', async () => {
    const mock = createMockAiTransport();
    const store = createDraftStore({
      repoId: 'repo-early',
      indexVersion: 1,
      initialSubject: 'keep early draft',
      aiTransport: mock.transport,
    });

    const handle = store.startAiGeneration({
      repoId: 'repo-early',
      indexVersion: 1,
    });
    expect(handle.started).toBe(true);
    const reqId = handle.request?.requestId ?? '';
    expect(reqId.length).toBeGreaterThan(0);
    expect(store.getRequestDispatchState(reqId)).toBe('uninvoked');

    // 同步立即取消（早于 createIpcChannel 的第一个微任务）：10I P0-09 uninvoked 直接本地收口，不发无谓后端取消
    store.cancelAiStream('user_cancel');

    expect(mock.cancelGeneration).not.toHaveBeenCalled();

    await flushMicrotasks();

    // createIpcChannel 解析后发现已取消，绝不发起多余的 generateCommitMessage 且立即销毁 Channel
    expect(mock.generateCommitMessage).not.toHaveBeenCalled();
    expect(mock.cancelGeneration).not.toHaveBeenCalled();
    expect(store.getRequestTerminal(reqId)?.terminal).toBe('cancelled');
    expect(store.getCancelLifecycle(reqId)?.cancelledBeforeInvoke).toBe(true);
    expect(store.getCancelLifecycle(reqId)?.backendConfirmed).toBe(false);
    expect(store.subject).toBe('keep early draft');
    expect(getActiveIpcChannelCount()).toBe(0);
  });
});

describe('10E.2 幂等取消、取消失败容错、唯一终态与错上下文帧拦截（a12）', () => {
  it('同一 requestId 重复取消严格幂等（仅调一次 aiCancelGeneration），取消失败保留开放 Channel 等待真实终态后零泄漏收口', async () => {
    // 1. 取消命令异步拒绝
    const asyncFailMock = createMockAiTransport({
      onCancel: () => Promise.reject(new Error('backend request already evicted')),
    });
    const store1 = createDraftStore({
      repoId: 'repo-idem',
      indexVersion: 2,
      initialSubject: 'keep on async cancel error',
      aiTransport: asyncFailMock.transport,
    });

    const h1 = store1.startAiGeneration({ repoId: 'repo-idem', indexVersion: 2 });
    await flushMicrotasks();
    const reqId1 = h1.request?.requestId ?? '';
    const call1 = asyncFailMock.getLastCall();

    await store1.stopAiGeneration('user_cancel');
    await store1.stopAiGeneration('user_cancel');
    store1.cancelAiStream('user_cancel');
    store1.resetForRepoSwitch('repo-other', 1);

    expect(asyncFailMock.cancelGeneration).toHaveBeenCalledTimes(1);
    expect(asyncFailMock.cancelGeneration).toHaveBeenCalledWith(reqId1);
    expect(store1.streamError).toBeNull();
    expect(store1.getCancelLifecycle(reqId1)?.phase).toBe('cancel_failed');
    expect(store1.isPreviewDiscarded(reqId1)).toBe(true);
    // 10I P0-09：in_flight 取消失败且尚未收到后端终态帧时，Channel 保持开放以承接真实终态
    expect(getActiveIpcChannelCount()).toBe(1);

    call1.emit({
      kind: 'cancelled',
      requestId: reqId1,
      operationId: call1.request.operationId,
      seq: 1,
    });
    expect(store1.getRequestTerminal(reqId1)?.terminal).toBe('cancelled');
    expect(getActiveIpcChannelCount()).toBe(0);

    // 2. 取消命令同步抛出异常
    const syncThrowMock = createMockAiTransport({
      onCancel: () => {
        throw new Error('sync transport failure');
      },
    });
    const store2 = createDraftStore({
      repoId: 'repo-idem-2',
      indexVersion: 2,
      initialSubject: 'keep on sync cancel throw',
      aiTransport: syncThrowMock.transport,
    });

    const h2 = store2.startAiGeneration({ repoId: 'repo-idem-2', indexVersion: 2 });
    await flushMicrotasks();
    const reqId2 = h2.request?.requestId ?? '';
    const call2 = syncThrowMock.getLastCall();

    expect(() => store2.setSubject('user manual edit despite cancel throw')).not.toThrow();
    expect(syncThrowMock.cancelGeneration).toHaveBeenCalledTimes(1);
    expect(syncThrowMock.cancelGeneration).toHaveBeenCalledWith(reqId2);
    expect(store2.subject).toBe('user manual edit despite cancel throw');
    expect(store2.streamPhase).toBe('cancelled');
    // 10I P0-09：取消异常时绝不伪造后端终态也不提前关闭 Channel，待真实终态到达后安全收口释放
    expect(store2.getRequestTerminal(reqId2)).toBeNull();
    expect(store2.getCancelLifecycle(reqId2)?.phase).toBe('cancel_failed');
    expect(store2.isPreviewDiscarded(reqId2)).toBe(true);
    expect(getActiveIpcChannelCount()).toBe(1);

    call2.emit({
      kind: 'cancelled',
      requestId: reqId2,
      operationId: call2.request.operationId,
      seq: 1,
    });
    expect(store2.getRequestTerminal(reqId2)?.terminal).toBe('cancelled');
    expect(store2.subject).toBe('user manual edit despite cancel throw');
    expect(getActiveIpcChannelCount()).toBe(0);
  });

  it('每个请求保证唯一终态：completed 先达则忽略后续 failed/cancelled/invoke 拒绝；failed 先达则忽略后续 completed', async () => {
    // 场景 A：completed 先达 + 后续残帧与底层 invoke 迟到拒绝均不得改写终态
    const mockA = createMockAiTransport({ autoResolveInvoke: false });
    const storeA = createDraftStore({
      repoId: 'repo-term',
      indexVersion: 5,
      initialSubject: 'orig A',
      aiTransport: mockA.transport,
    });

    const hA = storeA.startAiGeneration({ repoId: 'repo-term', indexVersion: 5 });
    await flushMicrotasks();
    const callA = mockA.getLastCall();

    callA.emit({
      kind: 'delta',
      requestId: callA.request.requestId,
      operationId: callA.request.operationId,
      seq: 1,
      chunk: 'feat: finalized once',
    });
    callA.emit({
      kind: 'completed',
      requestId: callA.request.requestId,
      operationId: callA.request.operationId,
      seq: 2,
      stateVersion: 10,
    });

    // 迟到 failed/cancelled 帧与底层迟到 reject 全部忽略
    callA.emit({
      kind: 'failed',
      requestId: callA.request.requestId,
      operationId: callA.request.operationId,
      seq: 3,
      error: {
        code: 'IoError',
        message: 'late io error',
        retryable: true,
        details: null,
      },
    });
    expect(
      storeA.applyStreamFrame({
        kind: 'cancelled',
        requestId: callA.request.requestId,
        operationId: callA.request.operationId,
        seq: 4,
      }),
    ).toBe(false);
    callA.rejectInvoke({
      code: 'Internal',
      message: 'late invoke rejection',
      retryable: false,
      details: null,
    });
    await flushMicrotasks();

    const outcomeA = await hA.done;
    expect(outcomeA.terminal).toBe('completed');
    expect(storeA.streamPhase).toBe('completed');
    expect(storeA.streamError).toBeNull();
    expect(storeA.getRequestTerminal(callA.request.requestId)).toMatchObject({
      terminal: 'completed',
      terminalTransitionCount: 1,
    });

    // 场景 B：failed 先达 + 后续 completed/cancelled 残帧全部丢弃且原稿完整保留
    const mockB = createMockAiTransport();
    const storeB = createDraftStore({
      repoId: 'repo-term',
      indexVersion: 5,
      initialSubject: 'orig B subject',
      initialBody: 'orig B body',
      aiTransport: mockB.transport,
    });

    const hB = storeB.startAiGeneration({ repoId: 'repo-term', indexVersion: 5 });
    await flushMicrotasks();
    const callB = mockB.getLastCall();

    callB.emit({
      kind: 'failed',
      requestId: callB.request.requestId,
      operationId: callB.request.operationId,
      seq: 1,
      error: {
        code: 'AuthFailed',
        message: 'upstream 401 unauthorized',
        retryable: true,
        details: null,
      },
    });
    expect(
      storeB.applyStreamFrame({
        kind: 'completed',
        requestId: callB.request.requestId,
        operationId: callB.request.operationId,
        seq: 2,
        stateVersion: 11,
      }),
    ).toBe(false);

    const outcomeB = await hB.done;
    expect(outcomeB.terminal).toBe('failed');
    expect(storeB.streamPhase).toBe('failed');
    expect(storeB.streamError?.code).toBe('AuthFailed');
    expect(storeB.subject).toBe('orig B subject');
    expect(storeB.body).toBe('orig B body');
    expect(storeB.getRequestTerminal(callB.request.requestId)).toMatchObject({
      terminal: 'failed',
      terminalTransitionCount: 1,
    });
    expect(getActiveIpcChannelCount()).toBe(0);
  });

  it('底层 generateCommitMessage 拒绝（普通失败与 Cancelled）正确进入唯一终态并恢复原稿', async () => {
    const mock = createMockAiTransport({ autoResolveInvoke: false });
    const store = createDraftStore({
      repoId: 'repo-reject',
      indexVersion: 2,
      initialSubject: 'orig subject',
      initialBody: 'orig body',
      aiTransport: mock.transport,
    });

    const h1 = store.startAiGeneration({
      repoId: 'repo-reject',
      indexVersion: 2,
      applyMode: 'direct',
    });
    await flushMicrotasks();
    const call1 = mock.getLastCall();
    call1.emit({
      kind: 'delta',
      requestId: call1.request.requestId,
      operationId: call1.request.operationId,
      seq: 1,
      chunk: 'partial overwritten subject\n\npartial overwritten body',
    });
    expect(store.subject).toBe('partial overwritten subject');

    const ioErr: CommandError = {
      code: 'IoError',
      message: 'connection timed out',
      retryable: true,
      details: null,
    };
    call1.rejectInvoke(ioErr);
    await flushMicrotasks();

    const out1 = await h1.done;
    expect(out1.terminal).toBe('failed');
    expect(store.streamPhase).toBe('failed');
    expect(store.streamError?.code).toBe('IoError');
    // direct 模式下失败立即恢复发起前原稿
    expect(store.subject).toBe('orig subject');
    expect(store.body).toBe('orig body');

    // 第二轮底层直接返回 Cancelled 错误码
    const h2 = store.startAiGeneration({
      repoId: 'repo-reject',
      indexVersion: 2,
      applyMode: 'direct',
    });
    await flushMicrotasks();
    const call2 = mock.getLastCall();
    call2.rejectInvoke({
      code: 'Cancelled',
      message: 'aborted by server',
      retryable: true,
      details: null,
    });
    await flushMicrotasks();

    const out2 = await h2.done;
    expect(out2.terminal).toBe('cancelled');
    expect(store.streamPhase).toBe('cancelled');
    expect(store.subject).toBe('orig subject');
    expect(store.body).toBe('orig body');
    expect(getActiveIpcChannelCount()).toBe(0);
  });

  it('校验四元组上下文（requestId / repoId / indexVersion / draftRevision / commitMode）：任何字段不匹配帧一律忽略', async () => {
    const mock = createMockAiTransport();
    const store = createDraftStore({
      repoId: 'repo-ctx',
      indexVersion: 7,
      aiTransport: mock.transport,
    });

    const handle = store.startAiGeneration({
      repoId: 'repo-ctx',
      indexVersion: 7,
      baseOid: 'deadbeef',
    });
    await flushMicrotasks();
    if (handle.request === null) {
      throw new Error('Expected handle.request to be non-null');
    }
    const req = handle.request;

    // 错 requestId
    expect(
      store.applyStreamFrame({
        kind: 'delta',
        requestId: 'wrong-req-id',
        operationId: req.operationId,
        seq: 1,
        chunk: 'BAD',
      }),
    ).toBe(false);

    // 错 repoId 上下文
    expect(
      store.applyStreamFrame(
        {
          kind: 'delta',
          requestId: req.requestId,
          operationId: req.operationId,
          seq: 1,
          chunk: 'BAD',
        },
        { currentRepoId: 'repo-foreign' },
      ),
    ).toBe(false);

    // 错 indexVersion 上下文
    expect(
      store.applyStreamFrame(
        {
          kind: 'delta',
          requestId: req.requestId,
          operationId: req.operationId,
          seq: 1,
          chunk: 'BAD',
        },
        { currentIndexVersion: 8 },
      ),
    ).toBe(false);

    // 错 draftRevision 上下文
    expect(
      store.applyStreamFrame(
        {
          kind: 'delta',
          requestId: req.requestId,
          operationId: req.operationId,
          seq: 1,
          chunk: 'BAD',
        },
        { currentDraftRevision: req.draftRevision + 1 },
      ),
    ).toBe(false);

    // 错 commitMode 上下文
    expect(
      store.applyStreamFrame(
        {
          kind: 'delta',
          requestId: req.requestId,
          operationId: req.operationId,
          seq: 1,
          chunk: 'BAD',
        },
        { currentCommitMode: 'amend' },
      ),
    ).toBe(false);

    // 完全匹配才放行
    expect(
      store.applyStreamFrame(
        {
          kind: 'delta',
          requestId: req.requestId,
          operationId: req.operationId,
          seq: 1,
          chunk: 'feat: exact quad match',
        },
        {
          currentRepoId: 'repo-ctx',
          currentIndexVersion: 7,
          currentDraftRevision: req.draftRevision,
          currentCommitMode: 'normal',
        },
      ),
    ).toBe(true);
    expect(store.previewSubject).toBe('feat: exact quad match');

    await store.stopAiGeneration('user_cancel');
    expect(getActiveIpcChannelCount()).toBe(0);
  });
});

describe('10E.2 原稿恢复与手改优先（direct 流式回填模式 + 跨重新生成/切仓恢复）（a11 / a12）', () => {
  it('direct 模式下停止、失败、连点重新生成后停止、切仓均完整恢复生成前原稿；手动编辑则立即胜出永不回滚', async () => {
    const mock = createMockAiTransport();
    const origSubject = 'wip: user original title';
    const origBody = 'Original user notes before AI generation';

    const store = createDraftStore({
      repoId: 'repo-direct',
      indexVersion: 1,
      initialSubject: origSubject,
      initialBody: origBody,
      aiTransport: mock.transport,
    });

    // 1. 第一轮流中写入后点击重新生成，第二轮流中再点击停止 -> 仍精确恢复最原始用户原稿
    store.startAiGeneration({
      repoId: 'repo-direct',
      indexVersion: 1,
      applyMode: 'direct',
    });
    await flushMicrotasks();
    const call1 = mock.getLastCall();
    call1.emit({
      kind: 'delta',
      requestId: call1.request.requestId,
      operationId: call1.request.operationId,
      seq: 1,
      chunk: 'ai-draft-1\n\nai-body-1',
    });
    expect(store.subject).toBe('ai-draft-1');
    expect(store.body).toBe('ai-body-1');

    store.regenerateAiCommitMessage({
      repoId: 'repo-direct',
      indexVersion: 1,
      applyMode: 'direct',
    });
    expect(mock.cancelGeneration).toHaveBeenCalledWith(call1.request.requestId);
    // 重新生成启动瞬间已先还原原稿
    expect(store.subject).toBe(origSubject);
    expect(store.body).toBe(origBody);

    await flushMicrotasks();
    const call2 = mock.getLastCall();
    call2.emit({
      kind: 'delta',
      requestId: call2.request.requestId,
      operationId: call2.request.operationId,
      seq: 1,
      chunk: 'ai-draft-2\n\nai-body-2',
    });
    expect(store.subject).toBe('ai-draft-2');

    await store.stopAiGeneration('user_cancel');
    expect(mock.cancelGeneration).toHaveBeenCalledWith(call2.request.requestId);
    expect(store.subject).toBe(origSubject);
    expect(store.body).toBe(origBody);

    // 2. 流中切仓 A->B->A：A 仓保存的是原稿而非半截 AI 文本
    store.startAiGeneration({
      repoId: 'repo-direct',
      indexVersion: 1,
      applyMode: 'direct',
    });
    await flushMicrotasks();
    const call3 = mock.getLastCall();
    call3.emit({
      kind: 'delta',
      requestId: call3.request.requestId,
      operationId: call3.request.operationId,
      seq: 1,
      chunk: 'ai-half-baked-before-switch\n\nhalf body',
    });
    expect(store.subject).toBe('ai-half-baked-before-switch');

    store.resetForRepoSwitch('repo-other', 1);
    expect(mock.cancelGeneration).toHaveBeenCalledWith(call3.request.requestId);
    expect(store.repoId).toBe('repo-other');

    store.resetForRepoSwitch('repo-direct', 1);
    expect(store.subject).toBe(origSubject);
    expect(store.body).toBe(origBody);

    // 3. 流中用户手动编辑 -> 手改立即胜出，后续帧与停止均绝不覆盖手改内容
    store.startAiGeneration({
      repoId: 'repo-direct',
      indexVersion: 1,
      applyMode: 'direct',
    });
    await flushMicrotasks();
    const call4 = mock.getLastCall();
    call4.emit({
      kind: 'delta',
      requestId: call4.request.requestId,
      operationId: call4.request.operationId,
      seq: 1,
      chunk: 'ai-partial-subject',
    });

    store.setSubject('user-final-handwritten-subject');
    store.setBody('user-final-handwritten-body');
    expect(mock.cancelGeneration).toHaveBeenCalledWith(call4.request.requestId);
    expect(store.cancelledByManualEdit).toBe(true);

    call4.emit({
      kind: 'delta',
      requestId: call4.request.requestId,
      operationId: call4.request.operationId,
      seq: 2,
      chunk: 'LATE_AI_OVERRIDE_ATTEMPT',
    });
    await store.stopAiGeneration('user_cancel');

    expect(store.subject).toBe('user-final-handwritten-subject');
    expect(store.body).toBe('user-final-handwritten-body');
    expect(getActiveIpcChannelCount()).toBe(0);
  });
});

describe('10E.2 生成期间不阻塞暂存操作与 indexVersion 竞态取消保护（a12）', () => {
  it('AI 流式生成进行中工作区保持非阻塞可并发暂存；暂存推进 indexVersion 后自动取消旧 AI 请求并允许基于新 indexVersion 重新生成', async () => {
    const mock = createMockAiTransport();
    const repoStore = createRepoStore();
    const gen = repoStore.selectRepo('repo-concurrent');
    const initialSnap = makeSnapshot({
      repoId: 'repo-concurrent',
      stateVersion: 5,
      indexVersion: 3,
    });
    expect(repoStore.applySnapshot(initialSnap, { generation: gen })).toBe(true);

    const draftStore = createDraftStore({
      repoId: 'repo-concurrent',
      indexVersion: 3,
      initialSubject: 'wip: keep while staging',
      aiTransport: mock.transport,
    });

    let currentSnap: RepoSnapshot = initialSnap;
    const controller = createAiControlsController({
      getStore: () => draftStore,
      getActions: () => null,
      getSnapshot: () => currentSnap,
      getAiConfigured: () => true,
      getTransport: () => mock.transport,
    });

    // 1. 启动 AI 生成并收到流中进度与首段增量
    const h1 = controller.startGenerate();
    expect(h1.started).toBe(true);
    await flushMicrotasks();
    const call1 = mock.getLastCall();
    call1.emit({
      kind: 'progress',
      requestId: call1.request.requestId,
      operationId: call1.request.operationId,
      seq: 1,
      phase: 'streaming',
      percent: 40,
      message: '生成提交说明中',
    });
    call1.emit({
      kind: 'delta',
      requestId: call1.request.requestId,
      operationId: call1.request.operationId,
      seq: 2,
      chunk: 'feat: draft for index v3',
    });

    // 关键断言：生成期间绝不锁死工作区或置位 submitting / repoStore.isBusy
    expect(draftStore.isGenerating).toBe(true);
    expect(draftStore.submitting).toBe(false);
    expect(draftStore.refreshInFlight).toBe(false);
    expect(repoStore.isBusy).toBe(false);
    expect(initialSnap.allowedActions.canStage).toBe(true);

    // 2. 生成期间并发执行暂存操作，产生 (stateVersion: 6, indexVersion: 4) 新快照
    const stagedSnap = makeSnapshot({
      repoId: 'repo-concurrent',
      stateVersion: 6,
      indexVersion: 4,
    });
    expect(repoStore.applySnapshot(stagedSnap, { generation: gen })).toBe(true);
    currentSnap = stagedSnap;
    controller.syncSnapshot(currentSnap);

    // 旧请求立即按场景 5 取消并待底层确认后释放 Channel，原草稿保持不变
    expect(mock.cancelGeneration).toHaveBeenCalledTimes(1);
    expect(mock.cancelGeneration).toHaveBeenCalledWith(call1.request.requestId);
    expect(draftStore.streamPhase).toBe('cancelled');
    expect(draftStore.previewInvalidReason).toBe('index_changed');
    expect(draftStore.subject).toBe('wip: keep while staging');
    await flushMicrotasks();
    expect(getActiveIpcChannelCount()).toBe(0);

    // 旧 indexVersion=3 的迟到完成帧被丢弃
    call1.emit({
      kind: 'completed',
      requestId: call1.request.requestId,
      operationId: call1.request.operationId,
      seq: 3,
      stateVersion: 5,
    });
    expect(draftStore.streamPhase).toBe('cancelled');

    // 3. 基于最新 indexVersion=4 立即重新生成并顺利完成
    const h2 = controller.regenerate();
    expect(h2.started).toBe(true);
    expect(h2.request?.indexVersion).toBe(4);
    await flushMicrotasks();

    const call2 = mock.getLastCall();
    call2.emit({
      kind: 'delta',
      requestId: call2.request.requestId,
      operationId: call2.request.operationId,
      seq: 1,
      chunk: 'feat: updated for staged index v4',
    });
    call2.emit({
      kind: 'completed',
      requestId: call2.request.requestId,
      operationId: call2.request.operationId,
      seq: 2,
      stateVersion: 6,
    });

    expect(draftStore.streamPhase).toBe('completed');
    expect(draftStore.previewSubject).toBe('feat: updated for staged index v4');
    expect(draftStore.canAdoptPreview).toBe(true);
    expect(getActiveIpcChannelCount()).toBe(0);
  });
});

describe('10E.2 默认 IPC 传输层契约、AiControls.svelte 状态机渲染、密钥脱敏与 10D.2 零回归（a11 / a12 / Q10）', () => {
  it('defaultAiGenerationTransport 严格调用冻结 IPC 命令 ai_generate_commit_message 与 ai_cancel_generation', async () => {
    const invoked: Array<{ command: string; args?: Record<string, unknown> }> = [];
    let resolveGenerateInvoke: (() => void) | null = null;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        invoked.push({ command, args });
        if (command === IPC_COMMANDS.AI_GENERATE_COMMIT_MESSAGE) {
          await new Promise<void>((resolve) => {
            resolveGenerateInvoke = resolve;
          });
        } else if (command === IPC_COMMANDS.AI_CANCEL_GENERATION) {
          resolveGenerateInvoke?.();
          resolveGenerateInvoke = null;
        }
        const emptyResult: unknown = undefined;
        return emptyResult as T;
      },
    });

    try {
      const store = createDraftStore({
        repoId: 'repo-ipc',
        indexVersion: 9,
        aiTransport: defaultAiGenerationTransport,
      });

      const handle = store.startAiGeneration({
        repoId: 'repo-ipc',
        indexVersion: 9,
        baseOid: 'cafebabe',
      });
      expect(handle.started).toBe(true);
      await flushMicrotasks();

      if (handle.request === null) {
        throw new Error('Expected handle.request to be non-null');
      }
      const req = handle.request;
      expect(invoked).toHaveLength(1);
      expect(invoked[0]?.command).toBe(IPC_COMMANDS.AI_GENERATE_COMMIT_MESSAGE);
      expect(invoked[0]?.args?.request).toEqual({
        repoId: 'repo-ipc',
        requestId: req.requestId,
        operationId: req.operationId,
        indexVersion: 9,
        commitMode: 'normal',
        baseOid: 'cafebabe',
        draftRevision: req.draftRevision,
      });
      expect('onEvent' in (invoked[0]?.args ?? {})).toBe(true);

      await store.stopAiGeneration('user_cancel');

      expect(invoked).toHaveLength(2);
      expect(invoked[1]).toEqual({
        command: IPC_COMMANDS.AI_CANCEL_GENERATION,
        args: { requestId: req.requestId },
      });
      expect(getActiveIpcChannelCount()).toBe(0);
    } finally {
      setIpcTransportAdapter(null);
    }
  });

  it('AiControls.svelte 完整渲染 idle / generating / completed / cancelled / error / 未配置 / 无暂存状态，严禁回显任何 API Key 且样式 100% 消费 app.css Token', () => {
    const snap = makeSnapshot({ repoId: 'repo-ui', indexVersion: 2 });

    // 1. idle（macOS 与 Windows 快捷键提示）
    const idleStore = createDraftStore({ repoId: 'repo-ui', indexVersion: 2 });
    const idleMac = render(AiControls, {
      props: {
        store: idleStore,
        actions: null,
        snapshot: snap,
        platform: 'macos',
        aiConfigured: true,
      },
    });
    expect(idleMac.body).toContain('data-testid="ai-controls-root"');
    expect(idleMac.body).toContain('data-ui-state="idle"');
    expect(idleMac.body).toContain('data-testid="ai-controls-generate-button"');
    expect(idleMac.body).toContain('Cmd+Shift+G');

    const idleWin = render(AiControls, {
      props: {
        store: idleStore,
        actions: null,
        snapshot: snap,
        platform: 'windows',
        aiConfigured: true,
      },
    });
    expect(idleWin.body).toContain('Ctrl+Shift+G');

    // 2. 未配置 AI 与无暂存禁用态
    const unconfiguredRender = render(AiControls, {
      props: {
        store: idleStore,
        actions: null,
        snapshot: snap,
        aiConfigured: false,
        onOpenAiSettings: () => {},
      },
    });
    expect(unconfiguredRender.body).toContain('data-testid="ai-controls-unconfigured-hint"');
    expect(unconfiguredRender.body).toContain('data-testid="ai-controls-open-settings-button"');
    expect(unconfiguredRender.body).toMatch(
      /data-testid="ai-controls-generate-button"[^>]*disabled/,
    );

    const noStagedSnap = makeSnapshot({
      repoId: 'repo-ui',
      indexVersion: 2,
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: true,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: true,
      },
    });
    const noStagedRender = render(AiControls, {
      props: {
        store: idleStore,
        actions: null,
        snapshot: noStagedSnap,
        aiConfigured: true,
      },
    });
    expect(noStagedRender.body).toContain('data-testid="ai-controls-disabled-hint"');
    expect(noStagedRender.body).toMatch(
      /data-testid="ai-controls-generate-button"[^>]*disabled/,
    );

    // 3. generating（流式进行中指示、停止与重新生成按钮）
    const genStore = createDraftStore({ repoId: 'repo-ui', indexVersion: 2 });
    genStore.beginAiStream({
      requestId: 'req-ui-gen',
      operationId: 'op-ui-gen',
      repoId: 'repo-ui',
      indexVersion: 2,
      draftRevision: genStore.draftRevision,
    });
    const generatingRender = render(AiControls, {
      props: { store: genStore, actions: null, snapshot: snap, aiConfigured: true },
    });
    expect(generatingRender.body).toContain('data-ui-state="generating"');
    expect(generatingRender.body).toContain('data-testid="ai-controls-stop-button"');
    expect(generatingRender.body).toContain('data-testid="ai-controls-regenerate-button"');
    expect(generatingRender.body).toContain('data-testid="ai-controls-streaming-indicator"');
    expect(generatingRender.body).toContain('data-testid="ai-controls-nonblocking-hint"');

    // 4. completed 状态
    genStore.applyStreamFrame({
      kind: 'delta',
      requestId: 'req-ui-gen',
      operationId: 'op-ui-gen',
      seq: 1,
      chunk: 'feat: render completed controls',
    });
    genStore.applyStreamFrame({
      kind: 'completed',
      requestId: 'req-ui-gen',
      operationId: 'op-ui-gen',
      seq: 2,
      stateVersion: 5,
    });
    const completedRender = render(AiControls, {
      props: { store: genStore, actions: null, snapshot: snap, aiConfigured: true },
    });
    expect(completedRender.body).toContain('data-ui-state="completed"');
    expect(completedRender.body).toContain('data-testid="ai-controls-regenerate-button"');
    expect(completedRender.body).toContain('data-testid="ai-controls-status-badge"');

    // 4.5 cancelled 状态（手动编辑中止）
    const cancelStore = createDraftStore({ repoId: 'repo-ui', indexVersion: 2 });
    cancelStore.beginAiStream({
      requestId: 'req-ui-cancel',
      operationId: 'op-ui-cancel',
      repoId: 'repo-ui',
      indexVersion: 2,
      draftRevision: cancelStore.draftRevision,
    });
    cancelStore.setSubject('manual edit wins in ui');
    const cancelledRender = render(AiControls, {
      props: { store: cancelStore, actions: null, snapshot: snap, aiConfigured: true },
    });
    expect(cancelledRender.body).toContain('data-ui-state="cancelled"');
    expect(cancelledRender.body).toContain('data-testid="ai-controls-cancelled-note"');
    expect(cancelledRender.body).toContain('data-testid="ai-controls-regenerate-button"');

    // 5. error 状态：严格校验任何敏感 API Key / Bearer / URL 密码绝不回显到 UI
    const SECRET_API_KEY = 'sk-proj-never-leak-this-key-987654321';
    const SECRET_BEARER = 'eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.leak.sig';
    const SECRET_URL_PASS = 'superSecretProxyPass42';
    const errStore = createDraftStore({ repoId: 'repo-ui', indexVersion: 2 });
    errStore.beginAiStream({
      requestId: 'req-ui-err',
      operationId: 'op-ui-err',
      repoId: 'repo-ui',
      indexVersion: 2,
      draftRevision: errStore.draftRevision,
    });
    errStore.applyStreamFrame({
      kind: 'failed',
      requestId: 'req-ui-err',
      operationId: 'op-ui-err',
      seq: 1,
      error: {
        code: 'AuthFailed',
        message: `HTTP 401 with key ${SECRET_API_KEY}, Authorization: Bearer ${SECRET_BEARER}, proxy https://alice:${SECRET_URL_PASS}@proxy.local:8080`,
        retryable: true,
        details: { rawKey: SECRET_API_KEY },
      },
    });

    const sanitizedMsg = sanitizeAiErrorMessage(errStore.streamError?.message ?? '');
    expect(sanitizedMsg).not.toContain(SECRET_API_KEY);
    expect(sanitizedMsg).not.toContain(SECRET_BEARER);
    expect(sanitizedMsg).not.toContain(SECRET_URL_PASS);

    const errorRender = render(AiControls, {
      props: { store: errStore, actions: null, snapshot: snap, aiConfigured: true },
    });
    expect(errorRender.body).toContain('data-ui-state="error"');
    expect(errorRender.body).toContain('data-testid="ai-controls-error"');
    expect(errorRender.body).toContain('data-error-code="AuthFailed"');
    expect(errorRender.body).not.toContain(SECRET_API_KEY);
    expect(errorRender.body).not.toContain(SECRET_BEARER);
    expect(errorRender.body).not.toContain(SECRET_URL_PASS);

    // 6. 静态审计 AiControls.svelte 样式：仅消费 src/app.css CSS 变量，零硬编码 px/em/rem 或色值
    const source = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/AiControls.svelte'),
      'utf8',
    );
    const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(source);
    expect(styleMatch).not.toBeNull();
    const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
    expect(styleBody).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em|rem)\b/);
    expect(styleBody).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
    expect(styleBody).not.toMatch(/\brgba?\s*\(/i);
  });

  it('与 10D.2 既有流程完全兼容：beginAiStream -> applyStreamFrame -> adoptAiPreview -> commit 全链路无回归', async () => {
    const store: DraftStore = createDraftStore('repo-compat');
    store.setSubject('initial draft');

    expect(
      store.beginAiStream({
        requestId: 'req-compat-1',
        operationId: 'op-compat-1',
        repoId: 'repo-compat',
        indexVersion: 3,
        draftRevision: store.draftRevision,
      }),
    ).toBe(true);

    expect(
      store.applyStreamFrame({
        kind: 'delta',
        requestId: 'req-compat-1',
        operationId: 'op-compat-1',
        seq: 1,
        chunk: '```gitcommit\nfeat(ai): 10E.2 keeps 10D.2 intact\n\nBody paragraph.\n```',
      }),
    ).toBe(true);
    expect(
      store.applyStreamFrame({
        kind: 'completed',
        requestId: 'req-compat-1',
        operationId: 'op-compat-1',
        seq: 2,
        stateVersion: 5,
      }),
    ).toBe(true);

    expect(store.subject).toBe('initial draft');
    expect(store.canAdoptPreview).toBe(true);
    expect(store.adoptAiPreview()).toBe(true);
    expect(store.subject).toBe('feat(ai): 10E.2 keeps 10D.2 intact');
    expect(store.body).toBe('Body paragraph.');

    const captured: CommitRequest[] = [];
    const commitRes = await store.commit(
      { repoId: 'repo-compat', stateVersion: 5, indexVersion: 3 },
      async (req) => {
        captured.push(req);
        return makeSnapshot({ repoId: 'repo-compat', stateVersion: 6, indexVersion: 4 });
      },
    );
    expect(commitRes.ok).toBe(true);
    expect(captured).toHaveLength(1);
    expect(captured[0]?.subject).toBe('feat(ai): 10E.2 keeps 10D.2 intact');
    expect(captured[0]?.body).toBe('Body paragraph.');
    expect(store.subject).toBe('');
    expect(store.body).toBe('');
  });
});

describe('10E.2 R1 缺陷修复回归套件（P0-04 / P0-05 / P0-06 / P0-07 / P1-14~P1-18 / P2-05）', () => {
  it('P0-04：AiControls 与控制器默认 aiConfigured=false 禁用生成，evaluateAiConfigurationReadiness 校验真实设置与凭据就绪态', () => {
    const snap = makeSnapshot({ repoId: 'repo-p004', indexVersion: 2 });
    const store = createDraftStore({ repoId: 'repo-p004', indexVersion: 2 });

    // 1. AiControls 不传 aiConfigured 时默认 false，禁用生成按钮并展示未配置提示
    const defaultRender = render(AiControls, {
      props: {
        store,
        actions: null,
        snapshot: snap,
      },
    });
    expect(defaultRender.body).toContain('data-ai-configured="false"');
    expect(defaultRender.body).toContain('data-testid="ai-controls-unconfigured-hint"');
    expect(defaultRender.body).toMatch(
      /data-testid="ai-controls-generate-button"[^>]*disabled/,
    );

    // 2. createAiControlsController 不传 getAiConfigured 时默认 false 且拒绝发起生成
    const mock = createMockAiTransport();
    const controller = createAiControlsController({
      getStore: () => store,
      getActions: () => null,
      getSnapshot: () => snap,
      getTransport: () => mock.transport,
    });
    expect(controller.aiConfigured).toBe(false);
    expect(controller.canStartGenerate).toBe(false);
    expect(controller.generateDisabledReason).toContain('配置');
    expect(controller.startGenerate().started).toBe(false);
    expect(mock.generateCommitMessage).not.toHaveBeenCalled();

    // 3. evaluateAiConfigurationReadiness 严格校验真实设置与凭据库状态
    expect(evaluateAiConfigurationReadiness(null).configured).toBe(false);
    expect(
      evaluateAiConfigurationReadiness({
        baseUrl: 'http://remote.example.com/v1',
        model: 'gpt-4o-mini',
        apiKeyConfigured: true,
      }).configured,
    ).toBe(false);
    expect(
      evaluateAiConfigurationReadiness({
        baseUrl: 'https://api.example.com/v1',
        model: '   ',
        apiKeyConfigured: true,
      }).configured,
    ).toBe(false);
    expect(
      evaluateAiConfigurationReadiness(
        {
          baseUrl: 'https://api.example.com/v1',
          model: 'custom-model',
          apiKeyConfigured: true,
        },
        { apiKeyUnavailable: true },
      ).configured,
    ).toBe(false);
    expect(
      evaluateAiConfigurationReadiness({
        baseUrl: 'https://api.example.com/v1',
        model: 'custom-model',
        apiKeyConfigured: false,
      }).configured,
    ).toBe(false);
    expect(
      evaluateAiConfigurationReadiness({
        baseUrl: 'http://127.0.0.1:11434/v1',
        model: 'qwen2.5-coder',
        apiKeyConfigured: true,
      }),
    ).toEqual({
      configured: true,
      reason: null,
    });
  });

  it('P0-05：同步 Channel transport 下首帧前同轮取消彻底杜绝 cancel -> generate 乱序发送，且 in_flight 取消失败可观测、脱敏并允许重试', async () => {
    const callOrder: string[] = [];
    let cancelAttempts = 0;

    function createSyncChannel(
      onMessage: (frame: IpcStreamFrame) => void,
    ): IpcChannelLike<IpcStreamFrame> {
      let disposed = false;
      let cancelled = false;
      return {
        get isDisposed() {
          return disposed;
        },
        get isCancelled() {
          return cancelled;
        },
        rawChannel: null,
        cancel() {
          cancelled = true;
          disposed = true;
        },
        dispose() {
          disposed = true;
        },
        emitLocal(frame) {
          if (!disposed && !cancelled) {
            onMessage(frame);
          }
        },
      };
    }

    const syncTransport: AiGenerationTransport = {
      createChannel: (onMessage) => createSyncChannel(onMessage),
      generateCommitMessage: () => {
        callOrder.push('generate');
        return new Promise<void>(() => {});
      },
      cancelGeneration: async () => {
        callOrder.push('cancel');
        cancelAttempts += 1;
        if (cancelAttempts === 1) {
          throw new Error(
            'cancel failed with OPENAI_API_KEY=opaque_cancel_secret_42',
          );
        }
      },
    };

    const observedCancelErrors: Array<{
      ctx: AiCancelErrorContext;
      error: AppError;
    }> = [];

    const store = createDraftStore({
      repoId: 'repo-p005',
      indexVersion: 3,
      initialSubject: 'keep subject on sync cancel',
      aiTransport: syncTransport,
      onCancelError: (ctx, error) => {
        observedCancelErrors.push({ ctx, error });
      },
    });

    // 1. 同一同步轮（uninvoked）立即停止：绝不得在后续微任务发出 generate，也不发送无谓后端取消
    const handleUninvoked = store.startAiGeneration({
      repoId: 'repo-p005',
      indexVersion: 3,
    });
    expect(handleUninvoked.started).toBe(true);
    const uninvokedReqId = handleUninvoked.request?.requestId ?? '';
    expect(uninvokedReqId.length).toBeGreaterThan(0);
    expect(store.getRequestDispatchState(uninvokedReqId)).toBe('uninvoked');

    const uninvokedStopRes = await store.stopAiGeneration('user_cancel');
    await flushMicrotasks();

    expect(callOrder).toEqual([]);
    expect(uninvokedStopRes.ok).toBe(true);
    expect(uninvokedStopRes.cancelledBeforeInvoke).toBe(true);
    expect(uninvokedStopRes.dispatchState).toBe('uninvoked');
    expect(store.streamPhase).toBe('cancelled');
    expect(store.getRequestTerminal(uninvokedReqId)?.terminal).toBe('cancelled');
    expect(store.pendingBackendCancelCount).toBe(0);

    // 2. 进入 in_flight 后停止：验证取消失败可观测、脱敏并允许显式重试（绝不永久缓存失败 Promise）
    const handle = store.startAiGeneration({
      repoId: 'repo-p005',
      indexVersion: 3,
    });
    expect(handle.started).toBe(true);
    const reqId = handle.request?.requestId ?? '';
    expect(reqId.length).toBeGreaterThan(0);

    await flushMicrotasks();
    expect(store.getRequestDispatchState(reqId)).toBe('in_flight');
    expect(callOrder).toEqual(['generate']);

    const stopRes = await store.stopAiGeneration('user_cancel');
    await flushMicrotasks();

    expect(stopRes.ok).toBe(false);
    expect(callOrder).toEqual(['generate', 'cancel']);
    expect(store.streamPhase).toBe('cancelled');
    expect(store.pendingBackendCancelCount).toBe(0);

    // 首次取消失败可观测且已脱敏，绝不静默吞错
    expect(observedCancelErrors).toHaveLength(1);
    expect(observedCancelErrors[0]?.ctx.requestId).toBe(reqId);
    expect(observedCancelErrors[0]?.error.message).not.toContain(
      'opaque_cancel_secret_42',
    );
    expect(store.lastCancelError).not.toBeNull();
    expect(store.lastCancelError?.message).not.toContain('opaque_cancel_secret_42');
    expect(store.getCancelStatus(reqId)).toMatchObject({
      requestId: reqId,
      status: 'failed',
      attempts: 1,
    });

    // 允许显式重试取消（绝不永久缓存失败 Promise）
    const retryRes = await store.retryCancelAiGeneration(reqId);
    expect(retryRes.ok).toBe(true);
    expect(retryRes.status).toBe('succeeded');
    expect(retryRes.attempts).toBe(2);
    expect(cancelAttempts).toBe(2);
    expect(store.lastCancelError).toBeNull();
    expect(store.getCancelStatus(reqId)?.status).toBe('succeeded');
    expect(store.getRequestTerminal(reqId)?.terminal).toBe('cancelled');
    expect(store.pendingBackendCancelCount).toBe(0);

    // 成功后再次重试保持幂等，不再重发
    const thirdRes = await store.retryCancelAiGeneration(reqId);
    expect(thirdRes.ok).toBe(true);
    expect(cancelAttempts).toBe(2);
  });

  it('P0-07：direct 模式下单字段手改完整保留另一字段原稿（仅吐标题不清空正文；双字段吐出后单字段手改自动恢复另一字段原稿）', async () => {
    const mock = createMockAiTransport();
    const origSubject = 'orig: keep full draft subject';
    const origBody =
      '第一段原稿说明：必须完整保留\n\n第二段原稿细节：不可被仅含标题的增量覆盖\n第三行收尾。';

    const store = createDraftStore({
      repoId: 'repo-p007',
      indexVersion: 2,
      initialSubject: origSubject,
      initialBody: origBody,
      aiTransport: mock.transport,
    });

    // 场景 1（原始反例）：原稿含标题+多段正文 -> AI 仅吐标题 -> 手改标题不碰正文 -> 原正文完整保留
    store.startAiGeneration({
      repoId: 'repo-p007',
      indexVersion: 2,
      applyMode: 'direct',
    });
    await flushMicrotasks();
    const call1 = mock.getLastCall();
    call1.emit({
      kind: 'delta',
      requestId: call1.request.requestId,
      operationId: call1.request.operationId,
      seq: 1,
      chunk: 'feat(ai): subject-only first chunk',
    });

    // 仅含标题的首个增量绝不得将原正文清空覆盖
    expect(store.subject).toBe('feat(ai): subject-only first chunk');
    expect(store.body).toBe(origBody);

    // 手改标题，不触碰正文
    store.setSubject('manually edited');
    expect(store.subject).toBe('manually edited');
    expect(store.body).toBe(origBody);
    expect(store.streamPhase).toBe('cancelled');
    expect(store.cancelledByManualEdit).toBe(true);

    // 切仓 A -> B -> A 验证持久化槽位同样完整保留手改标题 + 原多段正文
    store.resetForRepoSwitch('repo-p007-other', 1);
    store.resetForRepoSwitch('repo-p007', 2);
    expect(store.subject).toBe('manually edited');
    expect(store.body).toBe(origBody);

    // 场景 2：AI 同时吐标题和正文 -> 仅手改标题不碰正文 -> 正文自动恢复为用户原稿
    store.setSubject(origSubject);
    store.startAiGeneration({
      repoId: 'repo-p007',
      indexVersion: 2,
      applyMode: 'direct',
    });
    await flushMicrotasks();
    const call2 = mock.getLastCall();
    call2.emit({
      kind: 'delta',
      requestId: call2.request.requestId,
      operationId: call2.request.operationId,
      seq: 1,
      chunk: 'ai temporary subject\n\nai temporary body that must rollback',
    });
    expect(store.subject).toBe('ai temporary subject');
    expect(store.body).toBe('ai temporary body that must rollback');

    store.setSubject('handwritten subject wins');
    expect(store.subject).toBe('handwritten subject wins');
    expect(store.body).toBe(origBody);

    // 场景 3：AI 同时吐标题和正文 -> 仅手改正文不碰标题 -> 标题自动恢复为用户原稿
    store.setSubject(origSubject);
    store.startAiGeneration({
      repoId: 'repo-p007',
      indexVersion: 2,
      applyMode: 'direct',
    });
    await flushMicrotasks();
    const call3 = mock.getLastCall();
    call3.emit({
      kind: 'delta',
      requestId: call3.request.requestId,
      operationId: call3.request.operationId,
      seq: 1,
      chunk: 'ai temp title\n\nai temp body',
    });
    store.setBody('handwritten body wins');
    expect(store.subject).toBe(origSubject);
    expect(store.body).toBe('handwritten body wins');
    await flushMicrotasks();
    expect(getActiveIpcChannelCount()).toBe(0);
  });

  it('P1-14：indexVersion 不变但 HEAD/base OID 漂移（H1 -> H2）时，在途流立即中止且已完成预览禁止采纳', async () => {
    const mock = createMockAiTransport();
    const head1 = '1111111111111111111111111111111111111111';
    const head2 = '2222222222222222222222222222222222222222';

    const store = createDraftStore({
      repoId: 'repo-p114',
      indexVersion: 3,
      headOid: head1,
      initialSubject: 'keep on head drift',
      aiTransport: mock.transport,
    });

    // 1. 生成基于 H1 完成，随后 indexVersion 仍为 3 但 HEAD 变为 H2 -> 旧预览禁止采纳
    const h1 = store.startAiGeneration({
      repoId: 'repo-p114',
      indexVersion: 3,
      baseOid: head1,
    });
    await flushMicrotasks();
    const call1 = mock.getLastCall();
    call1.emit({
      kind: 'delta',
      requestId: call1.request.requestId,
      operationId: call1.request.operationId,
      seq: 1,
      chunk: 'feat: generated against H1',
    });
    call1.emit({
      kind: 'completed',
      requestId: call1.request.requestId,
      operationId: call1.request.operationId,
      seq: 2,
      stateVersion: 5,
    });
    expect(store.canAdoptPreview).toBe(true);

    store.syncRepoSnapshot(
      makeSnapshot({
        repoId: 'repo-p114',
        stateVersion: 6,
        indexVersion: 3,
        headOid: head2,
      }),
    );
    expect(store.previewInvalidated).toBe(true);
    expect(store.previewInvalidReason).toBe('head_changed');
    expect(store.canAdoptPreview).toBe(false);
    expect(store.adoptAiPreview()).toBe(false);
    expect(store.subject).toBe('keep on head drift');
    await h1.done;

    // 2. 流式生成进行中 HEAD 从 H2 变为 H3（indexVersion 仍为 3）-> 立即中止并触发后端取消
    const head3 = '3333333333333333333333333333333333333333';
    const h2 = store.startAiGeneration({
      repoId: 'repo-p114',
      indexVersion: 3,
      baseOid: head2,
    });
    await flushMicrotasks();
    const call2 = mock.getLastCall();

    // 错 baseOid 上下文帧直接拒绝
    expect(
      store.applyStreamFrame(
        {
          kind: 'delta',
          requestId: call2.request.requestId,
          operationId: call2.request.operationId,
          seq: 1,
          chunk: 'WRONG_BASE_OID',
        },
        { currentBaseOid: head3 },
      ),
    ).toBe(false);

    store.onHeadOidChanged(head3);
    expect(mock.cancelGeneration).toHaveBeenCalledWith(call2.request.requestId);
    expect(store.streamPhase).toBe('cancelled');
    expect(store.previewInvalidReason).toBe('head_changed');
    expect(store.canAdoptPreview).toBe(false);
    expect((await h2.done).terminal).toBe('cancelled');
    expect(getActiveIpcChannelCount()).toBe(0);
  });

  it('P1-15 & P0-06：提交成功（即使 indexVersion 未变）立即终止在途 AI 会话；invoke 结束但缺终态事件明确收口；提交协作透传 operationId 与取消重扫', async () => {
    const mock = createMockAiTransport();
    const store = createDraftStore({
      repoId: 'repo-p115',
      indexVersion: 3,
      headOid: 'aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111',
      initialSubject: 'feat: commit while ai streaming',
      aiTransport: mock.transport,
    });

    // 1. 生成进行中成功提交且返回相同 indexVersion=3 -> 旧 AI 会话必须立即收口而非永久 streaming
    const aiHandle = store.startAiGeneration({
      repoId: 'repo-p115',
      indexVersion: 3,
      baseOid: 'aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111',
    });
    await flushMicrotasks();
    const aiCall = mock.getLastCall();
    expect(store.streamPhase).toBe('streaming');

    const startedOps: string[] = [];
    const settledOps: Array<{ operationId: string; ok: boolean }> = [];
    const commitRes = await store.commit(
      {
        repoId: 'repo-p115',
        stateVersion: 5,
        indexVersion: 3,
        operationId: 'op-commit-p115-1',
      },
      async () =>
        makeSnapshot({
          repoId: 'repo-p115',
          stateVersion: 6,
          indexVersion: 3,
          headOid: 'bbbb2222bbbb2222bbbb2222bbbb2222bbbb2222',
        }),
      {
        onCommitStart: (ctx) => startedOps.push(ctx.operationId),
        onCommitSettled: (ctx) =>
          settledOps.push({ operationId: ctx.operationId, ok: ctx.result.ok }),
      },
    );

    expect(commitRes.ok).toBe(true);
    expect(startedOps).toEqual(['op-commit-p115-1']);
    expect(settledOps).toEqual([{ operationId: 'op-commit-p115-1', ok: true }]);
    expect(store.subject).toBe('');
    expect(store.streamPhase).toBe('cancelled');
    expect(store.isGenerating).toBe(false);
    expect(store.getRequestTerminal(aiCall.request.requestId)?.terminal).toBe(
      'cancelled',
    );
    expect(mock.cancelGeneration).toHaveBeenCalledWith(aiCall.request.requestId);

    // 提交后迟到 completed 帧必须丢弃，不得改变终态
    aiCall.emit({
      kind: 'completed',
      requestId: aiCall.request.requestId,
      operationId: aiCall.request.operationId,
      seq: 2,
      stateVersion: 5,
    });
    expect(store.streamPhase).toBe('cancelled');
    expect((await aiHandle.done).terminal).toBe('cancelled');
    expect(getActiveIpcChannelCount()).toBe(0);

    // 2. invoke Promise 正常 resolve 但 Channel 未收到任何终态事件 -> 必须明确收口为 failed 而非悬空在 streaming
    const silentDropTransport: AiGenerationTransport = {
      createChannel: (onMessage, binding) =>
        createIpcChannel<IpcStreamFrame>(onMessage, binding),
      generateCommitMessage: async () => {
        // 模拟后端正常返回但未发任何终态帧（如 Channel 断连）
      },
      cancelGeneration: () => {},
    };
    store.setSubject('keep draft when terminal frame missing');
    const silentHandle = store.startAiGeneration(
      {
        repoId: 'repo-p115',
        indexVersion: 3,
        baseOid: 'bbbb2222bbbb2222bbbb2222bbbb2222bbbb2222',
      },
      { transport: silentDropTransport },
    );
    const silentOutcome = await silentHandle.done;
    expect(silentOutcome.terminal).toBe('failed');
    expect(silentOutcome.error?.code).toBe('Internal');
    expect(store.streamPhase).toBe('failed');
    expect(store.isGenerating).toBe(false);
    expect(store.terminalSeen).toBe(true);
    expect(store.subject).toBe('keep draft when terminal frame missing');
    expect(getActiveIpcChannelCount()).toBe(0);

    // 3. P0-06 提交取消链路协作：cancelActiveCommit + 后端 Cancelled 返回后保留草稿并触发快照重扫
    let rejectPendingCommit!: (err: CommandError) => void;
    const cancelledOps: Array<{ opId: string; repoId: string }> = [];
    const refreshedAfterCancel: RepoSnapshot[] = [];

    const pendingCommit = store.commit(
      {
        repoId: 'repo-p115',
        stateVersion: 6,
        indexVersion: 3,
        operationId: 'op-commit-cancel-1',
      },
      () =>
        new Promise<RepoSnapshot>((_resolve, reject) => {
          rejectPendingCommit = reject;
        }),
      {
        refreshSnapshot: async (rid) =>
          makeSnapshot({ repoId: rid, stateVersion: 6, indexVersion: 3 }),
        onSnapshotRefreshed: (snap) => {
          refreshedAfterCancel.push(snap);
        },
      },
    );

    expect(store.activeCommitOperationId).toBe('op-commit-cancel-1');
    const cancelSent = await store.cancelActiveCommit((opId, rid) => {
      cancelledOps.push({ opId, repoId: rid });
    });
    expect(cancelSent).toBe(true);
    expect(cancelledOps).toEqual([
      { opId: 'op-commit-cancel-1', repoId: 'repo-p115' },
    ]);

    rejectPendingCommit({
      code: 'Cancelled',
      message: 'Commit cancelled by user',
      retryable: true,
      details: null,
      operationId: 'op-commit-cancel-1',
    });

    const cancelRes = await pendingCommit;
    expect(cancelRes.ok).toBe(false);
    expect(cancelRes.error?.code).toBe('Cancelled');
    expect(store.subject).toBe('keep draft when terminal frame missing');
    expect(refreshedAfterCancel).toHaveLength(1);
    expect(store.activeCommitOperationId).toBeNull();
  });

  it('P1-16：同仓多 store 生成全局唯一 requestId/operationId、绑定 repoId/windowId，且换绑/关仓/销毁均主动取消在途请求', async () => {
    const mock1 = createMockAiTransport();
    const mock2 = createMockAiTransport();

    const store1 = createDraftStore({
      repoId: 'repo-shared',
      indexVersion: 1,
      windowId: 'win-1',
      aiTransport: mock1.transport,
    });
    const store2 = createDraftStore({
      repoId: 'repo-shared',
      indexVersion: 1,
      windowId: 'win-2',
      aiTransport: mock2.transport,
    });

    const h1 = store1.startAiGeneration({ repoId: 'repo-shared', indexVersion: 1 });
    const h2 = store2.startAiGeneration({ repoId: 'repo-shared', indexVersion: 1 });
    await flushMicrotasks();

    expect(h1.request?.requestId).toBeDefined();
    expect(h2.request?.requestId).toBeDefined();
    expect(h1.request?.requestId).not.toBe(h2.request?.requestId);
    expect(h1.request?.operationId).not.toBe(h2.request?.operationId);
    expect(store1.activeStreamMeta).toMatchObject({
      repoId: 'repo-shared',
      windowId: 'win-1',
    });
    expect(store2.activeStreamMeta).toMatchObject({
      repoId: 'repo-shared',
      windowId: 'win-2',
    });

    // 换绑 controller 的 store 时自动取消旧 store1 在途请求
    let boundStore: DraftStore = store1;
    const snap = makeSnapshot({ repoId: 'repo-shared', indexVersion: 1 });
    const controller = createAiControlsController({
      getStore: () => boundStore,
      getActions: () => null,
      getSnapshot: () => snap,
      getAiConfigured: () => true,
      getTransport: () => mock1.transport,
    });
    controller.syncSnapshot(snap);
    boundStore = store2;
    controller.syncSnapshot(snap);
    await flushMicrotasks();

    expect(mock1.cancelGeneration).toHaveBeenCalledWith(h1.request?.requestId);
    expect(store1.isGenerating).toBe(false);

    // 控制器销毁主动取消当前绑定的 store2 在途请求
    await controller.dispose();
    expect(mock2.cancelGeneration).toHaveBeenCalledWith(h2.request?.requestId);
    expect(store2.isGenerating).toBe(false);

    // 关仓与 store.dispose() 主动取消在途请求
    const h3 = store1.startAiGeneration({ repoId: 'repo-shared', indexVersion: 1 });
    await flushMicrotasks();
    await store1.closeRepo('repo-shared');
    expect(mock1.cancelGeneration).toHaveBeenCalledWith(h3.request?.requestId);
    expect(store1.repoId).toBeNull();
    expect(store1.isGenerating).toBe(false);

    const store3 = createDraftStore({
      repoId: 'repo-dispose',
      indexVersion: 1,
      aiTransport: mock1.transport,
    });
    const h4 = store3.startAiGeneration({ repoId: 'repo-dispose', indexVersion: 1 });
    await flushMicrotasks();
    await store3.dispose();
    expect(mock1.cancelGeneration).toHaveBeenCalledWith(h4.request?.requestId);
    expect(store3.isGenerating).toBe(false);
    expect(
      store3.startAiGeneration({ repoId: 'repo-dispose', indexVersion: 1 }).skipReason,
    ).toBe('disposed');
    expect(getActiveIpcChannelCount()).toBe(0);
  });

  it('P1-17：依据真实 DOM 焦点解析 focusScope（Subject/Body 命中 composer，FileList 命中 file_list 不误判），且 AiControls 支持宿主容器与单一入口', async () => {
    const composerHost = {
      tagName: 'SECTION',
      getAttribute: (name: string) =>
        name === 'data-focus-scope' ? 'composer' : null,
      parentElement: null,
    };
    const subjectInputEl = {
      tagName: 'INPUT',
      type: 'text',
      readOnly: false,
      disabled: false,
      parentElement: composerHost,
      getAttribute: () => null,
      closest: (sel: string) =>
        sel === '[data-focus-scope]' ? composerHost : null,
    };
    const fileListHost = {
      tagName: 'SECTION',
      getAttribute: (name: string) =>
        name === 'data-focus-scope' ? 'file_list' : null,
      parentElement: null,
    };
    const fileRowEl = {
      tagName: 'BUTTON',
      parentElement: fileListHost,
      getAttribute: () => null,
      closest: (sel: string) =>
        sel === '[data-focus-scope]' ? fileListHost : null,
    };

    expect(resolveDomFocusContext(subjectInputEl)).toEqual({
      focusScope: 'composer',
      isTextInputFocused: true,
    });
    expect(resolveDomFocusContext(fileRowEl)).toEqual({
      focusScope: 'file_list',
      isTextInputFocused: false,
    });
    expect(resolveDomFocusContext(null)).toEqual({
      focusScope: 'global',
      isTextInputFocused: false,
    });

    // controller.handleKeyDown 不传 ctxOverride 时按真实 event.target 裁决
    const mock = createMockAiTransport();
    const store = createDraftStore({
      repoId: 'repo-p117',
      indexVersion: 1,
      aiTransport: mock.transport,
    });
    const snap = makeSnapshot({ repoId: 'repo-p117', indexVersion: 1 });
    const controller = createAiControlsController({
      getStore: () => store,
      getActions: () => null,
      getSnapshot: () => snap,
      getAiConfigured: () => true,
      getPlatform: () => 'macos',
      getTransport: () => mock.transport,
    });

    // 焦点位于文件列表：绝不可误判为 composer
    const fileListKeyEvent = makeKeyEvent({
      metaKey: true,
      shiftKey: true,
      key: 'g',
      target: fileRowEl,
    });
    const fileListRes = await controller.handleKeyDown(fileListKeyEvent);
    expect(fileListRes.handled).toBe(false);
    expect(fileListRes.triggered).toBe(false);
    expect(fileListRes.reason).toBe('scope_mismatch');
    expect(mock.generateCommitMessage).not.toHaveBeenCalled();

    // 焦点位于 Subject 输入框：准确解析为 composer + textInput，立即触发生成
    const subjectKeyEvent = makeKeyEvent({
      metaKey: true,
      shiftKey: true,
      key: 'g',
      target: subjectInputEl,
    });
    const subjectRes = await controller.handleKeyDown(subjectKeyEvent);
    expect(subjectRes.handled).toBe(true);
    expect(subjectRes.triggered).toBe(true);
    await flushMicrotasks();
    expect(mock.generateCommitMessage).toHaveBeenCalledTimes(1);

    await controller.stop('user_cancel');
    expect(getActiveIpcChannelCount()).toBe(0);

    // 静态审计 AiControls.svelte：键盘监听不再硬编码 focusScope: 'composer'，并支持宿主容器查找与 disableLocalShortcutListener 单一入口
    const controlsSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/AiControls.svelte'),
      'utf8',
    );
    expect(controlsSource).toContain('resolveDomFocusContext');
    expect(controlsSource).toContain('disableLocalShortcutListener');
    expect(controlsSource).not.toContain(
      "controller.handleKeyDown(event, { focusScope: 'composer' })",
    );
  });

  it('P1-18：draft store 入库前与 Composer / AiControls 展示出口联合脱敏，覆盖下划线环境变量、自定义认证头、URL 凭据与嵌套错误详情', async () => {
    const secrets = [
      'opaque_openai_42',
      'opaque_github_42',
      'opaque_anthropic_99',
      'sk-proj-secret-unit-999888777',
      'opaque_header_xapikey_88',
      'opaque_header_xauthtoken_77',
      'opaque_custom_scheme_66',
      'dXNlcjpwYXNzX3NlY3JldA==',
      'p@ssword_proxy_55',
      'nested_opaque_header_11',
      'nested_opaque_env_22',
    ];

    const leakedMessage = [
      `OPENAI_API_KEY=${secrets[0]}`,
      `GITHUB_TOKEN=${secrets[1]}`,
      `ANTHROPIC_API_KEY=${secrets[2]}`,
      `key ${secrets[3]}`,
      `X-API-Key: ${secrets[4]}`,
      `X-Auth-Token: ${secrets[5]}`,
      `Authorization: CustomScheme ${secrets[6]}`,
      `Proxy-Authorization: Basic ${secrets[7]}`,
      `proxy https://alice:${secrets[8]}@proxy.local:8080/v1`,
    ].join('; ');

    const store = createDraftStore({
      repoId: 'repo-p118',
      indexVersion: 2,
      initialSubject: 'feat: verify redaction',
    });

    // 1. AI 失败帧入库即脱敏（覆盖 message 与嵌套 details 敏感键名）
    store.beginAiStream({
      requestId: 'req-p118-ai',
      operationId: 'op-p118-ai',
      repoId: 'repo-p118',
      indexVersion: 2,
      draftRevision: store.draftRevision,
    });
    store.applyStreamFrame({
      kind: 'failed',
      requestId: 'req-p118-ai',
      operationId: 'op-p118-ai',
      seq: 1,
      error: {
        code: 'AuthFailed',
        message: leakedMessage,
        retryable: true,
        details: {
          headers: {
            'X-API-Key': secrets[9],
          },
          env: {
            OPENAI_API_KEY: secrets[10],
          },
        },
      },
    });

    const storedStreamErrJson = JSON.stringify(store.streamError);
    for (const secret of secrets) {
      expect(storedStreamErrJson).not.toContain(secret);
    }

    // 2. 提交错误、stderr 与 Hook 日志入库即脱敏
    await store.commit(
      { repoId: 'repo-p118', stateVersion: 5, indexVersion: 2 },
      async () => {
        store.appendHookLog(`hook env GITHUB_TOKEN=${secrets[1]}`);
        const err: CommandError = {
          code: 'HookFailed',
          message: leakedMessage,
          retryable: false,
          details: {
            stderr: `stderr: OPENAI_API_KEY=${secrets[0]} X-Auth-Token: ${secrets[5]}`,
          },
        };
        throw err;
      },
    );

    const storedCommitErrText = [
      JSON.stringify(store.lastError),
      store.lastErrorStderr ?? '',
      store.hookLogs.join('\n'),
    ].join('\n');
    for (const secret of secrets) {
      expect(storedCommitErrText).not.toContain(secret);
    }

    // 3. Composer 与 AiControls SSR 渲染联合验证零明文凭据
    const snap = makeSnapshot({ repoId: 'repo-p118', indexVersion: 2 });
    const composerHtml = render(Composer, {
      props: { store, snapshot: snap },
    }).body;
    const controlsHtml = render(AiControls, {
      props: { store, actions: null, snapshot: snap, aiConfigured: true },
    }).body;

    expect(composerHtml).toContain('data-testid="composer-ai-preview-error"');
    expect(composerHtml).toContain('data-testid="composer-error-panel"');
    expect(controlsHtml).toContain('data-testid="ai-controls-error"');
    for (const secret of secrets) {
      expect(composerHtml).not.toContain(secret);
      expect(controlsHtml).not.toContain(secret);
    }

    // 4. 工具函数自身亦校验脱敏无误伤常规字段
    const sanitized = sanitizeAiError({
      code: 'Internal',
      message: 'stateVersion=5 indexVersion=3 OPENAI_API_KEY=opaque_openai_42',
      retryable: false,
      details: { stateVersion: 5, apiKey: 'opaque_raw_secret' },
    });
    expect(sanitized?.message).toContain('stateVersion=5');
    expect(sanitized?.message).toContain('indexVersion=3');
    expect(sanitized?.message).not.toContain('opaque_openai_42');
    expect(JSON.stringify(sanitized?.details)).not.toContain('opaque_raw_secret');
  });

  it('P2-05：requestTerminals 按有界上限 FIFO 淘汰，已 settle 的取消 Promise 及时清理不累积', async () => {
    expect(MAX_AI_REQUEST_TERMINALS).toBe(256);

    const mock = createMockAiTransport();
    const store = createDraftStore({
      repoId: 'repo-p205',
      indexVersion: 1,
      aiTransport: mock.transport,
      maxRequestHistory: 8,
    });

    const requestIds: string[] = [];
    for (let i = 0; i < 20; i += 1) {
      const handle = store.startAiGeneration({
        repoId: 'repo-p205',
        indexVersion: 1,
      });
      expect(handle.started).toBe(true);
      const reqId = handle.request?.requestId ?? '';
      requestIds.push(reqId);
      await flushMicrotasks();
      await store.stopAiGeneration('user_cancel');
      expect(store.pendingBackendCancelCount).toBe(0);
    }

    expect(store.requestTerminalHistorySize).toBe(8);
    // 最早的 12 条已被 FIFO 淘汰，最近 8 条仍保留
    for (let i = 0; i < 12; i += 1) {
      expect(store.getRequestTerminal(requestIds[i] ?? '')).toBeNull();
    }
    for (let i = 12; i < 20; i += 1) {
      expect(store.getRequestTerminal(requestIds[i] ?? '')?.terminal).toBe(
        'cancelled',
      );
    }
    expect(store.pendingBackendCancelCount).toBe(0);
    expect(getActiveIpcChannelCount()).toBe(0);
  });
});
