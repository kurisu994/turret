//! 跨平台安全移入系统废纸篓与隔离废纸篓目录实现（基于 dir-fd 相对移动防 TOCTOU，绝不回退为永久删除，严格区分三态结果）

use super::*;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static ISOLATED_TRASH_SEQ: AtomicU64 = AtomicU64::new(1);

/// 废纸篓投递目标：由调用方或冻结的 `AppState` 显式注入，严禁在回收期重复读取环境变量（P0-07）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrashTarget {
    /// 投递到操作系统原生废纸篓（仅用于非隔离生产路径）
    System,
    /// 投递到显式冻结的隔离废纸篓目录（测试与 D0 隔离运行态专用，绝不触碰用户真实废纸篓）
    IsolatedDir(PathBuf),
}

/// 移入废纸篓成功后的结构化结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashMoveOutcome {
    /// 废纸篓中的落点路径（平台可返回或隔离目录可确定时提供）
    pub trashed_path: Option<PathBuf>,
}

/// 移入废纸篓三态裁定结果（P1-N04）：明确区分“已确认回收 / 已确认未移动 / 结果不确定”，
/// 严禁在无证据时声明原文件已保留，且结果不确定时必须完整保留已取得的逐项回执与恢复位置。
#[derive(Debug)]
pub enum TrashMoveDisposition {
    /// 已确认安全移入废纸篓（含落点路径）
    ConfirmedRecycled(TrashMoveOutcome),
    /// 有明确证据确认目标未被移动，原文件仍保留在原位置（绝未永久删除）
    ConfirmedNotMoved(std::io::Error),
    /// 操作结果不确定（例如 Windows 已收到成功 `PostDeleteItem` 回执及落点路径，但后续 `GetAnyOperationsAborted` 或整体状态异常），
    /// 保留已取得的回执标志与恢复位置，禁止声明原文件已保留
    Uncertain {
        confirmed_recycled_receipt: bool,
        trashed_path: Option<PathBuf>,
        error: std::io::Error,
    },
}

/// Windows `IFileOperation` 逐项回收回执与否决状态（供 `windows/trash.rs` 与跨平台单测同源验证，P1-06 / P1-N04）
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowsRecycleReceipt {
    pub(crate) perform_hr: i32,
    pub(crate) aborted_query_hr: i32,
    pub(crate) any_operations_aborted: bool,
    pub(crate) vetoed_non_recycle_delete: bool,
    pub(crate) post_delete_count: u32,
    pub(crate) post_delete_hr: Option<i32>,
    pub(crate) recycled_item_confirmed: bool,
    pub(crate) recycled_path: Option<PathBuf>,
}

