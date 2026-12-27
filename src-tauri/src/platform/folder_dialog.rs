//! 跨平台系统原生文件夹选择对话框公共契约与参数清洗辅助

use std::path::PathBuf;

/// 系统原生文件夹选择对话框请求参数
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FolderDialogRequest {
    /// 对话框标题或提示信息
    pub title: Option<String>,
    /// 确认按钮文案（例如「打开」「选择」）
    pub prompt: Option<String>,
    /// 可选初始定位目录（仅当为已存在的绝对目录时生效）
    pub default_path: Option<String>,
    /// 是否允许用户在系统选择器中直接新建文件夹
    pub can_create_directories: bool,
}

/// 系统原生文件夹选择对话框执行结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderDialogOutcome {
    /// 用户选中了指定本地目录路径
    Selected(String),
    /// 用户主动取消了对话框
    Cancelled,
    /// 当前运行环境不支持原生目录选择器（前端可安全回退内联输入）
    Unsupported,
}

/// 清洗对话框文案字段：去除首尾空白并拒绝空串或含控制字符的文本
pub fn sanitize_dialog_label(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_string())
}

/// 解析可选初始目录路径：过滤控制字符，仅当路径为已存在的绝对目录时返回 `Some`
pub fn resolve_existing_default_dir(raw: Option<&str>) -> Option<PathBuf> {
    let candidate = raw?;
    if candidate.trim().is_empty() || candidate.chars().any(char::is_control) {
        return None;
    }
    let path = PathBuf::from(candidate);
    if !path.is_absolute() {
        return None;
    }
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_dir() => Some(path),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::ExclusiveTempDir;

    #[test]
    fn sanitize_dialog_label_filters_empty_and_control_chars() {
        assert_eq!(sanitize_dialog_label(None), None);
        assert_eq!(sanitize_dialog_label(Some("   ")), None);
        assert_eq!(sanitize_dialog_label(Some("line1\nline2")), None);
        assert_eq!(sanitize_dialog_label(Some("a\0b")), None);
        assert_eq!(
            sanitize_dialog_label(Some("  打开本地 Git 仓库  ")),
            Some("打开本地 Git 仓库".to_string())
        );
    }

    #[test]
    fn resolve_existing_default_dir_requires_existing_absolute_directory() {
        let temp = ExclusiveTempDir::new("turret-folder-dialog-test").expect("create temp dir");
        let dir_path = temp.path().to_path_buf();
        let file_path = dir_path.join("sample.txt");
        std::fs::write(&file_path, b"hello").expect("write temp file");
        let missing_path = dir_path.join("does-not-exist");

        assert_eq!(resolve_existing_default_dir(None), None);
        assert_eq!(resolve_existing_default_dir(Some("")), None);
        assert_eq!(resolve_existing_default_dir(Some("relative/path")), None);
        assert_eq!(
            resolve_existing_default_dir(Some(&format!("{}\0bad", dir_path.display()))),
            None
        );
        assert_eq!(
            resolve_existing_default_dir(file_path.to_str()),
            None,
            "普通文件不应被视为目录"
        );
        assert_eq!(
            resolve_existing_default_dir(missing_path.to_str()),
            None,
            "尚不存在的目录应安全忽略"
        );
        assert_eq!(
            resolve_existing_default_dir(dir_path.to_str()),
            Some(dir_path)
        );
    }
}
