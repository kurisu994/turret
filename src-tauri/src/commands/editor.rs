//! 工作区冲突文件外部编辑器打开命令：实时仓库物理身份校验、会话令牌守卫与无 Shell 跨平台安全唤起

use std::ffi::OsStr;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::env_fix::{EnvFixState, ProcessRunner};
use crate::ipc::{self, AppError, AppErrorCode, OpenInEditorRequest, OpenInEditorResult};
use crate::platform::{self, EditorLaunchSpec, PlatformTarget};

use super::editor_path::retryable_io_error;
pub use super::editor_path::{
    resolve_safe_editor_target_path, validate_open_in_editor_request_path,
};

/// macOS 等需要等待退出状态的编辑器启动器超时上限（5 秒）
pub const EDITOR_LAUNCH_TIMEOUT: Duration = Duration::from_secs(5);

/// GUI 外部编辑器脱离启动后的快速失败探测窗口（捕获无图形会话/参数错误导致的立即非零退出，避免误报 `opened: true`）
const EDITOR_FAST_FAIL_PROBE_WINDOW: Duration = Duration::from_millis(150);

/// 快速失败探测单次轮询间隔（不使用任何 Tokio 宏）
const EDITOR_FAST_FAIL_POLL_INTERVAL: Duration = Duration::from_millis(15);

/// 外部编辑器启动执行结果（支持生产执行器与测试注入桩统一抽象，测试绝不弹出真实系统窗口）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorLaunchOutcome {
    /// 外部编辑器已成功启动（需要等待退出时已确认 0 退出码；脱离启动时已通过快速失败探测）
    Launched,
    /// 启动器进程无法创建（例如可执行文件缺失或无权限）
    SpawnFailed(String),
    /// 启动器进程返回非零退出码并附带原始错误输出
    NonZeroExit {
        exit_code: Option<i32>,
        stderr: String,
    },
    /// 等待启动器退出超过超时阈值
    TimedOut { timeout_ms: u64 },
}

/// 校验打开外部编辑器请求中的仓库标识（非空且不含控制字符）
fn validate_open_in_editor_repo_id(repo_id: &str) -> Result<(), AppError> {
    if repo_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "仓库标识不能为空，无法用外部编辑器打开文件",
        ));
    }
    if repo_id.chars().any(char::is_control) {
        return Err(AppError::invalid_input(
            "仓库标识包含非法控制字符，无法用外部编辑器打开文件",
        ));
    }
    Ok(())
}

/// 将底层仓库物理身份漂移错误转换为清晰的中文提示（保留 StaleState 错误码与已知版本号）
fn map_live_identity_drift_error(err: AppError) -> AppError {
    if err.code == AppErrorCode::StaleState {
        AppError::stale_state(
            "仓库工作区目录身份已发生变化或被替换，出于安全限制已拒绝用外部编辑器打开文件",
            err.operation_id,
            err.latest_state_version,
            err.latest_index_version,
        )
    } else {
        err
    }
}

/// 生产环境系统外部编辑器无 Shell 启动实现（测试请通过 `repo_open_in_editor_with_launcher` 注入桩，绝不直接弹窗）
pub async fn launch_editor_with_spec(
    env_state: EnvFixState,
    spec: EditorLaunchSpec,
) -> EditorLaunchOutcome {
    let mut std_cmd = platform::build_editor_std_command(&spec);

    if spec.wait_for_exit {
        // macOS `open -t -- <canonical_path>` 等瞬时启动器：等待退出并捕获真实退出码与错误输出，附带短超时保护
        let runner = ProcessRunner::new(env_state);
        let timeout_ms = u64::try_from(EDITOR_LAUNCH_TIMEOUT.as_millis()).unwrap_or(5_000);
        return match runner
            .run_command(std_cmd, None, Some(EDITOR_LAUNCH_TIMEOUT))
            .await
        {
            Ok(output) if output.timed_out || output.stream_drain_timed_out => {
                EditorLaunchOutcome::TimedOut { timeout_ms }
            }
            Ok(output) if output.success => EditorLaunchOutcome::Launched,
            Ok(output) => EditorLaunchOutcome::NonZeroExit {
                exit_code: output.status_code,
                stderr: output.stderr_lossy(),
            },
            Err(err) => EditorLaunchOutcome::SpawnFailed(err.message),
        };
    }

    // Windows `notepad.exe <path>` / Linux 白名单纯文本编辑器 `<editor> -- <path>`：
    // 脱离式启动 GUI 进程并在短暂观察窗口内检测立即非零退出（防止无图形会话/无效参数被吞没并误报 `opened: true`）。
    let has_explicit_path = std_cmd.get_envs().any(|(key, _)| {
        if platform::current_platform() == PlatformTarget::Windows {
            key.as_encoded_bytes().eq_ignore_ascii_case(b"PATH")
        } else {
            key == OsStr::new("PATH")
        }
    });
    if !has_explicit_path {
        std_cmd.env("PATH", env_state.merged_path_env());
    }

    let mut tokio_cmd = tokio::process::Command::from(std_cmd);
    tokio_cmd
        .kill_on_drop(false)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    let mut child = match tokio_cmd.spawn() {
        Ok(child) => child,
        Err(err) => return EditorLaunchOutcome::SpawnFailed(err.to_string()),
    };

    let deadline = Instant::now() + EDITOR_FAST_FAIL_PROBE_WINDOW;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return EditorLaunchOutcome::Launched;
                }
                return EditorLaunchOutcome::NonZeroExit {
                    exit_code: status.code(),
                    stderr: String::new(),
                };
            }
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    return EditorLaunchOutcome::Launched;
                }
                let remaining = deadline.saturating_duration_since(now);
                tokio::time::sleep(remaining.min(EDITOR_FAST_FAIL_POLL_INTERVAL)).await;
            }
            Err(err) => {
                return EditorLaunchOutcome::SpawnFailed(format!(
                    "无法探测外部编辑器进程状态：{err}"
                ));
            }
        }
    }
}

