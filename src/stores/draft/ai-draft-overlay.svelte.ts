// AI 生成前原稿快照、direct 模式按字段增量覆盖与手改优先恢复状态（P0-07）

import type { AiDraftSnapshot, AiManuallyEditedFields } from './ai-types';
import type { AiStreamApplyMode } from './types';

/** 原稿保护层与草稿编辑器协作的最小回调端口 */
export interface AiDraftOverlayHostPort {
  readonly getDraftSnapshot: () => {
    subject: string;
    body: string;
    draftRevision: number;
  };
  readonly setDraftTextRaw: (subject: string, body: string) => boolean;
  readonly persistAllSlots: () => void;
}

/**
 * 创建 AI 流式生成期间的原稿保护与 direct 模式按字段覆盖状态控制器：
 * - 在生成开始前捕获原稿快照 `preGenerationDraft`；
 * - direct 模式仅向未被手改且存在非空生成内容的字段回显预览，绝不用空正文清空原稿；
 * - 单字段手改、停止、失败或切仓时，手改字段永久保留，未手改字段无损恢复原稿。
 */
export function createAiDraftOverlay(host: AiDraftOverlayHostPort) {
  let preGenerationDraft = $state<AiDraftSnapshot | null>(null);
  let manuallyEditedFields = $state<AiManuallyEditedFields>({
    subject: false,
    body: false,
  });
  let directAppliedFields = $state<AiManuallyEditedFields>({
    subject: false,
    body: false,
  });
  let activeApplyMode: AiStreamApplyMode = 'preview';

  /** 为新开启的 AI 流式会话捕获原稿快照并重置字段追踪标记 */
  function captureForNewStream(snapshot: AiDraftSnapshot): void {
    preGenerationDraft = snapshot;
    manuallyEditedFields = { subject: false, body: false };
    directAppliedFields = { subject: false, body: false };
    activeApplyMode = 'preview';
  }

  /** 设置当前流式会话的应用模式（preview / direct） */
  function setApplyMode(mode: AiStreamApplyMode): void {
    activeApplyMode = mode;
  }

  /** 记录用户对标题/正文各字段的独立手工修改 */
  function markManualEdit(edited: { subject?: boolean; body?: boolean }): void {
    manuallyEditedFields = {
      subject: manuallyEditedFields.subject || edited.subject === true,
      body: manuallyEditedFields.body || edited.body === true,
    };
  }

  /** 清空原稿快照与 direct 应用标记（用于采纳、提交成功或非流态编辑） */
  function clearBackup(): void {
    preGenerationDraft = null;
    directAppliedFields = { subject: false, body: false };
  }

  /** 清空预览态时重置原稿保护层（不改动编辑器当前草稿） */
  function resetForClearPreview(): void {
    preGenerationDraft = null;
    manuallyEditedFields = { subject: false, body: false };
    directAppliedFields = { subject: false, body: false };
    activeApplyMode = 'preview';
  }

  /** direct 模式下仅向未被手改且存在非空内容的字段写入流式预览，并持久化槽位 */
  function applyDirectDelta(parsed: { subject: string; body: string }): void {
    if (activeApplyMode !== 'direct') {
      return;
    }
    const currentDraft = host.getDraftSnapshot();
    let nextSubject = currentDraft.subject;
    let nextBody = currentDraft.body;
    if (!manuallyEditedFields.subject && parsed.subject.length > 0) {
      nextSubject = parsed.subject;
      if (!directAppliedFields.subject) {
        directAppliedFields = { ...directAppliedFields, subject: true };
      }
    }
    if (!manuallyEditedFields.body && parsed.body.length > 0) {
      nextBody = parsed.body;
      if (!directAppliedFields.body) {
        directAppliedFields = { ...directAppliedFields, body: true };
      }
    }
    if (host.setDraftTextRaw(nextSubject, nextBody)) {
      host.persistAllSlots();
    }
  }

  /** 流式生成正常完成时清掉原稿备份，并在 direct 模式下将最终草稿持久化到槽位 */
  function finishOnStreamCompleted(): void {
    preGenerationDraft = null;
    directAppliedFields = { subject: false, body: false };
    if (activeApplyMode === 'direct') {
      host.persistAllSlots();
    }
  }

  /** 在槽位持久化时保护 direct 流式生成期间尚未被用户手改的原始草稿文本 */
  function resolvePersistedDraftText(
    isActivelyStreaming: boolean,
    currentSubject: string,
    currentBody: string,
  ): { subject: string; body: string } {
    const preDraft =
      activeApplyMode === 'direct' && isActivelyStreaming ? preGenerationDraft : null;
    return {
      subject:
        preDraft !== null && !manuallyEditedFields.subject
          ? preDraft.subject
          : currentSubject,
      body:
        preDraft !== null && !manuallyEditedFields.body ? preDraft.body : currentBody,
    };
  }

  /** 按字段恢复未手改的原稿（P0-07：手改字段始终保留，未手改字段完整恢复用户原稿） */
  function restoreUneditedFields(options?: { forceUneditedOnly?: boolean }): void {
    const snapshot = preGenerationDraft;
    preGenerationDraft = null;
    const hadDirectApplied = directAppliedFields;
    directAppliedFields = { subject: false, body: false };
    if (snapshot === null) {
      return;
    }

    const draft = host.getDraftSnapshot();
    const restoreSubject =
      !manuallyEditedFields.subject &&
      (options?.forceUneditedOnly === true
        ? hadDirectApplied.subject || draft.subject !== snapshot.subject
        : draft.draftRevision === snapshot.draftRevision);
    const restoreBody =
      !manuallyEditedFields.body &&
      (options?.forceUneditedOnly === true
        ? hadDirectApplied.body || draft.body !== snapshot.body
        : draft.draftRevision === snapshot.draftRevision);

    const nextSubject = restoreSubject ? snapshot.subject : draft.subject;
    const nextBody = restoreBody ? snapshot.body : draft.body;
    if (host.setDraftTextRaw(nextSubject, nextBody)) {
      host.persistAllSlots();
    }
  }

  return {
    get preGenerationDraft() {
      return preGenerationDraft;
    },
    get manuallyEditedFields(): Readonly<AiManuallyEditedFields> {
      return manuallyEditedFields;
    },
    captureForNewStream,
    setApplyMode,
    markManualEdit,
    clearBackup,
    resetForClearPreview,
    applyDirectDelta,
    finishOnStreamCompleted,
    resolvePersistedDraftText,
    restoreUneditedFields,
  };
}

export type AiDraftOverlay = ReturnType<typeof createAiDraftOverlay>;
