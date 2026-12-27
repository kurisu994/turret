//! Windows COM `IFileOpenDialog` (`FOS_PICKFOLDERS`) 现代原生目录选择器（零外部 crate 依赖）

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use tauri::Manager;

use super::super::folder_dialog::{
    resolve_existing_default_dir, sanitize_dialog_label, FolderDialogOutcome, FolderDialogRequest,
};

const COINIT_APARTMENTTHREADED: u32 = 0x2;
const CLSCTX_INPROC_SERVER: u32 = 0x1;
const FOS_NOCHANGEDIR: u32 = 0x0000_0008;
const FOS_PICKFOLDERS: u32 = 0x0000_0020;
const FOS_FORCEFILESYSTEM: u32 = 0x0000_0040;
const SIGDN_FILESYSPATH: u32 = 0x8005_8000;
const S_OK: i32 = 0;
const S_FALSE: i32 = 1;
const HRESULT_ERROR_CANCELLED: i32 = 0x8007_04C7u32 as i32;

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const CLSID_FILE_OPEN_DIALOG: Guid = Guid {
    data1: 0xDC1C_5A9C,
    data2: 0xE88A,
    data3: 0x4DDE,
    data4: [0xA5, 0xA1, 0x60, 0xF8, 0x2A, 0x20, 0xAE, 0xF7],
};

const IID_IFILE_OPEN_DIALOG: Guid = Guid {
    data1: 0xD57C_7288,
    data2: 0xD4AD,
    data3: 0x4768,
    data4: [0xBE, 0x02, 0x9D, 0x96, 0x95, 0x32, 0xD9, 0x60],
};

const IID_ISHELL_ITEM: Guid = Guid {
    data1: 0x4382_6D1E,
    data2: 0xE718,
    data3: 0x42EE,
    data4: [0xBC, 0x55, 0xA1, 0xE2, 0x61, 0xC3, 0x7B, 0xFE],
};

#[repr(C)]
struct IShellItem {
    vtable: *const IShellItemVtbl,
}

#[repr(C)]
struct IShellItemVtbl {
    query_interface: *const c_void,
    add_ref: *const c_void,
    release: unsafe extern "system" fn(*mut IShellItem) -> u32,
    bind_to_handler: *const c_void,
    get_parent: *const c_void,
    get_display_name: unsafe extern "system" fn(*mut IShellItem, u32, *mut *mut u16) -> i32,
}

#[repr(C)]
struct IFileOpenDialog {
    vtable: *const IFileOpenDialogVtbl,
}

