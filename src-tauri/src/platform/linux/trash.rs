//! Linux FreeDesktop Trash 规范实现与本地日历时间戳获取（原子无覆盖移动并写入标准 `YYYY-MM-DDThh:mm:ss` `.trashinfo`，失败绝不永久删除）

use super::super::trash::{
    move_path_to_isolated_trash_dir, move_pinned_child_to_isolated_trash_dir_with_barrier,
    TrashMoveDisposition, TrashMoveOutcome,
};
use super::super::{FileIdentity, PinnedDirectoryHandle};
use std::ffi::{c_char, c_int, c_long, OsStr};
use std::path::{Path, PathBuf};

/// Linux glibc/musl `<time.h>` `struct tm` 精确 ABI 布局
#[repr(C)]
struct LinuxTm {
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
    fn localtime_r(timep: *const c_long, result: *mut LinuxTm) -> *mut LinuxTm;
}

/// 返回本地日历时间 `(year, month, day, hour, minute, second)`，供 FreeDesktop `.trashinfo` 规范使用（P2-02）
pub(crate) fn local_calendar_timestamp() -> (i32, u32, u32, u32, u32, u32) {
    // SAFETY: `now` 与 `tm` 均为有效栈变量，POSIX `time` / `localtime_r` 线程安全
    unsafe {
        let mut now: c_long = 0;
        let _ = time(&mut now);
        let mut tm: LinuxTm = std::mem::zeroed();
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

/// 按 FreeDesktop Trash 规范解析当前用户的系统废纸篓目录（`$XDG_DATA_HOME/Trash` 或 `$HOME/.local/share/Trash`，保留合法尾空格路径）
fn resolve_freedesktop_trash_dir() -> std::io::Result<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        let s = xdg.to_string_lossy();
        if !s.trim().is_empty() {
            return Ok(PathBuf::from(xdg).join("Trash"));
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let s = home.to_string_lossy();
        if !s.trim().is_empty() {
            return Ok(PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("Trash"));
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "无法解析 Linux 用户废纸篓目录（未设置 XDG_DATA_HOME 与 HOME），已原样保留原文件",
    ))
}

/// 将目标条目按 FreeDesktop Trash 规范原子移入用户废纸篓（跨卷或不可写时直接失败并保留原文件）
pub(crate) fn move_path_to_system_trash(path: &Path) -> std::io::Result<TrashMoveOutcome> {
    let trash_dir = resolve_freedesktop_trash_dir()?;
    move_path_to_isolated_trash_dir(path, &trash_dir, true)
}

/// 基于已钉住父目录句柄将直接子项原子无覆盖移入 Linux FreeDesktop 用户废纸篓（全程 dir-fd `renameat2(RENAME_NOREPLACE)`，P0-05）
#[allow(clippy::too_many_arguments)]
pub(crate) fn move_pinned_child_to_system_trash_with_barrier<FBeforeMove>(
    pinned_parent: &PinnedDirectoryHandle,
    child_name: &OsStr,
    expected_child_identity: FileIdentity,
    expect_dir: bool,
    expect_symlink: bool,
    display_src_path: &Path,
    before_move_commit: FBeforeMove,
) -> TrashMoveDisposition
where
    FBeforeMove: FnOnce() -> std::io::Result<()>,
{
    let trash_dir = match resolve_freedesktop_trash_dir() {
        Ok(dir) => dir,
        Err(err) => return TrashMoveDisposition::ConfirmedNotMoved(err),
    };
    move_pinned_child_to_isolated_trash_dir_with_barrier(
        pinned_parent,
        child_name,
        expected_child_identity,
        expect_dir,
        expect_symlink,
        display_src_path,
        &trash_dir,
        true,
        before_move_commit,
    )
}
