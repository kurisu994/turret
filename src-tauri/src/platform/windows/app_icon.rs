//! 以系统窗口主题切换标题栏和任务切换器图标。图标均来自当前 EXE 的资源表。

use std::ffi::c_void;
use tauri::{Builder, Theme, Window, WindowEvent, Wry};

// 与 build.rs 追加的 ICON 资源对应，亮色沿用 Tauri 自带的资源编号。
const DARK_ICON_ID: u16 = 32513;
const WM_SETICON: u32 = 0x0080;
const ICON_BIG: usize = 1;
const IMAGE_ICON: u32 = 1;
const LR_DEFAULTSIZE: u32 = 0x0040;
const LR_SHARED: u32 = 0x8000;

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
}

#[link(name = "user32")]
extern "system" {
    fn LoadImageW(
        instance: *mut c_void,
        name: *const u16,
        kind: u32,
        width: i32,
        height: i32,
        flags: u32,
    ) -> *mut c_void;
    fn SendMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
}

/// 主窗口及后来创建的仓库窗口分别对齐系统外观，不读取 WebView 内部主题。
pub(crate) fn with_system_icons(builder: Builder<Wry>) -> Builder<Wry> {
    let plugin = tauri::plugin::Builder::<Wry>::new("system-icon")
        .on_window_ready(|window| refresh(&window, window.theme()))
        .build();
    builder
        .plugin(plugin)
        .on_window_event(|window, event| match event {
            WindowEvent::ThemeChanged(theme) => refresh(window, Ok(*theme)),
            WindowEvent::ScaleFactorChanged { .. } => refresh(window, window.theme()),
            _ => {}
        })
}

fn refresh(window: &Window, theme: tauri::Result<Theme>) {
    if let Err(err) = theme.and_then(|theme| apply(window, theme)) {
        eprintln!(
            "[turret:icon] 窗口 {} 同步系统图标失败：{err}",
            window.label()
        );
    }
}

fn apply(window: &Window, theme: Theme) -> tauri::Result<()> {
    let id = if theme == Theme::Dark {
        DARK_ICON_ID
    } else {
        tauri::utils::platform::WINDOWS_APP_ICON_RESOURCE_ID
    };
    let size = (16.0 * window.scale_factor()?).round() as u32;
    let small = tauri::image::Image::from_icon_resource(id, size, size)?;
    window.set_icon(small)?;

    // Tauri 的 set_icon 只更新 ICON_SMALL，另行设置 Alt+Tab 使用的 ICON_BIG。
    let hwnd = window.hwnd()?.0;
    // SAFETY: 窗口事件来自本进程，资源编号是 MAKEINTRESOURCEW 的低 16 位。
    // LR_SHARED 让系统管理大图标的生命周期，不销毁 Tauri 或其他窗口持有的句柄。
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        if module.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let icon = LoadImageW(
            module,
            id as usize as *const u16,
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        );
        if icon.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        SendMessageW(hwnd, WM_SETICON, ICON_BIG, icon as isize);
    }
    Ok(())
}
