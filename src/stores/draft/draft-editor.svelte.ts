// 每仓草稿文本、修订号、提交选项与仓库元数据槽位状态（含 50/72 软提示派生）

import type { HeadKind, RepoOperationKind, RepoSnapshot } from '$lib/ipc';
import { computeBodyMaxLineLength, countCodePoints } from './commit-message';
import {
  allocateStoreInstanceSeq,
  generateUniqueEntropy,
  isFiniteNumber,
  normalizeOid,
} from './primitives';
import {
  BODY_LINE_SOFT_LIMIT,
  DEFAULT_DRAFT_WINDOW_ID,
  SUBJECT_SOFT_LIMIT,
} from './types';

/** 单个仓库在草稿编辑层维护的隔离槽位 */
export interface EditorRepoSlot {
  subject: string;
  body: string;
  draftRevision: number;
  noVerify: boolean;
  knownIndexVersion: number | null;
  knownHeadOid: string | null;
  hasKnownHeadOid: boolean;
  knownHeadKind: HeadKind | null;
  knownOperationKind: RepoOperationKind;
  knownConflictCount: number;
}

/** 创建空仓库编辑槽位 */
export function createEmptyEditorRepoSlot(
  overrides?: Partial<EditorRepoSlot>,
): EditorRepoSlot {
  return {
    subject: '',
    body: '',
    draftRevision: 1,
    noVerify: false,
    knownIndexVersion: null,
    knownHeadOid: null,
    hasKnownHeadOid: false,
    knownHeadKind: null,
    knownOperationKind: 'None',
    knownConflictCount: 0,
    ...overrides,
  };
}

/** 初始化每仓草稿编辑状态所需参数 */
export interface CreateDraftEditorStateOptions {
  initialRepoId: string | null;
  initialIndexVersion: number | null;
  hasInitialHeadOid: boolean;
  initialHeadOid: string | null;
  initialHeadKind: HeadKind | null;
  initialWindowId?: string;
  initialSubject: string;
  initialBody: string;
  initialDraftRevision: number;
  /** 可选钩子：在 direct 流式生成进行中持久化槽位时保护未手改字段的原稿文本 */
  resolvePersistedDraftText?: (
    subject: string,
    body: string,
  ) => { subject: string; body: string };
}

/**
 * 创建每仓隔离的草稿编辑、版本元数据与 50/72 软提示响应式状态控制器。
 * 只持有文本编辑与仓库基础元数据，不掺杂 Amend、AI 流或提交执行状态。
 */
