//! macOS 原生系统废纸篓实现与本地日历时间戳获取：基于 Foundation `NSFileManager.trashItemAtURL:resultingItemURL:error:`（零外部依赖、适配 ARM64/x86_64 Objective-C `BOOL` ABI、失败绝不永久删除）

use super::super::trash::{TrashMoveDisposition, TrashMoveOutcome};
use super::super::{FileIdentity, PinnedDirectoryHandle};
use std::ffi::{c_char, c_int, c_long, c_schar, c_void, CStr, CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

type Object = *mut c_void;

/// Objective-C `BOOL` 在 macOS x86_64 上为 `signed char`，在 ARM64 上为 `bool`（同占 1 字节低 8 位）；
/// 统一使用 `c_schar` 传 `0`/`1` 并以 `!= 0` 判定返回值，彻底规避跨架构 Rust `bool` 非 0/1 ABI 风险（P2-01）。
type ObjcBool = c_schar;

#[link(name = "Foundation", kind = "framework")]
extern "C" {}

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Object;
    fn sel_registerName(name: *const c_char) -> Object;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> Object;
    fn objc_autoreleasePoolPop(pool: Object);
}

/// Darwin `<time.h>` `struct tm` 精确 ABI 布局（64 位 ARM64/x86_64 固定 56 字节）
#[repr(C)]
struct DarwinTm {
    tm_sec: c_int,
    tm_min: c_int,
    tm_hour: c_int,
    tm_mday: c_int,
    tm_mon: c_int,
    tm_year: c_int,
    tm_wday: c_int,
    tm_yday: c_int,
    tm_isdst: c_int,
    tm_gmtoff: c_long,
    tm_zone: *const c_char,
}

extern "C" {
    fn time(tloc: *mut c_long) -> c_long;
    fn localtime_r(timep: *const c_long, result: *mut DarwinTm) -> *mut DarwinTm;
}

/// 返回本地日历时间 `(year, month, day, hour, minute, second)`，供 FreeDesktop `.trashinfo` 规范使用（P2-02）
pub(crate) fn local_calendar_timestamp() -> (i32, u32, u32, u32, u32, u32) {
    // SAFETY: `now` 与 `tm` 均为有效栈变量，Darwin `time` / `localtime_r` 线程安全
    unsafe {
        let mut now: c_long = 0;
        let _ = time(&mut now);
        let mut tm: DarwinTm = std::mem::zeroed();
        if !localtime_r(&now, &mut tm).is_null() {
            let year = tm.tm_year.saturating_add(1900);
            let month = (tm.tm_mon + 1).clamp(1, 12) as u32;
            let day = tm.tm_mday.clamp(1, 31) as u32;
            let hour = tm.tm_hour.clamp(0, 23) as u32;
            let minute = tm.tm_min.clamp(0, 59) as u32;
            let second = tm.tm_sec.clamp(0, 59) as u32;
            return (year, month, day, hour, minute, second);
        }
    }
    (1970, 1, 1, 0, 0, 0)
}

struct AutoreleasePoolGuard(Object);

