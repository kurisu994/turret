// a10: AI 生成暂存门控与活动输出凭据脱敏

import { afterEach, describe, expect, it, vi } from 'vitest';
import { setIpcTransportAdapter } from '$lib/ipc';
import * as ActivityModule from '../../src/components/toolbar/Activity.svelte';
import {
  createObservableProductionActionHarness,
  readModuleExport,
  type ActivityControllerLike,
} from './a-shared';

const createActivityController = readModuleExport<
  (options?: { now?: () => number }) => ActivityControllerLike
>(ActivityModule, 'createActivityController');

describe('a10 UI Acceptance', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  it('a10: verifies composer.ai_generate requires staged changes and ActivityController redacts secrets', async () => {
    const harness = createObservableProductionActionHarness();
    const rejectedEmpty = await harness.actions.dispatchAction('composer.ai_generate', {
      ...harness.fullContext,
      hasStagedChanges: false,
    });
    expect(rejectedEmpty.executed).toBe(false);
    expect(rejectedEmpty.reason).toBe('disabled');
    expect(harness.effectCounts.aiGenerate).toBe(0);

    const allowed = await harness.actions.dispatchAction(
      'composer.ai_generate',
      harness.fullContext,
    );
    expect(allowed.executed).toBe(true);
    expect(harness.effectCounts.aiGenerate).toBe(1);
    harness.registration.dispose();

    const activity = createActivityController();
    const task = activity.startTask({
      taskId: 'task-a10',
      operationId: 'op-a10',
      repoId: 'repo-a10',
      title: 'Commit hook output',
      operationType: 'commit',
    });
    activity.appendOutput(task.taskId, {
      stream: 'stderr',
      text: 'Authorization: Bearer sk-secret-must-redact-12345',
    });
    const rawLines = activity.getTask(task.taskId)?.lines ?? [];
    expect(rawLines.some((l) => l.text.includes('sk-secret-must-redact-12345'))).toBe(false);
    activity.dispose();
  });
});
