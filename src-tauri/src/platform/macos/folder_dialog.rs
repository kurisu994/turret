//! macOS AppKit `NSOpenPanel` 原生目录选择器（通过 Objective-C Runtime 直接调用，零外部依赖）

use std::ffi::{c_char, c_int, c_void, CStr, CString};

use super::super::folder_dialog::{
    resolve_existing_default_dir, sanitize_dialog_label, FolderDialogOutcome, FolderDialogRequest,
};

type Object = *mut c_void;

const NS_MODAL_RESPONSE_OK: isize = 1;

extern "C" {
    fn pthread_main_np() -> c_int;
}

#[link(name = "AppKit", kind = "framework")]
extern "C" {
    static NSApp: Object;
}

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Object;
    fn sel_registerName(name: *const c_char) -> Object;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> Object;
    fn objc_autoreleasePoolPop(pool: Object);
}

struct AutoreleasePoolGuard(Object);

impl Drop for AutoreleasePoolGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: 配对释放本次 `objc_autoreleasePoolPush` 创建的池句柄
            unsafe {
                objc_autoreleasePoolPop(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

/// 在 AppKit 主线程创建自动释放的 `NSString`（调用方需持有活跃 autorelease pool）
unsafe fn make_ns_string(value: &str) -> Object {
    let Ok(cstr) = CString::new(value) else {
        return std::ptr::null_mut();
    };
    let send_str: unsafe extern "C" fn(Object, Object, *const c_char) -> Object =
        std::mem::transmute(objc_msgSend as *const ());
    send_str(
        objc_getClass(c"NSString".as_ptr()),
        sel_registerName(c"stringWithUTF8String:".as_ptr()),
        cstr.as_ptr(),
    )
}

/// 必须在 AppKit 主线程调用的原生单目录选择面板
pub(crate) fn pick_folder_on_main_thread(req: &FolderDialogRequest) -> FolderDialogOutcome {
    // SAFETY: 全部 Objective-C 消息均在校验主线程与 NSApp 有效后，按精确 C ABI 固定参数签名调用，并由 autorelease pool 托管临时对象
    unsafe {
        if pthread_main_np() == 0 || NSApp.is_null() {
            return FolderDialogOutcome::Unsupported;
        }
        let _pool = AutoreleasePoolGuard(objc_autoreleasePoolPush());

        let send_obj: unsafe extern "C" fn(Object, Object) -> Object =
            std::mem::transmute(objc_msgSend as *const ());
        let send_set_bool: unsafe extern "C" fn(Object, Object, bool) =
            std::mem::transmute(objc_msgSend as *const ());
        let send_set_obj: unsafe extern "C" fn(Object, Object, Object) =
            std::mem::transmute(objc_msgSend as *const ());
        let send_run_modal: unsafe extern "C" fn(Object, Object) -> isize =
            std::mem::transmute(objc_msgSend as *const ());
        let send_utf8: unsafe extern "C" fn(Object, Object) -> *const c_char =
            std::mem::transmute(objc_msgSend as *const ());
        let send_file_url: unsafe extern "C" fn(Object, Object, Object, bool) -> Object =
            std::mem::transmute(objc_msgSend as *const ());

        let panel_cls = objc_getClass(c"NSOpenPanel".as_ptr());
        if panel_cls.is_null() {
            return FolderDialogOutcome::Unsupported;
        }
        let panel = send_obj(panel_cls, sel_registerName(c"openPanel".as_ptr()));
        if panel.is_null() {
            return FolderDialogOutcome::Unsupported;
        }

        send_set_bool(
            panel,
            sel_registerName(c"setCanChooseDirectories:".as_ptr()),
            true,
        );
        send_set_bool(
            panel,
            sel_registerName(c"setCanChooseFiles:".as_ptr()),
            false,
        );
        send_set_bool(
            panel,
            sel_registerName(c"setAllowsMultipleSelection:".as_ptr()),
            false,
        );
        send_set_bool(
            panel,
            sel_registerName(c"setCanCreateDirectories:".as_ptr()),
            req.can_create_directories,
        );
        send_set_bool(
            panel,
            sel_registerName(c"setResolvesAliases:".as_ptr()),
            true,
        );

        if let Some(title) = sanitize_dialog_label(req.title.as_deref()) {
            let ns_title = make_ns_string(&title);
            if !ns_title.is_null() {
                send_set_obj(panel, sel_registerName(c"setTitle:".as_ptr()), ns_title);
                send_set_obj(panel, sel_registerName(c"setMessage:".as_ptr()), ns_title);
            }
        }

        if let Some(prompt) = sanitize_dialog_label(req.prompt.as_deref()) {
            let ns_prompt = make_ns_string(&prompt);
            if !ns_prompt.is_null() {
                send_set_obj(panel, sel_registerName(c"setPrompt:".as_ptr()), ns_prompt);
            }
        }

        if let Some(dir) = resolve_existing_default_dir(req.default_path.as_deref()) {
            if let Some(dir_str) = dir.to_str() {
                let ns_dir = make_ns_string(dir_str);
                if !ns_dir.is_null() {
                    let url_cls = objc_getClass(c"NSURL".as_ptr());
                    if !url_cls.is_null() {
                        let ns_url = send_file_url(
                            url_cls,
                            sel_registerName(c"fileURLWithPath:isDirectory:".as_ptr()),
                            ns_dir,
                            true,
                        );
                        if !ns_url.is_null() {
                            send_set_obj(
                                panel,
                                sel_registerName(c"setDirectoryURL:".as_ptr()),
                                ns_url,
                            );
                        }
                    }
                }
            }
        }

        send_set_bool(
            NSApp,
            sel_registerName(c"activateIgnoringOtherApps:".as_ptr()),
            true,
        );

        let response = send_run_modal(panel, sel_registerName(c"runModal".as_ptr()));
        if response != NS_MODAL_RESPONSE_OK {
            return FolderDialogOutcome::Cancelled;
        }

        let selected_url = send_obj(panel, sel_registerName(c"URL".as_ptr()));
        if selected_url.is_null() {
            return FolderDialogOutcome::Cancelled;
        }
        let ns_path = send_obj(selected_url, sel_registerName(c"path".as_ptr()));
        if ns_path.is_null() {
            return FolderDialogOutcome::Cancelled;
        }
        let utf8_ptr = send_utf8(ns_path, sel_registerName(c"UTF8String".as_ptr()));
        if utf8_ptr.is_null() {
            return FolderDialogOutcome::Cancelled;
        }
        let path_str = CStr::from_ptr(utf8_ptr).to_string_lossy().into_owned();
        if path_str.trim().is_empty() {
            FolderDialogOutcome::Cancelled
        } else {
            FolderDialogOutcome::Selected(path_str)
        }
    }
}

/// 经 Tauri `AppHandle` 调度到 AppKit 主线程弹出原生目录选择器，避免阻塞 Tokio 工作线程
pub(crate) async fn pick_folder_with_tauri_app(
    app: &tauri::AppHandle,
    _caller_window_label: Option<&str>,
    req: FolderDialogRequest,
) -> Result<FolderDialogOutcome, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let outcome = pick_folder_on_main_thread(&req);
        let _ = tx.send(outcome);
    })
    .map_err(|err| format!("调度 macOS 原生文件夹选择器到主线程失败: {err}"))?;

    rx.await
        .map_err(|_| "macOS 原生文件夹选择器结果通道提前关闭".to_string())
}
