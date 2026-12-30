//! Windows `ReplaceFileW` 失败、替换后核验、备份独占槽位选择与 `GetFileType` 状态分类纯逻辑（跨平台共用与单测，零新增平台 `#[cfg]`，P0-R5-03 / P1-R5-06 / P2-R5-01）

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static BACKUP_SLOT_SEQ: AtomicU64 = AtomicU64::new(1);

/// 仅依赖 Rust 标准库 OS 随机源（Windows 上经 `BCryptGenRandom` / `ProcessPrng` 初始化 `RandomState`）生成不可预测随机备份槽位候选名，
/// 彻底摆脱独立平台 harness 中未声明的 `uuid` 外部 crate 依赖（P0-R5-03 / P1-R6-04）
#[allow(dead_code)]
pub(crate) fn generate_unpredictable_backup_candidates(prefix: &str, count: usize) -> Vec<String> {
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    let mut out = Vec::with_capacity(count);
    for idx in 0..count {
        let seq = BACKUP_SLOT_SEQ.fetch_add(1, Ordering::Relaxed);
        let h1 = RandomState::new().hash_one((pid, seq, idx as u64, nanos));
        let h2 = RandomState::new().hash_one((nanos, idx as u64, seq.wrapping_mul(0x9E37_79B9_7F4A_7C15), pid));
        out.push(format!(".turret-{prefix}-{h1:016x}{h2:016x}.tmp"));
    }
    out
}

/// Win32 `GetFileType` 返回值常量（与 `windows/ffi.rs` 保持一致）
#[allow(dead_code)]
pub(crate) const WIN_FILE_TYPE_UNKNOWN: u32 = 0x0000;
#[allow(dead_code)]
pub(crate) const WIN_FILE_TYPE_DISK: u32 = 0x0001;
#[allow(dead_code)]
pub(crate) const WIN_NO_ERROR: u32 = 0;

/// Win32 `GetFileType` 结合 `GetLastError` 的严格分类结果（P1-R5-06）：
/// - `FILE_TYPE_DISK` -> `Disk`；
/// - `FILE_TYPE_UNKNOWN` 且 `last_error != 0` -> 真实系统查询 I/O 错误（绝不归为非磁盘或身份不匹配）；
/// - 其余情况（含 `FILE_TYPE_CHAR`/`FILE_TYPE_PIPE` 或 `FILE_TYPE_UNKNOWN` 且 `last_error == 0`）-> 非磁盘句柄。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum WinFileTypeCheck {
    Disk,
    NonDisk(u32),
    QueryIoError(u32),
}

/// 严格按 Microsoft `GetFileType` 文档规范结合 `last_error` 判定句柄类型与查询错误（P1-R5-06）
#[allow(dead_code)]
pub(crate) fn classify_win_file_type(file_type: u32, last_error: u32) -> WinFileTypeCheck {
    if file_type == WIN_FILE_TYPE_DISK {
        WinFileTypeCheck::Disk
    } else if file_type == WIN_FILE_TYPE_UNKNOWN && last_error != WIN_NO_ERROR {
        WinFileTypeCheck::QueryIoError(last_error)
    } else {
        WinFileTypeCheck::NonDisk(file_type)
    }
}

/// 在给定不可预测随机候选名序列中通过独占创建分配备份路径（P0-R5-03）：
/// - 若某候选名已存在（`AlreadyExists`），绝不覆盖已有文件，自动换用下一个候选名；
/// - 若遇到其他 I/O 错误或所有候选均冲突，立即返回错误拒绝操作。
#[allow(dead_code)]
pub(crate) fn select_exclusive_backup_slot<T, F>(
    candidates: impl IntoIterator<Item = String>,
    mut try_create_exclusive: F,
) -> std::io::Result<(String, T)>
where
    F: FnMut(&str) -> std::io::Result<T>,
{
    let mut saw_conflict = false;
    for name in candidates {
        match try_create_exclusive(&name) {
            Ok(token) => return Ok((name, token)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                saw_conflict = true;
                continue;
            }
            Err(err) => return Err(err),
        }
    }
    if saw_conflict {
        Err(std::io::Error::new(
            ErrorKind::AlreadyExists,
            "无法分配不冲突的独占备份路径（全部随机候选均已存在），为避免覆盖已有文件已拒绝替换",
        ))
    } else {
        Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "未提供任何备份路径候选名",
        ))
    }
}