/// Windows 回收回执三态安全裁定（P1-06 / P1-N04）：
/// - 仅当全部 HRESULT、非否决、非中止、逐项回执计数与 `psiNewlyCreated` 全部确认无误时返回 `ConfirmedRecycled`；
/// - 仅当有明确未移动证据（如 `PreDeleteItem` 执行前否决且 `post_delete_count == 0`，或 `PostDeleteItem` 明确返回失败 HRESULT 且未产生回收项）时返回 `ConfirmedNotMoved`；
/// - 一旦已收到成功 `PostDeleteItem` 回执但 `GetAnyOperationsAborted` / `PerformOperations` 失败，或其他无法证实原文件未动的情形，
///   一律返回 `Uncertain`，完整保留已取得的 `trashed_path` 与逐项回执，禁止声称原文件仍保留。
#[allow(dead_code)]
pub(crate) fn evaluate_windows_recycle_receipt_disposition(
    receipt: &WindowsRecycleReceipt,
) -> TrashMoveDisposition {
    let has_successful_recycle_receipt = receipt.post_delete_count >= 1
        && receipt.post_delete_hr.is_some_and(|hr| hr >= 0)
        && receipt.recycled_item_confirmed;

    // 1. 完整无异常确认回收成功
    if !receipt.vetoed_non_recycle_delete
        && receipt.aborted_query_hr >= 0
        && !receipt.any_operations_aborted
        && receipt.perform_hr >= 0
        && receipt.post_delete_count == 1
        && has_successful_recycle_receipt
    {
        return TrashMoveDisposition::ConfirmedRecycled(TrashMoveOutcome {
            trashed_path: receipt.recycled_path.clone(),
        });
    }

    // 2. 已收到成功 PostDeleteItem 回执，但后续状态查询或整体结果异常 -> 结果不确定，必须保留回执与恢复位置，绝不能宣称原文件已保留（P1-N04）
    if has_successful_recycle_receipt {
        let loc_hint = receipt
            .recycled_path
            .as_ref()
            .map(|p| format!("（已记录回收站位置: '{}'）", p.display()))
            .unwrap_or_default();
        let detail = if receipt.aborted_query_hr < 0 {
            format!(
                "已收到 Windows 回收站成功逐项回执{loc_hint}，但随后查询 GetAnyOperationsAborted 失败（HRESULT=0x{:08X}），操作结果不确定，请先核对回收站位置",
                receipt.aborted_query_hr as u32
            )
        } else if receipt.perform_hr < 0 || receipt.any_operations_aborted {
            format!(
                "已收到 Windows 回收站成功逐项回执{loc_hint}，但 PerformOperations 返回异常或中止（HRESULT=0x{:08X}, aborted={}），操作结果不确定，请先核对回收站位置",
                receipt.perform_hr as u32,
                receipt.any_operations_aborted
            )
        } else {
            format!(
                "已收到 Windows 回收站逐项回执（计数={}）{loc_hint}，但整体状态与单条目预期不符，操作结果不确定，请先核对回收站位置",
                receipt.post_delete_count
            )
        };
        return TrashMoveDisposition::Uncertain {
            confirmed_recycled_receipt: true,
            trashed_path: receipt.recycled_path.clone(),
            error: std::io::Error::other(detail),
        };
    }

    // 3. 执行前否决且从未触发 PostDeleteItem -> 明确确认未移动
    if receipt.vetoed_non_recycle_delete && receipt.post_delete_count == 0 {
        return TrashMoveDisposition::ConfirmedNotMoved(std::io::Error::other(
            "目标路径无法移入 Windows 回收站，已在执行前否决永久删除并确认原文件未移动",
        ));
    }

    // 4. PostDeleteItem 明确返回错误 HRESULT 且未确认回收项 -> 明确确认未移动
    if receipt.post_delete_count == 1
        && receipt.post_delete_hr.is_some_and(|hr| hr < 0)
        && !receipt.recycled_item_confirmed
    {
        let post_hr = receipt.post_delete_hr.unwrap_or(0);
        return TrashMoveDisposition::ConfirmedNotMoved(std::io::Error::other(format!(
            "Windows 回收站逐项回执返回错误（PostDeleteItem HRESULT=0x{:08X}），未执行回收并确认原文件未移动",
            post_hr as u32
        )));
    }

    // 5. 其余异常（例如 aborted_query_hr < 0、psiNewlyCreated == NULL 或缺失回执）缺乏“原文件仍保留”的充分证据，一律按结果不确定处理
    let detail = if receipt.aborted_query_hr < 0 {
        format!(
            "查询 Windows 回收站中止状态失败（GetAnyOperationsAborted HRESULT=0x{:08X}），无法确认目标是否已被移动，请核查原路径与回收站",
            receipt.aborted_query_hr as u32
        )
    } else if receipt.post_delete_count == 1
        && receipt.post_delete_hr.is_some_and(|hr| hr >= 0)
        && !receipt.recycled_item_confirmed
    {
        "Windows PostDeleteItem 返回成功但未提供回收站目标项（psiNewlyCreated 为空），操作结果不确定，请核查原路径与回收站".to_string()
    } else if receipt.perform_hr < 0 || receipt.any_operations_aborted {
        format!(
            "Windows 回收站操作返回失败或中止（HRESULT=0x{:08X}, aborted={}, post_count={}），未获得确认移动回执，结果不确定，请核查原路径与回收站",
            receipt.perform_hr as u32,
            receipt.any_operations_aborted,
            receipt.post_delete_count
        )
    } else {
        format!(
            "Windows 回收站逐项回执状态异常（post_count={}），操作结果不确定，请核查原路径与回收站",
            receipt.post_delete_count
        )
    };
    TrashMoveDisposition::Uncertain {
        confirmed_recycled_receipt: false,
        trashed_path: receipt.recycled_path.clone(),
        error: std::io::Error::other(detail),
    }
}

