// 布局快照默认持久化适配器（Tauri IPC 与无头内存安全降级）

import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  getIpcTransportAdapter,
  invokeCommand,
  isTauriRuntime,
  normalizeCommandError,
  type CommandError,
  type WindowKind,
} from '$lib/ipc';
import { validateLayoutOwnership } from './ownership';
import {
  cloneLayout,
  isNonEmptyString,
  isPositiveSafeInteger,
  makeLayoutScopeKey,
  normalizeRepoId,
  stripExpectedBaseFields,
} from './primitives';
import { sanitizeLayoutSnapshot } from './sanitize';
import type {
  LayoutPersistenceAdapter,
  VersionedLayoutSnapshot,
} from './types';

/**
 * 创建默认布局持久化适配器：
 * - 在 Tauri 运行时或注入自定义 IPC 传输适配器时调用 layout_load / layout_save IPC 命令；
 * - 加载前严格校验快照归属字段（repoId / windowKind），不匹配时拒绝采用并回退默认布局（P1-02）；
 * - 在非 Tauri 浏览器预览模式下安全降级为内存存储并校验单调 writeSequence，不抛未捕获错误。
 */
export function createDefaultLayoutPersistenceAdapter(): LayoutPersistenceAdapter {
  const memoryStore = new Map<string, VersionedLayoutSnapshot>();

  function createFallbackSnapshot(
    repoId: string | null,
    windowKind: WindowKind,
  ): VersionedLayoutSnapshot {
    return sanitizeLayoutSnapshot(
      {
        ...DEFAULT_MAIN_LAYOUT,
        repoId,
        windowKind,
      },
      DEFAULT_MAIN_LAYOUT,
    ).snapshot;
  }

  function saveToMemoryWithSeqCheck(key: string, clean: VersionedLayoutSnapshot): void {
    const existing = memoryStore.get(key);
    if (existing !== undefined) {
      const existingEpoch = isPositiveSafeInteger(existing.writeEpoch)
        ? existing.writeEpoch
        : null;
      const existingWriter = isNonEmptyString(existing.writerId)
        ? existing.writerId.trim()
        : null;
      const existingSeq = isPositiveSafeInteger(existing.writeSequence)
        ? existing.writeSequence
        : null;

      const incomingEpoch = isPositiveSafeInteger(clean.writeEpoch)
        ? clean.writeEpoch
        : null;
      const incomingWriter = isNonEmptyString(clean.writerId)
        ? clean.writerId.trim()
        : null;
      const incomingSeq = isPositiveSafeInteger(clean.writeSequence)
        ? clean.writeSequence
        : null;

      const expectedBaseWriter = isNonEmptyString(clean.expectedBaseWriterId)
        ? clean.expectedBaseWriterId.trim()
        : null;
      const expectedBaseEpoch = isPositiveSafeInteger(clean.expectedBaseEpoch)
        ? clean.expectedBaseEpoch
        : null;
      const expectedBaseSeq = isPositiveSafeInteger(clean.expectedBaseSequence)
        ? clean.expectedBaseSequence
        : null;

      const buildStaleError = (reason: string, message: string): CommandError => ({
        code: 'StaleState',
        message,
        retryable: false,
        details: {
          reason,
          existingWriterId: existingWriter,
          existingWriteEpoch: existingEpoch,
          existingWriteSequence: existingSeq,
          expectedBaseWriterId: expectedBaseWriter,
          expectedBaseEpoch: expectedBaseEpoch,
          expectedBaseSequence: expectedBaseSeq,
          incomingWriterId: incomingWriter,
          incomingWriteEpoch: incomingEpoch,
          incomingWriteSequence: incomingSeq,
        },
      });

      const storedEpochVal = existingEpoch ?? 0;
      const storedSeqVal = existingSeq ?? 0;

      // P1-07：与 Rust lib.rs layout_save_in_dir 保持严格同构：
      // 已有受追踪写入方或代次水位时，严禁缺少 writerId 或 writeEpoch 的不完整写入绕过归属/代次校验
      const missingRequiredWriter = existingWriter !== null && incomingWriter === null;
      const missingRequiredEpoch = storedEpochVal > 0 && incomingEpoch === null;
      if (missingRequiredWriter || missingRequiredEpoch) {
        throw buildStaleError(
          'stale_layout_writer',
          `Stale incomplete layout write (${String(incomingWriter)}, epoch=${String(incomingEpoch)}, seq=${String(incomingSeq)}) against (${String(existingWriter)}, epoch=${storedEpochVal}, seq=${storedSeqVal})`,
        );
      }

      if (existingWriter === incomingWriter) {
        // 同一写入方（或均未携带 writerId 保持向后兼容）：要求代次不回退且序号严格递增
        if (storedEpochVal > 0 && (incomingEpoch === null || incomingEpoch < storedEpochVal)) {
          throw buildStaleError(
            'stale_layout_writer',
            `Stale layout writeEpoch (${String(incomingEpoch)} < ${storedEpochVal})`,
          );
        }
        if (storedSeqVal > 0 && (incomingSeq === null || incomingSeq <= storedSeqVal)) {
          throw buildStaleError(
            'stale_write_sequence',
            `Stale layout writeSequence (${String(incomingSeq)} <= ${storedSeqVal})`,
          );
        }
      } else {
        // 跨窗口写入方接管：必须携带有效 writerId，且同时满足 writeEpoch 与 writeSequence 严格递增
        const canTakeover =
          incomingWriter !== null &&
          incomingEpoch !== null &&
          incomingEpoch > storedEpochVal &&
          incomingSeq !== null &&
          incomingSeq > storedSeqVal;
        if (!canTakeover) {
          throw buildStaleError(
            'stale_layout_writer',
            `Stale layout writer takeover (${String(incomingWriter)}, epoch=${String(incomingEpoch)}, seq=${String(incomingSeq)}) against (${String(existingWriter)}, epoch=${storedEpochVal}, seq=${storedSeqVal})`,
          );
        }
      }

      // P0-10：与 Rust lib.rs layout_save_in_dir 保持 100% 同构的读取基线 CAS 校验：
      // 既有单调/归属检查通过后，在准许覆盖/接管前强校验 expectedBase(WriterId/Epoch/Sequence) 与当前落盘版本完全一致
      const hasTrackedExistingVersion =
        existingWriter !== null || existingEpoch !== null || existingSeq !== null;
      if (hasTrackedExistingVersion) {
        const baseWriterMatches =
          existingWriter === null
            ? expectedBaseWriter === null
            : expectedBaseWriter === existingWriter;
        const baseEpochMatches =
          existingEpoch === null
            ? expectedBaseEpoch === null
            : expectedBaseEpoch === existingEpoch;
        const baseSeqMatches =
          existingSeq === null
            ? expectedBaseSeq === null
            : expectedBaseSeq === existingSeq;
        if (!baseWriterMatches || !baseEpochMatches || !baseSeqMatches) {
          throw buildStaleError(
            'stale_layout_base_version',
            `Stale layout base version expected (${String(expectedBaseWriter)}, epoch=${String(expectedBaseEpoch)}, seq=${String(expectedBaseSeq)}) against stored (${String(existingWriter)}, epoch=${storedEpochVal}, seq=${storedSeqVal})`,
          );
        }
      }
    }
    memoryStore.set(key, stripExpectedBaseFields(clean));
  }

  return {
    async load(
      repoId: string | null,
      windowKind: WindowKind,
    ): Promise<VersionedLayoutSnapshot> {
      const normalizedRepo = normalizeRepoId(repoId);
      const key = makeLayoutScopeKey(normalizedRepo, windowKind);

      if (!isTauriRuntime() && getIpcTransportAdapter() === null) {
        const stored = memoryStore.get(key);
        if (!stored) {
          return createFallbackSnapshot(normalizedRepo, windowKind);
        }
        const ownership = validateLayoutOwnership(stored, normalizedRepo, windowKind);
        if (!ownership.valid) {
          return createFallbackSnapshot(normalizedRepo, windowKind);
        }
        return cloneLayout(stored);
      }

      try {
        const loaded: VersionedLayoutSnapshot = await invokeCommand(
          IPC_COMMANDS.LAYOUT_LOAD,
          {
            repoId: normalizedRepo,
            windowKind,
          },
        );
        // P1-02：加载快照前严格验证归属字段，不匹配时拒绝采用并回退默认布局，绝不静默改写归属
        const ownership = validateLayoutOwnership(loaded, normalizedRepo, windowKind);
        if (!ownership.valid) {
          return createFallbackSnapshot(normalizedRepo, windowKind);
        }
        const clean = stripExpectedBaseFields(
          sanitizeLayoutSnapshot(
            loaded,
            createFallbackSnapshot(normalizedRepo, windowKind),
          ).snapshot,
        );
        memoryStore.set(key, cloneLayout(clean));
        return clean;
      } catch (err) {
        const normalized = normalizeCommandError(err);
        if (!isTauriRuntime() && normalized.code === 'NotImplemented') {
          const stored = memoryStore.get(key);
          return stored
            ? cloneLayout(stored)
            : createFallbackSnapshot(normalizedRepo, windowKind);
        }
        throw normalized;
      }
    },

    async save(layout: VersionedLayoutSnapshot): Promise<void> {
      const clean = sanitizeLayoutSnapshot(layout, DEFAULT_MAIN_LAYOUT).snapshot;
      const key = makeLayoutScopeKey(clean.repoId, clean.windowKind);

      if (!isTauriRuntime() && getIpcTransportAdapter() === null) {
        saveToMemoryWithSeqCheck(key, clean);
        return;
      }

      try {
        await invokeCommand(IPC_COMMANDS.LAYOUT_SAVE, { layout: clean });
        memoryStore.set(key, stripExpectedBaseFields(clean));
      } catch (err) {
        const normalized = normalizeCommandError(err);
        if (!isTauriRuntime() && normalized.code === 'NotImplemented') {
          saveToMemoryWithSeqCheck(key, clean);
          return;
        }
        throw normalized;
      }
    },
  };
}
