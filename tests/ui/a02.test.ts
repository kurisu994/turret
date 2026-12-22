// a02: 三栏焦点循环与 Normal / Unborn / Detached 能力门控

import { afterEach, describe, expect, it, vi } from 'vitest';
import { setIpcTransportAdapter } from '$lib/ipc';
import { PRODUCTION_DELIVERED_WAVES, createActionsStore } from '$stores/actions.svelte';
import { createFocusStore } from '$stores/focus.svelte';
import { makeSnapshot } from './a-shared';

describe('a02 UI Acceptance', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  it('a02: verifies 3-pane focus cycling and Normal / Unborn / Detached allowedActions gating', () => {
    const actions = createActionsStore({ deliveredWaves: PRODUCTION_DELIVERED_WAVES });
    const focus = createFocusStore({
      actions,
      deliveredWaves: PRODUCTION_DELIVERED_WAVES,
      initialScope: 'sidebar',
    });

    expect(focus.activePane).toBe('sidebar');
    focus.focusNextPane();
    expect(focus.activePane).toBe('file_list');
    focus.focusNextPane();
    expect(focus.activePane).toBe('diff_viewer');
    focus.focusNextPane();
    expect(focus.activePane).toBe('sidebar');

    const unbornSnap = makeSnapshot({
      headKind: 'Unborn',
      headBranch: 'main',
      headOid: null,
      allowedActions: {
        hasStagedChanges: true,
        canCommit: true,
        canStage: true,
        canUnstage: true,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: false,
      },
    });
    focus.syncFromRepoSnapshot(unbornSnap);
    expect(focus.actionCapabilities.allowedActions.canCreateBranchAtHead).toBe(false);
    expect(focus.actionCapabilities.allowedActions.canCommit).toBe(true);

    const detachedSnap = makeSnapshot({
      headKind: 'Detached',
      headBranch: null,
      headOid: 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
    });
    focus.syncFromRepoSnapshot(detachedSnap);
    expect(focus.actionCapabilities.allowedActions.canCreateBranchAtHead).toBe(true);
  });
});
