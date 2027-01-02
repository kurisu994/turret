import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import {
  IPC_COMMANDS,
  UNDO_ACTION_KINDS,
  UNDO_EXTERNAL_CHANGE_KINDS,
  UNDO_REVALIDATION_TOKEN_PREFIX,
  UNDO_SCOPE_ITEM_KINDS,
  isCommandError,
  isUndoActionKind,
  isUndoExternalChangeKind,
  isUndoScopeItemKind,
  repoExecuteUndo,
  repoGetUndoState,
  repoPreviewUndo,
  setIpcTransportAdapter,
  validateExecuteUndoRequest,
  validateUndoPreviewRequest,
  validateUndoStateRequest,
  type ExecuteUndoResponse,
  type UndoPreviewResponse,
  type UndoStateResponse,
} from '$lib/ipc';
import * as ipcM2 from '$lib/ipc_m2';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const FIXTURE_PATH = path.resolve(
  __dirname,
  '../fixtures/contracts/ipc-commands.json',
);
const GOLDEN_PATH = path.resolve(
  __dirname,
  '../fixtures/contracts/m2-undo-golden.json',
);

const VALID_TOKEN = `${UNDO_REVALIDATION_TOKEN_PREFIX}${'a1b2c3d4'.repeat(8)}`;

afterEach(() => {
  setIpcTransportAdapter(null);
});

