// a06: 半选工作区选中状态与暂存/撤暂存真实动作执行

import { afterEach, describe, expect, it, vi } from 'vitest';
import { setIpcTransportAdapter } from '$lib/ipc';
import { createObservableProductionActionHarness } from './a-shared';

describe('a06 UI Acceptance', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  it('a06: verifies partial-staged selection gating and working_copy stage/unstage production actions', async () => {
    const harness = createObservableProductionActionHarness();
    const resStage = await harness.actions.dispatchAction(
      'working_copy.stage_all',
      harness.fullContext,
    );
    const resUnstage = await harness.actions.dispatchAction(
      'working_copy.unstage_all',
      harness.fullContext,
    );
    const resToggle = await harness.actions.dispatchAction(
      'working_copy.toggle_stage_selected',
      harness.fullContext,
    );
    expect(resStage.executed).toBe(true);
    expect(resUnstage.executed).toBe(true);
    expect(resToggle.executed).toBe(true);
    expect(harness.effectCounts.stageAll).toBe(1);
    expect(harness.effectCounts.unstageAll).toBe(1);
    expect(harness.effectCounts.toggleStageSelected).toBe(1);

    // 无选中文件时禁止触发 toggle_stage_selected
    const disabledToggle = await harness.actions.dispatchAction(
      'working_copy.toggle_stage_selected',
      { ...harness.fullContext, hasSelection: false },
    );
    expect(disabledToggle.executed).toBe(false);
    expect(disabledToggle.reason).toBe('disabled');
    harness.registration.dispose();
  });
});