/// 兼容单值结果包装（保留供旧调用点与单测复用，内部委托三态裁定）
#[allow(dead_code)]
pub(crate) fn evaluate_windows_recycle_receipt(
    receipt: &WindowsRecycleReceipt,
) -> std::io::Result<TrashMoveOutcome> {
    match evaluate_windows_recycle_receipt_disposition(receipt) {
        TrashMoveDisposition::ConfirmedRecycled(outcome) => Ok(outcome),
        TrashMoveDisposition::ConfirmedNotMoved(err) => Err(err),
        TrashMoveDisposition::Uncertain { error, .. } => Err(error),
    }
}

/// 解析进程级默认废纸篓目标：非 harness 编译下严格遵守冻结隔离运行时（隔离态走隔离目录，隔离失败 fail-closed，绝不误入真实系统废纸篓，P0-07）
#[cfg(not(platform_branch_harness))]
fn resolve_process_default_trash_target_for_platform() -> std::io::Result<TrashTarget> {
    match crate::get_initialized_isolated_runtime() {
        Ok(Some(iso)) => Ok(TrashTarget::IsolatedDir(iso.trash_dir.clone())),
        Ok(None) => Ok(TrashTarget::System),
        Err(err) => Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "隔离运行时未正确初始化或已失败，独立废纸篓入口已按 fail-closed 拒绝访问系统废纸篓: {}",
                err.message
            ),
        )),
    }
}

#[cfg(platform_branch_harness)]
fn resolve_process_default_trash_target_for_platform() -> std::io::Result<TrashTarget> {
    Ok(TrashTarget::System)
}

/// 校验当前进程是否允许使用真实系统废纸篓（D0 隔离红线，P0-07）：
/// 只要处于隔离模式或隔离运行时初始化失败，一律 fail-closed 拒绝访问真实系统废纸篓，即使调用方显式指定 `TrashTarget::System`。
#[cfg(not(platform_branch_harness))]
fn ensure_system_trash_allowed() -> std::io::Result<()> {
    match crate::get_initialized_isolated_runtime() {
        Ok(None) => Ok(()),
        Ok(Some(_)) => Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "当前进程处于隔离运行模式，已按 fail-closed 拒绝显式调用真实系统废纸篓",
        )),
        Err(err) => Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "隔离运行时未正确初始化或已失败，已按 fail-closed 拒绝显式调用真实系统废纸篓: {}",
                err.message
            ),
        )),
    }
}

#[cfg(platform_branch_harness)]
fn ensure_system_trash_allowed() -> std::io::Result<()> {
    Ok(())
}

/// 将指定路径移入废纸篓（严格遵守进程隔离运行态，隔离态绝不触碰真实系统废纸篓；生产命令应经 `AppState::resolve_trash_target` 与已钉住父目录句柄调用）
pub fn move_path_to_trash(path: &Path) -> std::io::Result<TrashMoveOutcome> {
    let target = resolve_process_default_trash_target_for_platform()?;
    move_path_to_trash_with_target(path, &target)
}

/// 按显式 `TrashTarget` 将路径移入废纸篓（不跟随符号链接目标，不读取环境变量，失败时原路径原样保留、绝不回退永久删除）
pub fn move_path_to_trash_with_target(
    path: &Path,
    target: &TrashTarget,
) -> std::io::Result<TrashMoveOutcome> {
    if path.as_os_str().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "移入废纸篓的目标路径不能为空",
        ));
    }

    // 先以不跟随语义校验目标存在
    let _meta = std::fs::symlink_metadata(path).map_err(|err| {
        std::io::Error::new(
            err.kind(),
            format!(
                "待移入废纸篓的目标 '{}' 不存在或不可访问: {err}",
                path.display()
            ),
        )
    })?;

    match target {
        TrashTarget::IsolatedDir(dir) => move_path_to_isolated_trash_dir(path, dir, false),
        TrashTarget::System => {
            ensure_system_trash_allowed()?;
            os_adapter::move_path_to_system_trash(path)
        }
    }
}