/// 针对单个路径执行身份核验后的精确状态分类（严格区分不存在、身份匹配、身份/类型不匹配与查询 I/O 错误）
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum WinPathVerifyOutcome {
    /// 路径明确不存在（`ErrorKind::NotFound`）
    NotFound,
    /// 路径存在、为非重解析点常规文件且底层节点身份严格匹配预期
    Matched,
    /// 路径存在，但为重解析点/目录或底层节点身份与预期不一致
    PresentMismatch,
    /// 查询元数据、打开句柄、调用 `GetFileType` 或 `GetFileInformationByHandle` 发生 I/O 错误
    IoError(String),
}

impl WinPathVerifyOutcome {
    pub(crate) fn describe(&self, expected_label: &str) -> String {
        match self {
            Self::NotFound => "不存在".to_string(),
            Self::Matched => format!("存在且确认为{expected_label}"),
            Self::PresentMismatch => format!("存在但类型或节点身份与{expected_label}不匹配"),
            Self::IoError(err) => format!("状态未知（核验发生 I/O 错误: {err}）"),
        }
    }
}

/// 主 `ReplaceFileW` 返回失败后的处置决策
#[derive(Debug)]
#[allow(dead_code)]
pub(crate) enum WinReplaceFailureAction {
    /// 明确证实未产生旧文件备份（不存在或仍为我方未动的空占位文件）且原目标完好停留在原位（安全停留在 BeforeSwap，允许清理我方临时与占位文件）
    SafeBeforeSwapCleanup,
    /// 存在部分完成、备份产生、目标失踪或查询 I/O 错误：严禁删除任何文件，保留全部路径并如实上报
    PreserveAllPartialFailure(std::io::Error),
}

/// 裁定主 `ReplaceFileW` 失败后的真实状态与是否允许清理临时文件（P1-R4-07）：
/// - 仅当 `backup_probe == NotFound` 且 `target_probe == Matched` 时，才判定未进入交换阶段；
/// - 任何备份存在、备份查询 I/O 错误、目标失踪、目标不匹配或目标查询 I/O 错误均禁止删除任何文件。
#[allow(dead_code)]
pub(crate) fn classify_windows_replace_failure(
    replace_err: &std::io::Error,
    target_path: &Path,
    backup_path: &Path,
    tmp_path: &Path,
    target_probe: &WinPathVerifyOutcome,
    backup_probe: &WinPathVerifyOutcome,
    tmp_probe: &WinPathVerifyOutcome,
) -> WinReplaceFailureAction {
    classify_windows_replace_failure_with_placeholder(
        replace_err,
        target_path,
        backup_path,
        tmp_path,
        target_probe,
        backup_probe,
        false,
        tmp_probe,
    )
}

/// 支持识别我方独占预占的空备份占位文件的主 `ReplaceFileW` 失败裁定（P0-R5-03 / P1-R4-07）
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub(crate) fn classify_windows_replace_failure_with_placeholder(
    replace_err: &std::io::Error,
    target_path: &Path,
    backup_path: &Path,
    tmp_path: &Path,
    target_probe: &WinPathVerifyOutcome,
    backup_probe: &WinPathVerifyOutcome,
    backup_is_unchanged_placeholder: bool,
    tmp_probe: &WinPathVerifyOutcome,
) -> WinReplaceFailureAction {
    let backup_untouched =
        matches!(backup_probe, WinPathVerifyOutcome::NotFound) || backup_is_unchanged_placeholder;
    if backup_untouched && matches!(target_probe, WinPathVerifyOutcome::Matched) {
        return WinReplaceFailureAction::SafeBeforeSwapCleanup;
    }

    let detail = format!(
        "REPLACE_PARTIAL_FAILURE: Windows ReplaceFileW 失败（{replace_err}），为防止丢失原文件已保留全部相关路径未删除；\
核实状态：原目标 '{}' [{}]，备份路径 '{}' [{}]，待替换临时文件 '{}' [{}]，请人工核对后恢复",
        target_path.display(),
        target_probe.describe("原目标文件"),
        backup_path.display(),
        backup_probe.describe("原目标备份"),
        tmp_path.display(),
        tmp_probe.describe("新临时文件"),
    );
    WinReplaceFailureAction::PreserveAllPartialFailure(std::io::Error::other(detail))
}

