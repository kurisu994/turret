//! 前后端 IPC 契约数据结构、诊断脱敏边界与异步引导命令

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::Manager;

use crate::platform::{self, AuthMode, PathResolutionMode, PlatformTarget};
use crate::thresholds;

pub use crate::ipc_m11::*;
pub use crate::ipc_m12::*;
pub use crate::ipc_m2::*;

/// 冷启动 Git 版本探测超时上限（毫秒），避免阻塞应用冷启动首帧
pub const GIT_PROBE_TIMEOUT_MS: u64 = 1_500;

/// 统一默认主窗口布局常量（与前端和共享契约金样同源）
pub const DEFAULT_LAYOUT_VERSION: u32 = 1;
pub const DEFAULT_LAYOUT_WIDTH: u32 = 1_280;
pub const DEFAULT_LAYOUT_HEIGHT: u32 = 800;
pub const DEFAULT_SIDEBAR_WIDTH: u32 = 240;
pub const DEFAULT_RIGHT_PANEL_WIDTH: u32 = 480;
pub const DEFAULT_WORKING_COPY_COMPOSER_RATIO: f64 = 0.28;

/// 三栏比例默认契约与最小窗口防裁切约束（240 / 560 / 480 -> 0.1875 / 0.4375 / 0.375）
pub const DEFAULT_SIDEBAR_RATIO: f64 = 0.1875;
pub const DEFAULT_MIDDLE_RATIO: f64 = 0.4375;
pub const DEFAULT_RIGHT_RATIO: f64 = 0.375;
pub const MIN_WINDOW_WIDTH: u32 = 900;
pub const MIN_SIDEBAR_WIDTH: u32 = 160;
pub const MIN_MIDDLE_WIDTH: u32 = 280;
pub const MIN_RIGHT_PANEL_WIDTH: u32 = 260;
pub const SPLITTER_TOTAL_WIDTH: u32 = 2;

/// 细分结构化 IPC 错误码
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum AppErrorCode {
    NotImplemented,
    ExternalLock,
    StaleState,
    RepoConflict,
    AuthFailed,
    HookFailed,
    GitCliFailed,
    Cancelled,
    InvalidInput,
    IoError,
    SerializationError,
    Internal,
}

/// 跨边界统一错误响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
#[serde(rename_all = "camelCase")]
pub struct AppError {
    pub code: AppErrorCode,
    pub message: String,
    pub retryable: bool,
    pub details: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_state_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_index_version: Option<u64>,
}

impl AppError {
    /// 构造未实现功能的显式错误，附带功能名与计划波次
    pub fn not_implemented(feature: impl Into<String>, planned_wave: impl Into<String>) -> Self {
        let feature = feature.into();
        let planned_wave = planned_wave.into();
        Self {
            code: AppErrorCode::NotImplemented,
            message: format!(
                "Feature '{feature}' is not implemented yet (planned for wave {planned_wave})"
            ),
            retryable: false,
            details: Some(serde_json::json!({
                "feature": feature,
                "plannedWave": planned_wave,
            })),
            operation_id: None,
            latest_state_version: None,
            latest_index_version: None,
        }
    }

    /// 构造外部进程持有 Git 锁的可重试错误
    pub fn external_lock(message: impl Into<String>, lock_path: Option<String>) -> Self {
        Self {
            code: AppErrorCode::ExternalLock,
            message: sanitize_diagnostic(&message.into()),
            retryable: true,
            details: lock_path
                .map(|path| sanitize_json_value(serde_json::json!({ "lockPath": path }))),
            operation_id: None,
            latest_state_version: None,
            latest_index_version: None,
        }
    }

    /// 构造预期版本过期错误并附带最新版本号
    pub fn stale_state(
        message: impl Into<String>,
        operation_id: Option<String>,
        latest_state_version: Option<u64>,
        latest_index_version: Option<u64>,
    ) -> Self {
        Self {
            code: AppErrorCode::StaleState,
            message: sanitize_diagnostic(&message.into()),
            retryable: true,
            details: None,
            operation_id,
            latest_state_version,
            latest_index_version,
        }
    }

