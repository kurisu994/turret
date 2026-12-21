//! 跨平台进程策略、命令适配器、无损换行与 OS/Git 路径分离模块

/// Windows 静默创建子进程标志，避免弹出控制台黑框
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 支持的桌面目标平台
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "lowercase"))]
pub enum PlatformTarget {
    Windows,
    #[cfg_attr(not(platform_branch_harness), serde(rename = "macos"))]
    MacOs,
    Linux,
}

/// Git 子进程认证策略：区分前台交互认证与后台静默同步
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub enum AuthMode {
    ForegroundInteractive,
    BackgroundNonInteractive,
}

/// 子进程取消策略：统一清理整棵进程树
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub enum CancellationPolicy {
    ProcessTree,
}

/// 环境 PATH 解析模式：首帧使用内置路径，异步登录 Shell 补齐完整环境
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub enum PathResolutionMode {
    BuiltinFastPaths,
    AsyncLoginShell,
}

/// 跨平台子进程执行策略
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub struct ProcessPolicy {
    pub target: PlatformTarget,
    pub auth_mode: AuthMode,
    pub cancellation: CancellationPolicy,
    pub path_mode: PathResolutionMode,
    pub suppress_terminal_prompt: bool,
    pub creation_flags: Option<u32>,
    pub env_overrides: Vec<(String, String)>,
}

/// 结构化 Git 命令描述，隔离策略构建与底层系统调用
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub policy: ProcessPolicy,
}

/// 文本行尾风格（含混合行尾标记）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "lowercase"))]
pub enum LineEnding {
    Lf,
    Crlf,
    Mixed,
}

/// 保留逐行行尾与末尾换行标记的无损归一化文本
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub struct NormalizedText {
    pub content: String,
    pub line_ending: LineEnding,
    pub line_endings: Vec<LineEnding>,
    pub has_trailing_newline: bool,
}

/// 区分 OS 规范路径与界面展示路径的归一化结构
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub struct NormalizedPath {
    pub git_path: String,
    pub display_path: String,
    pub target: PlatformTarget,
}

/// Git 历史/索引内部原始路径标识（按原始字节可逆编码，绝不将字面 `a\b` 合并为 `a/b`）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub struct GitRawPath {
    pub raw_bytes_hex: String,
    pub display_lossy: String,
}

impl GitRawPath {
    /// 从原始字节构造可逆 Git 路径标识
    pub fn from_bytes(bytes: &[u8]) -> Self {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut raw_bytes_hex = String::with_capacity(bytes.len() * 2);
        for &byte in bytes {
            raw_bytes_hex.push(HEX[(byte >> 4) as usize] as char);
            raw_bytes_hex.push(HEX[(byte & 0x0f) as usize] as char);
        }
        Self {
            raw_bytes_hex,
            display_lossy: String::from_utf8_lossy(bytes).into_owned(),
        }
    }

    /// 从 UTF-8 Git 路径文本构造可逆路径标识（原样保留字面反斜杠）
    pub fn from_git_str(path: &str) -> Self {
        Self::from_bytes(path.as_bytes())
    }

    /// 无损还原为原始 Git 路径字节序列
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        let bytes = self.raw_bytes_hex.as_bytes();
        if !bytes.len().is_multiple_of(2) {
            return Err("Invalid GitRawPath hex length".to_string());
        }
        let mut out = Vec::with_capacity(bytes.len() / 2);
        for pair in bytes.as_chunks::<2>().0 {
            let hi = decode_hex_nibble(pair[0])?;
            let lo = decode_hex_nibble(pair[1])?;
            out.push((hi << 4) | lo);
        }
        Ok(out)
    }
}

fn decode_hex_nibble(ch: u8) -> Result<u8, String> {
    match ch {
        b'0'..=b'9' => Ok(ch - b'0'),
        b'a'..=b'f' => Ok(ch - b'a' + 10),
        b'A'..=b'F' => Ok(ch - b'A' + 10),
        _ => Err(format!("Invalid hex character byte: {ch}")),
    }
}

/// Windows 创建标志接收器 trait：由 `std::process::Command` 与记录适配器共用，消除测试与生产脱节假绿
pub trait WindowsFlagsSink {
    /// 设置 Windows 子进程创建标志（例如 `CREATE_NO_WINDOW`）
    fn set_windows_creation_flags(&mut self, flags: u32);
}

/// 最薄底层命令适配器 trait，收敛真实 std::process::Command 与跨端/测试记录适配器
pub trait ProcessCommandAdapter: WindowsFlagsSink {
    fn new_command(program: &str) -> Self;
    fn push_arg(&mut self, arg: &str);
    fn set_cwd(&mut self, cwd: &str);
    fn set_env(&mut self, key: &str, value: &str);
    fn set_creation_flags(&mut self, flags: u32);
    fn record_apply_call(&mut self) {}
}

impl WindowsFlagsSink for std::process::Command {
    fn set_windows_creation_flags(&mut self, flags: u32) {
        os_adapter::set_std_creation_flags(self, flags);
    }
}

impl ProcessCommandAdapter for std::process::Command {
    fn new_command(program: &str) -> Self {
        std::process::Command::new(program)
    }

    fn push_arg(&mut self, arg: &str) {
        self.arg(arg);
    }

    fn set_cwd(&mut self, cwd: &str) {
        self.current_dir(cwd);
    }

    fn set_env(&mut self, key: &str, value: &str) {
        self.env(key, value);
    }

    fn set_creation_flags(&mut self, flags: u32) {
        self.set_windows_creation_flags(flags);
    }
}

/// 跨端静态检查与单测共用的记录型命令适配器，捕捉最薄系统调用边界参数
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecordingCommandAdapter {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    pub creation_flags: Option<u32>,
    pub apply_count: usize,
}

impl WindowsFlagsSink for RecordingCommandAdapter {
    fn set_windows_creation_flags(&mut self, flags: u32) {
        self.creation_flags = Some(flags);
    }
}

impl ProcessCommandAdapter for RecordingCommandAdapter {
    fn new_command(program: &str) -> Self {
        Self {
            program: program.to_string(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            creation_flags: None,
            apply_count: 0,
        }
    }

    fn push_arg(&mut self, arg: &str) {
        self.args.push(arg.to_string());
    }

    fn set_cwd(&mut self, cwd: &str) {
        self.cwd = Some(cwd.to_string());
    }

    fn set_env(&mut self, key: &str, value: &str) {
        if let Some((_, existing)) = self.env.iter_mut().find(|(k, _)| k == key) {
            *existing = value.to_string();
        } else {
            self.env.push((key.to_string(), value.to_string()));
        }
    }

    fn set_creation_flags(&mut self, flags: u32) {
        self.set_windows_creation_flags(flags);
    }

    fn record_apply_call(&mut self) {
        self.apply_count += 1;
    }
}

/// 需要从子进程剥离的继承 Git 环境变量（防止外部仓库上下文或全局配置污染目标仓库）
pub const INHERITED_GIT_ENV_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_PREFIX",
    "GIT_SUPER_PREFIX",
];

/// 判断环境变量名是否按 ASCII 大小写无关以 `GIT_` 开头
pub fn is_git_env_key(key: &std::ffi::OsStr) -> bool {
    key.as_encoded_bytes()
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"git_"))
}

fn env_keys_match_for_target(
    target: PlatformTarget,
    a: &std::ffi::OsStr,
    b: &std::ffi::OsStr,
) -> bool {
    match target {
        PlatformTarget::Windows => a
            .as_encoded_bytes()
            .eq_ignore_ascii_case(b.as_encoded_bytes()),
        PlatformTarget::MacOs | PlatformTarget::Linux => {
            a.as_encoded_bytes() == b.as_encoded_bytes()
        }
    }
}

/// 从子进程命令中剥离所有继承的 Git 环境变量（大小写无关覆盖全部 `GIT_*` 变量及静态基线清单）
pub fn strip_inherited_git_env(cmd: &mut std::process::Command) {
    for (key, _) in std::env::vars_os() {
        if is_git_env_key(&key) {
            cmd.env_remove(&key);
        }
    }
    let existing_git_keys: Vec<std::ffi::OsString> = cmd
        .get_envs()
        .filter(|(key, _)| is_git_env_key(key))
        .map(|(key, _)| key.to_os_string())
        .collect();
    for key in existing_git_keys {
        cmd.env_remove(&key);
    }
    for var in INHERITED_GIT_ENV_VARS {
        cmd.env_remove(var);
    }
}

/// 仅剥离未在 `cmd` 上显式配置的继承 `GIT_*` 环境变量（保留调用方受控注入的 `GIT_TERMINAL_PROMPT` 等变量）
pub fn strip_unconfigured_inherited_git_env(cmd: &mut std::process::Command) {
    let configured_keys: Vec<std::ffi::OsString> =
        cmd.get_envs().map(|(k, _)| k.to_os_string()).collect();
    let target = current_platform();
    for (key, _) in std::env::vars_os() {
        if is_git_env_key(&key)
            && !configured_keys
                .iter()
                .any(|cfg| env_keys_match_for_target(target, &key, cfg))
        {
            cmd.env_remove(&key);
        }
    }
    for var in INHERITED_GIT_ENV_VARS {
        let var_os = std::ffi::OsStr::new(var);
        if !configured_keys
            .iter()
            .any(|cfg| env_keys_match_for_target(target, var_os, cfg))
        {
            cmd.env_remove(var_os);
        }
    }
}

/// 使用无损 `OsString` / `PathBuf` 参数构造的跨平台命令描述
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsCommandSpec {
    pub program: std::ffi::OsString,
    pub args: Vec<std::ffi::OsString>,
    pub cwd: Option<std::path::PathBuf>,
    pub policy: ProcessPolicy,
}

/// 进程树信号发送结果：区分成功发送信号与进程组已退出
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessSignalOutcome {
    Signaled,
    AlreadyExited,
}

/// 进程树整树终止三态结果，严格区分已确认退出、终止失败与无法确认退出
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminationOutcome {
    ConfirmedExited,
    TerminationFailed(String),
    ExitUnconfirmed(String),
}

impl TerminationOutcome {
    /// 判断进程树是否已严格确认完全退出
    pub fn is_confirmed_exited(&self) -> bool {
        matches!(self, Self::ConfirmedExited)
    }
}

/// Windows 进程树监管操作抽象（供生产 Job Object 适配器与跨端故障注入单测共用）
pub trait WindowsSupervisionOps {
    /// 通过 Job Object 终止整棵进程树（`AlreadyExited` 表示 Job 内已无活跃进程）
    fn terminate_job(&mut self) -> std::io::Result<ProcessSignalOutcome>;
    /// 未绑定 Job Object 时的根进程树回退强杀
    fn terminate_root_fallback(&mut self, pid: u32) -> std::io::Result<ProcessSignalOutcome>;
    /// 探测进程树是否仍有活跃成员
    fn is_tree_alive(&mut self, pid: u32) -> std::io::Result<bool>;
}

/// Windows 进程树终止状态机策略参数
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsSupervisionPolicy {
    pub root_exited_early: bool,
    pub job_assigned: bool,
    pub confirm_timeout: std::time::Duration,
    pub poll_interval: std::time::Duration,
}

/// Windows 终止轮询单步决策（支持同步 `std::thread::sleep` 与异步 `tokio::time::sleep` 分别驱动）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsPollDecision {
    Done(TerminationOutcome),
    ContinueAfter(std::time::Duration),
}

/// 执行 Windows 进程树终止起始阶段（覆盖根进程先退出、Job 终止与回退失败分支）
pub fn start_windows_termination_step<O: WindowsSupervisionOps>(
    ops: &mut O,
    pid: u32,
    policy: WindowsSupervisionPolicy,
) -> Option<TerminationOutcome> {
    if policy.job_assigned {
        match ops.terminate_job() {
            Ok(ProcessSignalOutcome::AlreadyExited) => Some(TerminationOutcome::ConfirmedExited),
            Ok(ProcessSignalOutcome::Signaled) => None,
            Err(err) => {
                let _ = ops.terminate_root_fallback(pid);
                Some(TerminationOutcome::TerminationFailed(format!(
                    "Failed to terminate Windows Job Object for pid {pid}: {err}"
                )))
            }
        }
    } else {
        match ops.terminate_root_fallback(pid) {
            Err(err) => Some(TerminationOutcome::TerminationFailed(format!(
                "Failed to terminate Windows process tree fallback for pid {pid}: {err}"
            ))),
            Ok(_) if policy.root_exited_early => Some(TerminationOutcome::ExitUnconfirmed(format!(
                "Root process pid {pid} exited before Job Object assignment; descendant exit unconfirmed"
            ))),
            Ok(_) => None,
        }
    }
}

/// 执行 Windows 进程树终止单步探活决策（超时或持续探活失败均返回 `ExitUnconfirmed`）
pub fn poll_windows_termination_step<O: WindowsSupervisionOps>(
    ops: &mut O,
    pid: u32,
    policy: WindowsSupervisionPolicy,
    elapsed: std::time::Duration,
    last_probe_err: &mut Option<String>,
) -> WindowsPollDecision {
    match ops.is_tree_alive(pid) {
        Ok(false) => WindowsPollDecision::Done(TerminationOutcome::ConfirmedExited),
        Ok(true) => {
            if elapsed >= policy.confirm_timeout {
                WindowsPollDecision::Done(TerminationOutcome::ExitUnconfirmed(format!(
                    "Windows process tree pid {pid} remained alive after {}ms confirmation timeout",
                    policy.confirm_timeout.as_millis()
                )))
            } else {
                let remaining = policy.confirm_timeout.saturating_sub(elapsed);
                WindowsPollDecision::ContinueAfter(policy.poll_interval.min(remaining))
            }
        }
        Err(err) => {
            *last_probe_err = Some(err.to_string());
            if elapsed >= policy.confirm_timeout {
                let detail = last_probe_err
                    .as_deref()
                    .unwrap_or("unknown liveness probe failure");
                WindowsPollDecision::Done(TerminationOutcome::ExitUnconfirmed(format!(
                    "Windows process tree pid {pid} liveness probe failed persistently: {detail}"
                )))
            } else {
                let remaining = policy.confirm_timeout.saturating_sub(elapsed);
                WindowsPollDecision::ContinueAfter(policy.poll_interval.min(remaining))
            }
        }
    }
}

