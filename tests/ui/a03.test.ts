// a03: 冲突状态机门控与生产 Continue / Skip / Abort 真实出口连线

import { afterEach, describe, expect, it, vi } from 'vitest';
import { IPC_COMMANDS, invokeRepoOperationExit, setIpcTransportAdapter } from '$lib/ipc';
import { PRODUCTION_DELIVERED_WAVES, createActionsStore } from '$stores/actions.svelte';
import { createFocusStore } from '$stores/focus.svelte';
import { makeSnapshot } from './a-shared';

describe('a03 UI Acceptance', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  it('a03: verifies conflict action gating and real Continue / Skip / Abort operation exit IPC wiring', async () => {
    const actions = createActionsStore({ deliveredWaves: PRODUCTION_DELIVERED_WAVES });
    const focus = createFocusStore({
      actions,
      deliveredWaves: PRODUCTION_DELIVERED_WAVES,
      initialScope: 'file_list',
    });

    const conflictSnap = makeSnapshot({
      repoId: 'repo-conflict',
      operationKind: 'Rebasing',
      operationStep: 2,
      operationTotal: 3,
      conflictCount: 2,
      conflictedPaths: ['a.txt', 'b.txt'],
      allowedActions: {
        hasStagedChanges: true,
        canCommit: false,
        canStage: true,
        canUnstage: true,
        canContinueOperation: false,
        canSkipOperation: true,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });
    focus.syncFromRepoSnapshot(conflictSnap);
    expect(focus.actionCapabilities.allowedActions.canCommit).toBe(false);
    expect(focus.actionCapabilities.allowedActions.canSkipOperation).toBe(true);
    expect(focus.actionCapabilities.allowedActions.canAbortOperation).toBe(true);

    const dispatched: Array<{ command: string; args?: Record<string, unknown> }> = [];
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        dispatched.push({ command, args });
        const empty: unknown = undefined;
        return empty as T;
      },
    });

    for (const opAction of ['continue', 'skip', 'abort'] as const) {
      await invokeRepoOperationExit({
        repoId: 'repo-conflict',
        action: opAction,
        operationId: `op-a03-${opAction}`,
        expectedStateVersion: 2,
        expectedIndexVersion: 2,
      });
    }
    expect(dispatched).toEqual([
      {
        command: IPC_COMMANDS.ACTION_DISPATCH,
        args: {
          actionId: 'operation.exit:continue:op-a03-continue:2:2',
          repoId: 'repo-conflict',
        },
      },
      {
        command: IPC_COMMANDS.ACTION_DISPATCH,
        args: {
          actionId: 'operation.exit:skip:op-a03-skip:2:2',
          repoId: 'repo-conflict',
        },
      },
      {
        command: IPC_COMMANDS.ACTION_DISPATCH,
        args: {
          actionId: 'operation.exit:abort:op-a03-abort:2:2',
          repoId: 'repo-conflict',
        },
      },
    ]);
  });
});
