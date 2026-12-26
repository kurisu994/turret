//! 新版应用包由系统选择 Icon Composer 外观。开发运行和旧系统只更新当前进程的 Dock 图标。

use std::ffi::{c_char, c_int, c_void, CStr};
use tauri::{Builder, Manager, RunEvent, Theme, WindowEvent, Wry};

type Object = *mut c_void;

extern "C" {
    fn pthread_main_np() -> c_int;
    fn sysctlbyname(
        name: *const c_char,
        old: Object,
        old_len: *mut usize,
        new: Object,
        new_len: usize,
    ) -> c_int;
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
}

/// 等 Tauri 在 Ready 写入开发图标之后再同步。多窗口共用一个 Dock 图标。
pub(crate) fn with_system_icons(builder: Builder<Wry>) -> Builder<Wry> {
    if has_native_appearances() {
        return builder;
    }
    let mut applied = None;
    let plugin = tauri::plugin::Builder::<Wry>::new("system-icon")
        .on_event(move |app, event| {
            let theme = match event {
                RunEvent::Ready => app.get_webview_window("main").map(|w| w.theme()),
                RunEvent::WindowEvent {
                    event: WindowEvent::ThemeChanged(theme),
                    ..
                } => Some(Ok(*theme)),
                _ => return,
            };
            match theme {
                Some(Ok(theme)) if applied != Some(theme) => {
                    if set_dock_icon(theme) {
                        applied = Some(theme);
                    } else {
                        eprintln!("[turret:icon] 无法设置 {theme:?} 外观的 Dock 图标");
                    }
                }
                Some(Err(err)) => eprintln!("[turret:icon] 读取系统外观失败：{err}"),
                _ => {}
            }
        })
        .build();
    builder.plugin(plugin)
}

fn has_native_appearances() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    if !exe
        .ancestors()
        .nth(2)
        .is_some_and(|dir| dir.ends_with("Contents") && dir.join("Resources/Assets.car").is_file())
    {
        return false;
    }
    let mut version = [0u8; 64];
    let mut len = version.len();
    // SAFETY: 只读系统版本号，内核最多写入缓冲区声明的字节数。
    let result = unsafe {
        sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            version.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    result == 0 && supports_icon_composer(&version)
}

fn supports_icon_composer(version: &[u8]) -> bool {
    CStr::from_bytes_until_nul(version)
        .ok()
        .and_then(|s| s.to_str().ok())
        .and_then(|s| s.split('.').next()?.parse::<u32>().ok())
        .is_some_and(|major| major >= 26)
}

fn icon_png(theme: Theme) -> &'static [u8] {
    if theme == Theme::Dark {
        include_bytes!("../../../icons/Turret.icon/Assets/Dark.png")
    } else {
        include_bytes!("../../../icons/Turret.icon/Assets/Light.png")
    }
}

fn set_dock_icon(theme: Theme) -> bool {
    let png = icon_png(theme);
    // SAFETY: 仅在 AppKit 主线程调用。按每个 Objective-C 方法的真实参数和返回值
    // 声明消息发送签名，避免 Apple Silicon 上可变参数和固定参数的传参差异。
    unsafe {
        if pthread_main_np() == 0 || NSApp.is_null() {
            return false;
        }
        let send: unsafe extern "C" fn(Object, Object) -> Object =
            std::mem::transmute(objc_msgSend as *const ());
        let data_with_bytes: unsafe extern "C" fn(Object, Object, *const u8, usize) -> Object =
            std::mem::transmute(objc_msgSend as *const ());
        let init: unsafe extern "C" fn(Object, Object, Object) -> Object =
            std::mem::transmute(objc_msgSend as *const ());
        let set: unsafe extern "C" fn(Object, Object, Object) =
            std::mem::transmute(objc_msgSend as *const ());
        let release: unsafe extern "C" fn(Object, Object) =
            std::mem::transmute(objc_msgSend as *const ());
        let data = data_with_bytes(
            objc_getClass(c"NSData".as_ptr()),
            sel_registerName(c"dataWithBytes:length:".as_ptr()),
            png.as_ptr(),
            png.len(),
        );
        if data.is_null() {
            return false;
        }
        let image = init(
            send(
                objc_getClass(c"NSImage".as_ptr()),
                sel_registerName(c"alloc".as_ptr()),
            ),
            sel_registerName(c"initWithData:".as_ptr()),
            data,
        );
        if image.is_null() {
            return false;
        }
        // NSApp 强持有图标，平衡本次 alloc。NSData 由事件循环自动释放。
        set(
            NSApp,
            sel_registerName(c"setApplicationIconImage:".as_ptr()),
            image,
        );
        release(image, sel_registerName(c"release".as_ptr()));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_icon_catalog_starts_at_macos_26() {
        assert!(!supports_icon_composer(b"15.7.3\0"));
        assert!(supports_icon_composer(b"26.0\0"));
        assert!(supports_icon_composer(b"27.3\0"));
        assert!(!supports_icon_composer(b"invalid\0"));
    }

    #[test]
    fn system_icon_fallback_uses_distinct_square_pngs() {
        let light = icon_png(Theme::Light);
        let dark = icon_png(Theme::Dark);
        assert!(light != dark);
        for png in [light, dark] {
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(&png[16..24], &[0, 0, 4, 0, 0, 0, 4, 0]);
        }
    }
}