/// 同步驱动 Windows 进程树终止策略状态机（可供生产与虚拟时钟单测共用）
pub fn execute_windows_termination_policy<O: WindowsSupervisionOps>(
    ops: &mut O,
    pid: u32,
    policy: WindowsSupervisionPolicy,
    mut sleep_fn: impl FnMut(std::time::Duration),
) -> TerminationOutcome {
    if let Some(outcome) = start_windows_termination_step(ops, pid, policy) {
        return outcome;
    }
    let start = std::time::Instant::now();
    let mut simulated_elapsed = std::time::Duration::ZERO;
    let mut last_probe_err = None;
    loop {
        let elapsed = start.elapsed().max(simulated_elapsed);
        match poll_windows_termination_step(ops, pid, policy, elapsed, &mut last_probe_err) {
            WindowsPollDecision::Done(outcome) => return outcome,
            WindowsPollDecision::ContinueAfter(dur) => {
                sleep_fn(dur);
                if dur.is_zero() {
                    simulated_elapsed = policy.confirm_timeout;
                } else {
                    simulated_elapsed = simulated_elapsed.saturating_add(dur);
                }
            }
        }
    }
}

static EXCLUSIVE_TEMP_DIR_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PROCESS_TREE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 排他创建的临时目录守卫（仅通过 `fs::create_dir` 原子创建并仅清理自身创建的目录，绝不预删同名路径）
#[derive(Debug)]
pub struct ExclusiveTempDir {
    path: std::path::PathBuf,
    created_by_self: bool,
}

impl ExclusiveTempDir {
    /// 在系统临时目录下排他创建唯一目录，遇冲突自动重试（最多 1024 次）
    pub fn new(prefix: &str) -> std::io::Result<Self> {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        let seq = EXCLUSIVE_TEMP_DIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let sanitized_prefix: String = prefix
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                    ch
                } else {
                    '-'
                }
            })
            .collect();
        let clean_prefix = if sanitized_prefix.is_empty() {
            "turret-tmp"
        } else {
            sanitized_prefix.as_str()
        };

        for attempt in 0..1024u32 {
            let candidate = base.join(format!("{clean_prefix}-{pid}-{seq}-{attempt}"));
            match std::fs::create_dir(&candidate) {
                Ok(()) => {
                    return Ok(Self {
                        path: candidate,
                        created_by_self: true,
                    });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }

        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "Failed to exclusively create temp dir for prefix '{clean_prefix}' after 1024 attempts"
            ),
        ))
    }

    /// 排他创建临时目录，失败时 panic（供测试辅助使用）
    pub fn new_or_panic(prefix: &str) -> Self {
        Self::new(prefix).unwrap_or_else(|err| {
            panic!("Failed to create exclusive temp dir '{prefix}': {err}");
        })
    }

    /// 返回当前排他临时目录路径
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for ExclusiveTempDir {
    fn drop(&mut self) {
        if !self.created_by_self {
            return;
        }
        if let Err(err) = std::fs::remove_dir_all(&self.path) {
            if self.path.exists() {
                eprintln!(
                    "[turret][platform] failed to remove ExclusiveTempDir {}: {err}",
                    self.path.display()
                );
            }
        }
    }
}

#[allow(dead_code)]
fn run_command_output_bounded(
    mut cmd: std::process::Command,
    timeout: std::time::Duration,
) -> std::io::Result<std::process::Output> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("Missing piped stdout for bounded command"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| std::io::Error::other("Missing piped stderr for bounded command"))?;

    let stdout_handle = std::thread::spawn(move || -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut reader = stdout;
        reader.read_to_end(&mut buf)?;
        Ok(buf)
    });
    let stderr_handle = std::thread::spawn(move || -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut reader = stderr;
        reader.read_to_end(&mut buf)?;
        Ok(buf)
    });

    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = std::time::Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_handle.join();
                    let _ = stderr_handle.join();
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("Helper command timed out after {}ms", timeout.as_millis()),
                    ));
                }
                let sleep_dur = (deadline - now).min(std::time::Duration::from_millis(5));
                std::thread::sleep(sleep_dur);
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(err);
            }
        }
    };

    let stdout_bytes = stdout_handle
        .join()
        .map_err(|_| std::io::Error::other("Stdout reader thread panicked"))??;
    let stderr_bytes = stderr_handle
        .join()
        .map_err(|_| std::io::Error::other("Stderr reader thread panicked"))??;

    Ok(std::process::Output {
        status,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
    })
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PsTreeRow {
    pid: u32,
    ppid: u32,
    pgid: u32,
}

#[allow(dead_code)]
fn parse_ps_tree_output(raw: &[u8]) -> Vec<PsTreeRow> {
    let text = String::from_utf8_lossy(raw);
    let mut rows = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(p), Some(pp), Some(pg)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if let (Ok(pid), Ok(ppid), Ok(pgid)) =
            (p.parse::<u32>(), pp.parse::<u32>(), pg.parse::<u32>())
        {
            rows.push(PsTreeRow { pid, ppid, pgid });
        }
    }
    rows
}

#[allow(dead_code)]
fn line_contains_exact_env_token(line: &str, tree_id: &str) -> bool {
    let needle = format!("TURRET_PROCESS_TREE_ID={tree_id}");
    let bytes = line.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = line[start..].find(&needle) {
        let abs_start = start + rel;
        let before_ok = abs_start == 0 || bytes[abs_start - 1].is_ascii_whitespace();
        let abs_end = abs_start + needle.len();
        let after_ok = abs_end == bytes.len() || bytes[abs_end].is_ascii_whitespace();
        if before_ok && after_ok {
            return true;
        }
        start = abs_end;
    }
    false
}

#[allow(dead_code)]
fn parse_ps_env_token_pids(raw: &[u8], tree_id: &str) -> Vec<u32> {
    if tree_id.is_empty() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(raw);
    let mut pids = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let mut split_idx = 0usize;
        for (idx, ch) in trimmed.char_indices() {
            if ch.is_ascii_digit() {
                split_idx = idx + ch.len_utf8();
            } else {
                break;
            }
        }
        if split_idx == 0 {
            continue;
        }
        let Ok(pid) = trimmed[..split_idx].parse::<u32>() else {
            continue;
        };
        let rest = &trimmed[split_idx..];
        if line_contains_exact_env_token(rest, tree_id) {
            pids.push(pid);
        }
    }
    pids
}

#[allow(dead_code)]
fn compute_posix_descendants(
    rows: &[PsTreeRow],
    env_matched_pids: &[u32],
    root_pid: u32,
    self_pid: u32,
    own_pgid: Option<u32>,
) -> Vec<u32> {
    let mut by_pid = std::collections::HashMap::with_capacity(rows.len());
    let mut children_by_ppid: std::collections::HashMap<u32, Vec<u32>> =
        std::collections::HashMap::new();
    for &row in rows {
        by_pid.insert(row.pid, row);
        children_by_ppid.entry(row.ppid).or_default().push(row.pid);
    }

    let mut matched = std::collections::BTreeSet::new();
    let mut queue = std::collections::VecDeque::new();

    if root_pid > 1 && root_pid != self_pid && own_pgid != Some(root_pid) {
        queue.push_back(root_pid);
    }

    for &row in rows {
        if row.pid > 1
            && row.pid != self_pid
            && own_pgid != Some(row.pgid)
            && row.pgid == root_pid
            && matched.insert(row.pid)
        {
            queue.push_back(row.pid);
        }
    }

    for &pid in env_matched_pids {
        if pid <= 1 || pid == self_pid {
            continue;
        }
        if let Some(row) = by_pid.get(&pid) {
            if own_pgid == Some(row.pgid) {
                continue;
            }
        }
        if matched.insert(pid) {
            queue.push_back(pid);
        }
    }

    while let Some(parent_pid) = queue.pop_front() {
        if let Some(children) = children_by_ppid.get(&parent_pid) {
            for &child_pid in children {
                if child_pid <= 1 || child_pid == self_pid {
                    continue;
                }
                if let Some(row) = by_pid.get(&child_pid) {
                    if own_pgid == Some(row.pgid) {
                        continue;
                    }
                }
                if matched.insert(child_pid) {
                    queue.push_back(child_pid);
                }
            }
        }
    }

    matched.remove(&root_pid);
    matched.into_iter().collect()
}

#[allow(dead_code)]
fn classify_unix_kill_output(
    output: &std::process::Output,
) -> std::io::Result<ProcessSignalOutcome> {
    if output.status.success() {
        return Ok(ProcessSignalOutcome::Signaled);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("no such process") || lower.contains("esrch") {
        return Ok(ProcessSignalOutcome::AlreadyExited);
    }
    if lower.contains("operation not permitted") || lower.contains("eperm") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("/bin/kill permission denied: {}", stderr.trim()),
        ));
    }
    Err(std::io::Error::other(format!(
        "/bin/kill failed with {:?}: {}",
        output.status.code(),
        stderr.trim()
    )))
}

#[allow(dead_code)]
fn classify_unix_probe_output(output: &std::process::Output) -> std::io::Result<bool> {
    if output.status.success() {
        return Ok(true);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("no such process") || lower.contains("esrch") {
        return Ok(false);
    }
    if lower.contains("operation not permitted") || lower.contains("eperm") {
        return Ok(true);
    }
    Err(std::io::Error::other(format!(
        "/bin/kill -0 failed with {:?}: {}",
        output.status.code(),
        stderr.trim()
    )))
}

#[allow(dead_code)]
fn classify_windows_taskkill_output(
    output: &std::process::Output,
) -> std::io::Result<ProcessSignalOutcome> {
    if output.status.success() {
        return Ok(ProcessSignalOutcome::Signaled);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lower_err = stderr.to_ascii_lowercase();
    let lower_out = stdout.to_ascii_lowercase();
    if output.status.code() == Some(128)
        || lower_err.contains("not found")
        || lower_err.contains("no running instance")
        || lower_out.contains("not found")
        || lower_out.contains("no running instance")
    {
        return Ok(ProcessSignalOutcome::AlreadyExited);
    }
    Err(std::io::Error::other(format!(
        "taskkill failed with {:?}: {}",
        output.status.code(),
        stderr.trim()
    )))
}

#[allow(dead_code)]
fn classify_windows_tasklist_output(
    pid: u32,
    output: &std::process::Output,
) -> std::io::Result<bool> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(std::io::Error::other(format!(
            "tasklist failed with {:?}: {}",
            output.status.code(),
            stderr.trim()
        )));
    }
    let pid_str = pid.to_string();
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.split_whitespace().any(|token| token == pid_str))
}

/// 最小操作系统适配器边界，将系统调用胶水与策略逻辑解耦
pub trait PlatformOsAdapter {
    /// 返回适配器对应的目标平台
    fn target() -> PlatformTarget;

    /// 将平台进程策略应用到底层命令适配器
    fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy);
}

/// 共享的 Windows 平台策略核心实现（由生产 Windows 适配器与跨端同源测试共用）
pub fn apply_windows_os_policy_to<T: WindowsFlagsSink>(target: &mut T, policy: &ProcessPolicy) {
    if let Some(flags) = policy.creation_flags {
        target.set_windows_creation_flags(flags);
    }
}

/// 兼容适配入口：委托共享 Windows 策略函数应用进程创建标志
pub fn apply_windows_os_policy<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
    apply_windows_os_policy_to(cmd, policy);
}

/// 共享的 POSIX（macOS / Linux）平台策略应用逻辑
pub fn apply_posix_os_policy<C: ProcessCommandAdapter>(_cmd: &mut C, _policy: &ProcessPolicy) {}

#[cfg(target_os = "windows")]
pub mod os_adapter {
    use std::os::windows::process::CommandExt;

    use super::{
        apply_windows_os_policy_to, PlatformOsAdapter, PlatformTarget, ProcessCommandAdapter,
        ProcessPolicy,
    };

