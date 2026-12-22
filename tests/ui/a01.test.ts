// a01: 非阻塞启动、双端预览协议 URL 构造与真实取消终态流转

import { afterEach, describe, expect, it, vi } from 'vitest';
import { buildTurretPreviewUrl, setIpcTransportAdapter } from '$lib/ipc';
import * as ActivityModule from '../../src/components/toolbar/Activity.svelte';
import { readModuleExport, type ActivityControllerLike } from './a-shared';

const createActivityController = readModuleExport<
  (options?: { now?: () => number }) => ActivityControllerLike
>(ActivityModule, 'createActivityController');

describe('a01 UI Acceptance', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  it('a01: verifies cross-platform preview URL construction and ActivityController real cancellation lifecycle without fake terminal states', async () => {
    const macUrl = buildTurretPreviewUrl(
      {
        handle: 'preview://repo-1/v1-1/old/1',
        repoId: 'repo-1',
        basis: 'Staged',
        stateVersion: 1,
        indexVersion: 1,
        side: 'old',
        fingerprint: 'sha256:abc',
      },
      { platform: 'macos' },
    );
    expect(macUrl.startsWith('turret-preview://localhost/image?')).toBe(true);

    const winUrl = buildTurretPreviewUrl(
      {
        handle: 'preview://repo-1/v1-1/old/1',
        repoId: 'repo-1',
        basis: 'Staged',
        stateVersion: 1,
        indexVersion: 1,
        side: 'old',
        fingerprint: 'sha256:abc',
      },
      { platform: 'windows' },
    );
    expect(winUrl.startsWith('http://turret-preview.localhost/image?')).toBe(true);

    const activity = createActivityController();
    let cancelCalls = 0;
    let cleanupCalls = 0;
    const task = activity.startTask({
      taskId: 'task-a01',
      operationId: 'op-a01',
      repoId: 'repo-a01',
      title: 'Background Git scan',
      operationType: 'refresh',
      cancellable: true,
      onCancel: () => {
        cancelCalls += 1;
      },
    });
    activity.bindTaskCleanup(task.taskId, () => {
      cleanupCalls += 1;
    });

    expect(await activity.requestCancel(task.taskId)).toBe(true);
    expect(cancelCalls).toBe(1);
    expect(activity.getTask(task.taskId)?.cancelling).toBe(true);
    expect(activity.getTask(task.taskId)?.status).toBe('running');
    expect(cleanupCalls).toBe(0);

    expect(activity.markCancelled(task.taskId)).toBe(true);
    expect(activity.getTask(task.taskId)?.status).toBe('cancelled');
    expect(cleanupCalls).toBe(1);
    expect(activity.getActiveSubscriptionCount(task.taskId)).toBe(0);
    activity.dispose();
  });
});
