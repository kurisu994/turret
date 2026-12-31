//! 非阻塞 PATH 环境补全、进程树级取消与跨平台子进程执行器

use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use tokio::sync::Notify;

use crate::ipc::{sanitize_diagnostic, AppError};
use crate::platform::{self, AuthMode, CommandSpec, PathResolutionMode, PlatformTarget};

mod cancel;
mod paths;
mod process_runner;
mod runner;
mod state;

pub use cancel::CancelSpawnPermit;
pub use cancel::CancellationToken;
pub use cancel::CommandOutput;
pub use process_runner::BoundedStdoutCommandOutput;
pub use process_runner::FirstObservedExit;
pub use process_runner::TerminationInitiator;
#[cfg(test)]
pub(crate) use process_runner::{
    set_next_post_spawn_fault_for_test, ProcessRunnerPostSpawnFault,
};
use paths::builtin_system_paths;
use paths::current_process_paths;
use paths::extract_login_shell_paths_with_runner;
use paths::join_paths_lossy;
use paths::merge_paths;
use runner::drain_streams_bounded;
use runner::is_protected_runner_env_key;
use runner::is_runner_non_interactive_blocked_key;
#[cfg(test)]
use runner::poll_stream_task;
use runner::take_sink_bytes;
use runner::DrainOutcome;
pub use runner::ProcessRunner;
use runner::ProcessTreeGuard;
use runner::SupervisedRunParts;
#[cfg(test)]
use state::EnvFixInner;
pub use state::EnvFixState;
pub use state::EnvPathStatus;
pub use state::PathEnvironmentSnapshot;
use state::RefreshExtractOutcome;
use state::LOGIN_PATH_END_MARKER;
use state::LOGIN_PATH_START_MARKER;
use state::PIPE_DRAIN_TIMEOUT;
use state::POST_KILL_CONFIRM_TIMEOUT;
use state::PROCESS_TERM_GRACE;

#[cfg(test)]
mod tests;