/// 在指定 `AppState` 中校验目标文件、实时仓库身份与会话代次，并通过可注入启动器打开外部编辑器（供生产与全隔离测试共用）
pub async fn repo_open_in_editor_with_launcher<F, Fut>(
    state: &crate::AppState,
    request: OpenInEditorRequest,
    launcher: F,
) -> Result<OpenInEditorResult, AppError>
where
    F: FnOnce(EditorLaunchSpec) -> Fut,
    Fut: Future<Output = EditorLaunchOutcome>,
{
    validate_open_in_editor_repo_id(&request.repo_id)?;
    let handle = state
        .repo_manager
        .get_handle(&request.repo_id)
        .map_err(|_| AppError::invalid_input("目标仓库未打开或已关闭，无法用外部编辑器打开文件"))?;

    // 在异步边界前捕获不可变会话令牌，防关仓并持写重开句柄时旧请求穿透会话代次
    let session_token = handle.session_token();
    if !session_token.is_active() || !handle.is_session_token_current(&session_token) {
        return Err(AppError::invalid_input(
            "目标仓库会话已关闭或失效，无法用外部编辑器打开文件",
        ));
    }

    let handle_for_verify = Arc::clone(&handle);
    let raw_path = request.path.clone();

    let canonical_target = tokio::task::spawn_blocking(move || {
        // 先核验 worktree_root / git_dir / common_dir 的实时物理 FileIdentity 与规范路径未漂移
        handle_for_verify
            .verify_live_worktree_identity_sync(None)
            .map_err(map_live_identity_drift_error)?;

        resolve_safe_editor_target_path(
            handle_for_verify.worktree_root(),
            handle_for_verify.git_dir(),
            handle_for_verify.common_dir(),
            &raw_path,
        )
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("校验外部编辑器目标路径任务异常中止：{err}"))
    })??;

    // 路径校验完成后再次核验会话代次与实时物理身份，阻断关仓重开或目录替换竞争窗口
    if !session_token.is_active() || !handle.is_session_token_current(&session_token) {
        return Err(AppError::invalid_input(
            "目标仓库会话已关闭或已切换，已取消用外部编辑器打开文件",
        ));
    }
    handle
        .verify_live_worktree_identity_async(None)
        .await
        .map_err(map_live_identity_drift_error)?;

    let merged_path_env = state.repo_manager.env_state().merged_path_env();
    let launch_spec =
        platform::resolve_editor_launch_spec(&canonical_target, Some(merged_path_env.as_os_str()))
            .map_err(AppError::invalid_input)?;
    let program = launch_spec.program.clone();

    match launcher(launch_spec).await {
        EditorLaunchOutcome::Launched => Ok(OpenInEditorResult {
            repo_id: request.repo_id,
            path: request.path,
            opened: true,
        }),
        EditorLaunchOutcome::SpawnFailed(detail) => {
            let sanitized = ipc::sanitize_diagnostic(detail.trim());
            let message = if sanitized.is_empty() {
                format!("无法启动系统外部编辑器（{program}）")
            } else {
                format!("无法启动系统外部编辑器（{program}）：{sanitized}")
            };
            Err(
                retryable_io_error(message).with_sanitized_details(serde_json::json!({
                    "program": program,
                    "reason": "spawn_failed",
                    "detail": sanitized,
                })),
            )
        }
        EditorLaunchOutcome::NonZeroExit { exit_code, stderr } => {
            let sanitized_stderr = ipc::sanitize_diagnostic(stderr.trim());
            let code_desc = exit_code
                .map(|code| format!("退出码 {code}"))
                .unwrap_or_else(|| "异常终止".to_string());
            let message = if sanitized_stderr.is_empty() {
                format!("外部编辑器启动器（{program}）执行失败（{code_desc}）")
            } else {
                format!("外部编辑器启动器（{program}）执行失败（{code_desc}）：{sanitized_stderr}")
            };
            Err(
                retryable_io_error(message).with_sanitized_details(serde_json::json!({
                    "program": program,
                    "reason": "non_zero_exit",
                    "exitCode": exit_code,
                    "stderr": if sanitized_stderr.is_empty() {
                        serde_json::Value::Null
                    } else {
                        serde_json::Value::String(sanitized_stderr)
                    },
                })),
            )
        }
        EditorLaunchOutcome::TimedOut { timeout_ms } => Err(retryable_io_error(format!(
            "调用系统外部编辑器（{program}）超时（超过 {timeout_ms} 毫秒），请重试"
        ))
        .with_sanitized_details(serde_json::json!({
            "program": program,
            "reason": "timeout",
            "timeoutMs": timeout_ms,
        }))),
    }
}

/// 在指定 `AppState` 中执行生产外部编辑器打开流程
pub async fn repo_open_in_editor_in_state(
    state: &crate::AppState,
    request: OpenInEditorRequest,
) -> Result<OpenInEditorResult, AppError> {
    let env_state = state.repo_manager.env_state().clone();
    repo_open_in_editor_with_launcher(state, request, move |spec| {
        launch_editor_with_spec(env_state, spec)
    })
    .await
}
