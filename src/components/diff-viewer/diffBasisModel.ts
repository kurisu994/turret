// Working Copy 双基准 Diff 语义描述、双侧变更探测与空态切换建议纯逻辑
import type { DiffBasis, FileStatusEntry } from '$lib/ipc';

/** 当前选中文件在 Staged / Unstaged 双侧的存在性摘要 */
export interface DiffBasisAvailability {
  hasStaged: boolean;
  hasUnstaged: boolean;
  isConflicted: boolean;
  /** 同时存在已暂存与未暂存两份更改（部分暂存 / 半选态） */
  isPartiallyStaged: boolean;
}

/** 对比基准的面向用户语义描述 */
export interface DiffBasisDescriptor {
  basis: DiffBasis;
  /** 紧凑分段按钮中文名 */
  shortLabel: string;
  /** 英文协议代号 */
  codeLabel: string;
  /** 对比区间说明（如 Index vs HEAD / Worktree vs Index） */
  rangeLabel: string;
  /** 提交归属说明（明确告知是否进入本次提交） */
  commitScopeLabel: string;
  /** 完整组合标题提示 */
  tooltip: string;
}

/** 空 Diff 时的双基准上下文提示与推荐切换动作 */
export interface EmptyDiffBasisGuidance {
  headline: string;
  detail: string;
  recommendedBasis: DiffBasis | null;
  recommendedActionLabel: string | null;
}

/** 计算选中文件在 Staged（Index vs HEAD）与 Unstaged（Worktree vs Index）双侧的变更分布 */
export function evaluateDiffBasisAvailability(
  fileStatus: FileStatusEntry | null | undefined,
): DiffBasisAvailability {
  if (fileStatus === null || fileStatus === undefined) {
    return {
      hasStaged: false,
      hasUnstaged: false,
      isConflicted: false,
      isPartiallyStaged: false,
    };
  }

  const isConflicted =
    fileStatus.isConflicted ||
    fileStatus.indexStatus === 'Conflicted' ||
    fileStatus.worktreeStatus === 'Conflicted';

  const hasStaged =
    !isConflicted &&
    fileStatus.indexStatus !== 'Unmodified' &&
    fileStatus.indexStatus !== 'Untracked';

  const hasUnstaged =
    !isConflicted && fileStatus.worktreeStatus !== 'Unmodified';

  return {
    hasStaged,
    hasUnstaged,
    isConflicted,
    isPartiallyStaged: hasStaged && hasUnstaged,
  };
}

/** 获取指定 Diff 基准的完整中文语义与提交归属说明 */
export function describeDiffBasis(basis: DiffBasis): DiffBasisDescriptor {
  switch (basis) {
    case 'Staged':
      return {
        basis: 'Staged',
        shortLabel: '已暂存',
        codeLabel: 'Staged',
        rangeLabel: 'Index vs HEAD',
        commitScopeLabel: '将纳入本次提交',
        tooltip: '已暂存 (Staged · Index vs HEAD)：将纳入本次提交的暂存区差异',
      };
    case 'Unstaged':
      return {
        basis: 'Unstaged',
        shortLabel: '未暂存',
        codeLabel: 'Unstaged',
        rangeLabel: 'Worktree vs Index',
        commitScopeLabel: '仅在工作区，不会提交',
        tooltip: '未暂存 (Unstaged · Worktree vs Index)：仅存在于工作区的未暂存差异',
      };
    case 'Commit':
      return {
        basis: 'Commit',
        shortLabel: '提交差异',
        codeLabel: 'Commit',
        rangeLabel: 'Commit Snapshot',
        commitScopeLabel: '历史提交快照对比',
        tooltip: '历史提交差异 (Commit)',
      };
  }
}

/** 生成空文本 Diff 时面向双基准的精准中文说明与一键切换建议 */
export function buildEmptyDiffBasisGuidance(
  basis: DiffBasis,
  availability: DiffBasisAvailability,
): EmptyDiffBasisGuidance {
  if (basis !== 'Commit' && availability.isConflicted) {
    const basisLabel =
      basis === 'Staged' ? '已暂存 (Index vs HEAD)' : '未暂存 (Worktree vs Index)';
    return {
      headline: `该文件存在未解决冲突（${basisLabel} 暂无可展示文本差异）`,
      detail: '请先在外部编辑器中解决冲突后核对内容并暂存，暂存将把该文件标记为已解决冲突。',
      recommendedBasis: null,
      recommendedActionLabel: null,
    };
  }

  if (basis === 'Staged') {
    if (availability.hasUnstaged) {
      return {
        headline: '当前基准「已暂存 (Index vs HEAD)」下无变更',
        detail: '该文件的修改目前仅保留在工作区（未暂存），不会被纳入本次提交。',
        recommendedBasis: 'Unstaged',
        recommendedActionLabel: '查看未暂存变更 (Worktree vs Index)',
      };
    }
    return {
      headline: '当前基准「已暂存 (Index vs HEAD)」下无文本差异',
      detail: '暂存区与 HEAD 在此基准下内容一致，不会产生文本改动。',
      recommendedBasis: null,
      recommendedActionLabel: null,
    };
  }

  if (basis === 'Unstaged') {
    if (availability.hasStaged) {
      return {
        headline: '当前基准「未暂存 (Worktree vs Index)」下无变更',
        detail: '该文件的全部改动已暂存至 Index，将在下次提交时一并提交。',
        recommendedBasis: 'Staged',
        recommendedActionLabel: '查看已暂存变更 (Index vs HEAD)',
      };
    }
    return {
      headline: '当前基准「未暂存 (Worktree vs Index)」下无文本差异',
      detail: '工作区与暂存区内容一致，暂无未暂存的文本改动。',
      recommendedBasis: null,
      recommendedActionLabel: null,
    };
  }

  return {
    headline: '当前对比基准（Commit）下无文本差异内容',
    detail: '该文件在此提交对比中未包含可展示的文本改动行。',
    recommendedBasis: null,
    recommendedActionLabel: null,
  };
}