/// 构造反向回滚 `ReplaceFileW` 失败后的真实诊断错误（绝不笼统宣称备份与当前目标均仍存在，P1-R4-07）
#[allow(dead_code)]
pub(crate) fn format_windows_rollback_failure(
    revert_err: &std::io::Error,
    target_path: &Path,
    backup_path: &Path,
    rollback_backup_path: Option<&Path>,
    target_probe: &WinPathVerifyOutcome,
    backup_probe: &WinPathVerifyOutcome,
    rollback_backup_probe: Option<&WinPathVerifyOutcome>,
) -> std::io::Error {
    let extra_rbk = match (rollback_backup_path, rollback_backup_probe) {
        (Some(path), Some(probe)) => format!(
            "，回滚备份路径 '{}' [{}]",
            path.display(),
            probe.describe("回滚换出的临时文件")
        ),
        _ => String::new(),
    };
    std::io::Error::other(format!(
        "ROLLBACK_FAILED: 检测到并发修改但反向 ReplaceFileW 换回失败（{revert_err}），未删除任何文件；\
实际核实状态：目标路径 '{}' [{}]，原文件备份路径 '{}' [{}]{extra_rbk}，请核对实际位置后手动恢复",
        target_path.display(),
        target_probe.describe("本次写入的新临时文件"),
        backup_path.display(),
        backup_probe.describe("原目标文件"),
    ))
}

/// 主 `ReplaceFileW` 成功后的完整生产核验与回滚决策序列（跨平台共享生产分支，直接由 `windows/pinned_dir.rs` 调用并在全平台单测，P1-R5-06 / P2-R5-01）：
/// - 备份或目标校验任一返回 `Err(io_err)` -> 立即返回 `SWAP_VERIFY_IO_ERROR`，绝不进入反向替换，绝不删除任何文件；
/// - 双方校验均 `Ok(true)` -> 清理旧备份（清理失败仅记录诊断，不把成功替换改报为失败）；
/// - 目标校验 `Ok(false)` -> 返回 `SWAP_CONCURRENT_TARGET_CHANGED`，绝不反向覆盖，保留双方文件；
/// - 仅当目标 `Ok(true)` 且备份 `Ok(false)` -> 执行反向替换回滚，回滚成功清理回滚备份并返回 `AlreadyExists`，回滚失败如实探测三方位置并报错。
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub(crate) fn execute_windows_post_swap_verification<
    FVerifyBackup,
    FVerifyTarget,
    FCleanupOldBackup,
    FRollbackReplace,
    FProbeAfterRollbackFail,
>(
    target_path: &Path,
    backup_path: &Path,
    verify_backup: FVerifyBackup,
    verify_target: FVerifyTarget,
    cleanup_old_backup: FCleanupOldBackup,
    rollback_replace: FRollbackReplace,
    probe_after_rollback_fail: FProbeAfterRollbackFail,
) -> std::io::Result<()>
where
    FVerifyBackup: FnOnce() -> std::io::Result<bool>,
    FVerifyTarget: FnOnce() -> std::io::Result<bool>,
    FCleanupOldBackup: FnOnce() -> std::io::Result<()>,
    FRollbackReplace: FnOnce() -> Result<Option<std::path::PathBuf>, (Option<std::path::PathBuf>, std::io::Error)>,
    FProbeAfterRollbackFail: FnOnce(
        Option<&Path>,
    ) -> (
        WinPathVerifyOutcome,
        WinPathVerifyOutcome,
        Option<WinPathVerifyOutcome>,
    ),
{
    let old_check = verify_backup();
    let new_check = verify_target();

    let (old_ok, new_ok) = match (old_check, new_check) {
        (Ok(old_ok), Ok(new_ok)) => (old_ok, new_ok),
        (Err(io_err), _) | (_, Err(io_err)) => {
            return Err(std::io::Error::other(format!(
                "SWAP_VERIFY_IO_ERROR: ReplaceFileW 已完成但读取校验发生 I/O 错误（{io_err}），未删除任何文件；原文件备份保留在 '{}'，当前目标位于 '{}'，请核对后手动处理",
                backup_path.display(),
                target_path.display()
            )));
        }
    };

    if old_ok && new_ok {
        if let Err(clean_err) = cleanup_old_backup() {
            eprintln!(
                "[turret][pinned-dir] Windows 主文件替换已成功，但清理已换出的旧备份 '{}' 失败（已保留残留路径）: {clean_err}",
                backup_path.display()
            );
        }
        return Ok(());
    }

    if !new_ok {
        return Err(std::io::Error::other(format!(
            "SWAP_CONCURRENT_TARGET_CHANGED: 替换后目标文件 '{}' 内容已不再匹配本次写入结果，为避免覆盖新编辑已停止回滚并保留双方文件（原文件备份位于 '{}'）",
            target_path.display(),
            backup_path.display()
        )));
    }

    match rollback_replace() {
        Ok(_cleaned_rbk) => Err(std::io::Error::new(
            ErrorKind::AlreadyExists,
            "TARGET_CONCURRENTLY_MODIFIED: 目标文件在读取后至替换之间被并发修改，已无损换回原文件并中止发布",
        )),
        Err((rbk_path_opt, revert_err)) => {
            let (target_probe, backup_probe, rbk_probe) =
                probe_after_rollback_fail(rbk_path_opt.as_deref());
            Err(format_windows_rollback_failure(
                &revert_err,
                target_path,
                backup_path,
                rbk_path_opt.as_deref(),
                &target_probe,
                &backup_probe,
                rbk_probe.as_ref(),
            ))
        }
    }
}