    type WinHandle = *mut std::ffi::c_void;
    const INVALID_HANDLE_VALUE: WinHandle = (-1isize) as WinHandle;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION_CLASS: u32 = 1;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    // PROCESS_SET_QUOTA (0x0100) | PROCESS_TERMINATE (0x0001) | SYNCHRONIZE (0x0010_0000)
    const PROCESS_ASSIGN_JOB_ACCESS: u32 = 0x0010_0101;

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicAccountingInformation {
        total_user_time: i64,
        total_kernel_time: i64,
        this_period_total_user_time: i64,
        this_period_total_kernel_time: i64,
        total_page_fault_count: u32,
        total_processes: u32,
        active_processes: u32,
        total_terminated_processes: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(
            lp_job_attributes: *mut std::ffi::c_void,
            lp_name: *const u16,
        ) -> WinHandle;
        fn SetInformationJobObject(
            h_job: WinHandle,
            job_object_information_class: u32,
            lp_job_object_information: *const std::ffi::c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        fn QueryInformationJobObject(
            h_job: WinHandle,
            job_object_information_class: u32,
            lp_job_object_information: *mut std::ffi::c_void,
            cb_job_object_information_length: u32,
            lp_return_length: *mut u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: WinHandle, h_process: WinHandle) -> i32;
        fn TerminateJobObject(h_job: WinHandle, u_exit_code: u32) -> i32;
        fn OpenProcess(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            dw_process_id: u32,
        ) -> WinHandle;
        fn CloseHandle(h_object: WinHandle) -> i32;
    }

    struct OwnedWinHandle(WinHandle);

    impl Drop for OwnedWinHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
                self.0 = std::ptr::null_mut();
            }
        }
    }

    /// Windows Job Object RAII 句柄（配置 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）
    pub(crate) struct WindowsJobHandle {
        handle: WinHandle,
    }

    unsafe impl Send for WindowsJobHandle {}
    unsafe impl Sync for WindowsJobHandle {}

    impl Drop for WindowsJobHandle {
        fn drop(&mut self) {
            if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
                unsafe {
                    let _ = CloseHandle(self.handle);
                }
                self.handle = std::ptr::null_mut();
            }
        }
    }

    impl WindowsJobHandle {
        fn create_kill_on_close() -> std::io::Result<Self> {
            let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            let job = Self { handle };
            let info = JobObjectExtendedLimitInformation {
                basic_limit_information: JobObjectBasicLimitInformation {
                    limit_flags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    ..Default::default()
                },
                ..Default::default()
            };
            let ok = unsafe {
                SetInformationJobObject(
                    job.handle,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                    (&info as *const JobObjectExtendedLimitInformation).cast::<std::ffi::c_void>(),
                    std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(job)
        }

        fn assign_pid(&self, pid: u32) -> std::io::Result<()> {
            let proc_raw = unsafe { OpenProcess(PROCESS_ASSIGN_JOB_ACCESS, 0, pid) };
            if proc_raw.is_null() || proc_raw == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            let proc_guard = OwnedWinHandle(proc_raw);
            let ok = unsafe { AssignProcessToJobObject(self.handle, proc_guard.0) };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        fn active_processes(&self) -> std::io::Result<u32> {
            let mut info = JobObjectBasicAccountingInformation::default();
            let mut ret_len: u32 = 0;
            let ok = unsafe {
                QueryInformationJobObject(
                    self.handle,
                    JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION_CLASS,
                    (&mut info as *mut JobObjectBasicAccountingInformation)
                        .cast::<std::ffi::c_void>(),
                    std::mem::size_of::<JobObjectBasicAccountingInformation>() as u32,
                    &mut ret_len,
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(info.active_processes)
        }

        fn terminate(&self) -> std::io::Result<super::ProcessSignalOutcome> {
            if let Ok(0) = self.active_processes() {
                return Ok(super::ProcessSignalOutcome::AlreadyExited);
            }
            let ok = unsafe { TerminateJobObject(self.handle, 1) };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(super::ProcessSignalOutcome::Signaled)
        }
    }

    pub(crate) struct OsProcessTreeState {
        job: Option<WindowsJobHandle>,
        job_assigned: bool,
        root_pid: Option<u32>,
    }

    struct WindowsSyncOps<'a> {
        state: &'a mut OsProcessTreeState,
    }

    impl super::WindowsSupervisionOps for WindowsSyncOps<'_> {
        fn terminate_job(&mut self) -> std::io::Result<super::ProcessSignalOutcome> {
            let Some(job) = self.state.job.as_ref() else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "Missing Windows Job Object handle",
                ));
            };
            job.terminate()
        }

        fn terminate_root_fallback(
            &mut self,
            pid: u32,
        ) -> std::io::Result<super::ProcessSignalOutcome> {
            terminate_taskkill_bounded(pid, std::time::Duration::from_secs(2))
        }

        fn is_tree_alive(&mut self, pid: u32) -> std::io::Result<bool> {
            if self.state.job_assigned {
                let Some(job) = self.state.job.as_ref() else {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "Missing Windows Job Object handle",
                    ));
                };
                return job.active_processes().map(|count| count > 0);
            }
            is_tasklist_alive_bounded(pid, std::time::Duration::from_secs(2))
        }
    }

    fn terminate_taskkill_bounded(
        pid: u32,
        timeout: std::time::Duration,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let pid_str = pid.to_string();
        let mut cmd = std::process::Command::new("taskkill");
        cmd.args(["/F", "/T", "/PID", &pid_str]);
        set_std_creation_flags(&mut cmd, super::CREATE_NO_WINDOW);
        let output = super::run_command_output_bounded(cmd, timeout)?;
        super::classify_windows_taskkill_output(&output)
    }

    fn is_tasklist_alive_bounded(pid: u32, timeout: std::time::Duration) -> std::io::Result<bool> {
        let mut cmd = std::process::Command::new("tasklist");
        cmd.args(["/FI", &format!("PID eq {pid}"), "/NH"]);
        set_std_creation_flags(&mut cmd, super::CREATE_NO_WINDOW);
        let output = super::run_command_output_bounded(cmd, timeout)?;
        super::classify_windows_tasklist_output(pid, &output)
    }

    impl OsProcessTreeState {
        pub(crate) fn new(_tree_id: String) -> Self {
            Self {
                job: WindowsJobHandle::create_kill_on_close().ok(),
                job_assigned: false,
                root_pid: None,
            }
        }

        pub(crate) fn root_pid(&self) -> Option<u32> {
            self.root_pid
        }

        pub(crate) fn attach_pid(&mut self, pid: u32) {
            self.root_pid = Some(pid);
            if let Some(job) = self.job.as_ref() {
                self.job_assigned = job.assign_pid(pid).is_ok();
            }
        }

        pub(crate) fn snapshot_descendants(&self) -> std::io::Result<Vec<u32>> {
            Ok(Vec::new())
        }

        pub(crate) fn terminate_tree_sync(
            &mut self,
            root_exited_early: bool,
            _grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            try_reap();
            let Some(pid) = self.root_pid.filter(|&p| p > 0) else {
                return super::TerminationOutcome::ConfirmedExited;
            };
            let policy = super::WindowsSupervisionPolicy {
                root_exited_early,
                job_assigned: self.job_assigned,
                confirm_timeout,
                poll_interval: std::time::Duration::from_millis(15),
            };
            let mut ops = WindowsSyncOps { state: self };
            let outcome = super::execute_windows_termination_policy(&mut ops, pid, policy, |dur| {
                try_reap();
                std::thread::sleep(dur);
            });
            try_reap();
            outcome
        }

        #[cfg(not(platform_branch_harness))]
        pub(crate) async fn terminate_tree_async(
            &mut self,
            root_exited_early: bool,
            _grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            try_reap();
            let Some(pid) = self.root_pid.filter(|&p| p > 0) else {
                return super::TerminationOutcome::ConfirmedExited;
            };
            let policy = super::WindowsSupervisionPolicy {
                root_exited_early,
                job_assigned: self.job_assigned,
                confirm_timeout,
                poll_interval: std::time::Duration::from_millis(15),
            };

            if self.job_assigned {
                let mut ops = WindowsSyncOps { state: self };
                if let Some(outcome) = super::start_windows_termination_step(&mut ops, pid, policy)
                {
                    try_reap();
                    return outcome;
                }
                let start = tokio::time::Instant::now();
                let mut last_probe_err = None;
                let outcome = loop {
                    try_reap();
                    match super::poll_windows_termination_step(
                        &mut ops,
                        pid,
                        policy,
                        start.elapsed(),
                        &mut last_probe_err,
                    ) {
                        super::WindowsPollDecision::Done(outcome) => break outcome,
                        super::WindowsPollDecision::ContinueAfter(dur) => {
                            tokio::time::sleep(dur).await;
                        }
                    }
                };
                try_reap();
                return outcome;
            }

            let fallback_res = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                terminate_process_tree_step_async(pid, true),
            )
            .await;
            match fallback_res {
                Ok(Err(err)) => {
                    try_reap();
                    return super::TerminationOutcome::TerminationFailed(format!(
                        "Failed to terminate Windows process tree fallback for pid {pid}: {err}"
                    ));
                }
                Err(_) => {
                    try_reap();
                    return super::TerminationOutcome::TerminationFailed(format!(
                        "Timed out invoking taskkill fallback for pid {pid}"
                    ));
                }
                Ok(Ok(_)) if root_exited_early => {
                    try_reap();
                    return super::TerminationOutcome::ExitUnconfirmed(format!(
                        "Root process pid {pid} exited before Job Object assignment; descendant exit unconfirmed"
                    ));
                }
                Ok(Ok(super::ProcessSignalOutcome::AlreadyExited)) => {
                    try_reap();
                    return super::TerminationOutcome::ConfirmedExited;
                }
                Ok(Ok(super::ProcessSignalOutcome::Signaled)) => {}
            }

            let start = tokio::time::Instant::now();
            let mut last_probe_err: Option<String> = None;
            loop {
                try_reap();
                match tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    is_process_group_alive_async(pid),
                )
                .await
                {
                    Ok(Ok(false)) => {
                        try_reap();
                        return super::TerminationOutcome::ConfirmedExited;
                    }
                    Ok(Ok(true)) => {}
                    Ok(Err(err)) => {
                        last_probe_err = Some(err.to_string());
                    }
                    Err(_) => {
                        last_probe_err = Some("tasklist probe timed out".to_string());
                    }
                }
                let elapsed = start.elapsed();
                if elapsed >= confirm_timeout {
                    try_reap();
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                        Some(detail) => format!(
                            "Windows process tree pid {pid} liveness probe failed persistently: {detail}"
                        ),
                        None => format!(
                            "Windows process tree pid {pid} remained alive after {}ms confirmation timeout",
                            confirm_timeout.as_millis()
                        ),
                    });
                }
                let remaining = confirm_timeout.saturating_sub(elapsed);
                tokio::time::sleep(policy.poll_interval.min(remaining)).await;
            }
        }

        pub(crate) fn drop_kill_sync(&mut self) {
            if self.job_assigned {
                if let Some(job) = self.job.take() {
                    let _ = job.terminate();
                    drop(job);
                    return;
                }
            }
            let _ = self.job.take();
            if let Some(pid) = self.root_pid.filter(|&p| p > 0) {
                let _ = terminate_taskkill_bounded(pid, std::time::Duration::from_millis(250));
            }
        }
    }

    /// Windows 平台系统调用适配器
    pub struct CurrentOsAdapter;

    impl PlatformOsAdapter for CurrentOsAdapter {
        fn target() -> PlatformTarget {
            PlatformTarget::Windows
        }

        fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
            apply_windows_os_policy_to(cmd, policy);
        }
    }

    pub(crate) fn set_std_creation_flags(cmd: &mut std::process::Command, flags: u32) {
        cmd.creation_flags(flags);
    }

    pub(crate) fn prepare_process_group(cmd: &mut std::process::Command) {
        let _ = cmd;
    }

    pub(crate) fn terminate_process_tree_step(pid: u32, force_kill: bool) -> std::io::Result<()> {
        let _ = force_kill;
        terminate_taskkill_bounded(pid, std::time::Duration::from_secs(2)).map(|_| ())
    }

    #[cfg(not(platform_branch_harness))]
    pub(crate) async fn terminate_process_tree_step_async(
        pid: u32,
        force_kill: bool,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let _ = force_kill;
        let pid_str = pid.to_string();
        let mut std_cmd = std::process::Command::new("taskkill");
        std_cmd
            .args(["/F", "/T", "/PID", &pid_str])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        set_std_creation_flags(&mut std_cmd, super::CREATE_NO_WINDOW);
        let mut cmd = tokio::process::Command::from(std_cmd);
        cmd.kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(2), cmd.output())
            .await
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "taskkill timed out")
            })??;
        super::classify_windows_taskkill_output(&output)
    }

    pub(crate) fn is_process_alive(pid: u32) -> bool {
        is_tasklist_alive_bounded(pid, std::time::Duration::from_secs(2)).unwrap_or(false)
    }

    #[cfg(not(platform_branch_harness))]
    pub(crate) async fn is_process_group_alive_async(pid: u32) -> std::io::Result<bool> {
        let mut std_cmd = std::process::Command::new("tasklist");
        std_cmd
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        set_std_creation_flags(&mut std_cmd, super::CREATE_NO_WINDOW);
        let mut cmd = tokio::process::Command::from(std_cmd);
        cmd.kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(2), cmd.output())
            .await
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "tasklist timed out")
            })??;
        super::classify_windows_tasklist_output(pid, &output)
    }

    #[allow(dead_code)]
    pub(crate) fn set_file_mode(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
        let _ = (path, mode);
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) fn is_non_root_user() -> bool {
        true
    }

    pub(crate) fn set_executable_permissions(path: &std::path::Path) -> std::io::Result<()> {
        let _ = path;
        Ok(())
    }

    pub(crate) fn is_executable_file(path: &std::path::Path) -> bool {
        std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
    }

    pub(crate) fn split_os_path_bytes(bytes: &[u8]) -> Vec<std::path::PathBuf> {
        let text = String::from_utf8_lossy(bytes);
        std::env::split_paths(text.as_ref())
            .filter(|p| !p.as_os_str().is_empty())
            .collect()
    }

    pub(crate) fn path_buf_from_raw_bytes(bytes: &[u8]) -> Result<std::path::PathBuf, String> {
        let text = std::str::from_utf8(bytes)
            .map_err(|err| format!("Non-UTF-8 git path pointer on Windows: {err}"))?;
        Ok(std::path::PathBuf::from(text))
    }
}

#[cfg(target_os = "windows")]
pub use os_adapter::CurrentOsAdapter as WindowsOsAdapter;

#[cfg(target_os = "macos")]
pub mod os_adapter {
    use super::{
        apply_posix_os_policy, PlatformOsAdapter, PlatformTarget, ProcessCommandAdapter,
        ProcessPolicy,
    };

    const SIGTERM: std::ffi::c_int = 15;
    const SIGKILL: std::ffi::c_int = 9;
    const X_OK: std::ffi::c_int = 1;
    const ESRCH: i32 = 3;
    const EPERM: i32 = 1;

    extern "C" {
        fn access(path: *const std::ffi::c_char, mode: std::ffi::c_int) -> std::ffi::c_int;
        fn kill(pid: std::ffi::c_int, sig: std::ffi::c_int) -> std::ffi::c_int;
        fn getpgrp() -> std::ffi::c_int;
        fn getpgid(pid: std::ffi::c_int) -> std::ffi::c_int;
        fn geteuid() -> u32;
    }

    fn current_pgrp() -> Option<u32> {
        let pg = unsafe { getpgrp() };
        (pg > 0).then_some(pg as u32)
    }

    fn getpgid_checked(pid: u32) -> Option<u32> {
        let Ok(raw_pid) = std::ffi::c_int::try_from(pid) else {
            return None;
        };
        if raw_pid <= 0 {
            return None;
        }
        let pg = unsafe { getpgid(raw_pid) };
        (pg > 0).then_some(pg as u32)
    }