impl Drop for AutoreleasePoolGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: 成对释放本次 `objc_autoreleasePoolPush` 创建的自动释放池
            unsafe {
                objc_autoreleasePoolPop(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

/// 构造 macOS Foundation `trashItemAtURL` 底层失败错误（P1-R4-11）：
/// 仅客观描述 Foundation 调用失败，绝不提前承诺“已原样保留原文件”；
/// 只有后续原位身份核验成功进入 `ConfirmedNotMoved` 时才允许向用户保证原文件已保留。
fn format_macos_foundation_trash_error(detail: &str) -> std::io::Error {
    std::io::Error::other(format!(
        "macOS Foundation trashItemAtURL 调用失败: {detail}"
    ))
}

/// 将指定文件、目录或符号链接（仅移走链接本身，不跟随链接目标）移入 macOS 系统废纸篓
pub(crate) fn move_path_to_system_trash(path: &Path) -> std::io::Result<TrashMoveOutcome> {
    let meta = std::fs::symlink_metadata(path)?;
    // 对符号链接传 isDirectory = 0，确保 Foundation 仅操作符号链接本身而不跟随目标
    let is_dir: ObjcBool = if !meta.file_type().is_symlink() && meta.file_type().is_dir() {
        1
    } else {
        0
    };

    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "待移入废纸篓的路径包含非法 NUL 字节",
        )
    })?;

    // SAFETY: 全部 Objective-C 消息在独立 autorelease pool 内按精确标量/指针 C ABI 签名调用；
    // `BOOL` 统一使用 `ObjcBool`（`c_schar`）兼容 ARM64 与 Intel x86_64；
    // `NSFileManager.defaultManager.trashItemAtURL:resultingItemURL:error:` 线程安全且失败时保留原文件。
    unsafe {
        let _pool = AutoreleasePoolGuard(objc_autoreleasePoolPush());

        let send_obj: unsafe extern "C" fn(Object, Object) -> Object =
            std::mem::transmute(objc_msgSend as *const ());
        let send_fs_url: unsafe extern "C" fn(
            Object,
            Object,
            *const c_char,
            ObjcBool,
            Object,
        ) -> Object = std::mem::transmute(objc_msgSend as *const ());
        let send_trash: unsafe extern "C" fn(
            Object,
            Object,
            Object,
            *mut Object,
            *mut Object,
        ) -> ObjcBool = std::mem::transmute(objc_msgSend as *const ());
        let send_cstr: unsafe extern "C" fn(Object, Object) -> *const c_char =
            std::mem::transmute(objc_msgSend as *const ());

        let url_cls = objc_getClass(c"NSURL".as_ptr());
        let fm_cls = objc_getClass(c"NSFileManager".as_ptr());
        if url_cls.is_null() || fm_cls.is_null() {
            return Err(std::io::Error::other(
                "无法加载 macOS Foundation NSFileManager/NSURL 类",
            ));
        }

        let target_url = send_fs_url(
            url_cls,
            sel_registerName(
                c"fileURLWithFileSystemRepresentation:isDirectory:relativeToURL:".as_ptr(),
            ),
            c_path.as_ptr(),
            is_dir,
            std::ptr::null_mut(),
        );
        if target_url.is_null() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("无法为路径 '{}' 构造 macOS 文件 URL", path.display()),
            ));
        }

        let file_manager = send_obj(fm_cls, sel_registerName(c"defaultManager".as_ptr()));
        if file_manager.is_null() {
            return Err(std::io::Error::other(
                "无法获取 macOS NSFileManager.defaultManager",
            ));
        }

        let mut resulting_url: Object = std::ptr::null_mut();
        let mut ns_error: Object = std::ptr::null_mut();
        let ok = send_trash(
            file_manager,
            sel_registerName(c"trashItemAtURL:resultingItemURL:error:".as_ptr()),
            target_url,
            &mut resulting_url,
            &mut ns_error,
        );

        if ok == 0 {
            let detail = if !ns_error.is_null() {
                let desc = send_obj(ns_error, sel_registerName(c"localizedDescription".as_ptr()));
                if !desc.is_null() {
                    let ptr = send_cstr(desc, sel_registerName(c"UTF8String".as_ptr()));
                    if !ptr.is_null() {
                        CStr::from_ptr(ptr).to_string_lossy().into_owned()
                    } else {
                        "未知 Foundation 错误".to_string()
                    }
                } else {
                    "未知 Foundation 错误".to_string()
                }
            } else {
                "系统废纸篓拒绝了该移动操作".to_string()
            };
            // P1-R4-11：底层错误只客观描述 Foundation 失败原因，绝不提前承诺“已原样保留原文件”；
            // 仅在后续原位身份核验成功进入 ConfirmedNotMoved 时才允许对用户承诺原文件已保留。
            return Err(format_macos_foundation_trash_error(&detail));
        }

        let trashed_path = if !resulting_url.is_null() {
            let fs_rep = send_cstr(
                resulting_url,
                sel_registerName(c"fileSystemRepresentation".as_ptr()),
            );
            if !fs_rep.is_null() {
                let raw_bytes = CStr::from_ptr(fs_rep).to_bytes();
                Some(PathBuf::from(std::ffi::OsStr::from_bytes(raw_bytes)))
            } else {
                None
            }
        } else {
            None
        };

        Ok(TrashMoveOutcome { trashed_path })
    }
}