/// Windows Hunk `ReplaceFileW` 主替换返回成功后的确认与备份清理状态机（跨平台共用与单测，P1-R6-05）：
/// - 在清理旧备份**之前**，先核验目标新文件已生效及目录状态；若此时遇到 I/O 错误则**保留旧备份不删**并返回带 `POST_REPLACE_VERIFY_IO_ERROR:` 的如实诊断；
/// - 一旦确认最终替换已生效再清理旧备份；清理失败仅记诊断日志，**绝不**在备份已清理后因额外目录诊断错误误报“原文件或备份仍保留”。
#[allow(dead_code)]
pub(crate) fn finalize_windows_hunk_replace_after_commit<FVerifyFinal, FCleanupBackup>(
    target_path: &Path,
    backup_path: &Path,
    verify_final_state: FVerifyFinal,
    cleanup_backup: FCleanupBackup,
) -> std::io::Result<()>
where
    FVerifyFinal: FnOnce() -> std::io::Result<()>,
    FCleanupBackup: FnOnce() -> std::io::Result<()>,
{
    if let Err(verify_err) = verify_final_state() {
        return Err(std::io::Error::other(format!(
            "POST_REPLACE_VERIFY_IO_ERROR: Windows ReplaceFileW 已返回成功，但在清理旧备份前核验最终状态失败（{verify_err}）；已保留原文件备份 '{}' 未删除，目标路径 '{}' 可能已生效，请核对后处理",
            backup_path.display(),
            target_path.display()
        )));
    }
    if let Err(clean_err) = cleanup_backup() {
        eprintln!(
            "[turret][pinned-dir] Windows 局部撤销主文件替换已生效并确认，但清理旧备份 '{}' 失败（已保留残留路径）: {clean_err}",
            backup_path.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn win_file_type_distinguishes_query_io_error_from_non_disk_handle() {
        assert_eq!(
            classify_win_file_type(WIN_FILE_TYPE_DISK, WIN_NO_ERROR),
            WinFileTypeCheck::Disk
        );
        // FILE_TYPE_UNKNOWN + last_error != 0 必须识别为查询 I/O 错误（含 87=ERROR_INVALID_PARAMETER）
        assert_eq!(
            classify_win_file_type(WIN_FILE_TYPE_UNKNOWN, 5),
            WinFileTypeCheck::QueryIoError(5)
        );
        assert_eq!(
            classify_win_file_type(WIN_FILE_TYPE_UNKNOWN, 87),
            WinFileTypeCheck::QueryIoError(87)
        );
        // FILE_TYPE_UNKNOWN + NO_ERROR 或管道/字符设备才是非磁盘句柄
        assert_eq!(
            classify_win_file_type(WIN_FILE_TYPE_UNKNOWN, WIN_NO_ERROR),
            WinFileTypeCheck::NonDisk(WIN_FILE_TYPE_UNKNOWN)
        );
        assert_eq!(
            classify_win_file_type(0x0003, WIN_NO_ERROR),
            WinFileTypeCheck::NonDisk(0x0003)
        );
    }

    #[test]
    fn exclusive_backup_slot_skips_preexisting_file_and_preserves_bytes() {
        let dir = crate::platform::ExclusiveTempDir::new_or_panic("turret-win-bak-slot");
        let existing_name = ".turret-bak-existing.tmp".to_string();
        let existing_path = dir.path().join(&existing_name);
        std::fs::write(&existing_path, b"PREEXISTING-RECOVERY-DATA\n")
            .expect("seed preexisting backup file");

        let second_name = ".turret-bak-fresh.tmp".to_string();
        let (chosen, ()) = select_exclusive_backup_slot(
            vec![existing_name.clone(), second_name.clone()],
            |cand| {
                let p = dir.path().join(cand);
                let _f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(p)?;
                Ok(())
            },
        )
        .expect("should pick non-conflicting backup slot");

        assert_eq!(chosen, second_name);
        assert_eq!(
            std::fs::read(&existing_path).expect("read preexisting"),
            b"PREEXISTING-RECOVERY-DATA\n",
            "preexisting colliding backup file MUST remain byte-identical"
        );

        // 全部候选均冲突时必须拒绝，且已有文件完好
        let err = select_exclusive_backup_slot(vec![existing_name], |cand| {
            let p = dir.path().join(cand);
            let _f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(p)?;
            Ok(())
        })
        .expect_err("all conflicting candidates must fail");
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read(&existing_path).expect("read preexisting after fail"),
            b"PREEXISTING-RECOVERY-DATA\n"
        );
    }

    #[test]
    fn windows_replace_failure_requires_both_no_backup_and_intact_target_before_cleanup() {
        let target = PathBuf::from("C:/repo/.gitignore");
        let backup = PathBuf::from("C:/repo/.turret-gitignore-bak.tmp");
        let tmp = PathBuf::from("C:/repo/.turret-gitignore-new.tmp");
        let io_err = std::io::Error::from_raw_os_error(1177);

        let safe = classify_windows_replace_failure(
            &io_err,
            &target,
            &backup,
            &tmp,
            &WinPathVerifyOutcome::Matched,
            &WinPathVerifyOutcome::NotFound,
            &WinPathVerifyOutcome::Matched,
        );
        assert!(matches!(safe, WinReplaceFailureAction::SafeBeforeSwapCleanup));

        // 独占空占位未被 ReplaceFileW 改动且原目标完好时也允许清理
        let safe_placeholder = classify_windows_replace_failure_with_placeholder(
            &io_err,
            &target,
            &backup,
            &tmp,
            &WinPathVerifyOutcome::Matched,
            &WinPathVerifyOutcome::PresentMismatch,
            true,
            &WinPathVerifyOutcome::Matched,
        );
        assert!(matches!(
            safe_placeholder,
            WinReplaceFailureAction::SafeBeforeSwapCleanup
        ));

        let backup_io = classify_windows_replace_failure(
            &io_err,
            &target,
            &backup,
            &tmp,
            &WinPathVerifyOutcome::Matched,
            &WinPathVerifyOutcome::IoError("access denied".to_string()),
            &WinPathVerifyOutcome::Matched,
        );
        match backup_io {
            WinReplaceFailureAction::PreserveAllPartialFailure(err) => {
                let msg = err.to_string();
                assert!(msg.contains("REPLACE_PARTIAL_FAILURE"));
                assert!(msg.contains("I/O 错误"));
            }
            WinReplaceFailureAction::SafeBeforeSwapCleanup => {
                panic!("backup query I/O error must NOT be treated as NotFound")
            }
        }

        let moved_to_backup = classify_windows_replace_failure(
            &io_err,
            &target,
            &backup,
            &tmp,
            &WinPathVerifyOutcome::NotFound,
            &WinPathVerifyOutcome::Matched,
            &WinPathVerifyOutcome::Matched,
        );
        match moved_to_backup {
            WinReplaceFailureAction::PreserveAllPartialFailure(err) => {
                let msg = err.to_string();
                assert!(msg.contains("REPLACE_PARTIAL_FAILURE"));
                assert!(msg.contains("[不存在]"));
                assert!(msg.contains("原目标备份"));
            }
            WinReplaceFailureAction::SafeBeforeSwapCleanup => {
                panic!("1177 partial replacement must preserve all files")
            }
        }
    }

    #[test]
    fn windows_rollback_failure_reports_verified_or_unknown_states_without_false_guarantees() {
        let target = PathBuf::from("C:/repo/.gitignore");
        let backup = PathBuf::from("C:/repo/.turret-gitignore-bak.tmp");
        let rbk = PathBuf::from("C:/repo/.turret-gitignore-rbk.tmp");
        let revert_err = std::io::Error::from_raw_os_error(1176);

        let err = format_windows_rollback_failure(
            &revert_err,
            &target,
            &backup,
            Some(&rbk),
            &WinPathVerifyOutcome::NotFound,
            &WinPathVerifyOutcome::IoError("sharing violation".to_string()),
            Some(&WinPathVerifyOutcome::PresentMismatch),
        );
        let msg = err.to_string();
        assert!(msg.contains("ROLLBACK_FAILED"));
        assert!(msg.contains("[不存在]"));
        assert!(msg.contains("状态未知"));
        assert!(msg.contains("sharing violation"));
        assert!(!msg.contains("原文件备份仍保留"));
    }

    #[test]
    fn unpredictable_backup_candidates_are_unique_and_std_only() {
        // P1-R6-04：纯 std 候选名生成不得重复且符合 .turret-<prefix>-<32hex>.tmp 规范
        let batch_a = generate_unpredictable_backup_candidates("hunk-bak", 32);
        let batch_b = generate_unpredictable_backup_candidates("hunk-bak", 32);
        assert_eq!(batch_a.len(), 32);
        assert_eq!(batch_b.len(), 32);
        let mut uniq = std::collections::HashSet::new();
        for name in batch_a.into_iter().chain(batch_b.into_iter()) {
            assert!(
                name.starts_with(".turret-hunk-bak-") && name.ends_with(".tmp"),
                "unexpected candidate format: {name}"
            );
            let hex = &name[".turret-hunk-bak-".len()..name.len() - ".tmp".len()];
            assert_eq!(hex.len(), 32, "expected 128-bit hex suffix in {name}");
            assert!(
                hex.bytes().all(|b| b.is_ascii_hexdigit()),
                "non-hex suffix in {name}"
            );
            assert!(uniq.insert(name), "duplicate backup candidate detected");
        }
    }

    #[test]
    fn windows_hunk_post_commit_verify_preserves_backup_and_cleanup_error_never_misreports() {
        // P1-R6-05：替换成功后，先核验最终状态再清理旧备份；核验失败则保留备份且带 POST_REPLACE_VERIFY_IO_ERROR
        let target = PathBuf::from("C:/repo/a.txt");
        let backup = PathBuf::from("C:/repo/.turret-hunk-bak-abc.tmp");

        let mut cleanup_called = false;
        let err = finalize_windows_hunk_replace_after_commit(
            &target,
            &backup,
            || Err(std::io::Error::new(ErrorKind::PermissionDenied, "dir query failed")),
            || {
                cleanup_called = true;
                Ok(())
            },
        )
        .expect_err("post-commit verify failure before cleanup must return error");
        assert!(
            !cleanup_called,
            "backup MUST NOT be deleted when final-state verification fails"
        );
        let msg = err.to_string();
        assert!(msg.contains("POST_REPLACE_VERIFY_IO_ERROR"), "msg={msg}");
        assert!(msg.contains("可能已生效"), "msg={msg}");
        assert!(msg.contains(&backup.display().to_string()), "msg={msg}");

        // 最终状态确认生效后，即便清理旧备份失败也必须返回 Ok(())（不误报原文件或备份仍保留在原位）
        let mut cleanup_attempted = false;
        finalize_windows_hunk_replace_after_commit(
            &target,
            &backup,
            || Ok(()),
            || {
                cleanup_attempted = true;
                Err(std::io::Error::new(ErrorKind::PermissionDenied, "backup locked"))
            },
        )
        .expect("verified replacement must succeed even if old backup cleanup fails");
        assert!(cleanup_attempted, "cleanup should be attempted after verification passes");
    }
}