    fn send_signal_raw(
        target: std::ffi::c_int,
        sig: std::ffi::c_int,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let rc = unsafe { kill(target, sig) };
        if rc == 0 {
            return Ok(super::ProcessSignalOutcome::Signaled);
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(ESRCH) => Ok(super::ProcessSignalOutcome::AlreadyExited),
            Some(EPERM) => Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("kill({target}, {sig}) permission denied: {err}"),
            )),
            _ => Err(err),
        }
    }

    fn send_signal_pgid(
        pgid: u32,
        sig: std::ffi::c_int,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let raw = std::ffi::c_int::try_from(pgid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PGID exceeds c_int")
        })?;
        if raw <= 1 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing to signal PGID <= 1",
            ));
        }
        send_signal_raw(-raw, sig)
    }

    fn send_signal_pid(
        pid: u32,
        sig: std::ffi::c_int,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let raw = std::ffi::c_int::try_from(pid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PID exceeds c_int")
        })?;
        if raw <= 1 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing to signal PID <= 1",
            ));
        }
        send_signal_raw(raw, sig)
    }

    fn probe_raw(target: std::ffi::c_int) -> std::io::Result<bool> {
        let rc = unsafe { kill(target, 0) };
        if rc == 0 {
            return Ok(true);
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(ESRCH) => Ok(false),
            Some(EPERM) => Ok(true),
            _ => Err(err),
        }
    }

    fn probe_pgid_alive(pgid: u32) -> std::io::Result<bool> {
        let raw = std::ffi::c_int::try_from(pgid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PGID exceeds c_int")
        })?;
        if raw <= 1 {
            return Ok(false);
        }
        probe_raw(-raw)
    }

    fn probe_pid_alive(pid: u32) -> std::io::Result<bool> {
        let raw = std::ffi::c_int::try_from(pid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PID exceeds c_int")
        })?;
        if raw <= 1 {
            return Ok(false);
        }
        probe_raw(raw)
    }

    fn snapshot_descendants_filtered(
        root_pid: u32,
        tree_id: &str,
        timeout: std::time::Duration,
    ) -> std::io::Result<Vec<u32>> {
        let tree_cmd = {
            let mut c = std::process::Command::new("/bin/ps");
            c.args(["-ax", "-o", "pid=,ppid=,pgid="])
                .env("LC_ALL", "C")
                .env("LANG", "C");
            c
        };
        let tree_out = super::run_command_output_bounded(tree_cmd, timeout)?;
        if !tree_out.status.success() {
            return Err(std::io::Error::other(format!(
                "ps -ax failed with {:?}",
                tree_out.status.code()
            )));
        }
        let rows = super::parse_ps_tree_output(&tree_out.stdout);

        let env_cmd = {
            let mut c = std::process::Command::new("/bin/ps");
            c.args(["eww", "-ax", "-o", "pid=,command="])
                .env("LC_ALL", "C")
                .env("LANG", "C");
            c
        };
        let env_out = super::run_command_output_bounded(env_cmd, timeout)?;
        if !env_out.status.success() {
            return Err(std::io::Error::other(format!(
                "ps eww failed with {:?}",
                env_out.status.code()
            )));
        }
        let env_pids = super::parse_ps_env_token_pids(&env_out.stdout, tree_id);

        let self_pid = std::process::id();
        let own_pgid = current_pgrp();
        let candidates =
            super::compute_posix_descendants(&rows, &env_pids, root_pid, self_pid, own_pgid);
        let mut filtered = Vec::with_capacity(candidates.len());
        for pid in candidates {
            if pid <= 1 || pid == self_pid {
                continue;
            }
            if let Some(pg) = getpgid_checked(pid) {
                if own_pgid == Some(pg) {
                    continue;
                }
                filtered.push(pid);
            }
        }
        Ok(filtered)
    }

    pub(crate) struct OsProcessTreeState {
        root_pid: Option<u32>,
        tree_id: String,
        tracked_pids: std::collections::BTreeSet<u32>,
    }

    impl OsProcessTreeState {
        pub(crate) fn new(tree_id: String) -> Self {
            Self {
                root_pid: None,
                tree_id,
                tracked_pids: std::collections::BTreeSet::new(),
            }
        }

        pub(crate) fn root_pid(&self) -> Option<u32> {
            self.root_pid
        }

        pub(crate) fn attach_pid(&mut self, pid: u32) {
            self.root_pid = Some(pid);
        }

        pub(crate) fn snapshot_descendants(&self) -> std::io::Result<Vec<u32>> {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                return Ok(Vec::new());
            };
            snapshot_descendants_filtered(pid, &self.tree_id, std::time::Duration::from_millis(200))
        }

        fn signal_tree(&mut self, root_pid: u32, sig: std::ffi::c_int) -> std::io::Result<()> {
            let self_pid = std::process::id();
            let own_pgid = current_pgrp();
            let mut first_err: Option<std::io::Error> = None;

            if root_pid > 1 && root_pid != self_pid && own_pgid != Some(root_pid) {
                if let Err(err) = send_signal_pgid(root_pid, sig) {
                    first_err = Some(err);
                }
            }

            let pids: Vec<u32> = self.tracked_pids.iter().copied().collect();
            for desc in pids {
                if desc <= 1 || desc == self_pid {
                    continue;
                }
                let Some(pgid) = getpgid_checked(desc) else {
                    continue;
                };
                if own_pgid == Some(pgid) {
                    continue;
                }
                if pgid > 1
                    && pgid != self_pid
                    && own_pgid != Some(pgid)
                    && (pgid == desc || self.tracked_pids.contains(&pgid))
                {
                    if let Err(err) = send_signal_pgid(pgid, sig) {
                        if first_err.is_none() {
                            first_err = Some(err);
                        }
                    }
                }
                if let Err(err) = send_signal_pid(desc, sig) {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }

            match first_err {
                Some(err) => Err(err),
                None => Ok(()),
            }
        }

        fn check_all_targets_exited(
            &mut self,
            root_pid: u32,
            last_probe_err: &mut Option<String>,
        ) -> bool {
            let pgid_alive = match probe_pgid_alive(root_pid) {
                Ok(alive) => alive,
                Err(err) => {
                    *last_probe_err = Some(err.to_string());
                    true
                }
            };
            let mut still_alive = std::collections::BTreeSet::new();
            for &desc in &self.tracked_pids {
                match probe_pid_alive(desc) {
                    Ok(true) => {
                        still_alive.insert(desc);
                    }
                    Ok(false) => {}
                    Err(err) => {
                        *last_probe_err = Some(err.to_string());
                        still_alive.insert(desc);
                    }
                }
            }
            self.tracked_pids = still_alive;
            !pgid_alive && self.tracked_pids.is_empty()
        }

        pub(crate) fn terminate_tree_sync(
            &mut self,
            _root_exited_early: bool,
            grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            try_reap();
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                return super::TerminationOutcome::ConfirmedExited;
            };
            let scan_timeout = std::time::Duration::from_millis(200);
            let poll_interval = std::time::Duration::from_millis(15);
            let mut scan_err: Option<String> = None;

            match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                Ok(descendants) => {
                    for d in descendants {
                        self.tracked_pids.insert(d);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            let mut probe_err = None;
            if self.check_all_targets_exited(pid, &mut probe_err) && scan_err.is_none() {
                try_reap();
                return super::TerminationOutcome::ConfirmedExited;
            }

            let term_err = self.signal_tree(pid, SIGTERM).err();

            let grace_start = std::time::Instant::now();
            loop {
                try_reap();
                let mut loop_err = None;
                if self.check_all_targets_exited(pid, &mut loop_err) {
                    match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                        Ok(more) if more.is_empty() => {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                        Ok(more) => {
                            for d in more {
                                self.tracked_pids.insert(d);
                            }
                        }
                        Err(err) => {
                            scan_err = Some(err.to_string());
                        }
                    }
                }
                let elapsed = grace_start.elapsed();
                if elapsed >= grace {
                    break;
                }
                std::thread::sleep(poll_interval.min(grace.saturating_sub(elapsed)));
            }

            match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                Ok(more) => {
                    for d in more {
                        self.tracked_pids.insert(d);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            if let Err(kill_err) = self.signal_tree(pid, SIGKILL) {
                try_reap();
                let detail = match term_err {
                    Some(te) => format!("{kill_err} (after SIGTERM error: {te})"),
                    None => kill_err.to_string(),
                };
                return super::TerminationOutcome::TerminationFailed(format!(
                    "Failed to SIGKILL POSIX process tree pid {pid}: {detail}"
                ));
            }

            let confirm_start = std::time::Instant::now();
            let mut last_probe_err = scan_err;
            loop {
                try_reap();
                let mut iter_probe_err = None;
                if self.check_all_targets_exited(pid, &mut iter_probe_err) {
                    match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                        Ok(more) if more.is_empty() => {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                        Ok(more) => {
                            for d in more {
                                self.tracked_pids.insert(d);
                            }
                            if let Err(kill_err) = self.signal_tree(pid, SIGKILL) {
                                try_reap();
                                return super::TerminationOutcome::TerminationFailed(format!(
                                    "Failed to SIGKILL newly discovered descendant for pid {pid}: {kill_err}"
                                ));
                            }
                        }
                        Err(err) => {
                            last_probe_err = Some(err.to_string());
                        }
                    }
                } else if iter_probe_err.is_some() {
                    last_probe_err = iter_probe_err;
                }

                let elapsed = confirm_start.elapsed();
                if elapsed >= confirm_timeout {
                    try_reap();
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                        Some(detail) => format!(
                            "POSIX process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                            confirm_timeout.as_millis()
                        ),
                        None => format!(
                            "POSIX process tree pid {pid} still has live processes after {}ms SIGKILL confirmation timeout (remaining={:?})",
                            confirm_timeout.as_millis(),
                            self.tracked_pids
                        ),
                    });
                }
                std::thread::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed)));
            }
        }

        #[cfg(not(platform_branch_harness))]
        pub(crate) async fn terminate_tree_async(
            &mut self,
            _root_exited_early: bool,
            grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            try_reap();
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                return super::TerminationOutcome::ConfirmedExited;
            };
            let scan_timeout = std::time::Duration::from_millis(200);
            let poll_interval = std::time::Duration::from_millis(15);
            let mut scan_err: Option<String> = None;

            match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                Ok(descendants) => {
                    for d in descendants {
                        self.tracked_pids.insert(d);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            let mut probe_err = None;
            if self.check_all_targets_exited(pid, &mut probe_err) && scan_err.is_none() {
                try_reap();
                return super::TerminationOutcome::ConfirmedExited;
            }

            let term_err = self.signal_tree(pid, SIGTERM).err();

            let grace_start = tokio::time::Instant::now();
            loop {
                try_reap();
                let mut loop_err = None;
                if self.check_all_targets_exited(pid, &mut loop_err) {
                    match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                        Ok(more) if more.is_empty() => {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                        Ok(more) => {
                            for d in more {
                                self.tracked_pids.insert(d);
                            }
                        }
                        Err(err) => {
                            scan_err = Some(err.to_string());
                        }
                    }
                }
                let elapsed = grace_start.elapsed();
                if elapsed >= grace {
                    break;
                }
                tokio::time::sleep(poll_interval.min(grace.saturating_sub(elapsed))).await;
            }

            match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                Ok(more) => {
                    for d in more {
                        self.tracked_pids.insert(d);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            if let Err(kill_err) = self.signal_tree(pid, SIGKILL) {
                try_reap();
                let detail = match term_err {
                    Some(te) => format!("{kill_err} (after SIGTERM error: {te})"),
                    None => kill_err.to_string(),
                };
                return super::TerminationOutcome::TerminationFailed(format!(
                    "Failed to SIGKILL POSIX process tree pid {pid}: {detail}"
                ));
            }

            let confirm_start = tokio::time::Instant::now();
            let mut last_probe_err = scan_err;
            loop {
                try_reap();
                let mut iter_probe_err = None;
                if self.check_all_targets_exited(pid, &mut iter_probe_err) {
                    match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                        Ok(more) if more.is_empty() => {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                        Ok(more) => {
                            for d in more {
                                self.tracked_pids.insert(d);
                            }
                            if let Err(kill_err) = self.signal_tree(pid, SIGKILL) {
                                try_reap();
                                return super::TerminationOutcome::TerminationFailed(format!(
                                    "Failed to SIGKILL newly discovered descendant for pid {pid}: {kill_err}"
                                ));
                            }
                        }
                        Err(err) => {
                            last_probe_err = Some(err.to_string());
                        }
                    }
                } else if iter_probe_err.is_some() {
                    last_probe_err = iter_probe_err;
                }

                let elapsed = confirm_start.elapsed();
                if elapsed >= confirm_timeout {
                    try_reap();
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                        Some(detail) => format!(
                            "POSIX process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                            confirm_timeout.as_millis()
                        ),
                        None => format!(
                            "POSIX process tree pid {pid} still has live processes after {}ms SIGKILL confirmation timeout (remaining={:?})",
                            confirm_timeout.as_millis(),
                            self.tracked_pids
                        ),
                    });
                }
                tokio::time::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed)))
                    .await;
            }
        }

        pub(crate) fn drop_kill_sync(&mut self) {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                return;
            };
            let self_pid = std::process::id();
            let own_pgid = current_pgrp();
            if pid != self_pid && own_pgid != Some(pid) {
                let _ = send_signal_pgid(pid, SIGKILL);
            }
            let scan_timeout = std::time::Duration::from_millis(120);
            if let Ok(more) = snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                for d in more {
                    self.tracked_pids.insert(d);
                }
            }
            let _ = self.signal_tree(pid, SIGKILL);
        }
    }

    /// macOS 平台系统调用适配器
    pub struct CurrentOsAdapter;

    impl PlatformOsAdapter for CurrentOsAdapter {
        fn target() -> PlatformTarget {
            PlatformTarget::MacOs
        }

        fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
            apply_posix_os_policy(cmd, policy);
        }
    }

    pub(crate) fn set_std_creation_flags(_cmd: &mut std::process::Command, _flags: u32) {}

    pub(crate) fn prepare_process_group(cmd: &mut std::process::Command) {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    pub(crate) fn terminate_process_tree_step(pid: u32, force_kill: bool) -> std::io::Result<()> {
        let sig = if force_kill { SIGKILL } else { SIGTERM };
        send_signal_pgid(pid, sig).map(|_| ())
    }

    #[cfg(not(platform_branch_harness))]
    pub(crate) async fn terminate_process_tree_step_async(
        pid: u32,
        force_kill: bool,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let sig = if force_kill { SIGKILL } else { SIGTERM };
        send_signal_pgid(pid, sig)
    }

    pub(crate) fn is_process_alive(pid: u32) -> bool {
        probe_pid_alive(pid).unwrap_or(false)
    }

    #[cfg(not(platform_branch_harness))]
    pub(crate) async fn is_process_group_alive_async(pid: u32) -> std::io::Result<bool> {
        probe_pgid_alive(pid)
    }

    pub(crate) fn set_file_mode(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(mode);
        std::fs::set_permissions(path, perms)
    }

    #[allow(dead_code)]
    pub(crate) fn is_non_root_user() -> bool {
        unsafe { geteuid() != 0 }
    }

    pub(crate) fn set_executable_permissions(path: &std::path::Path) -> std::io::Result<()> {
        set_file_mode(path, 0o755)
    }

    pub(crate) fn is_executable_file(path: &std::path::Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
            return false;
        }
        let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        unsafe { access(c_path.as_ptr(), X_OK) == 0 }
    }

    pub(crate) fn split_os_path_bytes(bytes: &[u8]) -> Vec<std::path::PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        bytes
            .split(|&b| b == b':')
            .filter(|part| !part.is_empty())
            .map(|part| std::path::PathBuf::from(std::ffi::OsStr::from_bytes(part)))
            .collect()
    }

    pub(crate) fn path_buf_from_raw_bytes(bytes: &[u8]) -> Result<std::path::PathBuf, String> {
        use std::os::unix::ffi::OsStrExt;
        Ok(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
}

#[cfg(target_os = "macos")]
pub use os_adapter::CurrentOsAdapter as MacOsAdapter;

#[cfg(target_os = "linux")]
pub mod os_adapter {
    use super::{
        apply_posix_os_policy, PlatformOsAdapter, PlatformTarget, ProcessCommandAdapter,
        ProcessPolicy,
    };

    const SIGTERM: std::ffi::c_int = 15;
    const SIGKILL: std::ffi::c_int = 9;
    const X_OK: std::ffi::c_int = 1;
    const ESRCH: i32 = 3;
    const EPERM: i32 = 1;

    extern "C" {
        fn access(path: *const std::ffi::c_char, mode: std::ffi::c_int) -> std::ffi::c_int;
        fn kill(pid: std::ffi::c_int, sig: std::ffi::c_int) -> std::ffi::c_int;
        fn getpgrp() -> std::ffi::c_int;
        fn getpgid(pid: std::ffi::c_int) -> std::ffi::c_int;
        fn geteuid() -> u32;
    }

    fn current_pgrp() -> Option<u32> {
        let pg = unsafe { getpgrp() };
        (pg > 0).then_some(pg as u32)
    }

    fn getpgid_checked(pid: u32) -> Option<u32> {
        let Ok(raw_pid) = std::ffi::c_int::try_from(pid) else {
            return None;
        };
        if raw_pid <= 0 {
            return None;
        }
        let pg = unsafe { getpgid(raw_pid) };
        (pg > 0).then_some(pg as u32)
    }

    fn send_signal_raw(
        target: std::ffi::c_int,
        sig: std::ffi::c_int,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let rc = unsafe { kill(target, sig) };
        if rc == 0 {
            return Ok(super::ProcessSignalOutcome::Signaled);
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(ESRCH) => Ok(super::ProcessSignalOutcome::AlreadyExited),
            Some(EPERM) => Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("kill({target}, {sig}) permission denied: {err}"),
            )),
            _ => Err(err),
        }
    }

    fn send_signal_pgid(
        pgid: u32,
        sig: std::ffi::c_int,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let raw = std::ffi::c_int::try_from(pgid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PGID exceeds c_int")
        })?;
        if raw <= 1 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing to signal PGID <= 1",
            ));
        }
        send_signal_raw(-raw, sig)
    }

    fn send_signal_pid(
        pid: u32,
        sig: std::ffi::c_int,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let raw = std::ffi::c_int::try_from(pid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PID exceeds c_int")
        })?;
        if raw <= 1 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing to signal PID <= 1",
            ));
        }
        send_signal_raw(raw, sig)
    }

    fn probe_raw(target: std::ffi::c_int) -> std::io::Result<bool> {
        let rc = unsafe { kill(target, 0) };
        if rc == 0 {
            return Ok(true);
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(ESRCH) => Ok(false),
            Some(EPERM) => Ok(true),
            _ => Err(err),
        }
    }

    fn probe_pgid_alive(pgid: u32) -> std::io::Result<bool> {
        let raw = std::ffi::c_int::try_from(pgid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PGID exceeds c_int")
        })?;
        if raw <= 1 {
            return Ok(false);
        }
        probe_raw(-raw)
    }

    fn probe_pid_alive(pid: u32) -> std::io::Result<bool> {
        let raw = std::ffi::c_int::try_from(pid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PID exceeds c_int")
        })?;
        if raw <= 1 {
            return Ok(false);
        }
        probe_raw(raw)
    }

    fn scan_proc_environ_pids(rows: &[super::PsTreeRow], tree_id: &str) -> Vec<u32> {
        let needle = format!("TURRET_PROCESS_TREE_ID={tree_id}");
        let needle_bytes = needle.as_bytes();
        let mut matched = Vec::new();
        for row in rows {
            let Ok(env_bytes) = std::fs::read(format!("/proc/{}/environ", row.pid)) else {
                continue;
            };
            if env_bytes
                .split(|&b| b == 0)
                .any(|entry| entry == needle_bytes)
            {
                matched.push(row.pid);
            }
        }
        matched
    }

    fn snapshot_descendants_filtered(
        root_pid: u32,
        tree_id: &str,
        timeout: std::time::Duration,
    ) -> std::io::Result<Vec<u32>> {
        let tree_cmd = {
            let mut c = std::process::Command::new("ps");
            c.args(["-ax", "-o", "pid=,ppid=,pgid="])
                .env("LC_ALL", "C")
                .env("LANG", "C");
            c
        };
        let tree_out = super::run_command_output_bounded(tree_cmd, timeout)?;
        if !tree_out.status.success() {
            return Err(std::io::Error::other(format!(
                "ps -ax failed with {:?}",
                tree_out.status.code()
            )));
        }
        let rows = super::parse_ps_tree_output(&tree_out.stdout);

        let env_cmd = {
            let mut c = std::process::Command::new("ps");
            c.args(["eww", "-ax", "-o", "pid=,command="])
                .env("LC_ALL", "C")
                .env("LANG", "C");
            c
        };
        let mut env_pids = match super::run_command_output_bounded(env_cmd, timeout) {
            Ok(env_out) if env_out.status.success() => {
                super::parse_ps_env_token_pids(&env_out.stdout, tree_id)
            }
            _ => Vec::new(),
        };
        if env_pids.is_empty() && !tree_id.is_empty() {
            env_pids = scan_proc_environ_pids(&rows, tree_id);
        }

        let self_pid = std::process::id();
        let own_pgid = current_pgrp();
        let candidates =
            super::compute_posix_descendants(&rows, &env_pids, root_pid, self_pid, own_pgid);
        let mut filtered = Vec::with_capacity(candidates.len());
        for pid in candidates {
            if pid <= 1 || pid == self_pid {
                continue;
            }
            if let Some(pg) = getpgid_checked(pid) {
                if own_pgid == Some(pg) {
                    continue;
                }
                filtered.push(pid);
            }
        }
        Ok(filtered)
    }

    pub(crate) struct OsProcessTreeState {
        root_pid: Option<u32>,
        tree_id: String,
        tracked_pids: std::collections::BTreeSet<u32>,
    }

    impl OsProcessTreeState {
        pub(crate) fn new(tree_id: String) -> Self {
            Self {
                root_pid: None,
                tree_id,
                tracked_pids: std::collections::BTreeSet::new(),
            }
        }

        pub(crate) fn root_pid(&self) -> Option<u32> {
            self.root_pid
        }

        pub(crate) fn attach_pid(&mut self, pid: u32) {
            self.root_pid = Some(pid);
        }

        pub(crate) fn snapshot_descendants(&self) -> std::io::Result<Vec<u32>> {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                return Ok(Vec::new());
            };
            snapshot_descendants_filtered(pid, &self.tree_id, std::time::Duration::from_millis(200))
        }

        fn signal_tree(&mut self, root_pid: u32, sig: std::ffi::c_int) -> std::io::Result<()> {
            let self_pid = std::process::id();
            let own_pgid = current_pgrp();
            let mut first_err: Option<std::io::Error> = None;

            if root_pid > 1 && root_pid != self_pid && own_pgid != Some(root_pid) {
                if let Err(err) = send_signal_pgid(root_pid, sig) {
                    first_err = Some(err);
                }
            }

            let pids: Vec<u32> = self.tracked_pids.iter().copied().collect();
            for desc in pids {
                if desc <= 1 || desc == self_pid {
                    continue;
                }
                let Some(pgid) = getpgid_checked(desc) else {
                    continue;
                };
                if own_pgid == Some(pgid) {
                    continue;
                }
                if pgid > 1
                    && pgid != self_pid
                    && own_pgid != Some(pgid)
                    && (pgid == desc || self.tracked_pids.contains(&pgid))
                {
                    if let Err(err) = send_signal_pgid(pgid, sig) {
                        if first_err.is_none() {
                            first_err = Some(err);
                        }
                    }
                }
                if let Err(err) = send_signal_pid(desc, sig) {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }

            match first_err {
                Some(err) => Err(err),
                None => Ok(()),
            }
        }

        fn check_all_targets_exited(
            &mut self,
            root_pid: u32,
            last_probe_err: &mut Option<String>,
        ) -> bool {
            let pgid_alive = match probe_pgid_alive(root_pid) {
                Ok(alive) => alive,
                Err(err) => {
                    *last_probe_err = Some(err.to_string());
                    true
                }
            };
            let mut still_alive = std::collections::BTreeSet::new();
            for &desc in &self.tracked_pids {
                match probe_pid_alive(desc) {
                    Ok(true) => {
                        still_alive.insert(desc);
                    }
                    Ok(false) => {}
                    Err(err) => {
                        *last_probe_err = Some(err.to_string());
                        still_alive.insert(desc);
                    }
                }
            }
            self.tracked_pids = still_alive;
            !pgid_alive && self.tracked_pids.is_empty()
        }

        pub(crate) fn terminate_tree_sync(
            &mut self,
            _root_exited_early: bool,
            grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            try_reap();
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                return super::TerminationOutcome::ConfirmedExited;
            };
            let scan_timeout = std::time::Duration::from_millis(200);
            let poll_interval = std::time::Duration::from_millis(15);
            let mut scan_err: Option<String> = None;

            match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                Ok(descendants) => {
                    for d in descendants {
                        self.tracked_pids.insert(d);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            let mut probe_err = None;
            if self.check_all_targets_exited(pid, &mut probe_err) && scan_err.is_none() {
                try_reap();
                return super::TerminationOutcome::ConfirmedExited;
            }

            let term_err = self.signal_tree(pid, SIGTERM).err();

            let grace_start = std::time::Instant::now();
            loop {
                try_reap();
                let mut loop_err = None;
                if self.check_all_targets_exited(pid, &mut loop_err) {
                    match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                        Ok(more) if more.is_empty() => {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                        Ok(more) => {
                            for d in more {
                                self.tracked_pids.insert(d);
                            }
                        }
                        Err(err) => {
                            scan_err = Some(err.to_string());
                        }
                    }
                }
                let elapsed = grace_start.elapsed();
                if elapsed >= grace {
                    break;
                }
                std::thread::sleep(poll_interval.min(grace.saturating_sub(elapsed)));
            }

            match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                Ok(more) => {
                    for d in more {
                        self.tracked_pids.insert(d);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            if let Err(kill_err) = self.signal_tree(pid, SIGKILL) {
                try_reap();
                let detail = match term_err {
                    Some(te) => format!("{kill_err} (after SIGTERM error: {te})"),
                    None => kill_err.to_string(),
                };
                return super::TerminationOutcome::TerminationFailed(format!(
                    "Failed to SIGKILL POSIX process tree pid {pid}: {detail}"
                ));
            }

            let confirm_start = std::time::Instant::now();
            let mut last_probe_err = scan_err;
            loop {
                try_reap();
                let mut iter_probe_err = None;
                if self.check_all_targets_exited(pid, &mut iter_probe_err) {
                    match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                        Ok(more) if more.is_empty() => {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                        Ok(more) => {
                            for d in more {
                                self.tracked_pids.insert(d);
                            }
                            if let Err(kill_err) = self.signal_tree(pid, SIGKILL) {
                                try_reap();
                                return super::TerminationOutcome::TerminationFailed(format!(
                                    "Failed to SIGKILL newly discovered descendant for pid {pid}: {kill_err}"
                                ));
                            }
                        }
                        Err(err) => {
                            last_probe_err = Some(err.to_string());
                        }
                    }
                } else if iter_probe_err.is_some() {
                    last_probe_err = iter_probe_err;
                }

                let elapsed = confirm_start.elapsed();
                if elapsed >= confirm_timeout {
                    try_reap();
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                        Some(detail) => format!(
                            "POSIX process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                            confirm_timeout.as_millis()
                        ),
                        None => format!(
                            "POSIX process tree pid {pid} still has live processes after {}ms SIGKILL confirmation timeout (remaining={:?})",
                            confirm_timeout.as_millis(),
                            self.tracked_pids
                        ),
                    });
                }
                std::thread::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed)));
            }
        }

        #[cfg(not(platform_branch_harness))]
        pub(crate) async fn terminate_tree_async(
            &mut self,
            _root_exited_early: bool,
            grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            try_reap();
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                return super::TerminationOutcome::ConfirmedExited;
            };
            let scan_timeout = std::time::Duration::from_millis(200);
            let poll_interval = std::time::Duration::from_millis(15);
            let mut scan_err: Option<String> = None;

            match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                Ok(descendants) => {
                    for d in descendants {
                        self.tracked_pids.insert(d);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            let mut probe_err = None;
            if self.check_all_targets_exited(pid, &mut probe_err) && scan_err.is_none() {
                try_reap();
                return super::TerminationOutcome::ConfirmedExited;
            }

            let term_err = self.signal_tree(pid, SIGTERM).err();

            let grace_start = tokio::time::Instant::now();
            loop {
                try_reap();
                let mut loop_err = None;
                if self.check_all_targets_exited(pid, &mut loop_err) {
                    match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                        Ok(more) if more.is_empty() => {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                        Ok(more) => {
                            for d in more {
                                self.tracked_pids.insert(d);
                            }
                        }
                        Err(err) => {
                            scan_err = Some(err.to_string());
                        }
                    }
                }
                let elapsed = grace_start.elapsed();
                if elapsed >= grace {
                    break;
                }
                tokio::time::sleep(poll_interval.min(grace.saturating_sub(elapsed))).await;
            }

            match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                Ok(more) => {
                    for d in more {
                        self.tracked_pids.insert(d);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            if let Err(kill_err) = self.signal_tree(pid, SIGKILL) {
                try_reap();
                let detail = match term_err {
                    Some(te) => format!("{kill_err} (after SIGTERM error: {te})"),
                    None => kill_err.to_string(),
                };
                return super::TerminationOutcome::TerminationFailed(format!(
                    "Failed to SIGKILL POSIX process tree pid {pid}: {detail}"
                ));
            }

            let confirm_start = tokio::time::Instant::now();
            let mut last_probe_err = scan_err;
            loop {
                try_reap();
                let mut iter_probe_err = None;
                if self.check_all_targets_exited(pid, &mut iter_probe_err) {
                    match snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                        Ok(more) if more.is_empty() => {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                        Ok(more) => {
                            for d in more {
                                self.tracked_pids.insert(d);
                            }
                            if let Err(kill_err) = self.signal_tree(pid, SIGKILL) {
                                try_reap();
                                return super::TerminationOutcome::TerminationFailed(format!(
                                    "Failed to SIGKILL newly discovered descendant for pid {pid}: {kill_err}"
                                ));
                            }
                        }
                        Err(err) => {
                            last_probe_err = Some(err.to_string());
                        }
                    }
                } else if iter_probe_err.is_some() {
                    last_probe_err = iter_probe_err;
                }

                let elapsed = confirm_start.elapsed();
                if elapsed >= confirm_timeout {
                    try_reap();
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                        Some(detail) => format!(
                            "POSIX process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                            confirm_timeout.as_millis()
                        ),
                        None => format!(
                            "POSIX process tree pid {pid} still has live processes after {}ms SIGKILL confirmation timeout (remaining={:?})",
                            confirm_timeout.as_millis(),
                            self.tracked_pids
                        ),
                    });
                }
                tokio::time::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed)))
                    .await;
            }
        }

        pub(crate) fn drop_kill_sync(&mut self) {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                return;
            };
            let self_pid = std::process::id();
            let own_pgid = current_pgrp();
            if pid != self_pid && own_pgid != Some(pid) {
                let _ = send_signal_pgid(pid, SIGKILL);
            }
            let scan_timeout = std::time::Duration::from_millis(120);
            if let Ok(more) = snapshot_descendants_filtered(pid, &self.tree_id, scan_timeout) {
                for d in more {
                    self.tracked_pids.insert(d);
                }
            }
            let _ = self.signal_tree(pid, SIGKILL);
        }
    }

    /// Linux 平台系统调用适配器
    pub struct CurrentOsAdapter;

    impl PlatformOsAdapter for CurrentOsAdapter {
        fn target() -> PlatformTarget {
            PlatformTarget::Linux
        }

        fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
            apply_posix_os_policy(cmd, policy);
        }
    }

    pub(crate) fn set_std_creation_flags(_cmd: &mut std::process::Command, _flags: u32) {}

    pub(crate) fn prepare_process_group(cmd: &mut std::process::Command) {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    pub(crate) fn terminate_process_tree_step(pid: u32, force_kill: bool) -> std::io::Result<()> {
        let sig = if force_kill { SIGKILL } else { SIGTERM };
        send_signal_pgid(pid, sig).map(|_| ())
    }

    #[cfg(not(platform_branch_harness))]
    pub(crate) async fn terminate_process_tree_step_async(
        pid: u32,
        force_kill: bool,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let sig = if force_kill { SIGKILL } else { SIGTERM };
        send_signal_pgid(pid, sig)
    }

    pub(crate) fn is_process_alive(pid: u32) -> bool {
        probe_pid_alive(pid).unwrap_or(false)
    }

    #[cfg(not(platform_branch_harness))]
    pub(crate) async fn is_process_group_alive_async(pid: u32) -> std::io::Result<bool> {
        probe_pgid_alive(pid)
    }

    pub(crate) fn set_file_mode(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(mode);
        std::fs::set_permissions(path, perms)
    }

    #[allow(dead_code)]
    pub(crate) fn is_non_root_user() -> bool {
        unsafe { geteuid() != 0 }
    }

    pub(crate) fn set_executable_permissions(path: &std::path::Path) -> std::io::Result<()> {
        set_file_mode(path, 0o755)
    }

    pub(crate) fn is_executable_file(path: &std::path::Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
            return false;
        }
        let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        unsafe { access(c_path.as_ptr(), X_OK) == 0 }
    }

    pub(crate) fn split_os_path_bytes(bytes: &[u8]) -> Vec<std::path::PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        bytes
            .split(|&b| b == b':')
            .filter(|part| !part.is_empty())
            .map(|part| std::path::PathBuf::from(std::ffi::OsStr::from_bytes(part)))
            .collect()
    }

    pub(crate) fn path_buf_from_raw_bytes(bytes: &[u8]) -> Result<std::path::PathBuf, String> {
        use std::os::unix::ffi::OsStrExt;
        Ok(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
}

#[cfg(target_os = "linux")]
pub use os_adapter::CurrentOsAdapter as LinuxOsAdapter;

/// 获取当前运行宿主平台标识
pub fn current_platform() -> PlatformTarget {
    os_adapter::CurrentOsAdapter::target()
}

/// 返回指定平台默认的 Git 可执行文件名
pub fn default_git_program(target: PlatformTarget) -> &'static str {
    match target {
        PlatformTarget::Windows => "git.exe",
        PlatformTarget::MacOs | PlatformTarget::Linux => "git",
    }
}

