//! Git 读写引擎模块占位入口（将在后续波次实现）

use crate::ipc::AppError;

/// 返回 Git 模块指定操作尚未实现的标准错误
pub fn not_implemented(operation: &str, planned_wave: &str) -> AppError {
    AppError::not_implemented(operation, planned_wave)
}