/// 基于已钉住父目录句柄核验父目录与叶节点身份后，直接委托原生废纸篓移动函数执行回收（P0-R3-01 / P0-05）：
/// - 绝不经由系统临时目录中转（消除 `ExclusiveTempDir` 析构 `remove_dir_all` 误删用户文件风险，并原生支持跨卷/外置磁盘废纸篓）；
/// - 调用前后基于已钉住父目录句柄与 `dir_fd` 相对 stat 核对父目录身份及叶节点身份，不一致则 fail-closed 拒绝并保留原文件；
/// - 移动失败时绝不永久删除、绝不递归清理任何包含用户文件的目录，并按原节点是否仍完整存在于原位如实区分 `ConfirmedNotMoved` 与 `Uncertain`。
#[allow(clippy::too_many_arguments)]
pub(crate) fn move_pinned_child_to_system_trash_with_mover<FBeforeMove, FMover>(
    pinned_parent: &PinnedDirectoryHandle,
    child_name: &OsStr,
    expected_child_identity: FileIdentity,
    expect_dir: bool,
    expect_symlink: bool,
    before_move_commit: FBeforeMove,
    mover: FMover,
) -> TrashMoveDisposition
where
    FBeforeMove: FnOnce() -> std::io::Result<()>,
    FMover: FnOnce(&Path) -> std::io::Result<TrashMoveOutcome>,
{
    // 1. 屏障前核对已钉住父目录身份与 dir_fd 相对叶节点身份
    if let Err(err) = pinned_parent.verify_pinned_child_identity_nofollow(
        child_name,
        expected_child_identity,
        expect_dir,
        expect_symlink,
    ) {
        return TrashMoveDisposition::ConfirmedNotMoved(std::io::Error::new(
            err.kind(),
            format!("移入 macOS 系统废纸篓前核验父目录或目标身份失败，已按 fail-closed 拒绝并保留原文件: {err}"),
        ));
    }

    // 2. 触发取消/会话/父目录替换测试屏障
    if let Err(err) = before_move_commit() {
        return TrashMoveDisposition::ConfirmedNotMoved(err);
    }

    // 3. 屏障后紧邻原生回收调用前再次核对父目录路径身份与 dir_fd 相对叶节点身份（保留 P0-05 父目录保护）
    if let Err(err) = pinned_parent.verify_pinned_child_identity_nofollow(
        child_name,
        expected_child_identity,
        expect_dir,
        expect_symlink,
    ) {
        return TrashMoveDisposition::ConfirmedNotMoved(std::io::Error::new(
            err.kind(),
            format!("移入 macOS 系统废纸篓提交前检测到父目录或目标身份漂移，已按 fail-closed 拒绝并保留原文件: {err}"),
        ));
    }

    // 4. 直接对原路径调用原生回收接口（跨卷/外置磁盘原生进入其所在卷废纸篓；失败绝不删除任何目录）
    let target_path = pinned_parent.path().join(child_name);
    match mover(&target_path) {
        Ok(outcome) => TrashMoveDisposition::ConfirmedRecycled(outcome),
        Err(trash_err) => {
            // 核实原节点是否仍在已钉住父目录下且身份未变，如实返回三态结果；
            // P1-R4-11：仅当原位身份复核成功进入 ConfirmedNotMoved 时才向用户保证原文件已原样保留。
            if pinned_parent
                .verify_pinned_child_identity_nofollow(
                    child_name,
                    expected_child_identity,
                    expect_dir,
                    expect_symlink,
                )
                .is_ok()
            {
                TrashMoveDisposition::ConfirmedNotMoved(std::io::Error::new(
                    trash_err.kind(),
                    format!(
                        "移入 macOS 系统废纸篓失败（已核实原文件仍原样保留在原位，未执行永久删除）: {trash_err}"
                    ),
                ))
            } else {
                TrashMoveDisposition::Uncertain {
                    confirmed_recycled_receipt: false,
                    trashed_path: None,
                    error: std::io::Error::other(format!(
                        "移入 macOS 系统废纸篓返回错误且未能确认原目标 '{}' 是否仍在原位，结果不确定，请检查原路径与废纸篓: {trash_err}",
                        target_path.display()
                    )),
                }
            }
        }
    }
}

