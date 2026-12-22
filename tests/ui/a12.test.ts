// a12: 手动编辑即时取消 AI 流式竞态与 Activity 非模态双任务并行

import { afterEach, describe, expect, it, vi } from 'vitest';
import { setIpcTransportAdapter } from '$lib/ipc';
import { createDraftStore } from '$stores/draft.svelte';
import * as ActivityModule from '../../src/components/toolbar/Activity.svelte';
import { readModuleExport, type ActivityControllerLike } from './a-shared';

const createActivityController = readModuleExport<
  (options?: { now?: () => number }) => ActivityControllerLike
>(ActivityModule, 'createActivityController');

describe('a12 UI Acceptance', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  it('a12: verifies manual edit cancels in-flight AI stream and blocks late frames while Activity runs non-modal tasks', () => {
    const draft = createDraftStore({ repoId: 'repo-a12', indexVersion: 4 });
    draft.setSubject('initial draft');
    const revBefore = draft.draftRevision;

    let cancelReasonObserved: string | null = null;
    expect(
      draft.beginAiStream(
        {
          requestId: 'ai-a12-req',
          operationId: 'ai-a12-op',
          repoId: 'repo-a12',
          indexVersion: 4,
          draftRevision: revBefore,
        },
        (_id, reason) => {
          cancelReasonObserved = reason;
        },
      ),
    ).toBe(true);

    draft.setSubject('user edited manually');
    expect(draft.draftRevision).toBe(revBefore + 1);
    expect(cancelReasonObserved).toBe('manual_edit');
    expect(draft.cancelledByManualEdit).toBe(true);
    expect(
      draft.applyStreamFrame({
        kind: 'delta',
        requestId: 'ai-a12-req',
        operationId: 'ai-a12-op',
        seq: 1,
        chunk: ' SHOULD_NOT_APPEND',
      }),
    ).toBe(false);
    expect(draft.subject).toBe('user edited manually');

    const activity = createActivityController();
    const refreshTask = activity.startTask({
      taskId: 'task-a12-refresh',
      operationId: 'op-a12-refresh',
      repoId: 'repo-a12',
      title: 'Refresh snapshot',
      operationType: 'refresh',
    });
    const commitTask = activity.startTask({
      taskId: 'task-a12-commit',
      operationId: 'op-a12-commit',
      repoId: 'repo-a12',
      title: 'Commit changes',
      operationType: 'commit',
      cancellable: true,
    });
    expect(activity.completeTask(refreshTask.taskId)).toBe(true);
    expect(activity.getTask(refreshTask.taskId)?.status).toBe('completed');
    expect(activity.getTask(commitTask.taskId)?.status).toBe('running');
    activity.dispose();
  });
});