/// 构造带跨平台进程与认证策略的 Git 命令描述
pub fn build_git_command_spec(
    target: PlatformTarget,
    program: Option<&str>,
    args: &[&str],
    cwd: Option<&str>,
    auth_mode: AuthMode,
    path_mode: PathResolutionMode,
) -> CommandSpec {
    let resolved_program = match program {
        Some(custom) => custom.to_string(),
        None => default_git_program(target).to_string(),
    };

    let creation_flags = match target {
        PlatformTarget::Windows => Some(CREATE_NO_WINDOW),
        PlatformTarget::MacOs | PlatformTarget::Linux => None,
    };

    let (suppress_terminal_prompt, env_overrides) = match auth_mode {
        AuthMode::BackgroundNonInteractive => (
            true,
            [
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GCM_INTERACTIVE", "never"),
                ("GIT_ASKPASS", ""),
                ("SSH_ASKPASS", ""),
                ("GIT_SSH_COMMAND", "ssh -o BatchMode=yes"),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
        ),
        AuthMode::ForegroundInteractive => (false, Vec::new()),
    };

    CommandSpec {
        program: resolved_program,
        args: args.iter().map(|arg| (*arg).to_string()).collect(),
        cwd: cwd.map(ToString::to_string),
        policy: ProcessPolicy {
            target,
            auth_mode,
            cancellation: CancellationPolicy::ProcessTree,
            path_mode,
            suppress_terminal_prompt,
            creation_flags,
            env_overrides,
        },
    }
}

/// 使用指定 OS 适配器将 ProcessPolicy 应用到底层命令适配器
pub fn apply_platform_process_flags_with_adapter<A: PlatformOsAdapter, C: ProcessCommandAdapter>(
    cmd: &mut C,
    policy: &ProcessPolicy,
) {
    cmd.record_apply_call();
    for (key, value) in &policy.env_overrides {
        cmd.set_env(key, value);
    }
    A::configure_command(cmd, policy);
}

/// 使用当前宿主 OS 适配器将 ProcessPolicy 应用到底层命令适配器
pub fn apply_platform_process_flags<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
    apply_platform_process_flags_with_adapter::<os_adapter::CurrentOsAdapter, C>(cmd, policy);
}

