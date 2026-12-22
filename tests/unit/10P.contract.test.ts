import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import {
  DEFAULT_DIFF_THRESHOLDS,
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  MIN_MIDDLE_WIDTH,
  MIN_RIGHT_PANEL_WIDTH,
  MIN_SIDEBAR_WIDTH,
  MIN_WINDOW_WIDTH,
  SPLITTER_TOTAL_WIDTH,
  aiGenerateCommitMessage,
  appBootstrap,
  createIpcChannel,
  emitLocalIpcEvent,
  getActiveIpcChannelCount,
  getIpcTransportAdapter,
  invokeCommand,
  isCommandError,
  isTauriRuntime,
  listenIpcEvent,
  normalizeCommandError,
  ping,
  resolveLayoutColumnWidths,
  setIpcTransportAdapter,
  type AiGenerateCommitRequest,
  type AppBootstrapResponse,
  type CommandError,
  type DiffResponse,
  type IpcEventEnvelope,
  type IpcStreamFrame,
  type LayoutSnapshot,
  type PingResponse,
  type RepoSnapshot,
} from '$lib/ipc';
import { createRepoStore } from '$stores/repo.svelte';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const GOLDEN_PATH = path.resolve(__dirname, '../fixtures/contracts/ipc-golden.json');

interface GoldenTestFixture {
  defaultLayout: LayoutSnapshot;
  bootstrap: AppBootstrapResponse;
  repoSnapshot: RepoSnapshot;
  diffResponse: DiffResponse;
  textDiffResponse: DiffResponse;
}

const GOLDEN_JSON: GoldenTestFixture = JSON.parse(
  fs.readFileSync(GOLDEN_PATH, 'utf8'),
);

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    ...GOLDEN_JSON.repoSnapshot,
    repoId: 'repo-alpha',
    worktreePath: '/tmp/repo-alpha',
    gitDirPath: '/tmp/repo-alpha/.git',
    stateVersion: 1,
    indexVersion: 1,
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    allowedActions: {
      hasStagedChanges: true,
      canCommit: true,
      canStage: true,
      canUnstage: true,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    },
    ...overrides,
  };
}

function makeDiff(overrides: Partial<DiffResponse> = {}): DiffResponse {
  return {
    ...GOLDEN_JSON.textDiffResponse,
    repoId: 'repo-alpha',
    repoPath: 'src/main.rs',
    displayPath: 'src/main.rs',
    basis: 'Unstaged',
    kind: 'Text',
    stateVersion: 1,
    indexVersion: 1,
    requestId: 'req-1',
    ignoreWhitespace: false,
    summaryOnly: false,
    truncatedReasons: [],
    chunks: [
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 0,
        totalChunks: 1,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 3,
        byteSize: 72,
      },
    ],
    contentText: '@@ -1,1 +1,1 @@\n-old\n+new\n',
    ...overrides,
  };
}

afterEach(() => {
  setIpcTransportAdapter(null);
});

