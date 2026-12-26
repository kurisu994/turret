fn main() {
    // Tauri 已登记亮色主图标。追加第二组多尺寸资源，保持资源管理器的默认图标顺序。
    println!("cargo:rerun-if-changed=icons/icon-dark.ico");
    let windows = tauri_build::WindowsAttributes::new()
        .append_rc_content(r#"32513 ICON "icons/icon-dark.ico""#);
    tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows))
        .expect("构建 Tauri 应用资源失败");
}
