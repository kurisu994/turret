// a09: 长标题多段正文草稿忠实保留与提交动作触发

import { afterEach, describe, expect, it, vi } from 'vitest';
import { setIpcTransportAdapter } from '$lib/ipc';
import { createDraftStore } from '$stores/draft.svelte';
import { createObservableProductionActionHarness } from './a-shared';

describe('a09 UI Acceptance', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  it('a09: verifies draftStore preserves long subject and multi-paragraph body verbatim and executes repo.commit action', async () => {
    const draft = createDraftStore({ repoId: 'repo-a09', indexVersion: 1 });
    const longSubject =
      'feat(ui): preserve long commit subject exceeding fifty characters verbatim without truncation';
    const longBody =
      'Paragraph one exceeds seventy-two characters on a single line to verify zero forced wrapping.\n\nParagraph two stays intact.';
    draft.setSubject(longSubject);
    draft.setBody(longBody);
    expect(draft.subject).toBe(longSubject);
    expect(draft.body).toBe(longBody);

    const harness = createObservableProductionActionHarness();
    const res = await harness.actions.dispatchAction('repo.commit', harness.fullContext);
    expect(res.executed).toBe(true);
    expect(harness.effectCounts.commit).toBe(1);
    harness.registration.dispose();
  });
});
