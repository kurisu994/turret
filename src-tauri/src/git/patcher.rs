//! 内存 Unified Patch 无损构造与校验模块（仅构造校验，绝不直接落盘）

mod parse;
#[cfg(test)]
mod tests;

use crate::ipc::{AppError, DiffBasis, HunkAction};
use crate::ipc_m12::validate_hunk_basis_action;

pub use parse::{build_untracked_file_unified_diff, format_git_patch_path};

/// 单 Hunk Unified Patch 构造输入参数
#[derive(Debug, Clone)]
pub struct HunkPatchBuildInput<'a> {
    /// 目标文件在当前基准下的原始 Unified Diff 字节（严禁传入忽略空白视图或 lossy 文本）
    pub raw_diff_bytes: &'a [u8],
    /// 目标文件编码路径（支持 `gitraw:` 编码）
    pub target_repo_path: &'a str,
    /// 当前 Diff 基准（仅允许 `Unstaged` 或 `Staged`）
    pub basis: DiffBasis,
    /// 要执行的局部写动作
    pub action: HunkAction,
    /// 目标 Hunk 0-based 索引
    pub hunk_index: u32,
    /// 可选目标 Hunk 标识（提供时必须与 `hunk-{hunk_index}` 严格一致）
    pub hunk_id: Option<&'a str>,
    /// 是否处于忽略空白视图（为 `true` 时一律拒写）
    pub ignore_whitespace: bool,
    /// 目标文件当前是否属于未跟踪工作区新文件（未跟踪文件禁止走补丁永久 Discard）
    pub is_untracked_file: bool,
    /// 目标文件当前是否属于 `git add -N`（intent-to-add）占位条目（禁止走补丁永久 Discard）
    pub is_intent_to_add: bool,
}

/// 单块 Discard 发布前校验未选区域（前缀、后缀与 Hunk 内部上下文行）逐字节保真的行区间规格（P0-R6-01 / P0-R6-02）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HunkDiscardUnselectedSpec {
    /// 原工作区文件中必须原封不动保留的前缀行数（含 Hunk 之前的全部行与 Hunk 头部连续上下文行）
    pub prefix_lines: u64,
    /// 原工作区文件中被本 Hunk 修改的核心区间行数（已扣除前导和尾部连续上下文行）
    pub changed_new_lines: u64,
    /// 反向应用后结果文件中对应核心区间的预期行数（已扣除前导和尾部连续上下文行）
    pub changed_old_lines: u64,
    /// 核心区间内夹心上下文行在原工作区核心区间中的 0-based 行偏移
    pub orig_inner_ctx_offsets: Vec<u64>,
    /// 核心区间内夹心上下文行在结果文件核心区间中的 0-based 行偏移
    pub result_inner_ctx_offsets: Vec<u64>,
}

/// 构造完成并通过字节级校验的内存 Unified Patch
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltHunkPatch {
    /// 可直接通过 stdin 喂给 `git apply` 的无损原始字节补丁
    pub patch_bytes: Vec<u8>,
    /// 目标 Hunk 0-based 索引
    pub hunk_index: u32,
    /// 目标 Hunk 稳定标识（`hunk-{hunk_index}`）
    pub hunk_id: String,
    /// 原始 Diff 中解析到的总 Hunk 数量
    pub total_hunks: u32,
    /// 目标 Hunk 原始字节的 SHA-256 十六进制摘要（用于写前内容级定位核验）
    pub hunk_sha256: String,
    /// 对应 `git apply` 固定参数（仅含 `--whitespace=nowarn` 与动作必需标志）
    pub git_apply_args: Vec<&'static str>,
    /// 当前补丁是否为已删除文本文件（新侧 `/dev/null`、旧侧存在）的反向创建恢复（P1-R6-03）
    pub is_deleted_file_recreation: bool,
    /// 常规已跟踪文件单块 Discard 的未选区域行区间规格（用于在原子发布前逐字节校验未选内容未被改写，P0-R6-01 / P0-R6-02）
    pub discard_unselected_spec: Option<HunkDiscardUnselectedSpec>,
}

/// 根据动作返回对应的 `git apply` 安全参数列表（始终附加 `--whitespace=nowarn` 避免破坏行尾与尾随空白）
pub fn git_apply_args_for_action(action: HunkAction) -> Vec<&'static str> {
    match action {
        HunkAction::Stage => vec!["--whitespace=nowarn", "--cached"],
        HunkAction::Unstage => vec!["--whitespace=nowarn", "--cached", "--reverse"],
        HunkAction::Discard => vec!["--whitespace=nowarn", "--reverse"],
    }
}

/// 从原始 Unified Diff 字节无损构造单个 Hunk 的标准内存 Patch，并执行完整边界与安全校验
pub fn build_single_hunk_patch(
    input: &HunkPatchBuildInput<'_>,
) -> Result<BuiltHunkPatch, AppError> {
    if input.ignore_whitespace {
        return Err(AppError::invalid_input(
            "开启忽略空白（Ignore Whitespace）时禁止构造或应用 Hunk 局部补丁，请关闭忽略空白后重试",
        ));
    }

    validate_hunk_basis_action(input.basis, input.action)?;

    if (input.is_untracked_file || input.is_intent_to_add) && input.action == HunkAction::Discard {
        let label = if input.is_intent_to_add {
            "git add -N（intent-to-add）意图新增文件"
        } else {
            "未跟踪文件"
        };
        return Err(AppError::invalid_input(format!(
            "{label}不支持块级 Discard（避免补丁反向删除绕过系统废纸篓永久销毁工作区唯一副本），请改用安全的文件级操作"
        )));
    }

    let expected_hunk_id = format!("hunk-{}", input.hunk_index);
    if let Some(provided_id) = input.hunk_id {
        if provided_id.trim().is_empty() || provided_id != expected_hunk_id {
            return Err(AppError::invalid_input(format!(
                "请求的 hunkId（'{provided_id}'）与 hunkIndex（{}，期望 '{expected_hunk_id}'）不匹配",
                input.hunk_index
            )));
        }
    }

    let target_raw_bytes = crate::git::reader::decode_repo_path_bytes(input.target_repo_path)?;
    if target_raw_bytes.is_empty() || target_raw_bytes.contains(&0) {
        return Err(AppError::invalid_input(
            "目标文件路径为空或包含非法 NUL 字节",
        ));
    }

    parse::extract_single_hunk_patch_bytes(
        input.raw_diff_bytes,
        &target_raw_bytes,
        input.action,
        input.hunk_index,
        expected_hunk_id,
    )
}
