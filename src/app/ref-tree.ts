import type { RefTreeSnapshot, RepoSnapshot } from '$lib/ipc';

// 引用树一致性、事务接收门控、上游三态推导与引用指纹纯逻辑（11B/11C）。

  /** 仓库当前分支上游跟踪明确三态（修复 R2-P1-01：严禁将未知态折叠为无上游） */
  export type RepoUpstreamStatus = 'unknown' | 'configured' | 'none';

  /**
   * 为引用条目解析完整 Git 引用名（refs/heads/...、refs/remotes/...、refs/tags/...），杜绝同名标签歧义（C-R1-P1-02 / R3-P1-06）：
   * 严禁在校验前裁剪首尾空白（含 Unicode 空白如 \u00A0、\u3000、\uFEFF），防止将非法引用静默改写为另一条真实引用。
   */
  export function resolveFullRefNameForEntry(entry: {
    fullName: string;
    shortName: string;
    kind: 'LocalBranch' | 'RemoteBranch' | 'Tag';
  }): string {
    const full = entry.fullName;
    if (full.length > 0 && (full.startsWith('refs/') || full.trimStart().startsWith('refs/'))) {
      return full;
    }
    const short = entry.shortName;
    if (short.length > 0 && (short.startsWith('refs/') || short.trimStart().startsWith('refs/'))) {
      return short;
    }
    const base = short.length > 0 ? short : full;
    if (entry.kind === 'RemoteBranch') {
      return `refs/remotes/${base}`;
    }
    if (entry.kind === 'Tag') {
      return `refs/tags/${base}`;
    }
    return `refs/heads/${base}`;
  }

  /**
   * 判断引用树是否为写后刷新失败产生的占位/降级快照（修复 R2-P1-06 & C-R1-P1-14）：
   * - 全部列表为空且 `headRef`/`headOid` 为空；
   * - 或即使 `headRef`/`headOid` 非空且 `stateVersion` 相同，当 `snapshot.headKind === 'Normal'`（或 `refs.headRef` 指向本地分支且非 Unborn）
   *   却出现 `refs.localBranches.length === 0` 时，必然为 Rust `build_fallback_ref_tree_for_snapshot` 生成的降级占位树。
   */
  export function isEmptyPlaceholderRefTree(
    refs: RefTreeSnapshot,
    snapshot?: RepoSnapshot | null,
  ): boolean {
    const allListsEmpty =
      refs.localBranches.length === 0 &&
      refs.remoteBranches.length === 0 &&
      refs.tags.length === 0;
    if (allListsEmpty && refs.headRef === null && refs.headOid === null) {
      return true;
    }
    if (
      snapshot !== undefined &&
      snapshot !== null &&
      snapshot.headKind === 'Normal' &&
      refs.localBranches.length === 0
    ) {
      return true;
    }
    if (
      (snapshot === undefined ||
        snapshot === null ||
        snapshot.headKind === 'Normal') &&
      refs.headRef !== null &&
      refs.headRef.trim().startsWith('refs/heads/') &&
      refs.localBranches.length === 0
    ) {
      return true;
    }
    return false;
  }

  /**
   * 严格校验引用树快照与当前仓库快照的事务一致性（C-R1-P1-13 & C-R1-P1-14）：
   * - `repoId` 与 `stateVersion` 必须完全一致；
   * - `Normal` 分支下 `refs.headRef` 必须匹配 `refs/heads/<headBranch>` 且 `localBranches` 非空；
   * - `Detached` 下 `refs.headRef` 不得指向本地分支；
   * - 双方均携带非空 `headOid` 时必须严格相等。
   */
  export function isRefTreeConsistentWithSnapshot(
    snapshot: RepoSnapshot,
    refs: RefTreeSnapshot | null,
  ): refs is RefTreeSnapshot {
    if (refs === null) {
      return false;
    }
    if (refs.repoId !== snapshot.repoId) {
      return false;
    }
    if (refs.stateVersion !== snapshot.stateVersion) {
      return false;
    }
    if (snapshot.headKind === 'Normal') {
      const expectedBranch = snapshot.headBranch?.trim() ?? '';
      if (expectedBranch.length === 0) {
        return false;
      }
      const expectedFullRef = expectedBranch.startsWith('refs/heads/')
        ? expectedBranch
        : `refs/heads/${expectedBranch}`;
      if (refs.headRef === null || refs.headRef.trim() !== expectedFullRef) {
        return false;
      }
      if (refs.localBranches.length === 0) {
        return false;
      }
    } else if (snapshot.headKind === 'Detached') {
      if (refs.headRef !== null && refs.headRef.trim().length > 0) {
        return false;
      }
    }
    const snapOid = snapshot.headOid?.trim().toLowerCase() ?? '';
    const refsOid = refs.headOid?.trim().toLowerCase() ?? '';
    if (snapOid.length > 0 && refsOid.length > 0 && snapOid !== refsOid) {
      return false;
    }
    if (snapshot.headKind === 'Normal' && snapOid.length > 0) {
      if (refsOid.length === 0 || refsOid !== snapOid) {
        return false;
      }
      const expectedBranch = snapshot.headBranch?.trim() ?? '';
      const expectedFullRef = expectedBranch.startsWith('refs/heads/')
        ? expectedBranch
        : `refs/heads/${expectedBranch}`;
      const currentBranchRef = refs.localBranches.find(
        (branch) =>
          branch.fullName.trim() === expectedFullRef || branch.isHead,
      );
      if (
        currentBranchRef === undefined ||
        currentBranchRef.targetOid.trim().toLowerCase() !== snapOid
      ) {
        return false;
      }
    }
    return true;
  }

  /**
   * 同步/分支响应中 `snapshot` 与 `refs` 作为同一事务结果的接收判定（修复 R2-P1-06 & C-R1-P1-14）：
   * - `repoStore.applySnapshot()` 拒绝旧版本快照时，同步拒绝其附带的 `refs`；
   * - `refreshFailed === true` 直接拒绝覆盖有效 refs（绝不把降级占位树写入 `repoRefs` 或 `draftStore.syncRepoRefs()`）；
   * - 识别 Rust 真实降级占位树（含 `headRef` 非空但 `Normal` 仓 `localBranches` 为空）并严格校验 `stateVersion` 与 HEAD 一致。
   */
  export function shouldAcceptTransactionalRefs(params: {
    snapshotApplied: boolean;
    expectedRepoId: string;
    incomingSnapshot: RepoSnapshot;
    incomingRefs: RefTreeSnapshot;
    currentRefs: RefTreeSnapshot | null;
    refreshFailed?: boolean;
  }): boolean {
    if (!params.snapshotApplied) {
      return false;
    }
    if (
      params.incomingSnapshot.repoId !== params.expectedRepoId ||
      params.incomingRefs.repoId !== params.expectedRepoId
    ) {
      return false;
    }
    if (params.refreshFailed === true) {
      return false;
    }
    if (isEmptyPlaceholderRefTree(params.incomingRefs, params.incomingSnapshot)) {
      return false;
    }
    if (!isRefTreeConsistentWithSnapshot(params.incomingSnapshot, params.incomingRefs)) {
      return false;
    }
    if (
      params.currentRefs !== null &&
      params.currentRefs.repoId === params.expectedRepoId &&
      params.incomingRefs.stateVersion < params.currentRefs.stateVersion
    ) {
      return false;
    }
    return true;
  }

  /**
   * 同步响应业务终态裁决（修复 R2-P1-03 & C-R1-P1-15）：
   * - 先判定 `rejectedNonFastForward` / 本次同步造成的冲突 / 成功三类业务终态，再叠加 `refreshFailed` 告警；
   * - 严格区分「本次同步操作造成的冲突（`response.hasConflicts`）」与「仓库既有冲突态」：
   *   Fetch / Push 成功遇到仓库既有 Merge/Rebase 冲突态绝不误报失败或强行接管视图。

  /**
   * 严格按三态推导当前仓库上游跟踪状态（修复 R2-P1-01 & C-R1-P1-13）：
   * - 无仓库：返回 `'unknown'`；
   * - Unborn / Detached HEAD：返回 `'none'`；
   * - Normal 分支：仅当 `refs` 与当前 `snapshot` 同 repoId、同 stateVersion、HEAD 分支名与 HEAD OID 均严格一致，
   *   且精确命中当前 HEAD 本地分支条目（目标 OID 一致）时，才按 `upstreamFullName` 裁定 `'configured'` 或 `'none'`；
   *   任一不一致时一律判定 `'unknown'`（或由同仓同 HEAD 的非空 `amendBaseline.upstreamRef` 补证 `'configured'`），
   *   绝不让旧 refs 诱导错误 `publish: true`。
   */
  export function deriveRepoUpstreamStatus(
    snapshot: RepoSnapshot | null,
    refs: RefTreeSnapshot | null,
    amendBaseline?: {
      repoId: string;
      headOid: string;
      upstreamRef: string | null;
    } | null,
  ): RepoUpstreamStatus {
    if (snapshot === null) {
      return 'unknown';
    }
    if (snapshot.headKind === 'Detached' || snapshot.headKind === 'Unborn') {
      return 'none';
    }

    if (isRefTreeConsistentWithSnapshot(snapshot, refs)) {
      const expectedShort = snapshot.headBranch?.trim() ?? '';
      const expectedFull = expectedShort.startsWith('refs/heads/')
        ? expectedShort
        : `refs/heads/${expectedShort}`;
      const snapOid = snapshot.headOid?.trim().toLowerCase() ?? '';

      // 优先按当前快照 HEAD 分支名精确匹配，绝不盲信旧 refs 上另一分支的 isHead: true
      let headBranchEntry = refs.localBranches.find(
        (branch) =>
          branch.shortName === expectedShort || branch.fullName === expectedFull,
      );
      if (headBranchEntry === undefined) {
        const flagged = refs.localBranches.find((branch) => branch.isHead);
        if (
          flagged !== undefined &&
          (flagged.shortName === expectedShort || flagged.fullName === expectedFull)
        ) {
          headBranchEntry = flagged;
        }
      }
      if (headBranchEntry !== undefined) {
        const entryOid = headBranchEntry.targetOid.trim().toLowerCase();
        if (snapOid.length > 0 && entryOid.length > 0 && entryOid !== snapOid) {
          return 'unknown';
        }
        return headBranchEntry.upstreamFullName !== null &&
          headBranchEntry.upstreamFullName.trim().length > 0
          ? 'configured'
          : 'none';
      }
    }

    if (
      amendBaseline !== undefined &&
      amendBaseline !== null &&
      amendBaseline.repoId === snapshot.repoId &&
      snapshot.headOid !== null &&
      amendBaseline.headOid === snapshot.headOid &&
      amendBaseline.upstreamRef !== null &&
      amendBaseline.upstreamRef.trim().length > 0
    ) {
      return 'configured';
    }

    return 'unknown';
  }

  /**
   * 从当前仓库快照与权威引用树真实推导 `hasUpstream`（兼容既有布尔签名，底层严格复用三态推导）：
   * 仅当上游状态明确为 `'configured'` 时返回 `true`。
   */
  export function deriveRepoHasUpstream(
    snapshot: RepoSnapshot | null,
    refs: RefTreeSnapshot | null,
    amendBaseline?: {
      repoId: string;
      headOid: string;
      upstreamRef: string | null;
    } | null,
  ): boolean {
    return deriveRepoUpstreamStatus(snapshot, refs, amendBaseline) === 'configured';
  }

  /**
   * 计算引用树确定性指纹（R1-P1-15 / R1-P2-05）：
   * 即使 HEAD OID 未变，外部 Fetch/Push/Upstream 或分支/标签变化也能精确触发定向失效与已推送风险重验。
   */
  export function computeRefsFingerprint(refs: RefTreeSnapshot | null): string {
    if (refs === null) {
      return '';
    }
    const localSig = refs.localBranches
      .map(
        (b) =>
          `${b.fullName}=${b.targetOid}|h:${b.isHead ? 1 : 0}|u:${b.upstreamFullName ?? ''}|ab:${b.aheadBehind ? `${b.aheadBehind.ahead}/${b.aheadBehind.behind}/${b.aheadBehind.diverged ? 1 : 0}` : ''}`,
      )
      .sort()
      .join(';');
    const remoteSig = refs.remoteBranches
      .map((b) => `${b.fullName}=${b.targetOid}`)
      .sort()
      .join(';');
    const tagSig = refs.tags
      .map((t) => `${t.fullName}=${t.targetOid}`)
      .sort()
      .join(';');
    return `${refs.repoId}|${refs.headRef ?? ''}|${refs.headOid ?? ''}|L:${localSig}|R:${remoteSig}|T:${tagSig}`;
  }
