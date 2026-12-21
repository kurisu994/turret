#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// Turret 桌面应用入口（设置 `TURRET_IPC_SMOKE=1` 时自动运行真实 Tauri 双向 IPC 冒烟并退出）
fn main() {
    turret_lib::run();
}