/// 通过指定 OS 适配器与底层命令适配器组装完整可执行命令
pub fn configure_command_with_adapter<A: PlatformOsAdapter, C: ProcessCommandAdapter>(
    spec: &CommandSpec,
) -> C {
    let mut cmd = C::new_command(&spec.program);
    for arg in &spec.args {
        cmd.push_arg(arg);
    }
    if let Some(cwd) = &spec.cwd {
        cmd.set_cwd(cwd);
    }
    apply_platform_process_flags_with_adapter::<A, C>(&mut cmd, &spec.policy);
    cmd
}

/// 组装面向当前宿主的可执行 `std::process::Command`（先剥离继承 `GIT_*`，再注入受控策略环境变量）
pub fn build_std_command(spec: &CommandSpec) -> std::process::Command {
    let mut cmd = std::process::Command::new(&spec.program);
    for arg in &spec.args {
        cmd.arg(arg);
    }
    if let Some(cwd) = &spec.cwd {
        cmd.current_dir(cwd);
    }
    strip_inherited_git_env(&mut cmd);
    apply_platform_process_flags(&mut cmd, &spec.policy);
    cmd
}

/// 基于无损 `OsCommandSpec` 组装可执行 `std::process::Command`（先剥离继承 `GIT_*`，再注入受控策略环境变量）
pub fn build_std_command_os(spec: &OsCommandSpec) -> std::process::Command {
    let mut cmd = std::process::Command::new(&spec.program);
    for arg in &spec.args {
        cmd.arg(arg);
    }
    if let Some(cwd) = &spec.cwd {
        cmd.current_dir(cwd);
    }
    strip_inherited_git_env(&mut cmd);
    apply_platform_process_flags(&mut cmd, &spec.policy);
    cmd
}

/// 跨平台子进程树监管句柄（POSIX 联合管控 PGID 与脱离进程组的后代，Windows 绑定 Job Object）
pub struct ProcessTreeHandle {
    inner: os_adapter::OsProcessTreeState,
}

impl ProcessTreeHandle {
    /// 为待启动命令注入进程树追踪标识并准备独立进程组
    pub fn prepare(cmd: &mut std::process::Command) -> Self {
        let seq = PROCESS_TREE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tree_id = format!("{}-{seq}", std::process::id());
        cmd.env("TURRET_PROCESS_TREE_ID", &tree_id);
        prepare_process_group(cmd);
        Self {
            inner: os_adapter::OsProcessTreeState::new(tree_id),
        }
    }

    /// 绑定已启动根进程的 PID（Windows 立即通过 `OpenProcess` 挂载到 Job Object）
    pub fn attach_pid(&mut self, pid: u32) {
        self.inner.attach_pid(pid);
    }

    /// 返回当前已绑定的根进程 PID
    pub fn pid(&self) -> Option<u32> {
        self.inner.root_pid()
    }

    /// 快照当前仍存活的受控后代进程 PID 列表
    pub fn snapshot_descendants(&self) -> std::io::Result<Vec<u32>> {
        self.inner.snapshot_descendants()
    }

    /// 同步终止整棵进程树并返回严格三态结果（探活前后持续调用 `try_reap` 防止 POSIX 僵尸死锁）
    pub fn terminate_tree_sync(
        &mut self,
        root_exited_early: bool,
        grace: std::time::Duration,
        confirm_timeout: std::time::Duration,
        try_reap: impl FnMut(),
    ) -> TerminationOutcome {
        self.inner
            .terminate_tree_sync(root_exited_early, grace, confirm_timeout, try_reap)
    }

    /// 异步终止整棵进程树并返回严格三态结果（探活前后持续调用 `try_reap` 防止 POSIX 僵尸死锁）
    #[cfg(not(platform_branch_harness))]
    pub async fn terminate_tree_async(
        &mut self,
        root_exited_early: bool,
        grace: std::time::Duration,
        confirm_timeout: std::time::Duration,
        try_reap: impl FnMut(),
    ) -> TerminationOutcome {
        self.inner
            .terminate_tree_async(root_exited_early, grace, confirm_timeout, try_reap)
            .await
    }

    /// Drop 阶段的同步 OS 级强杀兜底（零异步运行时依赖）
    pub fn drop_kill_sync(&mut self) {
        self.inner.drop_kill_sync();
    }
}

/// 将原始字节路径无损转换为平台 `PathBuf`（POSIX 保留原始字节，Windows 按 UTF-8 校验）
pub fn path_buf_from_raw_bytes(bytes: &[u8]) -> Result<std::path::PathBuf, String> {
    os_adapter::path_buf_from_raw_bytes(bytes)
}

/// 为子进程配置独立进程组（POSIX 设置 `process_group(0)`，Windows 保持空操作避免覆盖 `CREATE_NO_WINDOW`）
pub fn prepare_process_group(cmd: &mut std::process::Command) {
    os_adapter::prepare_process_group(cmd);
}

/// 按进程树终止指定 PID（POSIX 向 `-pid` 发送 SIGTERM/SIGKILL，Windows 调用 `taskkill /F /T`）
pub fn terminate_process_tree_step(pid: u32, force_kill: bool) -> std::io::Result<()> {
    if pid == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Refusing to terminate process ID 0",
        ));
    }
    os_adapter::terminate_process_tree_step(pid, force_kill)
}

/// 异步按进程树终止指定 PID，区分已发送信号与进程组已退出（真实失败返回 Err）
#[cfg(not(platform_branch_harness))]
pub async fn terminate_process_tree_step_async(
    pid: u32,
    force_kill: bool,
) -> std::io::Result<ProcessSignalOutcome> {
    if pid == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Refusing to terminate process ID 0",
        ));
    }
    os_adapter::terminate_process_tree_step_async(pid, force_kill).await
}

/// 检查指定 PID 进程是否仍存活
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    os_adapter::is_process_alive(pid)
}

/// 异步检测指定进程组（`-pid`）是否仍有成员存活
#[cfg(not(platform_branch_harness))]
pub async fn is_process_group_alive_async(pid: u32) -> std::io::Result<bool> {
    if pid == 0 {
        return Ok(false);
    }
    os_adapter::is_process_group_alive_async(pid).await
}

/// 为脚本或可执行文件设置可执行权限（POSIX 设为 `0o755`，Windows 为空操作）
pub fn set_executable_permissions(path: &std::path::Path) -> std::io::Result<()> {
    os_adapter::set_executable_permissions(path)
}

/// 检查路径是否为真实可执行普通文件（POSIX 校验 `is_file() && access(X_OK) == 0`，Windows 校验 `is_file()`）
pub fn is_executable_file(path: &std::path::Path) -> bool {
    os_adapter::is_executable_file(path)
}

/// 无损切分操作系统 `PATH` 原始字节序列（POSIX 按 `b':'` 保留非 UTF-8 路径，Windows 按 `split_paths`）
pub fn split_os_path_bytes(bytes: &[u8]) -> Vec<std::path::PathBuf> {
    os_adapter::split_os_path_bytes(bytes)
}

/// 将原始文本归一化为 LF 内容并逐行记录原始行尾（无损支持 LF / CRLF / 混合行尾）
pub fn normalize_text(raw: &str) -> NormalizedText {
    let mut content = String::with_capacity(raw.len());
    let mut line_endings = Vec::new();
    let bytes = raw.as_bytes();
    let mut idx = 0usize;

    while idx < bytes.len() {
        if bytes[idx] == b'\r' && idx + 1 < bytes.len() && bytes[idx + 1] == b'\n' {
            content.push('\n');
            line_endings.push(LineEnding::Crlf);
            idx += 2;
        } else if bytes[idx] == b'\n' {
            content.push('\n');
            line_endings.push(LineEnding::Lf);
            idx += 1;
        } else {
            let ch = raw[idx..].chars().next().expect("valid utf-8 boundary");
            content.push(ch);
            idx += ch.len_utf8();
        }
    }

    let has_crlf = line_endings.contains(&LineEnding::Crlf);
    let has_lf = line_endings.contains(&LineEnding::Lf);
    let line_ending = match (has_crlf, has_lf) {
        (true, true) => LineEnding::Mixed,
        (true, false) => LineEnding::Crlf,
        _ => LineEnding::Lf,
    };
    let has_trailing_newline = raw.ends_with('\n');

    NormalizedText {
        content,
        line_ending,
        line_endings,
        has_trailing_newline,
    }
}