describe('10P IPC Registry, Error Normalization, Layout Ratios & Safe Channel Adapter', () => {
  it('preserves all 13 M1.0 IPC commands and registers 35 unique commands in total', () => {
    const entries = Object.entries(IPC_COMMANDS);
    expect(entries).toHaveLength(35);
    expect(IPC_COMMANDS).toMatchObject({
      PING: 'ping',
      APP_BOOTSTRAP: 'app_bootstrap',
      REPO_OPEN: 'repo_open',
      REPO_GET_SNAPSHOT: 'repo_get_snapshot',
      REPO_STAGE_PATHS: 'repo_stage_paths',
      REPO_UNSTAGE_PATHS: 'repo_unstage_paths',
      REPO_COMMIT: 'repo_commit',
      REPO_GET_DIFF: 'repo_get_diff',
      AI_GENERATE_COMMIT_MESSAGE: 'ai_generate_commit_message',
      AI_CANCEL_GENERATION: 'ai_cancel_generation',
      LAYOUT_SAVE: 'layout_save',
      LAYOUT_LOAD: 'layout_load',
      ACTION_DISPATCH: 'action_dispatch',
    });
    expect(new Set(Object.values(IPC_COMMANDS)).size).toBe(35);
  });

  it('resolves layout ratios to clamped pixel widths with exact viewport total at 1280px and 900px', () => {
    expect(
      DEFAULT_MAIN_LAYOUT.sidebarRatio +
        DEFAULT_MAIN_LAYOUT.middleRatio +
        DEFAULT_MAIN_LAYOUT.rightRatio,
    ).toBeCloseTo(1.0, 10);

    const w1280 = resolveLayoutColumnWidths(DEFAULT_MAIN_LAYOUT, 1280);
    expect(
      w1280.sidebarWidth +
        w1280.middleWidth +
        w1280.rightWidth +
        w1280.splitterWidth,
    ).toBe(1280);
    expect(w1280.splitterWidth).toBe(SPLITTER_TOTAL_WIDTH);

    const w900 = resolveLayoutColumnWidths(DEFAULT_MAIN_LAYOUT, MIN_WINDOW_WIDTH);
    expect(w900.sidebarWidth).toBeGreaterThanOrEqual(MIN_SIDEBAR_WIDTH);
    expect(w900.middleWidth).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH);
    expect(w900.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
    expect(
      w900.sidebarWidth + w900.middleWidth + w900.rightWidth + w900.splitterWidth,
    ).toBe(MIN_WINDOW_WIDTH);

    // 极端窄栏比例在 900px 下钳位后仍不超出总宽且满足最小栏宽
    const skewedSmallSidebar: LayoutSnapshot = {
      ...DEFAULT_MAIN_LAYOUT,
      sidebarRatio: 0.05,
      middleRatio: 0.85,
      rightRatio: 0.1,
    };
    const skewedRes = resolveLayoutColumnWidths(skewedSmallSidebar, 900);
    expect(skewedRes.sidebarWidth).toBeGreaterThanOrEqual(MIN_SIDEBAR_WIDTH);
    expect(skewedRes.middleWidth).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH);
    expect(skewedRes.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
    expect(
      skewedRes.sidebarWidth +
        skewedRes.middleWidth +
        skewedRes.rightWidth +
        skewedRes.splitterWidth,
    ).toBe(900);

    // 比例之和不为 1.0 时抛出 InvalidInput
    expect(() =>
      resolveLayoutColumnWidths({
        ...DEFAULT_MAIN_LAYOUT,
        sidebarRatio: 0.5,
        middleRatio: 0.5,
        rightRatio: 0.5,
      }),
    ).toThrowError(expect.objectContaining({ code: 'InvalidInput' }));
  });

  it('validates and normalizes CommandError across structured objects, JSON strings, Error, and unknown values', () => {
    const structured: CommandError = {
      code: 'StaleState',
      message: 'Repository state changed before write',
      retryable: true,
      details: { expectedStateVersion: 2 },
      operationId: 'op-42',
      latestStateVersion: 3,
      latestIndexVersion: 5,
    };
    expect(isCommandError(structured)).toBe(true);
    expect(normalizeCommandError(structured)).toBe(structured);

    expect(isCommandError(null)).toBe(false);
    expect(isCommandError('raw')).toBe(false);
    expect(
      isCommandError({
        code: 'UnknownCode',
        message: 'x',
        retryable: false,
        details: null,
      }),
    ).toBe(false);
    expect(
      isCommandError({ code: 'InvalidInput', message: 'x', retryable: false }),
    ).toBe(false);
    expect(
      isCommandError({
        code: 'InvalidInput',
        message: 'x',
        retryable: 'no',
        details: null,
      }),
    ).toBe(false);
    expect(
      isCommandError({
        code: 'Cancelled',
        message: 'x',
        retryable: true,
        details: null,
        operationId: 123,
      }),
    ).toBe(false);
    expect(
      isCommandError({
        code: 'StaleState',
        message: 'x',
        retryable: true,
        details: null,
        latestStateVersion: '3',
      }),
    ).toBe(false);

    const serialized = JSON.stringify({
      code: 'NotImplemented',
      message: 'stubbed',
      retryable: false,
      details: { feature: 'repo_open', plannedWave: '10B.1' },
    });
    expect(normalizeCommandError(serialized)).toEqual({
      code: 'NotImplemented',
      message: 'stubbed',
      retryable: false,
      details: { feature: 'repo_open', plannedWave: '10B.1' },
    });

    expect(normalizeCommandError('connection reset')).toEqual({
      code: 'Internal',
      message: 'connection reset',
      retryable: false,
      details: null,
    });

    const plainError = new TypeError('bad argument');
    expect(normalizeCommandError(plainError)).toEqual({
      code: 'Internal',
      message: 'bad argument',
      retryable: false,
      details: { name: 'TypeError' },
    });

    const wrappedError = new Error(serialized);
    expect(normalizeCommandError(wrappedError).code).toBe('NotImplemented');

    expect(normalizeCommandError(undefined)).toEqual({
      code: 'Internal',
      message: 'Unknown IPC error',
      retryable: false,
      details: null,
    });
    expect(normalizeCommandError(503)).toEqual({
      code: 'Internal',
      message: '503',
      retryable: false,
      details: 503,
    });
  });

  it('provides safe non-Tauri fallbacks, transport adapter injection, and aiGenerateCommitMessage request+onEvent payload', async () => {
    expect(isTauriRuntime()).toBe(false);
    expect(getIpcTransportAdapter()).toBeNull();

    await expect(ping({ nonce: 'n0' })).rejects.toMatchObject({
      code: 'NotImplemented',
      retryable: false,
    });
    await expect(appBootstrap()).rejects.toMatchObject({
      code: 'NotImplemented',
      retryable: false,
    });
    await expect(
      invokeCommand(IPC_COMMANDS.REPO_OPEN, { path: '/tmp/repo' }),
    ).rejects.toMatchObject({
      code: 'NotImplemented',
    });

    const calls: Array<{
      command: string;
      args: Record<string, unknown> | undefined;
    }> = [];
    const mockPing: PingResponse = {
      pong: 'pong',
      nonce: 'ping-10p',
      serverTimeMs: 1_700_000_000_000,
      platform: 'macos',
    };
    const mockBootstrap: AppBootstrapResponse = {
      ...GOLDEN_JSON.bootstrap,
      defaultLayout: DEFAULT_MAIN_LAYOUT,
      diffThresholds: DEFAULT_DIFF_THRESHOLDS,
    };

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        calls.push({ command, args });
        if (command === IPC_COMMANDS.PING) {
          return JSON.parse(JSON.stringify(mockPing));
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return JSON.parse(JSON.stringify(mockBootstrap));
        }
        if (command === IPC_COMMANDS.AI_GENERATE_COMMIT_MESSAGE) {
          return JSON.parse('null');
        }
        throw JSON.stringify({
          code: 'NotImplemented',
          message: `Feature '${command}' is not implemented yet (planned for wave 10D.2)`,
          retryable: false,
          details: { feature: command, plannedWave: '10D.2' },
        });
      },
    });
    expect(getIpcTransportAdapter()).not.toBeNull();

    await expect(ping({ nonce: 'ping-10p' })).resolves.toEqual(mockPing);
    await expect(appBootstrap()).resolves.toEqual(mockBootstrap);

    const aiReq: AiGenerateCommitRequest = {
      repoId: 'repo-alpha',
      requestId: 'ai-req-1',
      operationId: 'op-ai-1',
      indexVersion: 2,
      commitMode: 'normal',
      baseOid: '0123456789abcdef0123456789abcdef01234567',
      draftRevision: 1,
    };
    const aiChannel = await createIpcChannel(() => {}, {
      requestId: aiReq.requestId,
      operationId: aiReq.operationId,
    });
    await expect(aiGenerateCommitMessage(aiReq, aiChannel)).resolves.toBeNull();
    aiChannel.dispose();

    await expect(
      invokeCommand(IPC_COMMANDS.REPO_COMMIT, {
        request: {
          repoId: 'r1',
          subject: 'feat: init',
          body: '',
          amend: false,
          noVerify: false,
          operationId: 'op-commit-1',
          expectedStateVersion: 1,
          expectedIndexVersion: 1,
        },
      }),
    ).rejects.toMatchObject({
      code: 'NotImplemented',
      details: { feature: 'repo_commit', plannedWave: '10D.2' },
    });

    expect(calls).toEqual([
      { command: 'ping', args: { request: { nonce: 'ping-10p' } } },
      { command: 'app_bootstrap', args: undefined },
      {
        command: 'ai_generate_commit_message',
        args: { request: aiReq, onEvent: aiChannel.rawChannel },
      },
      {
        command: 'repo_commit',
        args: {
          request: {
            repoId: 'r1',
            subject: 'feat: init',
            body: '',
            amend: false,
            noVerify: false,
            operationId: 'op-commit-1',
            expectedStateVersion: 1,
            expectedIndexVersion: 1,
          },
        },
      },
    ]);

    const receivedEvents: Array<IpcEventEnvelope<{ count: number }>> = [];
    const unlisten = await listenIpcEvent<{ count: number }>(
      'turret:test:state',
      (envelope) => {
        receivedEvents.push(envelope);
      },
    );
    emitLocalIpcEvent({
      eventName: 'turret:test:state',
      repoId: 'repo-alpha',
      stateVersion: 4,
      seq: 1,
      payload: { count: 7 },
    });
    unlisten();
    emitLocalIpcEvent({
      eventName: 'turret:test:state',
      repoId: 'repo-alpha',
      stateVersion: 5,
      seq: 2,
      payload: { count: 8 },
    });
    expect(receivedEvents).toHaveLength(1);
    expect(receivedEvents[0].payload.count).toBe(7);
  });

  it('rejects unbound createIpcChannel, ignores frames lacking both requestId & operationId (including cancelled), and guards seq/terminals', async () => {
    // 1. 构造时缺少 requestId 或 operationId 均直接抛错
    await expect(
      Reflect.apply(createIpcChannel, undefined, [() => {}, {}]),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    await expect(
      createIpcChannel(() => {}, { requestId: '', operationId: 'op-1' }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    await expect(
      createIpcChannel(() => {}, { requestId: 'req-1', operationId: '   ' }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });

    const frames: IpcStreamFrame[] = [];
    const channel = await createIpcChannel<IpcStreamFrame>(
      (frame) => {
        frames.push(frame);
      },
      { requestId: 'req-1', operationId: 'op-1' },
    );
    expect(getActiveIpcChannelCount()).toBe(1);

    // 2. 缺双 ID 的 cancelled / failed / delta / progress 帧一律严格忽略，不得抢先绑定或关闭流
    const unboundCancelledMissingReq: IpcStreamFrame = JSON.parse(
      JSON.stringify({ kind: 'cancelled', operationId: 'op-1', seq: 1 }),
    );
    const unboundCancelledMissingOp: IpcStreamFrame = JSON.parse(
      JSON.stringify({ kind: 'cancelled', requestId: 'req-1', seq: 1 }),
    );
    const unboundDeltaMissingOp: IpcStreamFrame = JSON.parse(
      JSON.stringify({
        kind: 'delta',
        requestId: 'req-1',
        seq: 1,
        chunk: 'hijack',
      }),
    );
    const unboundFailedMissingReq: IpcStreamFrame = JSON.parse(
      JSON.stringify({
        kind: 'failed',
        operationId: 'op-1',
        seq: 1,
        error: {
          code: 'Internal',
          message: 'hijack',
          retryable: false,
          details: null,
        },
      }),
    );
    const unboundProgressMissingReq: IpcStreamFrame = {
      kind: 'progress',
      operationId: 'op-1',
      seq: 1,
      phase: 'fetching',
      percent: 10,
      message: 'missing requestId',
    };

    channel.emitLocal?.(unboundCancelledMissingReq);
    channel.emitLocal?.(unboundCancelledMissingOp);
    channel.emitLocal?.(unboundDeltaMissingOp);
    channel.emitLocal?.(unboundFailedMissingReq);
    channel.emitLocal?.(unboundProgressMissingReq);
    expect(frames).toHaveLength(0);

    // 3. 随后正常携带双 ID 的 delta 仍能正常投递（证明未被上面任何帧抢先绑定或终止）
    channel.emitLocal?.({
      kind: 'delta',
      requestId: 'req-1',
      operationId: 'op-1',
      seq: 1,
      chunk: 'feat: ',
    });
    // Out-of-order seq <= 1 ignored
    channel.emitLocal?.({
      kind: 'delta',
      requestId: 'req-1',
      operationId: 'op-1',
      seq: 1,
      chunk: 'duplicate',
    });
    // Mismatched requestId / operationId ignored
    channel.emitLocal?.({
      kind: 'delta',
      requestId: 'req-other',
      operationId: 'op-1',
      seq: 2,
      chunk: 'foreign',
    });
    channel.emitLocal?.({
      kind: 'delta',
      requestId: 'req-1',
      operationId: 'op-other',
      seq: 2,
      chunk: 'foreign-op',
    });
    // Terminal completed frame accepted once
    channel.emitLocal?.({
      kind: 'completed',
      requestId: 'req-1',
      operationId: 'op-1',
      seq: 2,
      stateVersion: 4,
    });
    // Duplicate terminal & late delta after terminal ignored
    channel.emitLocal?.({
      kind: 'failed',
      requestId: 'req-1',
      operationId: 'op-1',
      seq: 3,
      error: {
        code: 'Internal',
        message: 'late',
        retryable: false,
        details: null,
      },
    });
    channel.emitLocal?.({
      kind: 'delta',
      requestId: 'req-1',
      operationId: 'op-1',
      seq: 4,
      chunk: 'late',
    });

    expect(frames).toHaveLength(2);
    expect(frames[0].kind).toBe('delta');
    expect(frames[1].kind).toBe('completed');

    // Idempotent dispose
    channel.dispose();
    channel.dispose();
    expect(channel.isDisposed).toBe(true);
    expect(getActiveIpcChannelCount()).toBe(0);

    // Cancel race drops subsequent frames without throwing
    const raceFrames: IpcStreamFrame[] = [];
    const raceChannel = await createIpcChannel<IpcStreamFrame>(
      (frame) => raceFrames.push(frame),
      { requestId: 'req-cancel', operationId: 'op-cancel' },
    );
    raceChannel.cancel();
    raceChannel.cancel();
    expect(raceChannel.isCancelled).toBe(true);
    expect(raceChannel.isDisposed).toBe(true);
    expect(getActiveIpcChannelCount()).toBe(0);
    raceChannel.emitLocal?.({
      kind: 'delta',
      requestId: 'req-cancel',
      operationId: 'op-cancel',
      seq: 1,
      chunk: 'after-cancel',
    });
    expect(raceFrames).toHaveLength(0);
  });

  it('unregisters Tauri __TAURI_INTERNALS__ callbacks completely after creating and disposing 5 Channels', async () => {
    const prevWindowDescriptor = Object.getOwnPropertyDescriptor(
      globalThis,
      'window',
    );
    const callbacks = new Map<number, (payload: unknown) => void>();
    let nextCallbackId = 1;

    const tauriInternals = {
      transformCallback(callback?: (payload: unknown) => void): number {
        const id = nextCallbackId;
        nextCallbackId += 1;
        if (typeof callback === 'function') {
          callbacks.set(id, callback);
        }
        return id;
      },
      unregisterCallback(id: number): void {
        callbacks.delete(id);
      },
      async invoke(): Promise<null> {
        return null;
      },
      convertFileSrc(filePath: string): string {
        return filePath;
      },
    };

    Object.defineProperty(globalThis, 'window', {
      value: { __TAURI_INTERNALS__: tauriInternals },
      configurable: true,
      writable: true,
    });

    try {
      expect(isTauriRuntime()).toBe(true);
      expect(getActiveIpcChannelCount()).toBe(0);

      const deliveredFrames: IpcStreamFrame[] = [];
      const channels = [];
      for (let i = 0; i < 5; i += 1) {
        const ch = await createIpcChannel<IpcStreamFrame>(
          (frame) => deliveredFrames.push(frame),
          { requestId: `tauri-req-${i}`, operationId: `tauri-op-${i}` },
        );
        channels.push(ch);
      }

      expect(callbacks.size).toBe(5);
      expect(getActiveIpcChannelCount()).toBe(5);

      // 通过真实 Tauri Channel 回调路径验证缺双 ID 的 cancelled 被忽略，合法双 ID delta 被投递
      const firstRaw = channels[0].rawChannel;
      expect(firstRaw).toBeTruthy();
      if (
        firstRaw &&
        typeof firstRaw === 'object' &&
        'id' in firstRaw &&
        typeof firstRaw.id === 'number'
      ) {
        const registeredCb = callbacks.get(firstRaw.id);
        expect(registeredCb).toBeTypeOf('function');
        registeredCb?.({ index: 0, message: { kind: 'cancelled', seq: 1 } });
        registeredCb?.({
          index: 1,
          message: {
            kind: 'delta',
            requestId: 'tauri-req-0',
            operationId: 'tauri-op-0',
            seq: 2,
            chunk: 'feat: tauri stream',
          },
        });
      }
      expect(deliveredFrames).toHaveLength(1);
      expect(deliveredFrames[0].kind).toBe('delta');

      for (const ch of channels) {
        ch.dispose();
      }
      channels[0].dispose(); // 幂等重复释放

      expect(callbacks.size).toBe(0);
      expect(getActiveIpcChannelCount()).toBe(0);
    } finally {
      if (prevWindowDescriptor) {
        Object.defineProperty(globalThis, 'window', prevWindowDescriptor);
      } else {
        Reflect.deleteProperty(globalThis, 'window');
      }
    }
  });
});

describe('10P RepoStore Bootstrap Handshake, Monotonic Versioning & Stale Diff Guards', () => {
  it('verifies ping nonce and pong strictly before calling app_bootstrap', async () => {
    const store = createRepoStore();

    // 1. Valid ping handshake proceeds to app_bootstrap
    let bootstrapCalls = 0;
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req =
            args && typeof args === 'object' && 'request' in args
              ? args.request
              : null;
          const nonce =
            req &&
            typeof req === 'object' &&
            'nonce' in req &&
            typeof req.nonce === 'string'
              ? req.nonce
              : '';
          const response: PingResponse = {
            pong: 'pong',
            nonce,
            serverTimeMs: 1_700_000_000_000,
            platform: 'macos',
          };
          return JSON.parse(JSON.stringify(response));
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          bootstrapCalls += 1;
          return JSON.parse(JSON.stringify(GOLDEN_JSON.bootstrap));
        }
        throw new Error(`Unexpected command ${command}`);
      },
    });
    const ok = await store.bootstrapApp();
    expect(ok).toEqual(GOLDEN_JSON.bootstrap);
    expect(bootstrapCalls).toBe(1);
    expect(store.lastError).toBeNull();

    // 2. Wrong nonce rejects bootstrap and records structured lastError
    bootstrapCalls = 0;
    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const response: PingResponse = {
            pong: 'pong',
            nonce: 'tampered-nonce',
            serverTimeMs: 1_700_000_000_000,
            platform: 'macos',
          };
          return JSON.parse(JSON.stringify(response));
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          bootstrapCalls += 1;
        }
        throw new Error('should not reach app_bootstrap');
      },
    });
    const badNonce = await store.bootstrapApp();
    expect(badNonce).toBeNull();
    expect(bootstrapCalls).toBe(0);
    expect(store.bootstrap).toBeNull();
    expect(store.pingResponse).toBeNull();
    expect(store.lastError?.code).toBe('InvalidInput');

    // 3. Invalid pong value rejects bootstrap and records structured lastError
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req =
            args && typeof args === 'object' && 'request' in args
              ? args.request
              : null;
          const nonce =
            req &&
            typeof req === 'object' &&
            'nonce' in req &&
            typeof req.nonce === 'string'
              ? req.nonce
              : '';
          const response: PingResponse = {
            pong: 'wrong-pong',
            nonce,
            serverTimeMs: 1_700_000_000_000,
            platform: 'macos',
          };
          return JSON.parse(JSON.stringify(response));
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          bootstrapCalls += 1;
        }
        throw new Error('should not reach app_bootstrap');
      },
    });
    const badPong = await store.bootstrapApp();
    expect(badPong).toBeNull();
    expect(bootstrapCalls).toBe(0);
    expect(store.lastError?.code).toBe('InvalidInput');
  });

  it('enforces strict monotonic stateVersion (rejects 1,1 -> 1,2), one-shot reloadToken invalidation, closed-repo & generation guards, and full DiffResponse verification', () => {
    const store = createRepoStore();
    expect(store.hasRepo).toBe(false);
    expect(store.stateVersion).toBe(0);

    // 未 selectRepo 时，即使传入当前 generation 也必须拒绝 applySnapshot
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 1, indexVersion: 1 }),
        { generation: store.selectionGeneration },
      ),
    ).toBe(false);
    expect(store.activeRepoId).toBeNull();

    // 必须先调用 selectRepo 获取当前代数
    const genAlpha = store.selectRepo('repo-alpha');
    expect(store.activeRepoId).toBe('repo-alpha');

    // Initial snapshot accepted
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 1, indexVersion: 1 }),
        { generation: genAlpha },
      ),
    ).toBe(true);
    expect(store.hasRepo).toBe(true);
    expect(store.stateVersion).toBe(1);
    expect(store.indexVersion).toBe(1);

    // 反例：(1, 1) -> (1, 2) 同 stateVersion 下仅 indexVersion 递增必须拒绝
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 1, indexVersion: 2 }),
        { generation: genAlpha },
      ),
    ).toBe(false);
    expect(store.stateVersion).toBe(1);
    expect(store.indexVersion).toBe(1);

    // Equal (stateVersion, indexVersion) rejected without reloadToken
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 1, indexVersion: 1 }),
        { generation: genAlpha },
      ),
    ).toBe(false);

    // 反例：签发 reloadToken 后若通过版本推进接受了新快照，旧 token 立即作废
    const tokenBeforeAdvance = store.issueReloadToken('repo-alpha');
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 2, indexVersion: 2 }),
        { generation: genAlpha },
      ),
    ).toBe(true);
    expect(store.stateVersion).toBe(2);
    expect(store.indexVersion).toBe(2);
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 2, indexVersion: 2 }),
        { generation: genAlpha, reloadToken: tokenBeforeAdvance },
      ),
    ).toBe(false);

    // Newer stateVersion MUST ALSO reject indexVersion regression (1 < 2)
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 3, indexVersion: 1 }),
        { generation: genAlpha },
      ),
    ).toBe(false);
    expect(store.stateVersion).toBe(2);
    expect(store.indexVersion).toBe(2);

    // Older stateVersion with high indexVersion rejected
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 1, indexVersion: 99 }),
        { generation: genAlpha },
      ),
    ).toBe(false);

    // Cross-repo snapshot rejected while repo-alpha is active
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-beta', stateVersion: 10, indexVersion: 10 }),
        { generation: genAlpha },
      ),
    ).toBe(false);

    // Wrong generation rejected
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 3, indexVersion: 2 }),
        { generation: genAlpha - 1 },
      ),
    ).toBe(false);

    // DiffResponse requires matching activeDiffRequest identity, exact snapshot version, chunkIndex, hunkId & response.requestId
    store.beginDiffRequest({
      requestId: 'diff-1',
      repoId: 'repo-alpha',
      repoPath: 'src/main.rs',
      basis: 'Unstaged',
      ignoreWhitespace: false,
      stateVersion: 2,
      indexVersion: 2,
      hunkIndex: 0,
      chunkIndex: 1,
      hunkId: 'hunk-1',
    });

    // Wrong repo rejected
    expect(
      store.applyDiffResponse(
        makeDiff({
          repoId: 'repo-beta',
          stateVersion: 2,
          indexVersion: 2,
          requestId: 'diff-1',
          chunkIndex: 1,
        }),
        { generation: genAlpha },
      ),
    ).toBe(false);
    // Stale version rejected
    expect(
      store.applyDiffResponse(
        makeDiff({
          repoId: 'repo-alpha',
          stateVersion: 1,
          indexVersion: 2,
          requestId: 'diff-1',
          chunkIndex: 1,
        }),
        { generation: genAlpha },
      ),
    ).toBe(false);
    // Future version (not yet backed by snapshot) rejected
    expect(
      store.applyDiffResponse(
        makeDiff({
          repoId: 'repo-alpha',
          stateVersion: 3,
          indexVersion: 2,
          requestId: 'diff-1',
          chunkIndex: 1,
        }),
        { generation: genAlpha },
      ),
    ).toBe(false);

    // 反例：请求 chunkIndex: 1 收到 chunkIndex: 0 拒绝
    expect(
      store.applyDiffResponse(
        makeDiff({
          repoId: 'repo-alpha',
          stateVersion: 2,
          indexVersion: 2,
          requestId: 'diff-1',
          chunkIndex: 0,
          lines: [
            {
              kind: 'Context',
              hunkId: 'hunk-1',
              oldLineNumber: 1,
              newLineNumber: 1,
              content: 'ok',
            },
          ],
          chunks: [
            {
              hunkId: 'hunk-1',
              hunkIndex: 0,
              chunkIndex: 0,
              totalChunks: 2,
              offsetLines: 0,
              offsetBytes: 0,
              lineCount: 1,
              byteSize: 2,
            },
          ],
        }),
        { generation: genAlpha },
      ),
    ).toBe(false);

    // 反例：请求 hunkId: 'hunk-1' 收到 hunkId: 'hunk-0' 拒绝
    expect(
      store.applyDiffResponse(
        makeDiff({
          repoId: 'repo-alpha',
          stateVersion: 2,
          indexVersion: 2,
          requestId: 'diff-1',
          chunkIndex: 1,
          lines: [
            {
              kind: 'Context',
              hunkId: 'hunk-0',
              oldLineNumber: 1,
              newLineNumber: 1,
              content: 'wrong hunk',
            },
          ],
          chunks: [
            {
              hunkId: 'hunk-0',
              hunkIndex: 0,
              chunkIndex: 1,
              totalChunks: 2,
              offsetLines: 0,
              offsetBytes: 0,
              lineCount: 1,
              byteSize: 10,
            },
          ],
        }),
        { generation: genAlpha },
      ),
    ).toBe(false);

    // 反例：响应自身 response.requestId 错误或缺失，即使 options.requestId 传了正确 ID 也必须拒绝！
    expect(
      store.applyDiffResponse(
        makeDiff({
          repoId: 'repo-alpha',
          stateVersion: 2,
          indexVersion: 2,
          requestId: 'diff-wrong',
          chunkIndex: 1,
          lines: [
            {
              kind: 'Context',
              hunkId: 'hunk-1',
              oldLineNumber: 1,
              newLineNumber: 1,
              content: 'ok',
            },
          ],
          chunks: [
            {
              hunkId: 'hunk-1',
              hunkIndex: 0,
              chunkIndex: 1,
              totalChunks: 2,
              offsetLines: 0,
              offsetBytes: 0,
              lineCount: 1,
              byteSize: 2,
            },
          ],
        }),
        { generation: genAlpha, requestId: 'diff-1' },
      ),
    ).toBe(false);
    expect(
      store.applyDiffResponse(
        makeDiff({
          repoId: 'repo-alpha',
          stateVersion: 2,
          indexVersion: 2,
          requestId: null,
          chunkIndex: 1,
          lines: [
            {
              kind: 'Context',
              hunkId: 'hunk-1',
              oldLineNumber: 1,
              newLineNumber: 1,
              content: 'ok',
            },
          ],
          chunks: [
            {
              hunkId: 'hunk-1',
              hunkIndex: 0,
              chunkIndex: 1,
              totalChunks: 2,
              offsetLines: 0,
              offsetBytes: 0,
              lineCount: 1,
              byteSize: 2,
            },
          ],
        }),
        { generation: genAlpha, requestId: 'diff-1' },
      ),
    ).toBe(false);

    // 全部字段与双请求参数匹配时成功
    expect(
      store.applyDiffResponse(
        makeDiff({
          repoId: 'repo-alpha',
          stateVersion: 2,
          indexVersion: 2,
          requestId: 'diff-1',
          chunkIndex: 1,
          lines: [
            {
              kind: 'Context',
              hunkId: 'hunk-1',
              oldLineNumber: 1,
              newLineNumber: 1,
              content: 'ok',
            },
          ],
          chunks: [
            {
              hunkId: 'hunk-1',
              hunkIndex: 0,
              chunkIndex: 1,
              totalChunks: 2,
              offsetLines: 0,
              offsetBytes: 0,
              lineCount: 1,
              byteSize: 2,
            },
          ],
        }),
        { generation: genAlpha },
      ),
    ).toBe(true);
    expect(store.diff?.chunkIndex).toBe(1);

    // Same-version out-of-order requestId rejected after user switches selection/options
    store.beginDiffRequest({
      requestId: 'diff-2',
      repoId: 'repo-alpha',
      repoPath: 'src/lib.rs',
      basis: 'Staged',
      ignoreWhitespace: true,
      stateVersion: 2,
      indexVersion: 2,
    });
    expect(
      store.applyDiffResponse(
        makeDiff({
          repoId: 'repo-alpha',
          repoPath: 'src/main.rs',
          basis: 'Unstaged',
          ignoreWhitespace: false,
          stateVersion: 2,
          indexVersion: 2,
          requestId: 'diff-1',
        }),
        { generation: genAlpha },
      ),
    ).toBe(false);
    expect(
      store.applyDiffResponse(
        makeDiff({
          repoId: 'repo-alpha',
          repoPath: 'src/lib.rs',
          basis: 'Staged',
          ignoreWhitespace: true,
          stateVersion: 2,
          indexVersion: 2,
          requestId: 'diff-2',
        }),
        { generation: genAlpha },
      ),
    ).toBe(true);
    expect(store.diff?.repoPath).toBe('src/lib.rs');

    // Switching repos restores cached snapshot when switching back, and reloadToken permits one-shot same-version refresh
    const genBeta = store.selectRepo('repo-beta');
    expect(store.activeRepoId).toBe('repo-beta');
    expect(store.snapshot).toBeNull();
    expect(store.diff).toBeNull();
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-beta', stateVersion: 1, indexVersion: 1 }),
        { generation: genBeta },
      ),
    ).toBe(true);

    const genAlphaReturn = store.selectRepo('repo-alpha');
    expect(genAlphaReturn).toBeGreaterThan(genBeta);
    expect(store.snapshot?.stateVersion).toBe(2);
    expect(store.snapshot?.indexVersion).toBe(2);
    const reloadToken = store.issueReloadToken('repo-alpha');
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 2, indexVersion: 2 }),
        { generation: genAlphaReturn, reloadToken },
      ),
    ).toBe(true);
    // One-shot reloadToken consumed; duplicate with same token rejected
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 2, indexVersion: 2 }),
        { generation: genAlphaReturn, reloadToken },
      ),
    ).toBe(false);

    // 签发 reloadToken 后如果切仓再切回，旧 token 必须作废
    const tokenBeforeSwitch = store.issueReloadToken('repo-alpha');
    store.selectRepo('repo-beta');
    const genAlphaAfterSwitch = store.selectRepo('repo-alpha');
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 2, indexVersion: 2 }),
        { generation: genAlphaAfterSwitch, reloadToken: tokenBeforeSwitch },
      ),
    ).toBe(false);

    // Closing repo (selectRepo(null) / closeRepo()) increments generation and prevents any resurrection
    const inFlightGen = store.selectionGeneration;
    store.beginDiffRequest({
      requestId: 'diff-before-close',
      repoId: 'repo-alpha',
      repoPath: 'src/lib.rs',
      basis: 'Staged',
      ignoreWhitespace: true,
      stateVersion: 2,
      indexVersion: 2,
    });
    const closedGen = store.closeRepo();
    expect(store.activeRepoId).toBeNull();
    expect(store.snapshot).toBeNull();
    expect(closedGen).toBeGreaterThan(inFlightGen);

    // 关仓后传旧 generation 拒绝
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 9, indexVersion: 9 }),
        { generation: inFlightGen },
      ),
    ).toBe(false);
    // 关仓后即使传最新 closedGen 也拒绝复活
    expect(
      store.applySnapshot(
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 9, indexVersion: 9 }),
        { generation: closedGen },
      ),
    ).toBe(false);
    // 反例：关仓后绕过类型检查省略 generation（{} 或 undefined）仍被拒绝、绝不复活仓库
    expect(
      Reflect.apply(store.applySnapshot, store, [
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 99, indexVersion: 99 }),
        JSON.parse('{}'),
      ]),
    ).toBe(false);
    expect(
      Reflect.apply(store.applySnapshot, store, [
        makeSnapshot({ repoId: 'repo-alpha', stateVersion: 99, indexVersion: 99 }),
      ]),
    ).toBe(false);
    expect(store.activeRepoId).toBeNull();

    expect(
      store.applyDiffResponse(
        makeDiff({
          repoId: 'repo-alpha',
          repoPath: 'src/lib.rs',
          basis: 'Staged',
          ignoreWhitespace: true,
          stateVersion: 2,
          indexVersion: 2,
          requestId: 'diff-before-close',
        }),
        { generation: inFlightGen },
      ),
    ).toBe(false);
    expect(
      Reflect.apply(store.applyDiffResponse, store, [
        makeDiff({
          repoId: 'repo-alpha',
          repoPath: 'src/lib.rs',
          basis: 'Staged',
          ignoreWhitespace: true,
          stateVersion: 2,
          indexVersion: 2,
          requestId: 'diff-before-close',
        }),
        JSON.parse('{}'),
      ]),
    ).toBe(false);
    expect(store.activeRepoId).toBeNull();
  });

  it('handles non-Tauri bootstrapApp fallback safely', async () => {
    const store = createRepoStore();
    const res = await store.bootstrapApp();
    expect(res).toBeNull();
    expect(store.isNonTauriFallback).toBe(true);
    expect(store.lastError).toBeNull();
    expect(store.isBusy).toBe(false);
  });
});