export function createDraftEditorState(options: CreateDraftEditorStateOptions) {
  const storeInstanceId = `s${allocateStoreInstanceSeq()}-${generateUniqueEntropy().slice(0, 6)}`;
  const initialWindowId =
    typeof options.initialWindowId === 'string' &&
    options.initialWindowId.trim().length > 0
      ? options.initialWindowId.trim()
      : DEFAULT_DRAFT_WINDOW_ID;

  // 按 repoId 独立维护各仓库的草稿文本与元数据槽位，切仓 A->B->A 绝不串仓也不丢稿
  const editorSlots = new Map<string, EditorRepoSlot>();

  let repoId = $state<string | null>(options.initialRepoId);
  let windowId = $state<string>(initialWindowId);
  let subject = $state<string>(options.initialSubject);
  let body = $state<string>(options.initialBody);
  let draftRevision = $state<number>(options.initialDraftRevision);
  let noVerify = $state<boolean>(false);
  let knownIndexVersion = $state<number | null>(options.initialIndexVersion);
  let knownHeadOid = $state<string | null>(options.initialHeadOid);
  let hasKnownHeadOid = $state<boolean>(options.hasInitialHeadOid);
  let knownHeadKind = $state<HeadKind | null>(options.initialHeadKind);
  let knownOperationKind = $state<RepoOperationKind>('None');
  let knownConflictCount = $state<number>(0);
  let repoSwitchGeneration = $state<number>(1);
  let disposed = false;

  if (options.initialRepoId !== null) {
    editorSlots.set(
      options.initialRepoId,
      createEmptyEditorRepoSlot({
        subject: options.initialSubject,
        body: options.initialBody,
        draftRevision: options.initialDraftRevision,
        knownIndexVersion: options.initialIndexVersion,
        knownHeadOid: options.initialHeadOid,
        hasKnownHeadOid: options.hasInitialHeadOid,
        knownHeadKind: options.initialHeadKind,
      }),
    );
  }

  // ── 50/72 软提示派生值（仅警示，绝不截断用户原文） ──
  const subjectLength = $derived<number>(countCodePoints(subject));
  const subjectOverLimit = $derived<boolean>(subjectLength > SUBJECT_SOFT_LIMIT);
  const bodyMaxLineLength = $derived<number>(computeBodyMaxLineLength(body));
  const bodyOverLimit = $derived<boolean>(bodyMaxLineLength > BODY_LINE_SOFT_LIMIT);

  /** 将当前激活仓库的文本与元数据写回对应槽位 */
  function persistCurrentSlot(): void {
    if (repoId === null) {
      return;
    }
    const persisted = options.resolvePersistedDraftText
      ? options.resolvePersistedDraftText(subject, body)
      : { subject, body };
    editorSlots.set(repoId, {
      subject: persisted.subject,
      body: persisted.body,
      draftRevision,
      noVerify,
      knownIndexVersion,
      knownHeadOid,
      hasKnownHeadOid,
      knownHeadKind,
      knownOperationKind,
      knownConflictCount,
    });
  }

  /** 将指定编辑槽位加载到当前激活响应式字段 */
  function loadSlotIntoState(slot: EditorRepoSlot): void {
    subject = slot.subject;
    body = slot.body;
    draftRevision = slot.draftRevision;
    noVerify = slot.noVerify;
    knownIndexVersion = slot.knownIndexVersion;
    knownHeadOid = slot.knownHeadOid;
    hasKnownHeadOid = slot.hasKnownHeadOid;
    knownHeadKind = slot.knownHeadKind;
    knownOperationKind = slot.knownOperationKind;
    knownConflictCount = slot.knownConflictCount;
  }

  /** 直接写入标题与正文（用于原稿恢复、Amend 回填或 direct 流式写入，按需决定是否递增 draftRevision） */
  function setDraftText(
    nextSubject: string,
    nextBody: string,
    bumpRevisionIfChanged: boolean,
  ): boolean {
    const changed = subject !== nextSubject || body !== nextBody;
    subject = nextSubject;
    body = nextBody;
    if (bumpRevisionIfChanged && changed) {
      draftRevision += 1;
    }
    return changed;
  }

  /** 设置当前提交标题并递增草稿修订号 */
  function setSubjectRaw(value: string): void {
    subject = value;
    draftRevision += 1;
  }

  /** 设置当前提交正文并递增草稿修订号 */
  function setBodyRaw(value: string): void {
    body = value;
    draftRevision += 1;
  }

  /** 批量更新标题/正文并递增一次草稿修订号 */
  function applyDraftPatchRaw(nextSubject?: string, nextBody?: string): boolean {
    if (nextSubject === undefined && nextBody === undefined) {
      return false;
    }
    if (nextSubject !== undefined) {
      subject = nextSubject;
    }
    if (nextBody !== undefined) {
      body = nextBody;
    }
    draftRevision += 1;
    return true;
  }

  /** 切换 `--no-verify` 标志并落槽 */
  function setNoVerify(value: boolean): void {
    noVerify = value;
    persistCurrentSlot();
  }

  /** 更新当前 Store 所属窗口标识 */
  function setWindowIdRaw(nextWindowId: string): void {
    windowId = nextWindowId;
  }

  /** 在开始纯本地 AI 流时按需绑定未绑定的仓库 ID 与 indexVersion */
  function bindRepoAndIndex(targetRepoId: string, indexVersion: number): void {
    if (repoId === null) {
      repoId = targetRepoId;
    }
    knownIndexVersion = indexVersion;
    persistCurrentSlot();
  }

  /** 更新已知 indexVersion */
  function setKnownIndexVersion(nextIndexVersion: number): void {
    knownIndexVersion = nextIndexVersion;
  }

  /** 更新已知 HEAD OID 并返回变更前后状态供上层触发漂移保护 */
  function updateKnownHeadOid(nextHeadOid: string | null): {
    normalizedNext: string | null;
    prevKnown: string | null;
    wasKnown: boolean;
  } {
    const normalizedNext = normalizeOid(nextHeadOid);
    const prevKnown = knownHeadOid;
    const wasKnown = hasKnownHeadOid;
    knownHeadOid = normalizedNext;
    hasKnownHeadOid = true;
    return { normalizedNext, prevKnown, wasKnown };
  }

  /** 在 Amend 基准返回后补全尚未记录的 HEAD OID 与类型 */
  function hydrateHeadFromBaseline(
    normalizedHeadOid: string | null,
    hasValidHead: boolean,
  ): void {
    if (normalizedHeadOid !== null && !hasKnownHeadOid) {
      knownHeadOid = normalizedHeadOid;
      hasKnownHeadOid = true;
    }
    if (knownHeadKind === null && hasValidHead) {
      knownHeadKind = 'Normal';
    }
  }

  /** 将当前仓库 HEAD 类型标记为 Unborn */
  function markHeadKindUnborn(): void {
    knownHeadKind = 'Unborn';
  }

  /** 从仓库快照更新 HEAD 类型、进行中操作与冲突数，并返回字段是否实际发生变化 */
  function applySnapshotMetadata(snapshot: RepoSnapshot): boolean {
    const prevHeadKind = knownHeadKind;
    const prevOpKind = knownOperationKind;
    const prevConflicts = knownConflictCount;
    knownHeadKind = snapshot.headKind;
    knownOperationKind = snapshot.operationKind;
    knownConflictCount = snapshot.conflictCount;
    return (
      prevHeadKind !== knownHeadKind ||
      prevOpKind !== knownOperationKind ||
      prevConflicts !== knownConflictCount
    );
  }

  /** 提交成功后清空草稿文本、复位 noVerify 并同步提交后快照的基础元数据 */
  function resetAfterCommitSuccess(nextSnapshot: RepoSnapshot): void {
    subject = '';
    body = '';
    noVerify = false;
    knownHeadKind = nextSnapshot.headKind;
    knownOperationKind = nextSnapshot.operationKind;
    knownConflictCount = nextSnapshot.conflictCount;
    draftRevision += 1;
  }

  /** 递增切仓代际计数 */
  function bumpRepoSwitchGeneration(): number {
    repoSwitchGeneration += 1;
    return repoSwitchGeneration;
  }

  /** 切换激活仓库并加载或初始化对应编辑槽位，返回是否需要落槽以及切回期间 HEAD 信息 */
  function switchRepoSlot(
    newRepoId: string | null,
    nextIndexVersion?: number | null,
    nextHeadOid?: string | null,
  ): {
    slotUpdated: boolean;
    nextHasHeadOid: boolean;
    normalizedNextHeadOid: string | null;
    prevSlotHeadOid: string | null;
    prevSlotHadHeadOid: boolean;
  } {
    repoId = newRepoId;
    if (newRepoId === null) {
      loadSlotIntoState(createEmptyEditorRepoSlot());
      return {
        slotUpdated: false,
        nextHasHeadOid: false,
        normalizedNextHeadOid: null,
        prevSlotHeadOid: null,
        prevSlotHadHeadOid: false,
      };
    }

    const normalizedNextHeadOid =
      nextHeadOid !== undefined ? normalizeOid(nextHeadOid) : null;
    const nextHasHeadOid = nextHeadOid !== undefined;

    let targetSlot = editorSlots.get(newRepoId);
    if (targetSlot === undefined) {
      targetSlot = createEmptyEditorRepoSlot({
        knownIndexVersion: isFiniteNumber(nextIndexVersion) ? nextIndexVersion : null,
        knownHeadOid: normalizedNextHeadOid,
        hasKnownHeadOid: nextHasHeadOid,
      });
      editorSlots.set(newRepoId, targetSlot);
    }

    loadSlotIntoState(targetSlot);
    let slotUpdated = false;
    if (isFiniteNumber(nextIndexVersion)) {
      knownIndexVersion = nextIndexVersion;
      slotUpdated = true;
    }

    const prevSlotHeadOid = knownHeadOid;
    const prevSlotHadHeadOid = hasKnownHeadOid;
    if (nextHasHeadOid) {
      knownHeadOid = normalizedNextHeadOid;
      hasKnownHeadOid = true;
      slotUpdated = true;
    }

    return {
      slotUpdated,
      nextHasHeadOid,
      normalizedNextHeadOid,
      prevSlotHeadOid,
      prevSlotHadHeadOid,
    };
  }

  /** 标记 Store 销毁状态 */
  function setDisposed(next: boolean): void {
    disposed = next;
  }

  /** 完整清空全部仓库编辑槽位与当前激活编辑状态 */
  function resetAll(): void {
    disposed = false;
    repoSwitchGeneration += 1;
    editorSlots.clear();
    repoId = null;
    loadSlotIntoState(createEmptyEditorRepoSlot());
  }

  return {
    storeInstanceId,
    get repoId() {
      return repoId;
    },
    get windowId() {
      return windowId;
    },
    get repoSwitchGeneration() {
      return repoSwitchGeneration;
    },
    get disposed() {
      return disposed;
    },
    get subject() {
      return subject;
    },
    get body() {
      return body;
    },
    get draftRevision() {
      return draftRevision;
    },
    get noVerify() {
      return noVerify;
    },
    get knownIndexVersion() {
      return knownIndexVersion;
    },
    get knownHeadOid() {
      return knownHeadOid;
    },
    get hasKnownHeadOid() {
      return hasKnownHeadOid;
    },
    get knownHeadKind() {
      return knownHeadKind;
    },
    get knownOperationKind() {
      return knownOperationKind;
    },
    get knownConflictCount() {
      return knownConflictCount;
    },
    get subjectLength() {
      return subjectLength;
    },
    get subjectOverLimit() {
      return subjectOverLimit;
    },
    get bodyMaxLineLength() {
      return bodyMaxLineLength;
    },
    get bodyOverLimit() {
      return bodyOverLimit;
    },
    persistCurrentSlot,
    setDraftText,
    setSubjectRaw,
    setBodyRaw,
    applyDraftPatchRaw,
    setNoVerify,
    setWindowIdRaw,
    bindRepoAndIndex,
    setKnownIndexVersion,
    updateKnownHeadOid,
    hydrateHeadFromBaseline,
    markHeadKindUnborn,
    applySnapshotMetadata,
    resetAfterCommitSuccess,
    bumpRepoSwitchGeneration,
    switchRepoSlot,
    setDisposed,
    resetAll,
  };
}

export type DraftEditorState = ReturnType<typeof createDraftEditorState>;
