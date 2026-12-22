// a11: AI 隔离流式预览保留原稿并在失败/超时后无损恢复

import { afterEach, describe, expect, it, vi } from 'vitest';
import { setIpcTransportAdapter } from '$lib/ipc';
import { createDraftStore } from '$stores/draft.svelte';

describe('a11 UI Acceptance', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  it('a11: verifies draftStore isolates AI streaming preview from user draft and preserves original text on failure', () => {
    const draft = createDraftStore({ repoId: 'repo-a11', indexVersion: 3 });
    draft.setSubject('user original subject');
    draft.setBody('user original body');
    const started = draft.beginAiStream({
      requestId: 'ai-a11-req',
      operationId: 'ai-a11-op',
      repoId: 'repo-a11',
      indexVersion: 3,
      draftRevision: draft.draftRevision,
    });
    expect(started).toBe(true);

    expect(
      draft.applyStreamFrame({
        kind: 'delta',
        requestId: 'ai-a11-req',
        operationId: 'ai-a11-op',
        seq: 1,
        chunk: 'feat(ai): isolated preview',
      }),
    ).toBe(true);
    expect(draft.subject).toBe('user original subject');
    expect(draft.previewSubject).toBe('feat(ai): isolated preview');

    expect(
      draft.applyStreamFrame({
        kind: 'failed',
        requestId: 'ai-a11-req',
        operationId: 'ai-a11-op',
        seq: 2,
        error: { code: 'IoError', message: 'idle timeout', retryable: true, details: null },
      }),
    ).toBe(true);
    expect(draft.subject).toBe('user original subject');
    expect(draft.body).toBe('user original body');
  });
});