#[repr(C)]
struct IFileOpenDialogVtbl {
    query_interface: *const c_void,
    add_ref: *const c_void,
    release: unsafe extern "system" fn(*mut IFileOpenDialog) -> u32,
    show: unsafe extern "system" fn(*mut IFileOpenDialog, isize) -> i32,
    set_file_types: *const c_void,
    set_file_type_index: *const c_void,
    get_file_type_index: *const c_void,
    advise: *const c_void,
    unadvise: *const c_void,
    set_options: unsafe extern "system" fn(*mut IFileOpenDialog, u32) -> i32,
    get_options: unsafe extern "system" fn(*mut IFileOpenDialog, *mut u32) -> i32,
    set_default_folder: *const c_void,
    set_folder: unsafe extern "system" fn(*mut IFileOpenDialog, *mut IShellItem) -> i32,
    get_folder: *const c_void,
    get_current_selection: *const c_void,
    set_file_name: *const c_void,
    get_file_name: *const c_void,
    set_title: unsafe extern "system" fn(*mut IFileOpenDialog, *const u16) -> i32,
    set_ok_button_label: unsafe extern "system" fn(*mut IFileOpenDialog, *const u16) -> i32,
    set_file_name_label: *const c_void,
    get_result: unsafe extern "system" fn(*mut IFileOpenDialog, *mut *mut IShellItem) -> i32,
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(
        rclsid: *const Guid,
        p_unk_outer: *mut c_void,
        dw_cls_context: u32,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> i32;
    fn CoTaskMemFree(pv: *mut c_void);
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
            // SAFETY: 配对释放本线程 `CoInitializeEx` 的初始化引用计数
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct FileOpenDialogGuard(*mut IFileOpenDialog);

impl Drop for FileOpenDialogGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: COM 对象释放符合 IUnknown::Release 约定
            unsafe {
                ((*(*self.0).vtable).release)(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

struct ShellItemGuard(*mut IShellItem);

impl Drop for ShellItemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: COM 对象释放符合 IUnknown::Release 约定
            unsafe {
                ((*(*self.0).vtable).release)(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

fn to_wide_nul(value: &str) -> Vec<u16> {
    std::ffi::OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 在独立 STA COM 线程中弹出 Windows 现代文件夹选择对话框
pub(crate) fn pick_folder_blocking(
    req: &FolderDialogRequest,
    owner_hwnd: Option<isize>,
) -> FolderDialogOutcome {
    let req_owned = req.clone();
    let handle = std::thread::spawn(move || run_sta_folder_dialog(&req_owned, owner_hwnd));
    handle.join().unwrap_or(FolderDialogOutcome::Unsupported)
}

fn run_sta_folder_dialog(
    req: &FolderDialogRequest,
    owner_hwnd: Option<isize>,
) -> FolderDialogOutcome {
    // SAFETY: 本函数运行在新建专属 STA 线程内，按 Win32 COM 生命周期通过 RAII 守卫成对释放接口与内存
    unsafe {
        let init_hr = CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED);
        if init_hr < 0 {
            return FolderDialogOutcome::Unsupported;
        }
        let _com_guard = ComInitGuard {
            should_uninit: init_hr == S_OK || init_hr == S_FALSE,
        };

        let mut raw_dialog: *mut c_void = std::ptr::null_mut();
        let create_hr = CoCreateInstance(
            &CLSID_FILE_OPEN_DIALOG,
            std::ptr::null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_IFILE_OPEN_DIALOG,
            &mut raw_dialog,
        );
        if create_hr < 0 || raw_dialog.is_null() {
            return FolderDialogOutcome::Unsupported;
        }
        let dialog = FileOpenDialogGuard(raw_dialog.cast::<IFileOpenDialog>());
        let vtbl = &*(*dialog.0).vtable;

        let mut opts: u32 = 0;
        if (vtbl.get_options)(dialog.0, &mut opts) >= 0 {
            let next_opts = opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR;
            if (vtbl.set_options)(dialog.0, next_opts) < 0 {
                return FolderDialogOutcome::Unsupported;
            }
        } else {
            return FolderDialogOutcome::Unsupported;
        }

        if let Some(title) = sanitize_dialog_label(req.title.as_deref()) {
            let wide_title = to_wide_nul(&title);
            let _ = (vtbl.set_title)(dialog.0, wide_title.as_ptr());
        }

        if let Some(prompt) = sanitize_dialog_label(req.prompt.as_deref()) {
            let wide_prompt = to_wide_nul(&prompt);
            let _ = (vtbl.set_ok_button_label)(dialog.0, wide_prompt.as_ptr());
        }

        if let Some(dir) = resolve_existing_default_dir(req.default_path.as_deref()) {
            let wide_dir: Vec<u16> = dir
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let mut raw_folder: *mut c_void = std::ptr::null_mut();
            let item_hr = SHCreateItemFromParsingName(
                wide_dir.as_ptr(),
                std::ptr::null_mut(),
                &IID_ISHELL_ITEM,
                &mut raw_folder,
            );
            if item_hr >= 0 && !raw_folder.is_null() {
                let folder_item = ShellItemGuard(raw_folder.cast::<IShellItem>());
                let _ = (vtbl.set_folder)(dialog.0, folder_item.0);
            }
        }

        let show_hr = (vtbl.show)(dialog.0, owner_hwnd.unwrap_or(0));
        if show_hr == HRESULT_ERROR_CANCELLED {
            return FolderDialogOutcome::Cancelled;
        }
        if show_hr < 0 {
            return FolderDialogOutcome::Unsupported;
        }

        let mut raw_item: *mut IShellItem = std::ptr::null_mut();
        if (vtbl.get_result)(dialog.0, &mut raw_item) < 0 || raw_item.is_null() {
            return FolderDialogOutcome::Cancelled;
        }
        let item = ShellItemGuard(raw_item);

        let mut wide_path_ptr: *mut u16 = std::ptr::null_mut();
        let display_hr =
            ((*(*item.0).vtable).get_display_name)(item.0, SIGDN_FILESYSPATH, &mut wide_path_ptr);
        if display_hr < 0 || wide_path_ptr.is_null() {
            return FolderDialogOutcome::Cancelled;
        }

        let mut len = 0usize;
        while *wide_path_ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(wide_path_ptr, len);
        let decoded = String::from_utf16_lossy(slice);
        CoTaskMemFree(wide_path_ptr.cast::<c_void>());

        if decoded.trim().is_empty() {
            FolderDialogOutcome::Cancelled
        } else {
            FolderDialogOutcome::Selected(decoded)
        }
    }
}

/// 经 Tauri `AppHandle` 提取调用方窗口句柄并在阻塞线程中打开 Windows 原生目录选择器
pub(crate) async fn pick_folder_with_tauri_app(
    app: &tauri::AppHandle,
    caller_window_label: Option<&str>,
    req: FolderDialogRequest,
) -> Result<FolderDialogOutcome, String> {
    let owner_hwnd = caller_window_label
        .and_then(|label| app.get_webview_window(label))
        .or_else(|| app.get_webview_window("main"))
        .and_then(|win| win.hwnd().ok())
        .map(|hwnd| hwnd.0 as isize);

    tokio::task::spawn_blocking(move || pick_folder_blocking(&req, owner_hwnd))
        .await
        .map_err(|err| format!("等待 Windows 原生文件夹选择器线程失败: {err}"))
}
