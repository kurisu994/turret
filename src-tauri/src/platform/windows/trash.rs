//! Windows 原生回收站实现与本地日历时间获取：基于 COM `IFileOperation` + `FOFX_RECYCLEONDELETE` + `IFileOperationProgressSink` 执行前否决与逐项回执核验（P1-06 / P2-02）

use super::super::text_path::normalize_windows_editor_target_path;
use super::super::trash::{
    evaluate_windows_recycle_receipt_disposition, TrashMoveDisposition, TrashMoveOutcome,
    WindowsRecycleReceipt,
};
use super::super::{FileIdentity, PinnedDirectoryHandle};
use super::file_identity::{is_symlink_or_reparse_point, symlink_file_identity};
use std::ffi::{c_void, OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

const COINIT_APARTMENTTHREADED: u32 = 0x2;
const CLSCTX_ALL: u32 = 0x17;
const S_OK: i32 = 0;
const S_FALSE: i32 = 1;
const E_NOINTERFACE: i32 = 0x8000_4002_u32 as i32;
const E_POINTER: i32 = 0x8000_4003_u32 as i32;
const E_ABORT: i32 = 0x8000_4004_u32 as i32;

// `Shellapi.h` / `ShObjIdl_core.h` 标志位：静默无弹窗 + 必须回收 + 无法回收时强制报错绝不永久删除
const FOF_SILENT: u32 = 0x0004;
const FOF_NOCONFIRMATION: u32 = 0x0010;
const FOF_ALLOWUNDO: u32 = 0x0040;
const FOF_NOCONFIRMMKDIR: u32 = 0x0200;
const FOF_NOERRORUI: u32 = 0x0400;
const FOFX_RECYCLEONDELETE: u32 = 0x0008_0000;
const FOFX_ADDUNDORECORD: u32 = 0x2000_0000;
const RECYCLE_ONLY_FLAGS: u32 = FOF_SILENT
    | FOF_NOCONFIRMATION
    | FOF_NOCONFIRMMKDIR
    | FOF_NOERRORUI
    | FOF_ALLOWUNDO
    | FOFX_RECYCLEONDELETE
    | FOFX_ADDUNDORECORD;

/// `TRANSFER_SOURCE_FLAGS::TSF_DELETE_RECYCLE_IF_POSSIBLE`（`ShObjIdl_core.h`）
const TSF_DELETE_RECYCLE_IF_POSSIBLE: u32 = 0x0080;

/// `SIGDN::SIGDN_FILESYSPATH`（`ShObjIdl_core.h`）
const SIGDN_FILESYSPATH: i32 = 0x8005_8000_u32 as i32;

#[repr(C)]
#[derive(PartialEq, Eq)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

/// `{00000000-0000-0000-C000-000000000046}`
const IID_IUNKNOWN: Guid = Guid {
    data1: 0x0000_0000,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

/// `{3AD05575-8857-4850-9277-11B85BDB8E09}`
const CLSID_FILE_OPERATION: Guid = Guid {
    data1: 0x3AD0_5575,
    data2: 0x8857,
    data3: 0x4850,
    data4: [0x92, 0x77, 0x11, 0xB8, 0x5B, 0xDB, 0x8E, 0x09],
};

/// `{947AAB5F-0A5C-4C13-B4D6-4BF7836FC9F8}`
const IID_IFILE_OPERATION: Guid = Guid {
    data1: 0x947A_AB5F,
    data2: 0x0A5C,
    data3: 0x4C13,
    data4: [0xB4, 0xD6, 0x4B, 0xF7, 0x83, 0x6F, 0xC9, 0xF8],
};

/// `{43826D1E-E718-42EE-BC55-A1E261C37BFE}`
const IID_ISHELL_ITEM: Guid = Guid {
    data1: 0x4382_6D1E,
    data2: 0xE718,
    data3: 0x42EE,
    data4: [0xBC, 0x55, 0xA1, 0xE2, 0x61, 0xC3, 0x7B, 0xFE],
};

/// `{04B0F1A7-9490-44BC-96E1-4296A31252E2}`
const IID_IFILE_OPERATION_PROGRESS_SINK: Guid = Guid {
    data1: 0x04B0_F1A7,
    data2: 0x9490,
    data3: 0x44BC,
    data4: [0x96, 0xE1, 0x42, 0x96, 0xA3, 0x12, 0x52, 0xE2],
};

#[repr(C)]
#[derive(Default)]
struct SystemTimeWin {
    w_year: u16,
    w_month: u16,
    w_day_of_week: u16,
    w_day: u16,
    w_hour: u16,
    w_minute: u16,
    w_second: u16,
    w_milliseconds: u16,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
}

/// 返回本地日历时间 `(year, month, day, hour, minute, second)`，供 FreeDesktop `.trashinfo` 规范使用（P2-02）
pub(crate) fn local_calendar_timestamp() -> (i32, u32, u32, u32, u32, u32) {
    let mut st = SystemTimeWin::default();
    // SAFETY: `st` 为有效栈结构体，匹配 Win32 `SYSTEMTIME` 精确 ABI
    unsafe {
        GetLocalTime(&mut st);
    }
    (
        i32::from(st.w_year),
        u32::from(st.w_month).clamp(1, 12),
        u32::from(st.w_day).clamp(1, 31),
        u32::from(st.w_hour).min(23),
        u32::from(st.w_minute).min(59),
        u32::from(st.w_second).min(59),
    )
}

#[repr(C)]
struct IShellItem {
    vtable: *const IShellItemVtbl,
}

/// 严格按 Windows SDK `ShObjIdl_core.h` 对齐 `IShellItem` vtable
#[repr(C)]
#[allow(dead_code)]
struct IShellItemVtbl {
    query_interface: *const c_void,
    add_ref: *const c_void,
    release: unsafe extern "system" fn(*mut IShellItem) -> u32,
    bind_to_handler: *const c_void,
    get_parent: *const c_void,
    get_display_name: unsafe extern "system" fn(*mut IShellItem, i32, *mut *mut u16) -> i32,
    get_attributes: *const c_void,
    compare: *const c_void,
}

#[repr(C)]
struct IFileOperation {
    vtable: *const IFileOperationVtbl,
}

/// 严格按 Windows SDK `ShObjIdl_core.h` 中 `IFileOperation` 方法声明顺序对齐的 COM vtable
#[repr(C)]
#[allow(dead_code)]
struct IFileOperationVtbl {
    query_interface: *const c_void,
    add_ref: *const c_void,
    release: unsafe extern "system" fn(*mut IFileOperation) -> u32,
    advise: unsafe extern "system" fn(*mut IFileOperation, *mut c_void, *mut u32) -> i32,
    unadvise: unsafe extern "system" fn(*mut IFileOperation, u32) -> i32,
    set_operation_flags: unsafe extern "system" fn(*mut IFileOperation, u32) -> i32,
    set_progress_message: *const c_void,
    set_progress_dialog: *const c_void,
    set_properties: *const c_void,
    set_owner_window: *const c_void,
    apply_properties_to_item: *const c_void,
    apply_properties_to_items: *const c_void,
    rename_item: *const c_void,
    rename_items: *const c_void,
    move_item: *const c_void,
    move_items: *const c_void,
    copy_item: *const c_void,
    copy_items: *const c_void,
    delete_item:
        unsafe extern "system" fn(*mut IFileOperation, *mut IShellItem, *mut c_void) -> i32,
    delete_items: *const c_void,
    new_item: *const c_void,
    perform_operations: unsafe extern "system" fn(*mut IFileOperation) -> i32,
    get_any_operations_aborted: unsafe extern "system" fn(*mut IFileOperation, *mut i32) -> i32,
}

/// 严格按 Windows SDK `ShObjIdl_core.h` 中 `IFileOperationProgressSink` 方法声明顺序对齐的 COM vtable（P1-06）
#[repr(C)]
struct IFileOperationProgressSinkVtbl {
    query_interface:
        unsafe extern "system" fn(*mut RecycleProgressSink, *const Guid, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut RecycleProgressSink) -> u32,
    release: unsafe extern "system" fn(*mut RecycleProgressSink) -> u32,
    start_operations: unsafe extern "system" fn(*mut RecycleProgressSink) -> i32,
    finish_operations: unsafe extern "system" fn(*mut RecycleProgressSink, i32) -> i32,
    pre_rename_item:
        unsafe extern "system" fn(*mut RecycleProgressSink, u32, *mut IShellItem, *const u16) -> i32,
    post_rename_item: unsafe extern "system" fn(
        *mut RecycleProgressSink,
        u32,
        *mut IShellItem,
        *const u16,
        i32,
        *mut IShellItem,
    ) -> i32,
    pre_move_item: unsafe extern "system" fn(
        *mut RecycleProgressSink,
        u32,
        *mut IShellItem,
        *mut IShellItem,
        *const u16,
    ) -> i32,
    post_move_item: unsafe extern "system" fn(
        *mut RecycleProgressSink,
        u32,
        *mut IShellItem,
        *mut IShellItem,
        *const u16,
        i32,
        *mut IShellItem,
    ) -> i32,
    pre_copy_item: unsafe extern "system" fn(
        *mut RecycleProgressSink,
        u32,
        *mut IShellItem,
        *mut IShellItem,
        *const u16,
    ) -> i32,
    post_copy_item: unsafe extern "system" fn(
        *mut RecycleProgressSink,
        u32,
        *mut IShellItem,
        *mut IShellItem,
        *const u16,
        i32,
        *mut IShellItem,
    ) -> i32,
    pre_delete_item:
        unsafe extern "system" fn(*mut RecycleProgressSink, u32, *mut IShellItem) -> i32,
    post_delete_item: unsafe extern "system" fn(
        *mut RecycleProgressSink,
        u32,
        *mut IShellItem,
        i32,
        *mut IShellItem,
    ) -> i32,
    pre_new_item: unsafe extern "system" fn(
        *mut RecycleProgressSink,
        u32,
        *mut IShellItem,
        *const u16,
    ) -> i32,
    post_new_item: unsafe extern "system" fn(
        *mut RecycleProgressSink,
        u32,
        *mut IShellItem,
        *const u16,
        *const u16,
        u32,
        i32,
        *mut IShellItem,
    ) -> i32,
    update_progress: unsafe extern "system" fn(*mut RecycleProgressSink, u32, u32) -> i32,
    reset_timer: unsafe extern "system" fn(*mut RecycleProgressSink) -> i32,
    pause_timer: unsafe extern "system" fn(*mut RecycleProgressSink) -> i32,
    resume_timer: unsafe extern "system" fn(*mut RecycleProgressSink) -> i32,
}

#[derive(Default)]
struct SinkRecordedState {
    vetoed_non_recycle_delete: bool,
    post_delete_count: u32,
    post_delete_hr: Option<i32>,
    recycled_item_confirmed: bool,
    recycled_path: Option<PathBuf>,
}

#[repr(C)]
struct RecycleProgressSink {
    vtable: *const IFileOperationProgressSinkVtbl,
    ref_count: AtomicU32,
    state: Arc<StdMutex<SinkRecordedState>>,
}

static RECYCLE_PROGRESS_SINK_VTBL: IFileOperationProgressSinkVtbl = IFileOperationProgressSinkVtbl {
    query_interface: sink_query_interface,
    add_ref: sink_add_ref,
    release: sink_release,
    start_operations: sink_noop_0,
    finish_operations: sink_noop_hr,
    pre_rename_item: sink_noop_rename_pre,
    post_rename_item: sink_noop_rename_post,
    pre_move_item: sink_noop_move_pre,
    post_move_item: sink_noop_move_post,
    pre_copy_item: sink_noop_move_pre,
    post_copy_item: sink_noop_move_post,
    pre_delete_item: sink_pre_delete_item,
    post_delete_item: sink_post_delete_item,
    pre_new_item: sink_noop_new_pre,
    post_new_item: sink_noop_new_post,
    update_progress: sink_noop_progress,
    reset_timer: sink_noop_0,
    pause_timer: sink_noop_0,
    resume_timer: sink_noop_0,
};

unsafe extern "system" fn sink_query_interface(
    this: *mut RecycleProgressSink,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> i32 {
    if ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    if riid.is_null() {
        return E_NOINTERFACE;
    }
    let id = &*riid;
    if *id == IID_IUNKNOWN || *id == IID_IFILE_OPERATION_PROGRESS_SINK {
        sink_add_ref(this);
        *ppv = this.cast::<c_void>();
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn sink_add_ref(this: *mut RecycleProgressSink) -> u32 {
    (*this).ref_count.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn sink_release(this: *mut RecycleProgressSink) -> u32 {
    let prev = (*this).ref_count.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(Box::from_raw(this));
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn sink_noop_0(_this: *mut RecycleProgressSink) -> i32 {
    S_OK
}
unsafe extern "system" fn sink_noop_hr(_this: *mut RecycleProgressSink, _hr: i32) -> i32 {
    S_OK
}
unsafe extern "system" fn sink_noop_rename_pre(
    _this: *mut RecycleProgressSink,
    _flags: u32,
    _item: *mut IShellItem,
    _name: *const u16,
) -> i32 {
    S_OK
}
unsafe extern "system" fn sink_noop_rename_post(
    _this: *mut RecycleProgressSink,
    _flags: u32,
    _item: *mut IShellItem,
    _name: *const u16,
    _hr: i32,
    _newly: *mut IShellItem,
) -> i32 {
    S_OK
}
unsafe extern "system" fn sink_noop_move_pre(
    _this: *mut RecycleProgressSink,
    _flags: u32,
    _item: *mut IShellItem,
    _dest: *mut IShellItem,
    _name: *const u16,
) -> i32 {
    S_OK
}
unsafe extern "system" fn sink_noop_move_post(
    _this: *mut RecycleProgressSink,
    _flags: u32,
    _item: *mut IShellItem,
    _dest: *mut IShellItem,
    _name: *const u16,
    _hr: i32,
    _newly: *mut IShellItem,
) -> i32 {
    S_OK
}
unsafe extern "system" fn sink_noop_new_pre(
    _this: *mut RecycleProgressSink,
    _flags: u32,
    _dest: *mut IShellItem,
    _name: *const u16,
) -> i32 {
    S_OK
}
unsafe extern "system" fn sink_noop_new_post(
    _this: *mut RecycleProgressSink,
    _flags: u32,
    _dest: *mut IShellItem,
    _name: *const u16,
    _template: *const u16,
    _attrs: u32,
    _hr: i32,
    _newly: *mut IShellItem,
) -> i32 {
    S_OK
}
unsafe extern "system" fn sink_noop_progress(
    _this: *mut RecycleProgressSink,
    _total: u32,
    _so_far: u32,
) -> i32 {
    S_OK
}

/// 执行前否决钩子：若 Windows 计划执行的删除未携带 `TSF_DELETE_RECYCLE_IF_POSSIBLE`（即可能永久删除），立刻返回 `E_ABORT` 中止（P1-06）
unsafe extern "system" fn sink_pre_delete_item(
    this: *mut RecycleProgressSink,
    dw_flags: u32,
    _psi_item: *mut IShellItem,
) -> i32 {
    if (dw_flags & TSF_DELETE_RECYCLE_IF_POSSIBLE) == 0 {
        if let Ok(mut guard) = (*this).state.lock() {
            guard.vetoed_non_recycle_delete = true;
        }
        return E_ABORT;
    }
    S_OK
}

/// 尝试读取回收站中新建 `IShellItem` 的文件系统路径，失败不影响回收存在性确认
unsafe fn try_read_shell_item_fs_path(item: *mut IShellItem) -> Option<PathBuf> {
    if item.is_null() {
        return None;
    }
    let mut raw_wide: *mut u16 = std::ptr::null_mut();
    let hr = ((*(*item).vtable).get_display_name)(item, SIGDN_FILESYSPATH, &mut raw_wide);
    if hr < 0 || raw_wide.is_null() {
        return None;
    }
    let mut len = 0usize;
    while *raw_wide.add(len) != 0 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(raw_wide, len);
    let path = PathBuf::from(OsString::from_wide(slice));
    CoTaskMemFree(raw_wide.cast::<c_void>());
    Some(path)
}

/// 逐项回收回执核验：仅当 `hrDelete >= 0` 且 `psiNewlyCreated != NULL`（微软文档明确规定永久删除时该指针为 NULL）才确认回收成功（P1-06）
unsafe extern "system" fn sink_post_delete_item(
    this: *mut RecycleProgressSink,
    dw_flags: u32,
    _psi_item: *mut IShellItem,
    hr_delete: i32,
    psi_newly_created: *mut IShellItem,
) -> i32 {
    let recycled_path = try_read_shell_item_fs_path(psi_newly_created);
    let confirmed = hr_delete >= 0
        && (dw_flags & TSF_DELETE_RECYCLE_IF_POSSIBLE) != 0
        && !psi_newly_created.is_null();
    if let Ok(mut guard) = (*this).state.lock() {
        guard.post_delete_count = guard.post_delete_count.saturating_add(1);
        guard.post_delete_hr = Some(hr_delete);
        guard.recycled_item_confirmed = confirmed;
        if confirmed {
            guard.recycled_path = recycled_path;
        }
    }
    S_OK
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
    fn CoUninitialize();
    fn CoTaskMemFree(pv: *mut c_void);
    fn CoCreateInstance(
        rclsid: *const Guid,
        p_unk_outer: *mut c_void,
        dw_cls_context: u32,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn SHCreateItemFromParsingName(
        psz_path: *const u16,
        pbc: *mut c_void,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> i32;
}

struct ComInitGuard {
    should_uninit: bool,
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: 配对释放本 STA 线程的 `CoInitializeEx` 引用计数
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct FileOperationGuard(*mut IFileOperation);

impl Drop for FileOperationGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: COM 接口释放符合 `IUnknown::Release` 约定
            unsafe {
                ((*(*self.0).vtable).release)(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

struct AdviseGuard {
    file_op: *mut IFileOperation,
    cookie: u32,
}

impl Drop for AdviseGuard {
    fn drop(&mut self) {
        if !self.file_op.is_null() && self.cookie != 0 {
            // SAFETY: 配对解除 `IFileOperation::Advise` 监听注册
            unsafe {
                let _ = ((*(*self.file_op).vtable).unadvise)(self.file_op, self.cookie);
            }
            self.cookie = 0;
        }
    }
}

struct SinkGuard(*mut RecycleProgressSink);

impl Drop for SinkGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: 配对释放本次构造持有的初始 COM 引用计数
            unsafe {
                let _ = sink_release(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

struct ShellItemGuard(*mut IShellItem);

impl Drop for ShellItemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: COM 接口释放符合 `IUnknown::Release` 约定
            unsafe {
                ((*(*self.0).vtable).release)(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

fn run_sta_recycle_bin_move_disposition(path: &Path) -> TrashMoveDisposition {
    let normalized_os = match normalize_windows_editor_target_path(path) {
        Ok(p) => p,
        Err(err) => {
            return TrashMoveDisposition::ConfirmedNotMoved(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("规范化 Windows 回收站目标路径失败，已保留原文件: {err}"),
            ));
        }
    };
    let wide_path: Vec<u16> = normalized_os
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: 运行在独立 STA 线程内，按 Win32 COM 生命周期以 RAII 守卫成对释放所有接口与 Sink 监听
    unsafe {
        let init_hr = CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED);
        if init_hr < 0 {
            return TrashMoveDisposition::ConfirmedNotMoved(std::io::Error::other(format!(
                "初始化 Windows COM 失败（HRESULT=0x{:08X}），已原样保留原文件",
                init_hr as u32
            )));
        }
        let _com_guard = ComInitGuard {
            should_uninit: init_hr == S_OK || init_hr == S_FALSE,
        };

        let mut raw_op: *mut c_void = std::ptr::null_mut();
        let create_hr = CoCreateInstance(
            &CLSID_FILE_OPERATION,
            std::ptr::null_mut(),
            CLSCTX_ALL,
            &IID_IFILE_OPERATION,
            &mut raw_op,
        );
        if create_hr < 0 || raw_op.is_null() {
            return TrashMoveDisposition::ConfirmedNotMoved(std::io::Error::other(format!(
                "创建 Windows IFileOperation 实例失败（HRESULT=0x{:08X}），已原样保留原文件",
                create_hr as u32
            )));
        }
        let file_op = FileOperationGuard(raw_op.cast::<IFileOperation>());
        let vtbl = &*(*file_op.0).vtable;

        let flags_hr = (vtbl.set_operation_flags)(file_op.0, RECYCLE_ONLY_FLAGS);
        if flags_hr < 0 {
            return TrashMoveDisposition::ConfirmedNotMoved(std::io::Error::other(format!(
                "配置 Windows 回收站标志失败（HRESULT=0x{:08X}），已原样保留原文件",
                flags_hr as u32
            )));
        }

        let sink_state = Arc::new(StdMutex::new(SinkRecordedState::default()));
        let sink_ptr = Box::into_raw(Box::new(RecycleProgressSink {
            vtable: &RECYCLE_PROGRESS_SINK_VTBL,
            ref_count: AtomicU32::new(1),
            state: Arc::clone(&sink_state),
        }));
        let sink_guard = SinkGuard(sink_ptr);

        let mut advise_cookie: u32 = 0;
        let advise_hr = (vtbl.advise)(file_op.0, sink_guard.0.cast::<c_void>(), &mut advise_cookie);
        if advise_hr < 0 || advise_cookie == 0 {
            return TrashMoveDisposition::ConfirmedNotMoved(std::io::Error::other(format!(
                "注册 Windows 回收站进度回执监听器失败（HRESULT=0x{:08X}），已原样保留原文件",
                advise_hr as u32
            )));
        }
        let _advise_guard = AdviseGuard {
            file_op: file_op.0,
            cookie: advise_cookie,
        };

        let mut raw_item: *mut c_void = std::ptr::null_mut();
        let item_hr = SHCreateItemFromParsingName(
            wide_path.as_ptr(),
            std::ptr::null_mut(),
            &IID_ISHELL_ITEM,
            &mut raw_item,
        );
        if item_hr < 0 || raw_item.is_null() {
            return TrashMoveDisposition::ConfirmedNotMoved(std::io::Error::other(format!(
                "解析 Windows Shell 条目失败（HRESULT=0x{:08X}），已原样保留原文件",
                item_hr as u32
            )));
        }
        let item = ShellItemGuard(raw_item.cast::<IShellItem>());

        let del_hr = (vtbl.delete_item)(file_op.0, item.0, std::ptr::null_mut());
        if del_hr < 0 {
            return TrashMoveDisposition::ConfirmedNotMoved(std::io::Error::other(format!(
                "登记 Windows 回收站移动项失败（HRESULT=0x{:08X}），已原样保留原文件",
                del_hr as u32
            )));
        }

        let perform_hr = (vtbl.perform_operations)(file_op.0);
        let mut aborted: i32 = 0;
        let aborted_query_hr = (vtbl.get_any_operations_aborted)(file_op.0, &mut aborted);

        let Ok(recorded) = sink_state.lock() else {
            return TrashMoveDisposition::Uncertain {
                confirmed_recycled_receipt: false,
                trashed_path: None,
                error: std::io::Error::other(
                    "读取 Windows 回收站回执状态锁失败，操作结果不确定，请检查原路径与回收站",
                ),
            };
        };
        let receipt = WindowsRecycleReceipt {
            perform_hr,
            aborted_query_hr,
            any_operations_aborted: aborted != 0,
            vetoed_non_recycle_delete: recorded.vetoed_non_recycle_delete,
            post_delete_count: recorded.post_delete_count,
            post_delete_hr: recorded.post_delete_hr,
            recycled_item_confirmed: recorded.recycled_item_confirmed,
            recycled_path: recorded.recycled_path.clone(),
        };
        drop(recorded);

        evaluate_windows_recycle_receipt_disposition(&receipt)
    }
}

/// 将指定文件、目录或符号链接（不跟随目标）安全移入 Windows 系统回收站
pub(crate) fn move_path_to_system_trash(path: &Path) -> std::io::Result<TrashMoveOutcome> {
    let _meta = std::fs::symlink_metadata(path)?;
    let owned = path.to_path_buf();
    let handle = std::thread::spawn(move || run_sta_recycle_bin_move_disposition(&owned));
    match handle.join() {
        Ok(TrashMoveDisposition::ConfirmedRecycled(outcome)) => Ok(outcome),
        Ok(TrashMoveDisposition::ConfirmedNotMoved(err)) => Err(err),
        Ok(TrashMoveDisposition::Uncertain { error, .. }) => Err(error),
        Err(_) => Err(std::io::Error::other(
            "Windows 回收站 STA 执行线程异常中断，操作结果不确定，请核查目标与回收站",
        )),
    }
}

/// 在持续持有不含 `FILE_SHARE_DELETE` 祖先链目录句柄的约束下将直接子项移入 Windows 系统回收站，返回三态裁定结果（P0-05 / P1-N04）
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
    let child_path = pinned_parent.path().join(child_name);
    let verify_target = || -> std::io::Result<()> {
        let meta = std::fs::symlink_metadata(&child_path)?;
        let is_reparse = is_symlink_or_reparse_point(&child_path)?;
        let kind_ok = if expect_symlink {
            meta.file_type().is_symlink() || is_reparse
        } else if expect_dir {
            !is_reparse && meta.file_type().is_dir()
        } else {
            !is_reparse && meta.file_type().is_file()
        };
        if !kind_ok || symlink_file_identity(&child_path)? != expected_child_identity {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "目标子项身份或类型在移入 Windows 回收站前发生漂移，已中止并保留原文件",
            ));
        }
        Ok(())
    };

    if let Err(err) = verify_target() {
        return TrashMoveDisposition::ConfirmedNotMoved(err);
    }
    if let Err(err) = before_move_commit() {
        return TrashMoveDisposition::ConfirmedNotMoved(err);
    }
    if let Err(err) = verify_target() {
        return TrashMoveDisposition::ConfirmedNotMoved(err);
    }

    let owned = child_path;
    let handle = std::thread::spawn(move || run_sta_recycle_bin_move_disposition(&owned));
    match handle.join() {
        Ok(disp) => disp,
        Err(_) => TrashMoveDisposition::Uncertain {
            confirmed_recycled_receipt: false,
            trashed_path: None,
            error: std::io::Error::other(
                "Windows 回收站 STA 执行线程异常中断，操作结果不确定，请检查原路径与回收站",
            ),
        },
    }
}