    /// 构造仓库冲突阻塞错误
    pub fn repo_conflict(
        message: impl Into<String>,
        operation_id: Option<String>,
        latest_state_version: Option<u64>,
        latest_index_version: Option<u64>,
    ) -> Self {
        Self {
            code: AppErrorCode::RepoConflict,
            message: sanitize_diagnostic(&message.into()),
            retryable: false,
            details: None,
            operation_id,
            latest_state_version,
            latest_index_version,
        }
    }

    /// 构造凭据或远端认证失败错误（经脱敏边界）
    pub fn auth_failed(message: impl Into<String>, stderr: Option<String>) -> Self {
        let sanitized_stderr = stderr.map(|s| sanitize_diagnostic(&s));
        Self {
            code: AppErrorCode::AuthFailed,
            message: sanitize_diagnostic(&message.into()),
            retryable: true,
            details: sanitized_stderr.map(|s| serde_json::json!({ "stderr": s })),
            operation_id: None,
            latest_state_version: None,
            latest_index_version: None,
        }
    }

    /// 构造本地 Git Hook 失败错误（经脱敏边界并可附带重扫版本）
    pub fn hook_failed(
        message: impl Into<String>,
        exit_code: Option<i32>,
        stderr: Option<String>,
        operation_id: Option<String>,
        latest_state_version: Option<u64>,
        latest_index_version: Option<u64>,
    ) -> Self {
        let sanitized_stderr = stderr.map(|s| sanitize_diagnostic(&s));
        let details = if exit_code.is_some() || sanitized_stderr.is_some() {
            Some(serde_json::json!({
                "exitCode": exit_code,
                "stderr": sanitized_stderr,
            }))
        } else {
            None
        };
        Self {
            code: AppErrorCode::HookFailed,
            message: sanitize_diagnostic(&message.into()),
            retryable: false,
            details,
            operation_id,
            latest_state_version,
            latest_index_version,
        }
    }

    /// 构造参数校验错误
    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self {
            code: AppErrorCode::InvalidInput,
            message: sanitize_diagnostic(&message.into()),
            retryable: false,
            details: None,
            operation_id: None,
            latest_state_version: None,
            latest_index_version: None,
        }
    }

    /// 构造 Git CLI 执行失败错误（强制经过诊断脱敏边界，并可附带操作 ID 与重扫版本）
    pub fn git_error(
        message: impl Into<String>,
        exit_code: Option<i32>,
        stderr: Option<String>,
        operation_id: Option<String>,
        latest_state_version: Option<u64>,
        latest_index_version: Option<u64>,
    ) -> Self {
        let sanitized_message = sanitize_diagnostic(&message.into());
        let sanitized_stderr = stderr.map(|s| sanitize_diagnostic(&s));
        let details = if exit_code.is_some() || sanitized_stderr.is_some() {
            Some(serde_json::json!({
                "exitCode": exit_code,
                "stderr": sanitized_stderr,
            }))
        } else {
            None
        };
        Self {
            code: AppErrorCode::GitCliFailed,
            message: sanitized_message,
            retryable: false,
            details,
            operation_id,
            latest_state_version,
            latest_index_version,
        }
    }

    /// 构造操作被用户取消的可重试状态错误（并可附带重扫版本）
    pub fn cancelled(
        operation_id: Option<String>,
        message: impl Into<String>,
        latest_state_version: Option<u64>,
        latest_index_version: Option<u64>,
    ) -> Self {
        Self {
            code: AppErrorCode::Cancelled,
            message: sanitize_diagnostic(&message.into()),
            retryable: true,
            details: None,
            operation_id,
            latest_state_version,
            latest_index_version,
        }
    }

    /// 构造本地文件系统 IO 错误
    pub fn io_error(message: impl Into<String>) -> Self {
        Self {
            code: AppErrorCode::IoError,
            message: sanitize_diagnostic(&message.into()),
            retryable: false,
            details: None,
            operation_id: None,
            latest_state_version: None,
            latest_index_version: None,
        }
    }

    /// 构造序列化或反序列化错误
    pub fn serialization_error(message: impl Into<String>) -> Self {
        Self {
            code: AppErrorCode::SerializationError,
            message: sanitize_diagnostic(&message.into()),
            retryable: false,
            details: None,
            operation_id: None,
            latest_state_version: None,
            latest_index_version: None,
        }
    }

    /// 构造内部不可预期错误
    pub fn internal_error(message: impl Into<String>) -> Self {
        Self {
            code: AppErrorCode::Internal,
            message: sanitize_diagnostic(&message.into()),
            retryable: false,
            details: None,
            operation_id: None,
            latest_state_version: None,
            latest_index_version: None,
        }
    }

    /// 为失败/取消终态补充重扫后的最新仓库版本
    pub fn with_latest_versions(
        mut self,
        latest_state_version: Option<u64>,
        latest_index_version: Option<u64>,
    ) -> Self {
        self.latest_state_version = latest_state_version;
        self.latest_index_version = latest_index_version;
        self
    }

    /// 附加经递归凭据脱敏的结构化错误详情
    pub fn with_sanitized_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(sanitize_json_value(details));
        self
    }

    /// 对当前 `AppError` 的消息与嵌套 `details` 执行统一脱敏兜底
    pub fn sanitize(mut self) -> Self {
        self.message = sanitize_diagnostic(&self.message);
        self.details = self.details.map(sanitize_json_value);
        self
    }
}