/// 根据 NormalizedText 逐行记录的行尾与末尾换行标志无损还原原始字节形式
pub fn restore_text(norm: &NormalizedText) -> String {
    let mut content = norm.content.clone();
    if norm.has_trailing_newline && !content.ends_with('\n') {
        content.push('\n');
    } else if !norm.has_trailing_newline && content.ends_with('\n') {
        content.pop();
    }

    let fallback_ending = match norm.line_ending {
        LineEnding::Crlf => LineEnding::Crlf,
        LineEnding::Lf | LineEnding::Mixed => LineEnding::Lf,
    };

    let mut restored = String::with_capacity(content.len() + norm.line_endings.len());
    let mut newline_idx = 0usize;
    for ch in content.chars() {
        if ch == '\n' {
            let ending = norm
                .line_endings
                .get(newline_idx)
                .copied()
                .unwrap_or(fallback_ending);
            newline_idx += 1;
            match ending {
                LineEnding::Crlf => restored.push_str("\r\n"),
                LineEnding::Lf | LineEnding::Mixed => restored.push('\n'),
            }
        } else {
            restored.push(ch);
        }
    }
    restored
}

fn collapse_slashes(input: &str, preserve_leading_unc: bool) -> String {
    if preserve_leading_unc && input.starts_with("//?/") {
        let rest = &input[4..];
        let mut out = String::with_capacity(input.len());
        out.push_str("//?/");
        let mut prev_slash = false;
        for ch in rest.chars() {
            if ch == '/' {
                if !prev_slash {
                    out.push('/');
                }
                prev_slash = true;
            } else {
                prev_slash = false;
                out.push(ch);
            }
        }
        return out;
    }

    let is_unc = preserve_leading_unc && input.starts_with("//") && !input.starts_with("///");
    let (prefix, rest) = if is_unc {
        ("//", input.trim_start_matches('/'))
    } else {
        ("", input)
    };
    let mut out = String::with_capacity(input.len());
    out.push_str(prefix);
    let mut prev_slash = false;
    for ch in rest.chars() {
        if ch == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            prev_slash = false;
            out.push(ch);
        }
    }
    out
}

fn is_windows_extended_drive_root(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() == 7
        && bytes.starts_with(b"//?/")
        && bytes[4].is_ascii_alphabetic()
        && bytes[5] == b':'
        && bytes[6] == b'/'
}

fn is_windows_extended_unc_root(path: &str) -> bool {
    let bytes = path.as_bytes();
    if bytes.len() < 8 || !bytes[..8].eq_ignore_ascii_case(b"//?/UNC/") {
        return false;
    }
    let rest = &path[8..];
    if rest.is_empty() {
        return true;
    }
    let Some(without_trailing) = rest.strip_suffix('/') else {
        return false;
    };
    let mut segments = without_trailing.split('/');
    matches!(
        (segments.next(), segments.next(), segments.next()),
        (Some(server), Some(share), None) if !server.is_empty() && !share.is_empty()
    )
}

fn is_windows_unc_share_root(path: &str) -> bool {
    if !path.starts_with("//") || path.starts_with("///") || path.starts_with("//?/") {
        return false;
    }
    let trimmed = path.trim_end_matches('/');
    let rest = &trimmed[2..];
    let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    parts.len() == 2 && path.ends_with('/')
}

fn trim_trailing_slash(mut path: String, target: PlatformTarget) -> String {
    while path.ends_with('/') {
        if path == "/" {
            break;
        }
        if target == PlatformTarget::Windows {
            if path == "//"
                || is_windows_extended_drive_root(&path)
                || is_windows_extended_unc_root(&path)
                || is_windows_unc_share_root(&path)
            {
                break;
            }
            let bytes = path.as_bytes();
            if bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                break;
            }
        }
        path.pop();
    }
    path
}

/// 归一化 OS 文件系统路径与界面展示路径（保留 Windows 盘根、`\\?\C:\` 扩展盘根与 UNC 根，POSIX 保留字面反斜杠）
/// 注：Git 内部历史/索引路径标识请使用 [`GitRawPath`]，禁止对历史对象路径执行反斜杠替换。
pub fn normalize_os_path(raw: &str, target: PlatformTarget) -> NormalizedPath {
    let converted = match target {
        PlatformTarget::Windows => raw.replace('\\', "/"),
        PlatformTarget::MacOs | PlatformTarget::Linux => raw.to_string(),
    };
    let collapsed = collapse_slashes(&converted, target == PlatformTarget::Windows);
    let git_path = trim_trailing_slash(collapsed, target);
    let display_path = format_display_path(&git_path, target);
    NormalizedPath {
        git_path,
        display_path,
        target,
    }
}

/// 兼容别名：归一化操作系统路径（Git 历史对象路径请使用 [`GitRawPath`]）
pub fn normalize_git_path(raw: &str, target: PlatformTarget) -> NormalizedPath {
    normalize_os_path(raw, target)
}

/// 将归一化后的路径格式化为目标平台界面展示路径
pub fn format_display_path(git_path: &str, target: PlatformTarget) -> String {
    match target {
        PlatformTarget::Windows => git_path.replace('/', "\\"),
        PlatformTarget::MacOs | PlatformTarget::Linux => git_path.to_string(),
    }
}

#[cfg(test)]
mod platform_args {
    use super::*;

    fn has_env(envs: &[(String, String)], key: &str, value: &str) -> bool {
        envs.iter().any(|(k, v)| k == key && v == value)
    }

    #[test]
    fn windows_command_spec_enforces_create_no_window_and_auth_separation() {
        let bg = build_git_command_spec(
            PlatformTarget::Windows,
            None,
            &["fetch", "--prune", "origin"],
            Some("C:\\Users\\dev\\repo"),
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        assert_eq!(bg.program, "git.exe");
        assert_eq!(bg.args, vec!["fetch", "--prune", "origin"]);
        assert_eq!(bg.cwd.as_deref(), Some("C:\\Users\\dev\\repo"));
        assert_eq!(bg.policy.target, PlatformTarget::Windows);
        assert_eq!(bg.policy.creation_flags, Some(CREATE_NO_WINDOW));
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
        assert!(bg.policy.suppress_terminal_prompt);
        assert_eq!(bg.policy.cancellation, CancellationPolicy::ProcessTree);
        assert_eq!(bg.policy.path_mode, PathResolutionMode::BuiltinFastPaths);
        assert!(has_env(
            &bg.policy.env_overrides,
            "GIT_TERMINAL_PROMPT",
            "0"
        ));
        assert!(has_env(
            &bg.policy.env_overrides,
            "GCM_INTERACTIVE",
            "never"
        ));
        assert!(has_env(&bg.policy.env_overrides, "GIT_ASKPASS", ""));
        assert!(has_env(&bg.policy.env_overrides, "SSH_ASKPASS", ""));

        let fg = build_git_command_spec(
            PlatformTarget::Windows,
            Some("C:\\Program Files\\Git\\cmd\\git.exe"),
            &["push", "origin", "main"],
            None,
            AuthMode::ForegroundInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        assert_eq!(fg.program, "C:\\Program Files\\Git\\cmd\\git.exe");
        assert_eq!(fg.policy.creation_flags, Some(CREATE_NO_WINDOW));
        assert!(!fg.policy.suppress_terminal_prompt);
        assert!(fg.policy.env_overrides.is_empty());
    }

    #[test]
    fn macos_command_spec_omits_creation_flags_and_supports_async_shell() {
        let bg = build_git_command_spec(
            PlatformTarget::MacOs,
            None,
            &["fetch", "--all"],
            Some("/Users/dev/repo with space"),
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::AsyncLoginShell,
        );
        assert_eq!(bg.program, "git");
        assert_eq!(bg.policy.target, PlatformTarget::MacOs);
        assert_eq!(bg.policy.creation_flags, None);
        assert!(bg.policy.suppress_terminal_prompt);
        assert_eq!(bg.policy.path_mode, PathResolutionMode::AsyncLoginShell);
        assert_eq!(bg.policy.cancellation, CancellationPolicy::ProcessTree);
        assert!(has_env(
            &bg.policy.env_overrides,
            "GIT_TERMINAL_PROMPT",
            "0"
        ));
        assert!(has_env(
            &bg.policy.env_overrides,
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes",
        ));

        let fg = build_git_command_spec(
            PlatformTarget::MacOs,
            Some("/opt/homebrew/bin/git"),
            &["commit", "-S"],
            None,
            AuthMode::ForegroundInteractive,
            PathResolutionMode::AsyncLoginShell,
        );
        assert_eq!(fg.program, "/opt/homebrew/bin/git");
        assert_eq!(fg.policy.creation_flags, None);
        assert!(!fg.policy.suppress_terminal_prompt);
        assert!(fg.policy.env_overrides.is_empty());
    }

    #[test]
    fn recording_and_std_adapters_share_production_flag_application() {
        assert_eq!(default_git_program(PlatformTarget::Windows), "git.exe");
        assert_eq!(default_git_program(PlatformTarget::MacOs), "git");
        assert_eq!(default_git_program(PlatformTarget::Linux), "git");
        assert_eq!(current_platform(), os_adapter::CurrentOsAdapter::target());

        let spec = build_git_command_spec(
            current_platform(),
            None,
            &["--version"],
            Some("/tmp/turret-cwd"),
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );

        let recorded: RecordingCommandAdapter = configure_command_with_adapter::<
            os_adapter::CurrentOsAdapter,
            RecordingCommandAdapter,
        >(&spec);
        assert_eq!(recorded.program, spec.program);
        assert_eq!(recorded.args, vec!["--version"]);
        assert_eq!(recorded.cwd.as_deref(), Some("/tmp/turret-cwd"));
        assert_eq!(recorded.apply_count, 1);
        assert!(has_env(&recorded.env, "GIT_TERMINAL_PROMPT", "0"));
        assert_eq!(recorded.creation_flags, spec.policy.creation_flags);

        let mut direct_sink = RecordingCommandAdapter::new_command("git.exe");
        let win_spec = build_git_command_spec(
            PlatformTarget::Windows,
            None,
            &["--version"],
            None,
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        apply_windows_os_policy_to(&mut direct_sink, &win_spec.policy);
        assert_eq!(direct_sink.creation_flags, Some(CREATE_NO_WINDOW));

        let mut std_win_cmd = std::process::Command::new("git.exe");
        apply_windows_os_policy_to(&mut std_win_cmd, &win_spec.policy);

        let std_cmd = build_std_command(&spec);
        let applied_prompt = std_cmd.get_envs().any(|(k, v)| {
            k == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT") && v == Some(std::ffi::OsStr::new("0"))
        });
        assert!(applied_prompt);
    }

    #[test]
    fn text_normalization_roundtrips_lf_crlf_and_mixed_line_endings() {
        let cases = [
            ("", LineEnding::Lf, false),
            ("alpha\nbeta", LineEnding::Lf, false),
            ("alpha\nbeta\n", LineEnding::Lf, true),
            ("alpha\r\nbeta", LineEnding::Crlf, false),
            ("alpha\r\nbeta\r\n", LineEnding::Crlf, true),
            ("\r\n", LineEnding::Crlf, true),
            ("a\r\nb\nc", LineEnding::Mixed, false),
            ("a\nb\r\n", LineEnding::Mixed, true),
        ];

        for (raw, expected_ending, expected_trailing) in cases {
            let norm = normalize_text(raw);
            assert_eq!(norm.line_ending, expected_ending);
            assert_eq!(norm.has_trailing_newline, expected_trailing);
            assert!(!norm.content.contains("\r\n"));
            assert_eq!(restore_text(&norm), raw);
        }

        let extra_cr = normalize_text("a\r\r\n");
        assert_eq!(extra_cr.line_ending, LineEnding::Crlf);
        assert!(extra_cr.has_trailing_newline);
        assert_eq!(restore_text(&extra_cr), "a\r\r\n");
    }

    #[test]
    fn path_normalization_preserves_windows_roots_and_git_raw_path_is_lossless() {
        let win = normalize_os_path(
            "C:\\Users\\开发者\\repo//src\\main.rs\\",
            PlatformTarget::Windows,
        );
        assert_eq!(win.git_path, "C:/Users/开发者/repo/src/main.rs");
        assert_eq!(win.display_path, "C:\\Users\\开发者\\repo\\src\\main.rs");

        let win_root = normalize_os_path("C:\\", PlatformTarget::Windows);
        assert_eq!(win_root.git_path, "C:/");
        assert_eq!(win_root.display_path, "C:\\");

        let win_ext_root = normalize_os_path("\\\\?\\C:\\", PlatformTarget::Windows);
        assert_eq!(win_ext_root.git_path, "//?/C:/");
        assert_eq!(win_ext_root.display_path, "\\\\?\\C:\\");

        let win_ext_sub = normalize_os_path("\\\\?\\C:\\repo\\sub\\", PlatformTarget::Windows);
        assert_eq!(win_ext_sub.git_path, "//?/C:/repo/sub");
        assert_eq!(win_ext_sub.display_path, "\\\\?\\C:\\repo\\sub");

        let win_unc_root = normalize_os_path("\\\\server\\share\\", PlatformTarget::Windows);
        assert_eq!(win_unc_root.git_path, "//server/share/");
        assert_eq!(win_unc_root.display_path, "\\\\server\\share\\");

        let win_ext_unc_prefix = normalize_os_path("\\\\?\\UNC\\", PlatformTarget::Windows);
        assert_eq!(win_ext_unc_prefix.git_path, "//?/UNC/");
        assert_eq!(win_ext_unc_prefix.display_path, "\\\\?\\UNC\\");

        let win_ext_unc_root =
            normalize_os_path("\\\\?\\UNC\\fileserver\\share\\", PlatformTarget::Windows);
        assert_eq!(win_ext_unc_root.git_path, "//?/UNC/fileserver/share/");
        assert_eq!(
            win_ext_unc_root.display_path,
            "\\\\?\\UNC\\fileserver\\share\\"
        );

        let win_ext_unc_slash_root =
            normalize_os_path("//?/UNC/fileserver/share/", PlatformTarget::Windows);
        assert_eq!(win_ext_unc_slash_root.git_path, "//?/UNC/fileserver/share/");
        assert_eq!(
            win_ext_unc_slash_root.display_path,
            "\\\\?\\UNC\\fileserver\\share\\"
        );

        let win_ext_unc_lower =
            normalize_os_path("\\\\?\\unc\\fileserver\\share\\", PlatformTarget::Windows);
        assert_eq!(win_ext_unc_lower.git_path, "//?/unc/fileserver/share/");
        assert_eq!(
            win_ext_unc_lower.display_path,
            "\\\\?\\unc\\fileserver\\share\\"
        );

        let win_ext_unc_sub = normalize_os_path(
            "\\\\?\\UNC\\fileserver\\share\\dir\\",
            PlatformTarget::Windows,
        );
        assert_eq!(win_ext_unc_sub.git_path, "//?/UNC/fileserver/share/dir");
        assert_eq!(
            win_ext_unc_sub.display_path,
            "\\\\?\\UNC\\fileserver\\share\\dir"
        );

        let slash_raw = GitRawPath::from_git_str("a/b");
        let backslash_raw = GitRawPath::from_git_str("a\\b");
        assert_ne!(slash_raw, backslash_raw);
        assert_eq!(slash_raw.to_bytes().unwrap(), b"a/b");
        assert_eq!(backslash_raw.to_bytes().unwrap(), b"a\\b");
    }

    #[test]
    fn strip_inherited_git_env_removes_all_13_variables() {
        assert_eq!(INHERITED_GIT_ENV_VARS.len(), 13);
        let mut cmd = std::process::Command::new("git");
        for var in INHERITED_GIT_ENV_VARS {
            cmd.env(var, "contaminated");
        }
        cmd.env("KEEP_ME", "ok");
        strip_inherited_git_env(&mut cmd);

        let envs: Vec<(String, Option<String>)> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|val| val.to_string_lossy().into_owned()),
                )
            })
            .collect();