/// 基于已钉住父目录句柄与预期叶节点身份安全移入废纸篓（全程 dir-fd 相对移动，杜绝父目录被替换为仓外符号链接的 TOCTOU 窗口，并返回三态结果，P0-05 / P1-N04）
#[allow(clippy::too_many_arguments)]
pub fn move_pinned_child_to_trash_with_target_and_barrier<FBeforeMove>(
    pinned_parent: &PinnedDirectoryHandle,
    child_name: &OsStr,
    expected_child_identity: FileIdentity,
    expect_dir: bool,
    expect_symlink: bool,
    display_src_path: &Path,
    target: &TrashTarget,
    before_move_commit: FBeforeMove,
) -> TrashMoveDisposition
where
    FBeforeMove: FnOnce() -> std::io::Result<()>,
{
    match target {
        TrashTarget::IsolatedDir(dir) => move_pinned_child_to_isolated_trash_dir_with_barrier(
            pinned_parent,
            child_name,
            expected_child_identity,
            expect_dir,
            expect_symlink,
            display_src_path,
            dir,
            false,
            before_move_commit,
        ),
        TrashTarget::System => {
            if let Err(err) = ensure_system_trash_allowed() {
                return TrashMoveDisposition::ConfirmedNotMoved(err);
            }
            os_adapter::move_pinned_child_to_system_trash_with_barrier(
                pinned_parent,
                child_name,
                expected_child_identity,
                expect_dir,
                expect_symlink,
                display_src_path,
                before_move_commit,
            )
        }
    }
}

/// 将任意字节路径做百分号编码，用于写入 FreeDesktop 风格的 `.trashinfo` 恢复元数据
fn percent_encode_trash_path(raw: &[u8]) -> String {
    let mut out = String::with_capacity(raw.len());
    for &b in raw {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 生成严格符合 FreeDesktop Trash 规范的本地时间字符串 `YYYY-MM-DDThh:mm:ss`（P2-02）
pub(crate) fn format_freedesktop_deletion_date() -> String {
    let (year, month, day, hour, minute, second) = os_adapter::local_calendar_timestamp();
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}")
}

/// 核验并打开隔离/FreeDesktop 废纸篓根目录下的 `files/` 与 `info/` 钉住目录句柄
fn prepare_pinned_trash_subdirs(
    trash_root: &Path,
    auto_create_root: bool,
) -> std::io::Result<(PinnedDirectoryHandle, PathBuf, PathBuf)> {
    if trash_root.as_os_str().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "隔离废纸篓目录路径不能为空，已原样保留原文件",
        ));
    }

    if auto_create_root {
        std::fs::create_dir_all(trash_root)?;
    }

    let root_meta = std::fs::symlink_metadata(trash_root).map_err(|err| {
        std::io::Error::new(
            err.kind(),
            format!(
                "废纸篓目录 '{}' 不可用，已保留原文件: {err}",
                trash_root.display()
            ),
        )
    })?;
    let root_reparse = is_symlink_or_reparse_point(trash_root).map_err(|err| {
        std::io::Error::new(
            err.kind(),
            format!(
                "校验废纸篓目录 '{}' 符号链接属性失败，已保留原文件: {err}",
                trash_root.display()
            ),
        )
    })?;
    if root_meta.file_type().is_symlink() || !root_meta.file_type().is_dir() || root_reparse {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "废纸篓目标 '{}' 不是合法常规目录，已拒绝移动并保留原文件",
                trash_root.display()
            ),
        ));
    }

    let files_dir = trash_root.join("files");
    let info_dir = trash_root.join("info");
    for sub in [&files_dir, &info_dir] {
        match std::fs::symlink_metadata(sub) {
            Ok(meta) => {
                let sub_reparse = is_symlink_or_reparse_point(sub).map_err(|err| {
                    std::io::Error::new(
                        err.kind(),
                        format!(
                            "校验废纸篓子目录 '{}' 符号链接属性失败，已保留原文件: {err}",
                            sub.display()
                        ),
                    )
                })?;
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() || sub_reparse {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!(
                            "废纸篓子目录 '{}' 不是合法常规目录，已拒绝移动并保留原文件",
                            sub.display()
                        ),
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(sub).map_err(|create_err| {
                    std::io::Error::new(
                        create_err.kind(),
                        format!(
                            "创建废纸篓子目录 '{}' 失败，已保留原文件: {create_err}",
                            sub.display()
                        ),
                    )
                })?;
            }
            Err(err) => return Err(err),
        }
    }

    let pinned_files_dir = open_pinned_directory_nofollow(&files_dir)?;
    Ok((pinned_files_dir, files_dir, info_dir))
}