async fn probe_git_version_with_env(
    env_state: crate::env_fix::EnvFixState,
    target: PlatformTarget,
) -> (bool, Option<String>) {
    let runner = crate::env_fix::ProcessRunner::new(env_state.clone());
    let std_cmd = build_git_version_probe_command(&env_state, target);

    match runner
        .run_command(
            std_cmd,
            None,
            Some(Duration::from_millis(GIT_PROBE_TIMEOUT_MS)),
        )
        .await
    {
        Ok(output) if output.success => {
            let text = output.stdout_lossy().trim().to_string();
            let version = if text.is_empty() { None } else { Some(text) };
            (true, version)
        }
        _ => (false, None),
    }
}

fn build_git_version_probe_command(
    env_state: &crate::env_fix::EnvFixState,
    target: PlatformTarget,
) -> std::process::Command {
    let program = env_state.resolve_git_program_os(None);
    let spec = platform::build_git_command_spec(
        target,
        None,
        &["--version"],
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    let os_spec = platform::OsCommandSpec {
        program,
        args: spec
            .args
            .into_iter()
            .map(std::ffi::OsString::from)
            .collect(),
        cwd: None,
        policy: spec.policy,
    };
    platform::build_std_command_os(&os_spec)
}

/// IPC 基础连通性探测命令
pub fn ping(request: PingRequest) -> Result<PingResponse, AppError> {
    let server_time_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);

    Ok(PingResponse {
        pong: "pong".to_string(),
        nonce: request.nonce,
        server_time_ms,
        platform: platform::current_platform(),
    })
}