describe('20P / 20A.2 M2 Wave 1A Undo IPC Contract & Thin Wrappers', () => {
  it('aligns all 3 Wave 1A undo commands in ipc-commands.json (66 total) with zero Cherry-pick entry', () => {
    const raw = JSON.parse(fs.readFileSync(FIXTURE_PATH, 'utf8')) as {
      version: string;
      commands: Array<{
        name: string;
        implementedInWave: string;
        argKeys: string[];
      }>;
    };

    expect(raw.commands).toHaveLength(66);
    const byName = new Map(raw.commands.map((c) => [c.name, c]));

    // 严禁在 Wave 1A 注册任何 Cherry-pick 命令
    expect(
      raw.commands.some((c) => c.name.toLowerCase().includes('cherry_pick')),
    ).toBe(false);
    expect(
      Object.values(IPC_COMMANDS).some((c) =>
        c.toLowerCase().includes('cherry_pick'),
      ),
    ).toBe(false);

    expect(IPC_COMMANDS.REPO_GET_UNDO_STATE).toBe('repo_get_undo_state');
    expect(IPC_COMMANDS.REPO_PREVIEW_UNDO).toBe('repo_preview_undo');
    expect(IPC_COMMANDS.REPO_EXECUTE_UNDO).toBe('repo_execute_undo');

    expect(byName.get('repo_get_undo_state')).toEqual({
      name: 'repo_get_undo_state',
      implementedInWave: '20A.2',
      argKeys: ['request'],
    });
    expect(byName.get('repo_preview_undo')).toEqual({
      name: 'repo_preview_undo',
      implementedInWave: '20A.2',
      argKeys: ['request'],
    });
    expect(byName.get('repo_execute_undo')).toEqual({
      name: 'repo_execute_undo',
      implementedInWave: '20B.1',
      argKeys: ['request'],
    });

    // 独立入口 src/lib/ipc_m2.ts 完整导出所有调用与校验函数
    expect(ipcM2.repoGetUndoState).toBe(repoGetUndoState);
    expect(ipcM2.repoPreviewUndo).toBe(repoPreviewUndo);
    expect(ipcM2.repoExecuteUndo).toBe(repoExecuteUndo);
  });

  it('covers all d04 UndoActionKind variants including Wave 3A LineDiscard reservation and runtime guards', () => {
    expect(UNDO_ACTION_KINDS).toEqual([
      'Commit',
      'Amend',
      'Merge',
      'ResetSoft',
      'ResetMixed',
      'ResetHard',
      'CheckoutBranch',
      'DeleteBranch',
      'DropStash',
      'FileDiscard',
      'HunkDiscard',
      'LineDiscard',
    ]);
    for (const kind of UNDO_ACTION_KINDS) {
      expect(isUndoActionKind(kind)).toBe(true);
    }
    expect(isUndoActionKind('CherryPick')).toBe(false);
    expect(isUndoActionKind('')).toBe(false);

    for (const scope of UNDO_SCOPE_ITEM_KINDS) {
      expect(isUndoScopeItemKind(scope)).toBe(true);
    }
    expect(isUndoScopeItemKind('Remote')).toBe(false);

    for (const ext of UNDO_EXTERNAL_CHANGE_KINDS) {
      expect(isUndoExternalChangeKind(ext)).toBe(true);
    }
    expect(isUndoExternalChangeKind('Unknown')).toBe(false);
  });

  it('validates UndoStateRequest, UndoPreviewRequest and ExecuteUndoRequest symmetrically with Rust', () => {
    expect(validateUndoStateRequest({ repoId: 'repo-1' })).toEqual({
      ok: true,
      errors: [],
    });
    expect(validateUndoStateRequest({ repoId: '  repo-1  ' }).ok).toBe(false);
    expect(
      validateUndoStateRequest({ repoId: 'repo-1', extra: 1 }).ok,
    ).toBe(false);

    expect(
      validateUndoPreviewRequest({
        repoId: 'repo-1',
        expectedEntryId: 'undo-1',
      }),
    ).toEqual({ ok: true, errors: [] });
    expect(
      validateUndoPreviewRequest({
        repoId: 'repo-1',
        expectedEntryId: '\uFEFFundo-1',
      }).ok,
    ).toBe(false);

    expect(
      validateExecuteUndoRequest({
        repoId: 'repo-1',
        entryId: 'undo-1',
        revalidationToken: VALID_TOKEN,
        allowOverwriteExternalChanges: false,
        operationId: 'op-undo-1',
        expectedStateVersion: 3,
        expectedIndexVersion: 2,
      }),
    ).toEqual({ ok: true, errors: [] });

    // 非法令牌前缀、短哈希、版本号 0 与越界安全整数均拒绝
    expect(
      validateExecuteUndoRequest({
        repoId: 'repo-1',
        entryId: 'undo-1',
        revalidationToken: `wrong-${'a'.repeat(64)}`,
        operationId: 'op-1',
        expectedStateVersion: 1,
      }).ok,
    ).toBe(false);
    expect(
      validateExecuteUndoRequest({
        repoId: 'repo-1',
        entryId: 'undo-1',
        revalidationToken: `${UNDO_REVALIDATION_TOKEN_PREFIX}1234`,
        operationId: 'op-1',
        expectedStateVersion: 1,
      }).ok,
    ).toBe(false);
    expect(
      validateExecuteUndoRequest({
        repoId: 'repo-1',
        entryId: 'undo-1',
        revalidationToken: VALID_TOKEN,
        operationId: 'op-1',
        expectedStateVersion: 0,
      }).ok,
    ).toBe(false);
    expect(
      validateExecuteUndoRequest({
        repoId: 'repo-1',
        entryId: 'undo-1',
        revalidationToken: VALID_TOKEN,
        operationId: 'op-1',
        expectedStateVersion: 1,
        expectedIndexVersion: Number.MAX_SAFE_INTEGER + 1,
      }).ok,
    ).toBe(false);
  });

  it('invokes transport with exact frozen wire payloads and blocks invalid inputs before transport', async () => {
    const calls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        calls.push({ command, args });
        if (command === IPC_COMMANDS.REPO_GET_UNDO_STATE) {
          const resp: UndoStateResponse = {
            repoId: 'repo-a',
            canUndo: true,
            stackDepth: 1,
            maxStackDepth: 50,
            topEntry: {
              entryId: 'undo-1',
              repoId: 'repo-a',
              actionKind: 'Commit',
              summary: '提交「feat: init」',
              createdAtMs: 1700000000000,
              affectedPaths: [],
              affectedRefs: ['HEAD', 'refs/heads/main'],
            },
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_PREVIEW_UNDO) {
          const resp: UndoPreviewResponse = {
            repoId: 'repo-a',
            entryId: 'undo-1',
            actionKind: 'Commit',
            summary: '提交「feat: init」',
            createdAtMs: 1700000000000,
            scopeItems: [],
            hasExternalChanges: false,
            externalChanges: [],
            canExecute: true,
            requiresOverwriteConfirmation: false,
            revalidationToken: VALID_TOKEN,
            observedStateVersion: 4,
            observedIndexVersion: 2,
          };
          return resp as T;
        }
        const resp: ExecuteUndoResponse = {
          operationId: 'op-exec-1',
          undoneEntryId: 'undo-1',
          actionKind: 'Commit',
          summary: '提交「feat: init」',
          overwroteExternalChanges: false,
          snapshot: {
            repoId: 'repo-a',
            worktreePath: '/tmp/repo-a',
            gitDirPath: '/tmp/repo-a/.git',
            stateVersion: 5,
            indexVersion: 3,
            headKind: 'Normal',
            headBranch: 'main',
            headOid: 'b'.repeat(40),
            operationKind: 'None',
            operationStep: null,
            operationTotal: null,
            conflictCount: 0,
            conflictedPaths: [],
            files: [],
            allowedActions: {
              hasStagedChanges: true,
              canCommit: true,
              canStage: false,
              canUnstage: true,
              canContinueOperation: false,
              canSkipOperation: false,
              canAbortOperation: false,
              canCreateBranchAtHead: true,
            },
          },
          remainingUndoCount: 0,
          nextUndoEntry: null,
        };
        return resp as T;
      },
    });

    const stateResp = await repoGetUndoState({ repoId: 'repo-a' });
    expect(stateResp.canUndo).toBe(true);
    expect(stateResp.maxStackDepth).toBe(50);

    const previewResp = await repoPreviewUndo({
      repoId: 'repo-a',
      expectedEntryId: 'undo-1',
    });
    expect(previewResp.revalidationToken).toBe(VALID_TOKEN);

    const execResp = await repoExecuteUndo({
      repoId: 'repo-a',
      entryId: 'undo-1',
      revalidationToken: VALID_TOKEN,
      operationId: 'op-exec-1',
      expectedStateVersion: 4,
    });
    expect(execResp.undoneEntryId).toBe('undo-1');
    expect(calls).toHaveLength(3);
    expect(calls[0]).toEqual({
      command: 'repo_get_undo_state',
      args: { request: { repoId: 'repo-a' } },
    });
    expect(calls[1]).toEqual({
      command: 'repo_preview_undo',
      args: { request: { repoId: 'repo-a', expectedEntryId: 'undo-1' } },
    });
    expect(calls[2]).toEqual({
      command: 'repo_execute_undo',
      args: {
        request: {
          repoId: 'repo-a',
          entryId: 'undo-1',
          revalidationToken: VALID_TOKEN,
          allowOverwriteExternalChanges: false,
          operationId: 'op-exec-1',
          expectedStateVersion: 4,
        },
      },
    });

    // 非法输入在到达传输层前直接抛出 CommandError(InvalidInput)
    let caught: unknown = null;
    try {
      await repoExecuteUndo({
        repoId: 'repo-a',
        entryId: 'undo-1',
        revalidationToken: 'invalid-token',
        operationId: 'op-bad',
        expectedStateVersion: 4,
      });
    } catch (err) {
      caught = err;
    }
    expect(isCommandError(caught)).toBe(true);
    if (isCommandError(caught)) {
      expect(caught.code).toBe('InvalidInput');
    }
    expect(calls).toHaveLength(3);
  });

  it('validates shared m2-undo-golden.json requests and success responses across transport round-trip', async () => {
    const golden = JSON.parse(fs.readFileSync(GOLDEN_PATH, 'utf8')) as {
      version: string;
      undoStateRequest: { repoId: string };
      undoStateResponseActive: UndoStateResponse;
      undoStateResponseSkipped: UndoStateResponse;
      undoPreviewRequest: { repoId: string; expectedEntryId?: string };
      undoPreviewResponseClean: UndoPreviewResponse;
      undoPreviewResponseWithExternalChanges: UndoPreviewResponse;
      undoPreviewResponseBlocked: UndoPreviewResponse;
      executeUndoRequest: {
        repoId: string;
        entryId: string;
        revalidationToken: string;
        allowOverwriteExternalChanges: boolean;
        operationId: string;
        expectedStateVersion: number;
        expectedIndexVersion?: number;
      };
      executeUndoResponse: ExecuteUndoResponse;
    };

    expect(golden.version).toBe('v20P-1');
    expect(validateUndoStateRequest(golden.undoStateRequest)).toEqual({
      ok: true,
      errors: [],
    });
    expect(validateUndoPreviewRequest(golden.undoPreviewRequest)).toEqual({
      ok: true,
      errors: [],
    });
    expect(validateExecuteUndoRequest(golden.executeUndoRequest)).toEqual({
      ok: true,
      errors: [],
    });

    // 验证所有枚举字段与共享金样一致
    expect(
      isUndoActionKind(golden.undoStateResponseActive.topEntry?.actionKind),
    ).toBe(true);
    expect(isUndoActionKind(golden.undoPreviewResponseClean.actionKind)).toBe(
      true,
    );
    expect(
      isUndoActionKind(golden.undoPreviewResponseWithExternalChanges.actionKind),
    ).toBe(true);
    expect(golden.undoPreviewResponseClean.canExecute).toBe(true);
    expect(golden.undoPreviewResponseClean.requiresOverwriteConfirmation).toBe(
      false,
    );
    expect(golden.undoPreviewResponseWithExternalChanges.canExecute).toBe(true);
    expect(
      golden.undoPreviewResponseWithExternalChanges
        .requiresOverwriteConfirmation,
    ).toBe(true);
    expect(golden.undoPreviewResponseBlocked.canExecute).toBe(false);
    expect(
      golden.undoPreviewResponseBlocked.requiresOverwriteConfirmation,
    ).toBe(false);
    expect(typeof golden.undoPreviewResponseBlocked.blockingReason).toBe(
      'string',
    );
    expect(
      isUndoActionKind(golden.undoPreviewResponseBlocked.actionKind),
    ).toBe(true);
    for (const item of golden.undoPreviewResponseClean.scopeItems) {
      expect(isUndoScopeItemKind(item.kind)).toBe(true);
    }
    for (const ext of golden.undoPreviewResponseWithExternalChanges
      .externalChanges) {
      expect(isUndoExternalChangeKind(ext.kind)).toBe(true);
    }
    expect(isUndoActionKind(golden.executeUndoResponse.actionKind)).toBe(true);

    // 经传输层回放共享金样成功响应，确保零手写结构漂移（P2-03）
    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_GET_UNDO_STATE) {
          return golden.undoStateResponseActive as T;
        }
        if (command === IPC_COMMANDS.REPO_PREVIEW_UNDO) {
          return golden.undoPreviewResponseClean as T;
        }
        return golden.executeUndoResponse as T;
      },
    });

    const stateResp = await repoGetUndoState(golden.undoStateRequest);
    expect(stateResp).toEqual(golden.undoStateResponseActive);

    const previewResp = await repoPreviewUndo(golden.undoPreviewRequest);
    expect(previewResp).toEqual(golden.undoPreviewResponseClean);

    const execResp = await repoExecuteUndo(golden.executeUndoRequest);
    expect(execResp).toEqual(golden.executeUndoResponse);
  });
});