        for var in INHERITED_GIT_ENV_VARS {
            assert!(
                envs.iter().any(|(k, v)| k == var && v.is_none()),
                "Expected {var} to be marked env_remove"
            );
        }
        assert!(envs
            .iter()
            .any(|(k, v)| k == "KEEP_ME" && v.as_deref() == Some("ok")));
    }

    #[test]
    fn split_os_path_bytes_and_executable_check_work_across_platforms() {
        if matches!(
            current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            let paths = split_os_path_bytes(b"/usr/bin::/opt/\xff/bin:");
            assert_eq!(paths.len(), 2);
            assert_eq!(paths[0].as_os_str().as_encoded_bytes(), b"/usr/bin");
            assert_eq!(paths[1].as_os_str().as_encoded_bytes(), b"/opt/\xff/bin");
        } else {
            let paths = split_os_path_bytes(br"C:\Windows\System32;C:\Program Files\Git\cmd");
            assert_eq!(paths.len(), 2);
        }

        let tmp_dir = ExclusiveTempDir::new_or_panic("turret-platform-exec-check");
        assert!(!is_executable_file(tmp_dir.path()));

        let file_path = tmp_dir.path().join("tool");
        std::fs::write(&file_path, "#!/bin/sh\n").expect("write temp file");
        if matches!(
            current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            assert!(!is_executable_file(&file_path));

            // 0o641（owner 无执行位、other 有执行位）文件在非 root 下必须判定为不可执行
            let file_0641 = tmp_dir.path().join("tool_0641");
            std::fs::write(&file_0641, "#!/bin/sh\n").expect("write 0641 file");
            os_adapter::set_file_mode(&file_0641, 0o641).expect("set 0641 mode");
            if os_adapter::is_non_root_user() {
                assert!(
                    !is_executable_file(&file_0641),
                    "0o641 owned by current non-root user must not pass access(X_OK)"
                );
            }
        }
        set_executable_permissions(&file_path).expect("set exec permissions");
        assert!(is_executable_file(&file_path));
    }

    #[test]
    fn strip_inherited_git_env_and_windows_collision_boundary_work_case_insensitively() {
        assert!(is_git_env_key(std::ffi::OsStr::new("GIT_TRACE")));
        assert!(is_git_env_key(std::ffi::OsStr::new("git_config")));
        assert!(is_git_env_key(std::ffi::OsStr::new("Git_Template_Dir")));
        assert!(!is_git_env_key(std::ffi::OsStr::new("MY_GIT_VAR")));

        // 验证 build_std_command 与 build_std_command_os 均在注入策略变量前执行清理，不会误删 GIT_TERMINAL_PROMPT
        let spec = build_git_command_spec(
            current_platform(),
            None,
            &["status"],
            None,
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let cmd = build_std_command(&spec);
        assert!(cmd.get_envs().any(|(k, v)| {
            k == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT") && v == Some(std::ffi::OsStr::new("0"))
        }));
        assert!(cmd.get_envs().any(|(k, v)| {
            k == std::ffi::OsStr::new("GIT_ASKPASS") && v == Some(std::ffi::OsStr::new(""))
        }));

        let os_spec = OsCommandSpec {
            program: std::ffi::OsString::from("git"),
            args: vec![std::ffi::OsString::from("status")],
            cwd: None,
            policy: spec.policy.clone(),
        };
        let os_cmd = build_std_command_os(&os_spec);
        assert!(os_cmd.get_envs().any(|(k, v)| {
            k == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT") && v == Some(std::ffi::OsStr::new("0"))
        }));

        // 验证 strip_unconfigured_inherited_git_env 保留显式设置的 GIT_TERMINAL_PROMPT
        let mut raw_cmd = std::process::Command::new("git");
        raw_cmd.env("GIT_TERMINAL_PROMPT", "0");
        raw_cmd.env("CUSTOM_VAR", "keep");
        strip_unconfigured_inherited_git_env(&mut raw_cmd);
        assert!(raw_cmd.get_envs().any(|(k, v)| {
            k == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT") && v == Some(std::ffi::OsStr::new("0"))
        }));
        assert!(raw_cmd.get_envs().any(|(k, v)| {
            k == std::ffi::OsStr::new("CUSTOM_VAR") && v == Some(std::ffi::OsStr::new("keep"))
        }));

        // 校验 Windows EnvKey 大小写折叠冲突场景与 POSIX 大小写精确匹配场景
        assert!(env_keys_match_for_target(
            PlatformTarget::Windows,
            std::ffi::OsStr::new("Git_Terminal_Prompt"),
            std::ffi::OsStr::new("GIT_TERMINAL_PROMPT"),
        ));
        assert!(!env_keys_match_for_target(
            PlatformTarget::MacOs,
            std::ffi::OsStr::new("Git_Terminal_Prompt"),
            std::ffi::OsStr::new("GIT_TERMINAL_PROMPT"),
        ));
        assert!(!env_keys_match_for_target(
            PlatformTarget::Linux,
            std::ffi::OsStr::new("Git_Terminal_Prompt"),
            std::ffi::OsStr::new("GIT_TERMINAL_PROMPT"),
        ));
    }

    #[test]
    fn windows_supervision_policy_fault_injection_covers_all_branches() {
        struct MockWinOps {
            terminate_job_results:
                std::collections::VecDeque<std::io::Result<ProcessSignalOutcome>>,
            fallback_results: std::collections::VecDeque<std::io::Result<ProcessSignalOutcome>>,
            alive_results: std::collections::VecDeque<std::io::Result<bool>>,
            job_calls: usize,
            fallback_calls: usize,
            alive_calls: usize,
        }

        impl WindowsSupervisionOps for MockWinOps {
            fn terminate_job(&mut self) -> std::io::Result<ProcessSignalOutcome> {
                self.job_calls += 1;
                self.terminate_job_results
                    .pop_front()
                    .unwrap_or(Ok(ProcessSignalOutcome::Signaled))
            }

            fn terminate_root_fallback(
                &mut self,
                _pid: u32,
            ) -> std::io::Result<ProcessSignalOutcome> {
                self.fallback_calls += 1;
                self.fallback_results
                    .pop_front()
                    .unwrap_or(Ok(ProcessSignalOutcome::Signaled))
            }

            fn is_tree_alive(&mut self, _pid: u32) -> std::io::Result<bool> {
                self.alive_calls += 1;
                self.alive_results.pop_front().unwrap_or(Ok(false))
            }
        }

        let base_policy = WindowsSupervisionPolicy {
            root_exited_early: true,
            job_assigned: true,
            confirm_timeout: std::time::Duration::from_millis(40),
            poll_interval: std::time::Duration::from_millis(15),
        };

        // 1. 根进程先退出 + 已绑定 Job Object -> 仍执行 TerminateJobObject 并确认退出
        let mut ops1 = MockWinOps {
            terminate_job_results: [Ok(ProcessSignalOutcome::Signaled)].into(),
            fallback_results: [].into(),
            alive_results: [Ok(true), Ok(false)].into(),
            job_calls: 0,
            fallback_calls: 0,
            alive_calls: 0,
        };
        let out1 = execute_windows_termination_policy(&mut ops1, 4242, base_policy, |_| {});
        assert_eq!(out1, TerminationOutcome::ConfirmedExited);
        assert_eq!(ops1.job_calls, 1);
        assert_eq!(ops1.fallback_calls, 0);

        // 2. 根进程先退出 + 未绑定 Job Object -> 返回 ExitUnconfirmed
        let mut ops2 = MockWinOps {
            terminate_job_results: [].into(),
            fallback_results: [Ok(ProcessSignalOutcome::Signaled)].into(),
            alive_results: [].into(),
            job_calls: 0,
            fallback_calls: 0,
            alive_calls: 0,
        };
        let out2 = execute_windows_termination_policy(
            &mut ops2,
            4242,
            WindowsSupervisionPolicy {
                job_assigned: false,
                ..base_policy
            },
            |_| {},
        );
        assert!(matches!(out2, TerminationOutcome::ExitUnconfirmed(_)));
        assert_eq!(ops2.job_calls, 0);
        assert_eq!(ops2.fallback_calls, 1);

        // 3. TerminateJobObject 返回 AlreadyExited -> 返回 ConfirmedExited
        let mut ops3 = MockWinOps {
            terminate_job_results: [Ok(ProcessSignalOutcome::AlreadyExited)].into(),
            fallback_results: [].into(),
            alive_results: [].into(),
            job_calls: 0,
            fallback_calls: 0,
            alive_calls: 0,
        };
        let out3 = execute_windows_termination_policy(&mut ops3, 4242, base_policy, |_| {});
        assert_eq!(out3, TerminationOutcome::ConfirmedExited);

        // 4. TerminateJobObject 返回 Err -> 触发回退并返回 TerminationFailed
        let mut ops4 = MockWinOps {
            terminate_job_results: [Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "access denied",
            ))]
            .into(),
            fallback_results: [Ok(ProcessSignalOutcome::Signaled)].into(),
            alive_results: [].into(),
            job_calls: 0,
            fallback_calls: 0,
            alive_calls: 0,
        };
        let out4 = execute_windows_termination_policy(&mut ops4, 4242, base_policy, |_| {});
        assert!(matches!(out4, TerminationOutcome::TerminationFailed(_)));
        assert_eq!(ops4.fallback_calls, 1);

        // 5. TerminateJobObject 后探活持续报错 -> 返回 ExitUnconfirmed
        let mut ops5 = MockWinOps {
            terminate_job_results: [Ok(ProcessSignalOutcome::Signaled)].into(),
            fallback_results: [].into(),
            alive_results: [
                Err(std::io::Error::other("query fail 1")),
                Err(std::io::Error::other("query fail 2")),
                Err(std::io::Error::other("query fail 3")),
                Err(std::io::Error::other("query fail 4")),
            ]
            .into(),
            job_calls: 0,
            fallback_calls: 0,
            alive_calls: 0,
        };
        let out5 = execute_windows_termination_policy(&mut ops5, 4242, base_policy, |_| {});
        assert!(matches!(out5, TerminationOutcome::ExitUnconfirmed(_)));
        assert!(ops5.alive_calls >= 2);

        // 6. 进程树在确认超时内持续存活 -> 返回 ExitUnconfirmed
        let mut ops6 = MockWinOps {
            terminate_job_results: [Ok(ProcessSignalOutcome::Signaled)].into(),
            fallback_results: [].into(),
            alive_results: [Ok(true), Ok(true), Ok(true), Ok(true)].into(),
            job_calls: 0,
            fallback_calls: 0,
            alive_calls: 0,
        };
        let out6 = execute_windows_termination_policy(&mut ops6, 4242, base_policy, |_| {});
        assert!(matches!(out6, TerminationOutcome::ExitUnconfirmed(_)));
    }

    #[test]
    fn exclusive_temp_dir_creates_atomically_and_cleans_self_only() {
        let dir1 = ExclusiveTempDir::new("turret-unit-excl").expect("create dir1");
        let dir2 = ExclusiveTempDir::new("turret-unit-excl").expect("create dir2");
        assert_ne!(dir1.path(), dir2.path());
        assert!(dir1.path().is_dir());
        assert!(dir2.path().is_dir());

        let saved_path = dir1.path().to_path_buf();
        drop(dir1);
        assert!(!saved_path.exists());
        assert!(dir2.path().is_dir());
    }

    #[test]
    fn posix_ps_parsing_and_safety_filters_prevent_own_pgid_signaling() {
        let ps_tree = b"  1   0   1\n 100  99  100\n 200 100  200\n 300 200  300\n 400 300  500\n";
        let rows = parse_ps_tree_output(ps_tree);
        assert_eq!(rows.len(), 5);

        let ps_env = b" 200 /bin/sh -c sleep 10 TURRET_PROCESS_TREE_ID=99-1\n 999 /bin/sh TURRET_PROCESS_TREE_ID=99-10\n";
        let env_pids = parse_ps_env_token_pids(ps_env, "99-1");
        assert_eq!(env_pids, vec![200]);

        let descendants = compute_posix_descendants(&rows, &env_pids, 100, 99, Some(500));
        // 200 与 300 应被纳入，而 400（pgid == own_pgid 500）、1（pid<=1）、99（self_pid）被严格排除
        assert_eq!(descendants, vec![200, 300]);

        // 实时 POSIX ProcessTreeHandle 僵尸防死锁验证：根进程直接退出后立即调用 terminate_tree_sync 并通过 try_reap 回收
        if matches!(
            current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.args(["-c", "exit 0"]);
            let mut tree = ProcessTreeHandle::prepare(&mut cmd);
            let mut child = cmd.spawn().expect("spawn short sh");
            tree.attach_pid(child.id());
            std::thread::sleep(std::time::Duration::from_millis(25));
            let mut reaped = false;
            let outcome = tree.terminate_tree_sync(
                true,
                std::time::Duration::from_millis(100),
                std::time::Duration::from_millis(300),
                || {
                    if let Ok(Some(_)) = child.try_wait() {
                        reaped = true;
                    }
                },
            );
            assert_eq!(outcome, TerminationOutcome::ConfirmedExited);
            assert!(reaped);
        }
    }
}