/// 纯组装 `AppBootstrapResponse` 响应体：将隔离态与传入 `EnvFixState`（以及同源 `ProcessRunner`）绑定为单一权威来源
pub(crate) fn assemble_app_bootstrap_response(
    resolved_dir: PathBuf,
    target: PlatformTarget,
    git_available: bool,
    git_version: Option<String>,
    env_state: &crate::env_fix::EnvFixState,
) -> AppBootstrapResponse {
    AppBootstrapResponse {
        app_name: "Turret".to_string(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        platform: target,
        arch: std::env::consts::ARCH.to_string(),
        app_data_dir: resolved_dir.to_string_lossy().into_owned(),
        default_layout: LayoutSnapshot::default_main(),
        diff_thresholds: thresholds::current_diff_thresholds(),
        git_available,
        git_version,
        isolated_mode: Some(env_state.is_d0_isolated()),
    }
}

/// 可注入独立 `EnvFixState` 与受控 Git 探测器的引导核心逻辑：
/// - 生产入口通过共享 `EnvFixState` 与真实异步 Git 探针调用；
/// - 测试可传入独立 `EnvFixState` 与受控探针，完全隔离宿主登录 Shell 与外部 Git，绝不依赖进程共享状态或执行顺序。
pub(crate) async fn app_bootstrap_with_env_and_probe<F, Fut>(
    app_data_dir: Result<PathBuf, String>,
    env_state: &crate::env_fix::EnvFixState,
    trigger_background_refresh: bool,
    git_probe: F,
) -> Result<AppBootstrapResponse, AppError>
where
    F: FnOnce(PlatformTarget) -> Fut,
    Fut: std::future::Future<Output = (bool, Option<String>)>,
{
    let resolved_dir = app_data_dir.map_err(|err| {
        AppError::io_error(format!(
            "Failed to resolve application data directory: {err}"
        ))
    })?;

    if resolved_dir.as_os_str().is_empty() {
        return Err(AppError::io_error(
            "Resolved application data directory path is empty",
        ));
    }

    if trigger_background_refresh {
        env_state.ensure_background_refresh(Duration::from_secs(5));
    }

    let target = platform::current_platform();
    let (git_available, git_version) = git_probe(target).await;

    Ok(assemble_app_bootstrap_response(
        resolved_dir,
        target,
        git_available,
        git_version,
        env_state,
    ))
}

/// 可测试的异步引导核心逻辑：显式要求合法的应用数据目录，绝不静默回退到相对路径 `.turret-data`
pub async fn app_bootstrap_with_data_dir(
    app_data_dir: Result<PathBuf, String>,
) -> Result<AppBootstrapResponse, AppError> {
    let env_state = crate::env_fix::EnvFixState::shared();
    app_bootstrap_with_env_and_probe(app_data_dir, env_state, true, |target| {
        probe_git_version_with_env(env_state.clone(), target)
    })
    .await
}

/// 应用冷启动基础环境与默认配置引导命令（异步非阻塞主线程，含超时 Git 探测）
pub async fn app_bootstrap(app: tauri::AppHandle) -> Result<AppBootstrapResponse, AppError> {
    let app_data_dir = app.path().app_data_dir().map_err(|err| err.to_string());
    app_bootstrap_with_data_dir(app_data_dir).await
}

mod contract;
mod sanitize;

pub use contract::AiCommitMode;
pub use contract::AiGenerateCommitRequest;
pub use contract::AllowedActions;
pub use contract::AppBootstrapResponse;
pub use contract::CommitRequest;
pub use contract::DiffBasis;
pub use contract::DiffChunkSlice;
pub use contract::DiffKind;
pub use contract::DiffLine;
pub use contract::DiffLineKind;
pub use contract::DiffRequest;
pub use contract::DiffResponse;
pub use contract::DiffThresholds;
pub use contract::DiffTruncatedReason;
pub use contract::FileChangeStatus;
pub use contract::FileStatusEntry;
pub use contract::HeadKind;
pub use contract::ImageDiffMetadata;
pub use contract::ImageSideMetadata;
pub use contract::IpcEventEnvelope;
pub use contract::IpcStreamFrame;
pub use contract::LayoutColumnWidths;
pub use contract::LayoutSnapshot;
pub use contract::OpenInEditorRequest;
pub use contract::OpenInEditorResult;
pub use contract::PingRequest;
pub use contract::PingResponse;
pub use contract::RepoOperationKind;
pub use contract::RepoSnapshot;
pub use contract::StagePathsRequest;
pub use contract::UnstagePathsRequest;
pub use contract::WindowKind;
pub(crate) use sanitize::{is_sensitive_url_query_key, percent_decode_ascii_lossy};
pub use sanitize::sanitize_diagnostic;
pub use sanitize::sanitize_json_value;

#[cfg(test)]
mod tests;