/// 基于已钉住父目录句柄将直接子项原子无覆盖移入指定隔离/FreeDesktop 废纸篓目录（全程 dir-fd 相对操作，绝不按路径重解析源父目录，P0-05）
#[allow(clippy::too_many_arguments)]
pub(crate) fn move_pinned_child_to_isolated_trash_dir_with_barrier<FBeforeMove>(
    pinned_parent: &PinnedDirectoryHandle,
    child_name: &OsStr,
    expected_child_identity: FileIdentity,
    expect_dir: bool,
    expect_symlink: bool,
    display_src_path: &Path,
    trash_root: &Path,
    auto_create_root: bool,
    before_move_commit: FBeforeMove,
) -> TrashMoveDisposition
where
    FBeforeMove: FnOnce() -> std::io::Result<()>,
{
    let (pinned_files_dir, files_dir, info_dir) =
        match prepare_pinned_trash_subdirs(trash_root, auto_create_root) {
            Ok(v) => v,
            Err(err) => return TrashMoveDisposition::ConfirmedNotMoved(err),
        };

    let base_name = child_name.to_string_lossy().into_owned();
    let safe_base = if !base_name.is_empty() && base_name != "." && base_name != ".." {
        base_name
    } else {
        "item".to_string()
    };

    let pid = std::process::id();
    let mut last_exists_err: Option<std::io::Error> = None;
    let mut barrier_opt = Some(before_move_commit);

    for attempt in 0..64u32 {
        let candidate_name = if attempt == 0 {
            safe_base.clone()
        } else {
            let seq = ISOLATED_TRASH_SEQ.fetch_add(1, Ordering::Relaxed);
            format!("{safe_base}-{pid}-{seq}")
        };
        let dst_path = files_dir.join(&candidate_name);
        let info_path = info_dir.join(format!("{candidate_name}.trashinfo"));

        let mut info_file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&info_path)
        {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                last_exists_err = Some(err);
                continue;
            }
            Err(err) => {
                return TrashMoveDisposition::ConfirmedNotMoved(std::io::Error::new(
                    err.kind(),
                    format!("写入废纸篓恢复元数据失败，已保留原文件: {err}"),
                ));
            }
        };

        let encoded_src = percent_encode_trash_path(display_src_path.as_os_str().as_encoded_bytes());
        let deletion_date = format_freedesktop_deletion_date();
        let metadata_body =
            format!("[Trash Info]\nPath={encoded_src}\nDeletionDate={deletion_date}\n");
        if let Err(err) = std::io::Write::write_all(&mut info_file, metadata_body.as_bytes()) {
            drop(info_file);
            let _ = std::fs::remove_file(&info_path);
            return TrashMoveDisposition::ConfirmedNotMoved(std::io::Error::new(
                err.kind(),
                format!("写入废纸篓恢复元数据内容失败，已保留原文件: {err}"),
            ));
        }
        drop(info_file);

        let barrier_fn = barrier_opt.take();
        let move_res = pinned_parent.rename_verified_child_to_pinned_dir_no_replace_with_barrier(
            child_name,
            expected_child_identity,
            expect_dir,
            expect_symlink,
            &pinned_files_dir,
            OsStr::new(&candidate_name),
            move || {
                if let Some(f) = barrier_fn {
                    f()
                } else {
                    Ok(())
                }
            },
        );

        match move_res {
            Ok(()) => {
                return TrashMoveDisposition::ConfirmedRecycled(TrashMoveOutcome {
                    trashed_path: Some(dst_path),
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = std::fs::remove_file(&info_path);
                last_exists_err = Some(err);
                continue;
            }
            Err(err) => {
                let _ = std::fs::remove_file(&info_path);
                return TrashMoveDisposition::ConfirmedNotMoved(std::io::Error::new(
                    err.kind(),
                    format!(
                        "基于已钉住目录句柄移入废纸篓失败（已确认原文件 '{}' 未移动，未执行永久删除）: {err}",
                        display_src_path.display()
                    ),
                ));
            }
        }
    }

    TrashMoveDisposition::ConfirmedNotMoved(last_exists_err.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "在废纸篓目录中分配不冲突文件名失败，已原样保留原文件",
        )
    }))
}