/// 基于已钉住父目录句柄安全将子项直接移入 macOS 系统废纸篓（P0-R3-01 / P0-05）：
/// 核验父目录与叶节点身份后直接调用 `NSFileManager.trashItemAtURL:resultingItemURL:error:`，
/// 不创建任何可能递归清理用户文件的临时中转目录，原生支持外置磁盘等跨卷文件回收。
#[allow(clippy::too_many_arguments)]
pub(crate) fn move_pinned_child_to_system_trash_with_barrier<FBeforeMove>(
    pinned_parent: &PinnedDirectoryHandle,
    child_name: &OsStr,
    expected_child_identity: FileIdentity,
    expect_dir: bool,
    expect_symlink: bool,
    _display_src_path: &Path,
    before_move_commit: FBeforeMove,
) -> TrashMoveDisposition
where
    FBeforeMove: FnOnce() -> std::io::Result<()>,
{
    move_pinned_child_to_system_trash_with_mover(
        pinned_parent,
        child_name,
        expected_child_identity,
        expect_dir,
        expect_symlink,
        before_move_commit,
        move_path_to_system_trash,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{
        move_path_to_trash_with_target, open_pinned_directory_nofollow, symlink_file_identity,
        ExclusiveTempDir, TrashTarget,
    };
    use std::fs;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[test]
    fn macos_direct_trash_succeeds_into_isolated_target_without_staging_dir() {
        let work_dir = ExclusiveTempDir::new_or_panic("turret-macos-trash-ok-work");
        let isolated_trash = ExclusiveTempDir::new_or_panic("turret-macos-trash-ok-dst");
        let sub_dir = work_dir.path().join("sub");
        fs::create_dir(&sub_dir).expect("create sub");
        let target = sub_dir.join("hello.txt");
        fs::write(&target, b"macos direct trash payload\n").expect("write target");

        let id = symlink_file_identity(&target).expect("file identity");
        let pinned_parent = open_pinned_directory_nofollow(&sub_dir).expect("pin parent");
        let expected_dst = isolated_trash.path().to_path_buf();
        let mover_called_with = Arc::new(std::sync::Mutex::new(Option::<PathBuf>::None));
        let mover_called_c = Arc::clone(&mover_called_with);

        let disp = move_pinned_child_to_system_trash_with_mover(
            &pinned_parent,
            OsStr::new("hello.txt"),
            id,
            false,
            false,
            || Ok(()),
            move |direct_path| {
                *mover_called_c.lock().unwrap() = Some(direct_path.to_path_buf());
                move_path_to_trash_with_target(
                    direct_path,
                    &TrashTarget::IsolatedDir(expected_dst),
                )
            },
        );

        match disp {
            TrashMoveDisposition::ConfirmedRecycled(outcome) => {
                let trashed = outcome.trashed_path.expect("trashed path");
                assert_eq!(
                    fs::read(&trashed).expect("read trashed"),
                    b"macos direct trash payload\n"
                );
            }
            other => panic!("expected ConfirmedRecycled, got {other:?}"),
        }
        // 断言直接传给原生回收接口的是原始目标路径，而非临时中转目录路径
        let passed = mover_called_with.lock().unwrap().clone().expect("mover called");
        assert_eq!(passed, pinned_parent.path().join("hello.txt"));
        assert!(!target.exists());
    }

    #[test]
    fn macos_direct_trash_failure_preserves_source_and_never_deletes_user_file() {
        let work_dir = ExclusiveTempDir::new_or_panic("turret-macos-trash-fail-work");
        let target = work_dir.path().join("keep_me.txt");
        fs::write(&target, b"precious content\n").expect("write target");

        let id = symlink_file_identity(&target).expect("file identity");
        let pinned_parent = open_pinned_directory_nofollow(work_dir.path()).expect("pin parent");

        let disp = move_pinned_child_to_system_trash_with_mover(
            &pinned_parent,
            OsStr::new("keep_me.txt"),
            id,
            false,
            false,
            || Ok(()),
            |_direct_path| Err(std::io::Error::other("simulated NSFileManager refusal")),
        );

        assert!(matches!(disp, TrashMoveDisposition::ConfirmedNotMoved(_)));
        assert_eq!(
            fs::read(&target).expect("source file must remain intact"),
            b"precious content\n"
        );
    }

    #[test]
    fn macos_direct_trash_rejects_parent_symlink_swap_and_supports_cross_volume_receipt_and_uncertain()
    {
        // 1. 屏障期间父目录被替换为仓外符号链接 -> 第二次父目录身份核验 fail-closed 拒绝，绝不调用 mover
        let work_dir = ExclusiveTempDir::new_or_panic("turret-macos-trash-p005-work");
        let outside_dir = ExclusiveTempDir::new_or_panic("turret-macos-trash-p005-outside");
        let sub_dir = work_dir.path().join("sub");
        fs::create_dir(&sub_dir).expect("create sub");
        let target = sub_dir.join("victim.txt");
        fs::write(&target, b"in-repo\n").expect("write target");
        let outside_file = outside_dir.path().join("victim.txt");
        fs::write(&outside_file, b"OUTSIDE-PROTECTED\n").expect("write outside");

        let id = symlink_file_identity(&target).expect("file identity");
        let pinned_parent = open_pinned_directory_nofollow(&sub_dir).expect("pin parent");
        let sub_for_swap = sub_dir.clone();
        let outside_for_swap = outside_dir.path().to_path_buf();
        let mover_invoked = Arc::new(AtomicBool::new(false));
        let mover_invoked_c = Arc::clone(&mover_invoked);

        let disp_swap = move_pinned_child_to_system_trash_with_mover(
            &pinned_parent,
            OsStr::new("victim.txt"),
            id,
            false,
            false,
            move || {
                fs::remove_dir_all(&sub_for_swap).expect("remove sub");
                std::os::unix::fs::symlink(&outside_for_swap, &sub_for_swap)
                    .expect("symlink sub -> outside");
                Ok(())
            },
            move |_path| {
                mover_invoked_c.store(true, Ordering::SeqCst);
                Ok(TrashMoveOutcome { trashed_path: None })
            },
        );
        assert!(matches!(disp_swap, TrashMoveDisposition::ConfirmedNotMoved(_)));
        assert!(
            !mover_invoked.load(Ordering::SeqCst),
            "mover must NEVER be called once parent directory identity drifted"
        );
        assert_eq!(
            fs::read(&outside_file).expect("outside file intact"),
            b"OUTSIDE-PROTECTED\n"
        );

        // 2. 跨卷外置磁盘回收逻辑分支：mover 直接返回外置卷 .Trashes 路径，无 EXDEV 失败
        let ext_work = ExclusiveTempDir::new_or_panic("turret-macos-trash-xvol");
        let ext_file = ext_work.path().join("disk_file.txt");
        fs::write(&ext_file, b"external volume data\n").expect("write ext_file");
        let ext_id = symlink_file_identity(&ext_file).expect("ext_id");
        let pinned_ext = open_pinned_directory_nofollow(ext_work.path()).expect("pin ext");
        let simulated_volume_trash = PathBuf::from("/Volumes/ExternalDisk/.Trashes/501/disk_file.txt");
        let expected_receipt = simulated_volume_trash.clone();
        let disp_xvol = move_pinned_child_to_system_trash_with_mover(
            &pinned_ext,
            OsStr::new("disk_file.txt"),
            ext_id,
            false,
            false,
            || Ok(()),
            move |_path| {
                Ok(TrashMoveOutcome {
                    trashed_path: Some(expected_receipt),
                })
            },
        );
        match disp_xvol {
            TrashMoveDisposition::ConfirmedRecycled(outcome) => {
                assert_eq!(outcome.trashed_path, Some(simulated_volume_trash));
            }
            other => panic!("expected ConfirmedRecycled for cross-volume receipt, got {other:?}"),
        }

        // 3. 移动失败且原文件已不在原位 -> 必须如实报告 Uncertain，禁止声称原文件已保留（P1-R4-11）
        let unc_work = ExclusiveTempDir::new_or_panic("turret-macos-trash-unc");
        let unc_file = unc_work.path().join("vanished.txt");
        fs::write(&unc_file, b"vanished during trash\n").expect("write unc_file");
        let unc_id = symlink_file_identity(&unc_file).expect("unc_id");
        let pinned_unc = open_pinned_directory_nofollow(unc_work.path()).expect("pin unc");
        let disp_unc = move_pinned_child_to_system_trash_with_mover(
            &pinned_unc,
            OsStr::new("vanished.txt"),
            unc_id,
            false,
            false,
            || Ok(()),
            |direct_path| {
                // 模拟底层 Foundation 框架移走文件后却返回错误
                let _ = fs::remove_file(direct_path);
                Err(format_macos_foundation_trash_error(
                    "simulated post-move foundation error",
                ))
            },
        );
        match disp_unc {
            TrashMoveDisposition::Uncertain {
                confirmed_recycled_receipt: false,
                trashed_path: None,
                error,
            } => {
                let msg = error.to_string();
                assert!(
                    !msg.contains("已原样保留")
                        && !msg.contains("原样保留")
                        && !msg.contains("已保留原文件"),
                    "Uncertain receipt MUST NOT claim original file is preserved, got: {msg}"
                );
                assert!(
                    msg.contains("未能确认") || msg.contains("不确定"),
                    "Uncertain receipt should state uncertain status, got: {msg}"
                );
            }
            other => panic!("expected Uncertain without preserved claim, got {other:?}"),
        }
    }

    #[test]
    fn macos_p1_r4_11_uncertain_omits_preserved_guarantee_and_confirmed_not_moved_includes_it() {
        let base_err = format_macos_foundation_trash_error("The operation couldn't be completed");
        let base_msg = base_err.to_string();
        assert!(
            !base_msg.contains("已原样保留")
                && !base_msg.contains("原样保留")
                && !base_msg.contains("已保留原文件"),
            "underlying Foundation error must not promise preservation: {base_msg}"
        );

        // A. 原文件确仍在原位 -> ConfirmedNotMoved，允许明确告知原文件已原样保留
        let work_ok = ExclusiveTempDir::new_or_panic("turret-macos-r5-p1-11-ok");
        let keep_file = work_ok.path().join("keep.txt");
        fs::write(&keep_file, b"keep-body\n").expect("write keep");
        let keep_id = symlink_file_identity(&keep_file).expect("keep id");
        let pinned_ok = open_pinned_directory_nofollow(work_ok.path()).expect("pin ok");
        let disp_ok = move_pinned_child_to_system_trash_with_mover(
            &pinned_ok,
            OsStr::new("keep.txt"),
            keep_id,
            false,
            false,
            || Ok(()),
            |_| Err(format_macos_foundation_trash_error("permission denied")),
        );
        match disp_ok {
            TrashMoveDisposition::ConfirmedNotMoved(err) => {
                let msg = err.to_string();
                assert!(
                    msg.contains("已核实原文件仍原样保留在原位"),
                    "ConfirmedNotMoved should guarantee preservation, got: {msg}"
                );
            }
            other => panic!("expected ConfirmedNotMoved, got {other:?}"),
        }

        // B. 原位核验因目录身份漂移或文件消失失败 -> Uncertain，绝不能出现“已原样保留”矛盾文案
        let work_unc = ExclusiveTempDir::new_or_panic("turret-macos-r5-p1-11-unc");
        let unc_file = work_unc.path().join("unc.txt");
        fs::write(&unc_file, b"unc-body\n").expect("write unc");
        let unc_id = symlink_file_identity(&unc_file).expect("unc id");
        let pinned_unc = open_pinned_directory_nofollow(work_unc.path()).expect("pin unc");
        let disp_unc = move_pinned_child_to_system_trash_with_mover(
            &pinned_unc,
            OsStr::new("unc.txt"),
            unc_id,
            false,
            false,
            || Ok(()),
            |p| {
                let _ = fs::remove_file(p);
                Err(format_macos_foundation_trash_error("I/O error after move"))
            },
        );
        match disp_unc {
            TrashMoveDisposition::Uncertain { error, .. } => {
                let msg = error.to_string();
                assert!(
                    !msg.contains("已原样保留")
                        && !msg.contains("原样保留")
                        && !msg.contains("已保留原文件"),
                    "Uncertain MUST NOT contain contradictory preservation promise, got: {msg}"
                );
                assert!(
                    msg.contains("未能确认") && msg.contains("不确定"),
                    "Uncertain must report uncertain state, got: {msg}"
                );
            }
            other => panic!("expected Uncertain, got {other:?}"),
        }
    }
}