/// 将源路径原子无覆盖移入指定隔离废纸篓目录（兼容独立路径入口；写入 `.trashinfo` 并保持失败无损）
pub(crate) fn move_path_to_isolated_trash_dir(
    src_path: &Path,
    trash_root: &Path,
    auto_create_root: bool,
) -> std::io::Result<TrashMoveOutcome> {
    let parent = src_path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "待移入废纸篓的路径缺少父目录",
        )
    })?;
    let child_name = src_path.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "待移入废纸篓的路径缺少文件名",
        )
    })?;
    let meta = std::fs::symlink_metadata(src_path)?;
    let is_reparse = is_symlink_or_reparse_point(src_path)?;
    let expect_symlink = meta.file_type().is_symlink() || is_reparse;
    let expect_dir = !expect_symlink && meta.file_type().is_dir();
    let expected_id = symlink_file_identity(src_path)?;
    let pinned_parent = open_pinned_directory_nofollow(parent)?;

    match move_pinned_child_to_isolated_trash_dir_with_barrier(
        &pinned_parent,
        child_name,
        expected_id,
        expect_dir,
        expect_symlink,
        src_path,
        trash_root,
        auto_create_root,
        || Ok(()),
    ) {
        TrashMoveDisposition::ConfirmedRecycled(outcome) => Ok(outcome),
        TrashMoveDisposition::ConfirmedNotMoved(err) => Err(err),
        TrashMoveDisposition::Uncertain { error, .. } => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freedesktop_deletion_date_matches_iso_local_timestamp_spec() {
        let ts = format_freedesktop_deletion_date();
        assert_eq!(ts.len(), 19, "timestamp must be YYYY-MM-DDThh:mm:ss: {ts}");
        let bytes = ts.as_bytes();
        assert_eq!(bytes[4], b'-');
        assert_eq!(bytes[7], b'-');
        assert_eq!(bytes[10], b'T');
        assert_eq!(bytes[13], b':');
        assert_eq!(bytes[16], b':');
        for idx in [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18] {
            assert!(
                bytes[idx].is_ascii_digit(),
                "non-digit at {idx} in timestamp '{ts}'"
            );
        }
        let year: i32 = ts[0..4].parse().expect("year");
        let month: u32 = ts[5..7].parse().expect("month");
        let day: u32 = ts[8..10].parse().expect("day");
        let hour: u32 = ts[11..13].parse().expect("hour");
        let minute: u32 = ts[14..16].parse().expect("minute");
        let second: u32 = ts[17..19].parse().expect("second");
        assert!((1970..=9999).contains(&year));
        assert!((1..=12).contains(&month));
        assert!((1..=31).contains(&day));
        assert!(hour <= 23);
        assert!(minute <= 59);
        assert!(second <= 59);
    }

    #[test]
    fn windows_recycle_receipt_disposition_distinguishes_confirmed_not_moved_and_uncertain() {
        let recycled_loc = PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21\$R001.txt");
        let base_ok = WindowsRecycleReceipt {
            perform_hr: 0,
            aborted_query_hr: 0,
            any_operations_aborted: false,
            vetoed_non_recycle_delete: false,
            post_delete_count: 1,
            post_delete_hr: Some(0),
            recycled_item_confirmed: true,
            recycled_path: Some(recycled_loc.clone()),
        };

        // 1. 完整无异常 -> ConfirmedRecycled
        match evaluate_windows_recycle_receipt_disposition(&base_ok) {
            TrashMoveDisposition::ConfirmedRecycled(outcome) => {
                assert_eq!(outcome.trashed_path, Some(recycled_loc.clone()));
            }
            other => panic!("expected ConfirmedRecycled, got {other:?}"),
        }

        // 2. PreDeleteItem 执行前否决且未触发 PostDeleteItem -> ConfirmedNotMoved
        let mut vetoed = base_ok.clone();
        vetoed.vetoed_non_recycle_delete = true;
        vetoed.post_delete_count = 0;
        vetoed.post_delete_hr = None;
        vetoed.recycled_item_confirmed = false;
        vetoed.recycled_path = None;
        assert!(matches!(
            evaluate_windows_recycle_receipt_disposition(&vetoed),
            TrashMoveDisposition::ConfirmedNotMoved(_)
        ));

        // 3. P1-N04 核心场景：已收到成功 PostDeleteItem 回执及恢复位置，但 GetAnyOperationsAborted 失败
        //    必须判为 Uncertain，完整保留 confirmed_recycled_receipt=true 与 trashed_path，且禁止声称“原文件已保留”
        let mut bad_query_after_ok = base_ok.clone();
        bad_query_after_ok.aborted_query_hr = -2_147_467_259; // E_FAIL
        match evaluate_windows_recycle_receipt_disposition(&bad_query_after_ok) {
            TrashMoveDisposition::Uncertain {
                confirmed_recycled_receipt,
                trashed_path,
                error,
            } => {
                assert!(confirmed_recycled_receipt);
                assert_eq!(trashed_path, Some(recycled_loc.clone()));
                let msg = error.to_string();
                assert!(
                    !msg.contains("原文件已保留") && !msg.contains("未移动"),
                    "uncertain disposition must never claim source file stayed intact: {msg}"
                );
            }
            other => panic!("expected Uncertain preserving receipt, got {other:?}"),
        }

        // 4. PostDeleteItem 成功但 PerformOperations 返回错误 -> Uncertain 且保留恢复位置
        let mut bad_perform_after_ok = base_ok.clone();
        bad_perform_after_ok.perform_hr = -2_147_467_259;
        match evaluate_windows_recycle_receipt_disposition(&bad_perform_after_ok) {
            TrashMoveDisposition::Uncertain {
                confirmed_recycled_receipt,
                trashed_path,
                error,
            } => {
                assert!(confirmed_recycled_receipt);
                assert_eq!(trashed_path, Some(recycled_loc));
                assert!(!error.to_string().contains("原文件已保留"));
            }
            other => panic!("expected Uncertain, got {other:?}"),
        }

        // 5. PostDeleteItem 返回成功但 psiNewlyCreated == NULL（未确认回收项）-> Uncertain，绝不声称原文件已保留
        let mut unconfirmed = base_ok.clone();
        unconfirmed.recycled_item_confirmed = false;
        unconfirmed.recycled_path = None;
        match evaluate_windows_recycle_receipt_disposition(&unconfirmed) {
            TrashMoveDisposition::Uncertain {
                confirmed_recycled_receipt,
                error,
                ..
            } => {
                assert!(!confirmed_recycled_receipt);
                assert!(!error.to_string().contains("原文件已保留"));
            }
            other => panic!("expected Uncertain for null psiNewlyCreated, got {other:?}"),
        }

        // 6. PostDeleteItem 明确返回错误 HRESULT 且无回收项 -> ConfirmedNotMoved
        let mut failed_cb = base_ok;
        failed_cb.post_delete_hr = Some(-2_147_024_891); // E_ACCESSDENIED
        failed_cb.recycled_item_confirmed = false;
        failed_cb.recycled_path = None;
        assert!(matches!(
            evaluate_windows_recycle_receipt_disposition(&failed_cb),
            TrashMoveDisposition::ConfirmedNotMoved(_)
        ));
    }
}
