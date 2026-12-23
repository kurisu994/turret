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

/// 检测 `std::process::Command` 是否已调用 `env_clear()`（利用标准库清空态下 `env_remove` 不保留删除项的语义）
pub fn is_command_env_cleared(cmd: &mut std::process::Command) -> bool {
    let mut suffix = 0u32;
    let probe_key = loop {
        let candidate = format!("__TURRET_ENV_CLEAR_PROBE_{suffix}__");
        let in_cmd = cmd.get_envs().any(|(k, _)| {
            k.as_encoded_bytes()
                .eq_ignore_ascii_case(candidate.as_bytes())
        });
        let in_parent = std::env::var_os(&candidate).is_some();
        if !in_cmd && !in_parent {
            break candidate;
        }
        suffix = suffix.wrapping_add(1);
    };
    cmd.env_remove(&probe_key);
    !cmd.get_envs().any(|(k, v)| {
        k.as_encoded_bytes()
            .eq_ignore_ascii_case(probe_key.as_bytes())
            && v.is_none()
    })
}

#[allow(dead_code)]
fn wide_to_uppercase(wide: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(wide.len());
    for res in char::decode_utf16(wide.iter().copied()) {
        match res {
            Ok(ch) => {
                for upper in ch.to_uppercase() {
                    let mut buf = [0u16; 2];
                    out.extend_from_slice(upper.encode_utf16(&mut buf));
                }
            }
            Err(unpaired) => out.push(unpaired.unpaired_surrogate()),
        }
    }
    out
}

#[allow(dead_code)]
fn is_git_env_key_wide(wide: &[u16]) -> bool {
    wide.len() >= 4
        && (wide[0] == u16::from(b'G') || wide[0] == u16::from(b'g'))
        && (wide[1] == u16::from(b'I') || wide[1] == u16::from(b'i'))
        && (wide[2] == u16::from(b'T') || wide[2] == u16::from(b't'))
        && wide[3] == u16::from(b'_')
}

/// 根据是否已调用 `env_clear()` 构造 Windows UTF-16 环境块并提取有效 `PATH`：
/// - `env_cleared == true`：不继承父进程环境，仅写入显式设置的环境变量；
/// - `env_cleared == false`：继承父进程环境并自动过滤全部 `GIT_*` 变量，再按大小写无关叠加显式设置与删除项。
#[allow(dead_code)]
fn build_windows_env_block_from_wide(
    parent_env: impl IntoIterator<Item = (Vec<u16>, Vec<u16>)>,
    cmd_env: impl IntoIterator<Item = (Vec<u16>, Option<Vec<u16>>)>,
    env_cleared: bool,
) -> std::io::Result<(Vec<u16>, Option<Vec<u16>>)> {
    use std::collections::BTreeMap;

    let mut env_map: BTreeMap<Vec<u16>, (Vec<u16>, Vec<u16>)> = BTreeMap::new();

    if !env_cleared {
        for (k_w, v_w) in parent_env {
            if k_w.is_empty()
                || k_w
                    .get(1..)
                    .is_some_and(|rest| rest.contains(&u16::from(b'=')))
                || is_git_env_key_wide(&k_w)
            {
                continue;
            }
            let upper = wide_to_uppercase(&k_w);
            env_map.insert(upper, (k_w, v_w));
        }
    }

    for (k_w, v_opt) in cmd_env {
        if k_w.is_empty() || k_w.contains(&u16::from(b'=')) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Invalid Windows environment variable key",
            ));
        }
        let upper = wide_to_uppercase(&k_w);
        match v_opt {
            Some(v_w) => {
                env_map.insert(upper, (k_w, v_w));
            }
            None => {
                env_map.remove(&upper);
            }
        }
    }

    let path_upper: Vec<u16> = "PATH".encode_utf16().collect();
    let effective_path = env_map.get(&path_upper).map(|(_, v_w)| v_w.clone());

    let mut block = Vec::new();
    for (_, (k_w, v_w)) in env_map {
        block.extend_from_slice(&k_w);
        block.push(u16::from(b'='));
        block.extend_from_slice(&v_w);
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);

    Ok((block, effective_path))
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

/// 输出管道 EOF 与读取失败观测状态（严格区分真实 EOF 与读取异常，作为整树退出确认前置条件）
#[derive(Debug, Clone)]
pub struct PipeEofMonitor {
    stdout_eof: std::sync::Arc<std::sync::atomic::AtomicBool>,
    stderr_eof: std::sync::Arc<std::sync::atomic::AtomicBool>,
    stdout_failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    stderr_failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl PipeEofMonitor {
    /// 按 stdout/stderr 管道存在性初始化观测器（未连接管道的通道默认视为已 EOF 且未失败）
    pub fn new(has_stdout: bool, has_stderr: bool) -> Self {
        Self {
            stdout_eof: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(!has_stdout)),
            stderr_eof: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(!has_stderr)),
            stdout_failed: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            stderr_failed: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// 构造无输出管道的默认观测器（双通道默认已 EOF 且未失败）
    pub fn unpiped() -> Self {
        Self::new(false, false)
    }

    /// 返回 stdout 真实 EOF 原子标记句柄
    pub fn stdout_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.stdout_eof)
    }

    /// 返回 stderr 真实 EOF 原子标记句柄
    pub fn stderr_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.stderr_eof)
    }

    /// 返回 stdout 读取失败原子标记句柄
    pub fn stdout_failed_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.stdout_failed)
    }

    /// 返回 stderr 读取失败原子标记句柄
    pub fn stderr_failed_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.stderr_failed)
    }

    /// 标记 stdout 已观测到真实 EOF（仅应在 `read()` 返回 `Ok(0)` 时调用）
    pub fn mark_stdout_eof(&self) {
        self.stdout_eof
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// 标记 stderr 已观测到真实 EOF（仅应在 `read()` 返回 `Ok(0)` 时调用）
    pub fn mark_stderr_eof(&self) {
        self.stderr_eof
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// 标记 stdout 发生读取失败或读取任务异常退出（绝不置位 EOF）
    pub fn mark_stdout_failed(&self) {
        self.stdout_failed
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// 标记 stderr 发生读取失败或读取任务异常退出（绝不置位 EOF）
    pub fn mark_stderr_failed(&self) {
        self.stderr_failed
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// 检查 stdout 是否已观测到真实 EOF 且未发生读取失败
    pub fn is_stdout_eof(&self) -> bool {
        self.stdout_eof.load(std::sync::atomic::Ordering::Acquire)
            && !self
                .stdout_failed
                .load(std::sync::atomic::Ordering::Acquire)
    }

    /// 检查 stderr 是否已观测到真实 EOF 且未发生读取失败
    pub fn is_stderr_eof(&self) -> bool {
        self.stderr_eof.load(std::sync::atomic::Ordering::Acquire)
            && !self
                .stderr_failed
                .load(std::sync::atomic::Ordering::Acquire)
    }

    /// 检查 stdout 是否发生读取失败
    pub fn is_stdout_failed(&self) -> bool {
        self.stdout_failed
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// 检查 stderr 是否发生读取失败
    pub fn is_stderr_failed(&self) -> bool {
        self.stderr_failed
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// 检查任一受监管输出管道是否发生读取失败
    pub fn has_read_failure(&self) -> bool {
        self.is_stdout_failed() || self.is_stderr_failed()
    }

    /// 严格检查所有受监管输出管道均已观测到真实 EOF 且无任何读取失败
    pub fn all_pipes_eof(&self) -> bool {
        self.stdout_eof.load(std::sync::atomic::Ordering::Acquire)
            && self.stderr_eof.load(std::sync::atomic::Ordering::Acquire)
            && !self
                .stdout_failed
                .load(std::sync::atomic::Ordering::Acquire)
            && !self
                .stderr_failed
                .load(std::sync::atomic::Ordering::Acquire)
    }

    #[allow(dead_code)]
    fn failed_channels_label(&self) -> &'static str {
        match (self.is_stdout_failed(), self.is_stderr_failed()) {
            (true, true) => "stdout and stderr",
            (true, false) => "stdout",
            (false, true) => "stderr",
            (false, false) => "none",
        }
    }

    #[allow(dead_code)]
    pub(crate) fn read_failure_diagnostic(&self, platform_label: &str, pid: u32) -> String {
        format!(
            "{platform_label} process tree pid {pid} exit unconfirmed: pipe read failure on {} prevented verifying pipe EOF",
            self.failed_channels_label()
        )
    }

    #[allow(dead_code)]
    pub(crate) fn eof_timeout_diagnostic(
        &self,
        platform_label: &str,
        pid: u32,
        timeout_ms: u128,
    ) -> String {
        format!(
            "{platform_label} process tree pid {pid} exit unconfirmed: all tracked processes exited, but stdout/stderr pipes did not reach EOF within {timeout_ms}ms (stdout_eof={}, stderr_eof={}, untracked descendants may still hold pipes)",
            self.is_stdout_eof(),
            self.is_stderr_eof()
        )
    }
}

/// 构造曾观测到未知持管者时的未确认退出诊断文案
#[allow(dead_code)]
pub(crate) fn unknown_pipe_holder_diagnostic(platform_label: &str, pid: u32) -> String {
    format!(
        "{platform_label} process tree pid {pid} exit unconfirmed: stdout/stderr pipes remained open while tracked process set was empty, indicating an untracked pipe holder may still be running even after pipes later reached EOF"
    )
}

/// POSIX 整树终止管道确认跟踪器：
/// 一旦观测到「追踪集合为空但 stdout/stderr 管道尚未全部 EOF（存在未知持管者/脱组孤儿）」，
/// 立即单调锁定 `unknown_holder_observed = true`；后续即便双管道到达 EOF，也严禁自动升级为 `ConfirmedExited`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(dead_code)]
struct PosixPipeConfirmationTracker {
    unknown_holder_observed: bool,
}

#[allow(dead_code)]
impl PosixPipeConfirmationTracker {
    /// 在确认根进程组与全部受追踪进程均已退出/清空后评估管道终态：
    /// - 存在管道读取失败 -> `Some(ExitUnconfirmed)`；
    /// - 全部管道已达真实 EOF：若此前曾观测到未知持管者则返回 `Some(ExitUnconfirmed)`，否则返回 `Some(ConfirmedExited)`；
    /// - 管道尚未全部 EOF：置位 `unknown_holder_observed = true` 并返回 `None`。
    fn evaluate_when_tracked_empty(
        &mut self,
        platform_label: &str,
        pid: u32,
        pipe_monitor: &PipeEofMonitor,
    ) -> Option<TerminationOutcome> {
        if pipe_monitor.has_read_failure() {
            return Some(TerminationOutcome::ExitUnconfirmed(
                pipe_monitor.read_failure_diagnostic(platform_label, pid),
            ));
        }
        if pipe_monitor.all_pipes_eof() {
            if self.unknown_holder_observed {
                return Some(TerminationOutcome::ExitUnconfirmed(
                    unknown_pipe_holder_diagnostic(platform_label, pid),
                ));
            }
            return Some(TerminationOutcome::ConfirmedExited);
        }
        self.unknown_holder_observed = true;
        None
    }

    /// 返回是否曾观测到未知持管者状态
    fn unknown_holder_observed(&self) -> bool {
        self.unknown_holder_observed
    }
}

/// 异步读取任务中止守卫：通过消费自身的 `mark_completed(mut self)` 确保整个守卫被 `move` 进异步任务，
/// 避免 Rust Edition 2021 精确字段捕获导致外层函数返回前提前析构并误置读取失败标志。
#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
struct TaskAbortGuard {
    eof_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    completed: bool,
}

#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
impl TaskAbortGuard {
    /// 构造未完成状态的异步读取任务中止守卫
    fn new(
        eof_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
        failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self {
            eof_flag,
            failed_flag,
            completed: false,
        }
    }

    /// 标记异步读取任务正常收敛并消费守卫，解除 Drop 阶段的失败置位保护
    fn mark_completed(mut self) {
        self.completed = true;
    }
}

#[cfg(not(platform_branch_harness))]
impl Drop for TaskAbortGuard {
    fn drop(&mut self) {
        if !self.completed && !self.eof_flag.load(std::sync::atomic::Ordering::Acquire) {
            self.failed_flag
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

/// 结合输出管道观测状态收敛最终整树终止结果（凡管道失败或未达真实 EOF 一律降级为 `ExitUnconfirmed`）
#[allow(dead_code)]
fn finalize_termination_with_pipes(
    outcome: TerminationOutcome,
    platform_label: &str,
    pid: u32,
    pipe_monitor: &PipeEofMonitor,
    timeout_ms: u128,
) -> TerminationOutcome {
    match outcome {
        TerminationOutcome::ConfirmedExited => {
            if pipe_monitor.has_read_failure() {
                TerminationOutcome::ExitUnconfirmed(
                    pipe_monitor.read_failure_diagnostic(platform_label, pid),
                )
            } else if pipe_monitor.all_pipes_eof() {
                TerminationOutcome::ConfirmedExited
            } else {
                TerminationOutcome::ExitUnconfirmed(pipe_monitor.eof_timeout_diagnostic(
                    platform_label,
                    pid,
                    timeout_ms,
                ))
            }
        }
        other => other,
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
            Ok(ProcessSignalOutcome::AlreadyExited) => Some(TerminationOutcome::ExitUnconfirmed(
                format!(
                    "Windows process pid {pid} already exited without Job Object supervision; descendant exit unconfirmed"
                ),
            )),
            Ok(ProcessSignalOutcome::Signaled) if policy.root_exited_early => {
                Some(TerminationOutcome::ExitUnconfirmed(format!(
                    "Root process pid {pid} exited before Job Object assignment; descendant exit unconfirmed"
                )))
            }
            Ok(ProcessSignalOutcome::Signaled) => None,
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

const PROCESS_TREE_ID_ENV: &str = "TURRET_PROCESS_TREE_ID";
const PROCESS_TREE_NONCE_ENV: &str = "TURRET_PROCESS_TREE_NONCE";

/// 进程树高熵双因子追踪令牌（同时注入子进程环境并在扫描时联合精确校验）
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct ProcessTreeToken {
    pub(crate) tree_id: String,
    pub(crate) nonce: String,
}

fn mix_entropy_u64(domain: u64, seq: u64) -> u64 {
    use std::hash::{BuildHasher, Hasher};

    let state = std::collections::hash_map::RandomState::new();
    let mut hasher = state.build_hasher();
    hasher.write_u64(domain);
    hasher.write_u64(seq);
    hasher.write_u32(std::process::id());
    let now_nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.write_u128(now_nanos);
    let stack_probe = 0u8;
    hasher.write_usize(std::ptr::addr_of!(stack_probe) as usize);
    hasher.finish()
}

fn next_process_tree_token() -> ProcessTreeToken {
    let pid = std::process::id();
    let seq = PROCESS_TREE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let id_hi = mix_entropy_u64(0x5455_5252_4554_4944, seq);
    let id_lo = mix_entropy_u64(0x4944_5f4c_4f5f_3031, seq);
    let nonce_hi = mix_entropy_u64(0x5455_5252_4554_4e43, seq);
    let nonce_lo = mix_entropy_u64(0x4e43_5f4c_4f5f_3032, seq);
    ProcessTreeToken {
        tree_id: format!("{pid}-{seq}-{id_hi:016x}{id_lo:016x}"),
        nonce: format!("{nonce_hi:016x}{nonce_lo:016x}"),
    }
}

/// POSIX 进程启动时间戳（用于防 PID 复用误杀及过滤早于根进程的无关进程）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[allow(dead_code)]
enum ProcessStartTime {
    /// macOS `proc_bsdinfo` 启动时间（Unix 纪元秒 + 微秒）
    MacOs { sec: u64, usec: u64 },
    /// Linux `/proc/<pid>/stat` 第 22 字段 `starttime`（jiffies）
    LinuxJiffies(u64),
}

impl ProcessStartTime {
    /// 校验候选后代进程启动时间是否不早于根进程（macOS 允许 1 秒抖动，Linux 严格 `>=`）
    #[allow(dead_code)]
    fn is_not_older_than_root(self, root_start: Self) -> bool {
        match (self, root_start) {
            (Self::MacOs { sec: cand_sec, .. }, Self::MacOs { sec: root_sec, .. }) => {
                cand_sec >= root_sec.saturating_sub(1)
            }
            (Self::LinuxJiffies(cand), Self::LinuxJiffies(root)) => cand >= root,
            _ => false,
        }
    }

    /// 严格校验候选进程启动时间是否落在 `[root_start, root_reap_wall_bound]` 闭区间内
    #[allow(dead_code)]
    fn is_within_root_lifetime_bounds(self, root_start: Self, root_reap_wall_bound: Self) -> bool {
        match (self, root_start, root_reap_wall_bound) {
            (
                Self::MacOs {
                    sec: cand_sec,
                    usec: cand_usec,
                },
                Self::MacOs {
                    sec: root_sec,
                    usec: root_usec,
                },
                Self::MacOs {
                    sec: bound_sec,
                    usec: bound_usec,
                },
            ) => {
                let cand = (cand_sec, cand_usec);
                let lower = (root_sec, root_usec);
                let upper = (bound_sec, bound_usec);
                lower <= upper && cand >= lower && cand <= upper
            }
            (Self::LinuxJiffies(cand), Self::LinuxJiffies(root), Self::LinuxJiffies(bound)) => {
                root <= bound && cand >= root && cand <= bound
            }
            _ => false,
        }
    }

    /// 比较两个同平台启动时间戳是否满足 `self <= other`
    #[allow(dead_code)]
    fn is_not_after(self, other: Self) -> bool {
        match (self, other) {
            (
                Self::MacOs {
                    sec: lhs_sec,
                    usec: lhs_usec,
                },
                Self::MacOs {
                    sec: rhs_sec,
                    usec: rhs_usec,
                },
            ) => (lhs_sec, lhs_usec) <= (rhs_sec, rhs_usec),
            (Self::LinuxJiffies(lhs), Self::LinuxJiffies(rhs)) => lhs <= rhs,
            _ => false,
        }
    }
}

/// 根进程回收前采样的单调时间上界快照：
/// 在调用 `try_wait` / `wait` 之前采样，确认根进程被内核回收后再锁定至 `ProcessTreeHandle`，
/// 确保记录上界严格不晚于实际内核回收时刻，不受回收后调度延迟影响。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReapBoundSnapshot {
    timestamp: Option<ProcessStartTime>,
}

impl ReapBoundSnapshot {
    fn from_raw(timestamp: Option<ProcessStartTime>) -> Self {
        Self { timestamp }
    }

    fn into_raw(self) -> Option<ProcessStartTime> {
        self.timestamp
    }

    /// 返回当前快照是否捕获了有效的平台时间戳（Windows 依赖 Job Object，恒为 `false`）
    #[allow(dead_code)]
    pub(crate) fn is_captured(&self) -> bool {
        self.timestamp.is_some()
    }

    /// 校验当前时间上界是否严格不晚于目标快照（`self <= other`）
    #[allow(dead_code)]
    pub(crate) fn is_not_after(self, other: Self) -> bool {
        match (self.timestamp, other.timestamp) {
            (Some(lhs), Some(rhs)) => lhs.is_not_after(rhs),
            _ => false,
        }
    }
}

/// POSIX 进程身份核验四态结果（严格区分身份匹配、PID 复用变更、确认已退出与无法核验）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum ProcessIdentityState {
    /// 目标进程存活且当前启动时间与记录值严格一致
    Matched,
    /// 目标数字 PID 当前已指向启动时间不同的进程（发生 PID 复用）
    Changed,
    /// 内核明确返回 `ESRCH`（不存在该进程），确认原进程已退出
    DefinitelyExited,
    /// 进程存活或探活结果不明，但无法读取或比对启动时间（严禁折叠为已退出或放行信号）
    Unverifiable,
}

/// 结合内核存活探测结果与启动时间比对结果，严格推导进程身份四态
#[allow(dead_code)]
fn classify_process_identity_state(
    probe_alive: Result<bool, ()>,
    recorded_start: Option<ProcessStartTime>,
    current_start: Option<ProcessStartTime>,
) -> ProcessIdentityState {
    match probe_alive {
        Ok(false) => ProcessIdentityState::DefinitelyExited,
        Err(()) => ProcessIdentityState::Unverifiable,
        Ok(true) => match (recorded_start, current_start) {
            (Some(expected), Some(actual)) if expected == actual => ProcessIdentityState::Matched,
            (Some(_), Some(_)) => ProcessIdentityState::Changed,
            _ => ProcessIdentityState::Unverifiable,
        },
    }
}

/// 已追踪后代目标在四态身份核验下的处置决策
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum TrackedTargetDecision {
    /// 身份严格匹配：允许发送信号并继续追踪
    SignalAndKeep,
    /// 确认已退出或 PID 已被无关进程复用：拒绝发信号并移出追踪
    RemoveWithoutSignal,
    /// 身份无法核验：拒绝发送未验证信号并保留追踪，阻止误判 `ConfirmedExited`
    KeepWithoutSignalUnverifiable,
}

/// 根据四态进程身份判定追踪目标是否允许发信号及是否移出追踪集合
#[allow(dead_code)]
fn decide_tracked_target_action(state: ProcessIdentityState) -> TrackedTargetDecision {
    match state {
        ProcessIdentityState::Matched => TrackedTargetDecision::SignalAndKeep,
        ProcessIdentityState::DefinitelyExited | ProcessIdentityState::Changed => {
            TrackedTargetDecision::RemoveWithoutSignal
        }
        ProcessIdentityState::Unverifiable => TrackedTargetDecision::KeepWithoutSignalUnverifiable,
    }
}

/// 根据四态进程身份核验结果判断是否允许向目标发送信号（仅 `Matched` 放行，其余三态一律拒绝）
#[allow(dead_code)]
fn verify_process_identity_before_signal(state: ProcessIdentityState) -> bool {
    state == ProcessIdentityState::Matched
}

/// 判断是否允许向指定 PGID 发送进程组信号：
/// 仅允许对原始根进程组 `root_pid`（非自身/当前进程组且 `> 1`）且根进程身份严格为 `Matched` 时放行；
/// 若根进程已退出（`DefinitelyExited`）、已复用（`Changed`）或无法核验（`Unverifiable`），一律拒绝向数字 PGID 发信号。
#[allow(dead_code)]
fn should_signal_root_pgid(
    pgid: u32,
    root_pid: u32,
    self_pid: u32,
    own_pgid: Option<u32>,
    root_identity: ProcessIdentityState,
) -> bool {
    if pgid <= 1 || pgid != root_pid || pgid == self_pid || own_pgid == Some(pgid) {
        return false;
    }
    root_identity == ProcessIdentityState::Matched
}

/// 解析 Linux `/proc/<pid>/stat` 第 22 字段 `starttime`（跳过含空格或嵌套括号的 `comm` 后取 0-based 第 19 项）
#[allow(dead_code)]
fn parse_linux_proc_stat_starttime(raw: &str) -> Option<u64> {
    let close_paren = raw.rfind(')')?;
    let after_comm = raw.get(close_paren + 1..)?;
    after_comm.split_whitespace().nth(19)?.parse::<u64>().ok()
}

/// 解析 Linux `/proc/uptime` 首列开机秒数并按 `clk_tck` 换算为 jiffies 上界（向上取整并补齐截断步长，避免低估同 tick 进程启动时刻）
#[allow(dead_code)]
fn parse_linux_uptime_to_jiffies(raw: &str, clk_tck: u64) -> Option<u64> {
    if clk_tck == 0 {
        return None;
    }
    let first = raw.split_whitespace().next()?;
    let (secs_str, frac_str) = match first.split_once('.') {
        Some((s, f)) => (s, Some(f)),
        None => (first, None),
    };
    if secs_str.is_empty() || !secs_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let secs = secs_str.parse::<u64>().ok()?;
    let whole_jiffies = secs.checked_mul(clk_tck)?;
    let frac_jiffies = match frac_str {
        Some(frac) => {
            if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let mut nanos: u64 = 0;
            let mut digits = 0usize;
            let mut has_extra_nonzero = false;
            for b in frac.bytes() {
                if digits < 9 {
                    nanos = nanos * 10 + u64::from(b - b'0');
                    digits += 1;
                } else if b != b'0' {
                    has_extra_nonzero = true;
                }
            }
            while digits < 9 {
                nanos *= 10;
                digits += 1;
            }
            if has_extra_nonzero {
                nanos = nanos.saturating_add(1);
            }
            let scaled = u128::from(nanos) * u128::from(clk_tck);
            let ceil_ticks = scaled.div_ceil(1_000_000_000);
            u64::try_from(ceil_ticks).ok()?
        }
        None => 0,
    };
    let truncation_slack = clk_tck.div_ceil(100);
    Some(
        whole_jiffies
            .saturating_add(frac_jiffies)
            .saturating_add(truncation_slack),
    )
}

/// 候选后代进程身份过滤决策（严格保留首次发现时的 `cand_start`，禁止重读覆盖身份基线）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum CandidateIdentityCheck {
    /// 身份与首次基线一致（或经家族树首次确立且不早于根），允许纳入追踪
    Keep(ProcessStartTime),
    /// 候选已退出、发生 PID 复用漂移或早于根进程，安全忽略
    Skip,
    /// 候选仍存活但无法核验身份，必须报错阻断误判 `ConfirmedExited`
    Unverifiable,
}

/// 核验候选后代进程身份：
/// - 若 `discovered_start` 为 `Some(baseline)`，必须验证当前存活态与 `current_start` 严格等于 `baseline`，
///   禁止丢弃 `baseline` 并重新读取新值作为身份基线；
/// - 若 `discovered_start` 为 `None`（首次发现时未能取得可靠启动时间），严禁使用后读时间 `current_start`
///   建立身份基线：仅当内核明确返回 `ESRCH`（`probe_alive == Ok(false)`）才安全忽略，其余一律返回 `Unverifiable`。
#[allow(dead_code)]
fn verify_candidate_descendant_identity(
    discovered_start: Option<ProcessStartTime>,
    probe_alive: Result<bool, ()>,
    current_start: Option<ProcessStartTime>,
    root_start: ProcessStartTime,
) -> CandidateIdentityCheck {
    let Some(baseline) = discovered_start else {
        return match probe_alive {
            Ok(false) => CandidateIdentityCheck::Skip,
            Ok(true) | Err(()) => CandidateIdentityCheck::Unverifiable,
        };
    };

    match classify_process_identity_state(probe_alive, Some(baseline), current_start) {
        ProcessIdentityState::Matched => {
            if baseline.is_not_older_than_root(root_start) {
                CandidateIdentityCheck::Keep(baseline)
            } else {
                CandidateIdentityCheck::Skip
            }
        }
        ProcessIdentityState::DefinitelyExited | ProcessIdentityState::Changed => {
            CandidateIdentityCheck::Skip
        }
        ProcessIdentityState::Unverifiable => CandidateIdentityCheck::Unverifiable,
    }
}

/// 推导生效的根进程回收时刻上界（单调只写一次，严禁放宽）：
/// - 若句柄已锁定 `recorded_reap_bound`（例如提前退出回收瞬间记录），必须原样保留，严禁被更晚墙钟覆盖；
/// - 若 `root_exited_early == true`（调用方已提前回收根进程），严禁使用进入终止流程时的当前墙钟时间补写上界；
/// - 仅当 `!root_exited_early` 且当前终止流程内已实证根进程处于 `Matched` 态（`allow_capture_current_reap == true`），
///   并在本次回收后首次观测到 `DefinitelyExited | Changed` 时，才允许使用当前回收时刻锁定上界。
#[allow(dead_code)]
fn resolve_effective_reap_wall_bound(
    recorded_reap_bound: Option<ProcessStartTime>,
    root_exited_early: bool,
    allow_capture_current_reap: bool,
    root_identity: ProcessIdentityState,
    current_reap_wall_candidate: Option<ProcessStartTime>,
) -> Option<ProcessStartTime> {
    if recorded_reap_bound.is_some() {
        return recorded_reap_bound;
    }
    if root_exited_early || !allow_capture_current_reap {
        return None;
    }
    if matches!(
        root_identity,
        ProcessIdentityState::DefinitelyExited | ProcessIdentityState::Changed
    ) {
        current_reap_wall_candidate
    } else {
        None
    }
}

/// 判定 macOS SIP 剥离 `envp` 兜底候选是否满足全部严格准入条件：
/// 仅在 `root_identity == DefinitelyExited && row.pgid == root_pid && row.pid != root_pid && env_stripped`
/// 且候选与当前进程同 UID、且首次发现时的 `cand_start` 严格满足 `root_start <= cand_start <= root_reap_wall_bound` 时放行。
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
fn can_admit_macos_sip_stripped_candidate(
    root_identity: ProcessIdentityState,
    row: PsTreeRow,
    root_pid: u32,
    env_stripped: bool,
    cand_uid: Option<u32>,
    self_uid: u32,
    cand_start: ProcessStartTime,
    root_start: Option<ProcessStartTime>,
    root_reap_wall_bound: Option<ProcessStartTime>,
) -> bool {
    if root_identity != ProcessIdentityState::DefinitelyExited {
        return false;
    }
    if row.pid <= 1 || row.pid == root_pid || row.pgid != root_pid {
        return false;
    }
    if !env_stripped {
        return false;
    }
    if cand_uid != Some(self_uid) {
        return false;
    }
    let (Some(lower), Some(upper)) = (root_start, root_reap_wall_bound) else {
        return false;
    };
    cand_start.is_within_root_lifetime_bounds(lower, upper)
}

/// POSIX 根进程组退出确认结果（供 `check_all_targets_exited` 与跨平台单测共用）
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
enum RootPgidExitCheck {
    /// 根进程组已确认无存活成员（或因安全边界不探测自身进程组）
    Exited,
    /// 根身份已匹配且进程组仍有活跃成员，属已知待终止成员
    StillAliveOwned,
    /// 无法确认根进程组已清空（根已退出/复用但 PGID 仍存活、根身份无法核验、或探活失败），严禁放行 `ConfirmedExited`
    Unconfirmed(String),
}

/// 结合根进程四态身份与 `probe_pgid_alive(root_pid)` 评估根进程组退出状态：
/// - 绝不在根已退出（`DefinitelyExited`）或 PID 复用（`Changed`）时直接跳过 PGID 探活当 `false` 放行；
/// - 凡无法证明归属但 `probe_pgid_alive(root_pid) == Ok(true)` 的场景严禁发信号，必须返回 `Unconfirmed` 阻断 `ConfirmedExited`。
#[allow(dead_code)]
fn evaluate_root_pgid_exit_state(
    root_pid: u32,
    self_pid: u32,
    own_pgid: Option<u32>,
    root_identity: ProcessIdentityState,
    probe_pgid: impl FnOnce() -> Result<bool, String>,
) -> RootPgidExitCheck {
    if root_pid <= 1 || root_pid == self_pid || own_pgid == Some(root_pid) {
        return RootPgidExitCheck::Exited;
    }
    match root_identity {
        ProcessIdentityState::Matched => match probe_pgid() {
            Ok(false) => RootPgidExitCheck::Exited,
            Ok(true) => RootPgidExitCheck::StillAliveOwned,
            Err(err) => RootPgidExitCheck::Unconfirmed(err),
        },
        ProcessIdentityState::DefinitelyExited => match probe_pgid() {
            Ok(false) => RootPgidExitCheck::Exited,
            Ok(true) => RootPgidExitCheck::Unconfirmed(format!(
                "root process pid {root_pid} exited, but process group {root_pid} still has live member(s) whose ownership cannot be proven"
            )),
            Err(err) => RootPgidExitCheck::Unconfirmed(format!(
                "root process pid {root_pid} exited, and probing process group {root_pid} failed: {err}"
            )),
        },
        ProcessIdentityState::Changed => match probe_pgid() {
            Ok(false) => RootPgidExitCheck::Exited,
            Ok(true) => RootPgidExitCheck::Unconfirmed(format!(
                "root process pid {root_pid} was reused, while process group {root_pid} still has live member(s); refusing to signal or confirm exit"
            )),
            Err(err) => RootPgidExitCheck::Unconfirmed(format!(
                "root process pid {root_pid} was reused, and probing process group {root_pid} failed: {err}"
            )),
        },
        ProcessIdentityState::Unverifiable => RootPgidExitCheck::Unconfirmed(format!(
            "unable to verify root process pid {root_pid} identity"
        )),
    }
}

/// 校验单个 envp 条目是否为合法 `KEY=VALUE`（键非空、不以 `-` 开头且不含空白或控制字符）
#[allow(dead_code)]
fn is_valid_envp_entry(entry: &[u8]) -> bool {
    let Some(eq_idx) = entry.iter().position(|&b| b == b'=') else {
        return false;
    };
    if eq_idx == 0 {
        return false;
    }
    let key = &entry[..eq_idx];
    if key[0] == b'-' {
        return false;
    }
    key.iter().all(|&b| b > 0x20 && b != 0x7f && b != b'=')
}

/// 严格解析 macOS `KERN_PROCARGS2` 缓冲：跳过 `exec_path\0`、填充 `\0` 与 `argc` 个 `argv`，
/// 并在合法 `KEY=VALUE` 序列中要求 `TURRET_PROCESS_TREE_ID` 与 `TURRET_PROCESS_TREE_NONCE` 同时精确命中。
#[allow(dead_code)]
fn parse_macos_procargs2_has_tree_tokens(buf: &[u8], tree_id: &str, nonce: &str) -> bool {
    if tree_id.is_empty() || nonce.is_empty() || buf.len() < 4 {
        return false;
    }
    let argc = i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if argc < 0 {
        return false;
    }
    let mut idx = 4usize;

    let Some(exec_nul) = buf[idx..].iter().position(|&b| b == 0) else {
        return false;
    };
    idx += exec_nul + 1;

    while idx < buf.len() && buf[idx] == 0 {
        idx += 1;
    }

    for _ in 0..argc {
        let Some(arg_nul) = buf[idx..].iter().position(|&b| b == 0) else {
            return false;
        };
        idx += arg_nul + 1;
    }

    let id_needle = format!("{PROCESS_TREE_ID_ENV}={tree_id}");
    let nonce_needle = format!("{PROCESS_TREE_NONCE_ENV}={nonce}");
    let id_bytes = id_needle.as_bytes();
    let nonce_bytes = nonce_needle.as_bytes();
    let mut found_id = false;
    let mut found_nonce = false;

    while idx < buf.len() {
        let Some(rel_nul) = buf[idx..].iter().position(|&b| b == 0) else {
            break;
        };
        let entry = &buf[idx..idx + rel_nul];
        if entry.is_empty() {
            break;
        }
        if !is_valid_envp_entry(entry) {
            return false;
        }
        if entry == id_bytes {
            found_id = true;
        } else if entry == nonce_bytes {
            found_nonce = true;
        }
        if found_id && found_nonce {
            return true;
        }
        idx += rel_nul + 1;
    }
    false
}

/// 检查 macOS `KERN_PROCARGS2` 缓冲中是否完全缺失环境变量段（SIP 签名系统二进制如 `/bin/sleep` 会被内核剥离全部 envp）。
#[allow(dead_code)]
fn parse_macos_procargs2_env_stripped(buf: &[u8]) -> bool {
    if buf.len() < 4 {
        return false;
    }
    let argc = i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if argc < 0 {
        return false;
    }
    let mut idx = 4usize;
    let Some(exec_nul) = buf[idx..].iter().position(|&b| b == 0) else {
        return false;
    };
    idx += exec_nul + 1;
    while idx < buf.len() && buf[idx] == 0 {
        idx += 1;
    }
    for _ in 0..argc {
        let Some(arg_nul) = buf[idx..].iter().position(|&b| b == 0) else {
            return false;
        };
        idx += arg_nul + 1;
    }
    while idx < buf.len() && buf[idx] == 0 {
        idx += 1;
    }
    idx >= buf.len()
}

/// 严格解析 Linux `/proc/<pid>/environ`：匹配完成前所有条目必须均为合法 `KEY=VALUE`，
/// 且同时精确存在 `TURRET_PROCESS_TREE_ID` 与 `TURRET_PROCESS_TREE_NONCE`。
#[allow(dead_code)]
fn parse_proc_environ_has_tree_tokens(buf: &[u8], tree_id: &str, nonce: &str) -> bool {
    if tree_id.is_empty() || nonce.is_empty() {
        return false;
    }
    let id_needle = format!("{PROCESS_TREE_ID_ENV}={tree_id}");
    let nonce_needle = format!("{PROCESS_TREE_NONCE_ENV}={nonce}");
    let id_bytes = id_needle.as_bytes();
    let nonce_bytes = nonce_needle.as_bytes();
    let mut found_id = false;
    let mut found_nonce = false;

    for entry in buf.split(|&b| b == 0) {
        if entry.is_empty() {
            break;
        }
        if !is_valid_envp_entry(entry) {
            return false;
        }
        if entry == id_bytes {
            found_id = true;
        } else if entry == nonce_bytes {
            found_nonce = true;
        }
        if found_id && found_nonce {
            return true;
        }
    }
    false
}

/// 跨平台底层文件系统节点身份标识（POSIX 使用 `(dev, ino)`，Windows 使用卷序列号与 64 位文件索引）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    pub volume_id: u64,
    pub file_id_high: u64,
    pub file_id_low: u64,
}

/// 经非跟随校验读取到的常规文件底层身份、硬链接数与只读属性
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegularFileNoFollowInfo {
    pub identity: FileIdentity,
    pub nlink: u64,
    pub readonly: bool,
}

/// 基于已钉住目录句柄执行非跟随校验观察到的目录子项状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinnedChildEntryInfo {
    /// 子项自身为符号链接或 Windows 重解析点（含悬空链接）
    SymlinkOrReparse,
    /// 子项为常规非链接文件及其节点身份、硬链接数与只读属性
    RegularFile(RegularFileNoFollowInfo),
    /// 子项为目录、FIFO、设备或其他非常规文件类型
    OtherFileType,
}

/// 锚定目录上的 `.git/config` 事务锁与提交错误分类（贯穿写入期持续归属保护）
#[derive(Debug)]
pub enum LocalConfigLockError {
    /// `.git/config` 为符号链接或 Windows 重解析点
    ConfigSymlink,
    /// `.git/config` 为 FIFO、设备、目录或其他非常规文件
    ConfigNotRegular,
    /// `.git/config` 硬链接数大于 1，存在仓外共享节点风险
    ConfigHardlinked,
    /// `.git/config` 在锁定或提交期间发生内容、节点身份或存在性漂移
    ConfigDrifted,
    /// `.git/config.lock` 为符号链接或 Windows 重解析点
    LockSymlink,
    /// `.git/config.lock` 为 FIFO、设备、目录或其他非常规文件
    LockNotRegular,
    /// `.git/config.lock` 已被外部持有（严禁删除外部锁文件）
    AlreadyLocked,
    /// 本次创建的 `.git/config.lock` 在写入或提交期间被外部替换或移除
    LockReplacedDuringWrite,
    /// 当前文件系统或内核不支持非跟随原子交换提交，拒绝降级无保护路径写入
    AtomicCommitUnsupported(String),
    /// 仓库工作区、git_dir 或 common_dir 在写入或提交边界发生路径/身份漂移
    TargetDrifted(String),
    /// 底层系统 I/O 错误
    Io(std::io::Error),
}

impl std::fmt::Display for LocalConfigLockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConfigSymlink => write!(f, "local git config is a symlink or reparse point"),
            Self::ConfigNotRegular => write!(f, "local git config is not a regular file"),
            Self::ConfigHardlinked => write!(f, "local git config has multiple hard links"),
            Self::ConfigDrifted => write!(f, "local git config drifted during write"),
            Self::LockSymlink => write!(f, "local git config.lock is a symlink or reparse point"),
            Self::LockNotRegular => write!(f, "local git config.lock is not a regular file"),
            Self::AlreadyLocked => write!(f, "local git config.lock is already held"),
            Self::LockReplacedDuringWrite => {
                write!(f, "local git config.lock was replaced during write")
            }
            Self::AtomicCommitUnsupported(msg) => {
                write!(f, "atomic non-following config commit unsupported: {msg}")
            }
            Self::TargetDrifted(msg) => write!(f, "repository target drifted: {msg}"),
            Self::Io(err) => write!(f, "local git config lock io error: {err}"),
        }
    }
}

/// 贯穿单次 `.git/config` 字段修改与原子提交的内核锚定事务锁句柄：
/// - 写前在已钉住 `common_dir` 内独占创建 `config.lock` 并锁定已校验基线 `config`；
/// - 实际写入内容由独立 `git config --local` 在受控隔离目录产出，再写入独占锁句柄并通过内核非跟随原子交换提交；
/// - 提交期间若发生目录重命名、子项替换、同 inode 原地改写或锁替换，立即拒绝或原子换回，绝不触碰仓外诱饵与外部锁。
pub struct PinnedLocalConfigWriteLock {
    inner: os_adapter::OsPinnedLocalConfigWriteLock,
}

impl PinnedLocalConfigWriteLock {
    /// 返回锁定时校验通过的基线 `config` 完整原始字节（基线不存在时为 `None`）
    pub fn baseline_bytes(&self) -> Option<&[u8]> {
        self.inner.baseline_bytes()
    }

    /// 返回锁定时校验通过的基线 `config` 文件系统节点身份（基线不存在时为 `None`）
    pub fn baseline_identity(&self) -> Option<FileIdentity> {
        self.inner.baseline_identity()
    }

    /// 返回本次独占创建的 `config.lock` 文件系统节点身份
    pub fn lock_identity(&self) -> FileIdentity {
        self.inner.lock_identity()
    }

    /// 将真实 `git config --local` 产出的完整配置字节写入已持有的独占 `config.lock` 句柄并刷盘
    pub fn write_staged_bytes(&mut self, new_bytes: &[u8]) -> Result<(), LocalConfigLockError> {
        self.inner.write_staged_bytes(new_bytes)
    }

    /// 在提交临界边界再次核对目标归属、锁身份与基线完整字节后，执行内核非跟随原子提交，返回提交后的新 `config` 节点身份
    pub fn commit<F>(self, verify_target: F) -> Result<FileIdentity, LocalConfigLockError>
    where
        F: Fn() -> Result<(), String>,
    {
        self.inner.commit(verify_target)
    }

    /// 主动放弃本次事务：仅当 `config.lock` 仍为本次创建的 `lock_identity` 时才清理，绝不删除外来锁文件
    pub fn abort(self) {
        self.inner.abort();
    }
}

/// 跨写入期存活的底层内核目录钉住句柄：
/// - POSIX 持有已核验目录的文件描述符，支持锚定目录 fd 非跟随打开/校验/删除直接子项与事务锁提交，以及通过 `pre_exec` 绑定子进程工作目录；
/// - Windows 以不含 `FILE_SHARE_DELETE` 的共享模式持有目标目录及其整条祖先目录链句柄，并经 `GetFinalPathNameByHandleW` 校验内核路径未漂移。
pub struct PinnedDirectoryHandle {
    inner: os_adapter::OsPinnedDirectory,
}

impl PinnedDirectoryHandle {
    /// 返回被钉住目录的底层文件系统节点身份
    pub fn identity(&self) -> FileIdentity {
        self.inner.identity()
    }

    /// 返回打开时校验通过的目录路径
    pub fn path(&self) -> &std::path::Path {
        self.inner.path()
    }

    fn validate_child_name(name: &str) -> std::io::Result<()> {
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\\')
            || name.contains('\0')
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Pinned directory child entry name must be a single safe filename",
            ));
        }
        Ok(())
    }

    fn validate_child_name_os(name: &std::ffi::OsStr) -> std::io::Result<()> {
        if name.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Pinned directory child entry name must not be empty",
            ));
        }
        let mut comps = std::path::Path::new(name).components();
        match (comps.next(), comps.next()) {
            (Some(std::path::Component::Normal(single)), None) if single == name => {}
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Pinned directory child entry name must be a single safe filename",
                ));
            }
        }
        let lossy = name.to_string_lossy();
        if lossy.contains('/') || lossy.contains('\\') || lossy.contains('\0') {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Pinned directory child entry name must not contain path separators or NUL",
            ));
        }
        Ok(())
    }

    /// 锚定在当前已钉住目录上非跟随核验直接子项（拒绝路径分隔符、NUL 与 `.`/`..`；永不阻塞于 FIFO）
    pub fn inspect_child_entry_nofollow(
        &self,
        name: &str,
    ) -> std::io::Result<Option<PinnedChildEntryInfo>> {
        Self::validate_child_name(name)?;
        self.inner.inspect_child_entry_nofollow(name)
    }

    /// 锚定在当前已钉住目录上以非跟随、非阻塞方式打开直接常规子文件句柄，返回同一句柄的元数据与只读 `File`：
    /// - 不存在时返回 `Ok(None)`；符号链接、重解析点或非常规文件（含 FIFO/设备/目录）立即返回 `InvalidInput` 错误；
    /// - Windows 上 `allow_delete_share=false` 时不授予 `FILE_SHARE_WRITE | FILE_SHARE_DELETE`；
    ///   `allow_delete_share=true` 时仅授予 `FILE_SHARE_READ | FILE_SHARE_DELETE`。
    pub fn open_child_regular_file_nofollow(
        &self,
        name: &str,
        allow_delete_share: bool,
    ) -> std::io::Result<Option<(RegularFileNoFollowInfo, std::fs::File)>> {
        Self::validate_child_name(name)?;
        self.inner
            .open_child_regular_file_nofollow(name, allow_delete_share)
    }

    /// 锚定在当前已钉住目录上按原始 `OsStr` 文件名非跟随、非阻塞打开直接常规子文件（支持含换行等任意合法字节文件名）
    pub fn open_child_regular_file_nofollow_os(
        &self,
        name: &std::ffi::OsStr,
        allow_delete_share: bool,
    ) -> std::io::Result<Option<(RegularFileNoFollowInfo, std::fs::File)>> {
        Self::validate_child_name_os(name)?;
        self.inner
            .open_child_regular_file_nofollow_os(name, allow_delete_share)
    }

    /// 锚定在当前已钉住目录上核对节点身份后删除直接子文件（POSIX `unlinkat`，Windows 句柄 `FileDispositionInfo`，消除路径替换空窗）
    pub fn unlink_child_file_nofollow(
        &self,
        name: &std::ffi::OsStr,
        expected_identity: Option<FileIdentity>,
    ) -> std::io::Result<()> {
        Self::validate_child_name_os(name)?;
        self.inner
            .unlink_child_file_nofollow(name, expected_identity)
    }

    /// 锚定在当前已钉住目录上核对目录节点身份后删除空直接子目录（POSIX `unlinkat(AT_REMOVEDIR)`，Windows 句柄 `FileDispositionInfo`）
    pub fn rmdir_child_dir_nofollow(
        &self,
        name: &std::ffi::OsStr,
        expected_identity: FileIdentity,
    ) -> std::io::Result<()> {
        Self::validate_child_name_os(name)?;
        self.inner.rmdir_child_dir_nofollow(name, expected_identity)
    }

    /// 在当前已钉住的 `common_dir` 上建立贯穿写入与提交的本地配置事务锁（独占创建 `config.lock` 并校验锁定基线 `config`）
    pub fn acquire_local_config_write_lock(
        &self,
        expected_config_identity: Option<FileIdentity>,
    ) -> Result<PinnedLocalConfigWriteLock, LocalConfigLockError> {
        let inner = self
            .inner
            .acquire_local_config_write_lock(expected_config_identity)?;
        Ok(PinnedLocalConfigWriteLock { inner })
    }

    /// 将待启动子进程的工作目录绑定到当前被钉住目录（POSIX 通过 `pre_exec` 执行 async-signal-safe `fchdir(2)`；Windows 校验内核句柄路径后绑定目录）
    pub fn bind_command_cwd(&self, cmd: &mut std::process::Command) -> std::io::Result<()> {
        self.inner.bind_command_cwd(cmd)
    }

    /// 将身份配置写入子进程严格绑定到当前钉住目录，并在紧邻进程启动/执行前复核祖先目录链、目标目录身份、`config.lock` 缺失与 `config` 节点身份
    pub fn bind_strict_identity_command_cwd(
        &self,
        cmd: &mut std::process::Command,
        expected_ancestors_and_dir: &[(std::path::PathBuf, FileIdentity)],
        expected_config_identity: Option<FileIdentity>,
    ) -> std::io::Result<()> {
        self.inner.bind_strict_identity_command_cwd(
            cmd,
            expected_ancestors_and_dir,
            expected_config_identity,
        )
    }
}

/// 翻转文件名中首个 ASCII 字母的大小写（用于只读探测目录所在卷的大小写敏感性）
#[allow(dead_code)]
fn flip_first_ascii_alpha_case(name: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
    let text = name.to_str()?;
    let mut flipped = String::with_capacity(text.len());
    let mut changed = false;
    for ch in text.chars() {
        if !changed && ch.is_ascii_alphabetic() {
            let next = if ch.is_ascii_lowercase() {
                ch.to_ascii_uppercase()
            } else {
                ch.to_ascii_lowercase()
            };
            flipped.push(next);
            changed = true;
        } else {
            flipped.push(ch);
        }
    }
    changed.then(|| std::ffi::OsString::from(flipped))
}

/// 通过只读比对目录内已有条目及同卷目录自身的大小写别名节点身份，探测目录所在文件系统的大小写敏感性（零磁盘写入）
#[allow(dead_code)]
fn probe_dir_case_sensitivity_readonly(
    dir: &std::path::Path,
    default_case_sensitive: bool,
) -> bool {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.take(64).flatten() {
            let orig_name = entry.file_name();
            let Some(flipped_name) = flip_first_ascii_alpha_case(&orig_name) else {
                continue;
            };
            let orig_path = entry.path();
            let Ok(orig_id) = symlink_file_identity(&orig_path) else {
                continue;
            };
            let flipped_path = dir.join(flipped_name);
            match symlink_file_identity(&flipped_path) {
                Ok(flipped_id) if flipped_id == orig_id => return false,
                Ok(_) => return true,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return true,
                Err(_) => continue,
            }
        }
    }

    if let (Some(leaf_name), Some(parent)) = (dir.file_name(), dir.parent()) {
        if let (Some(flipped_leaf), Ok(dir_id), Ok(parent_id)) = (
            flip_first_ascii_alpha_case(leaf_name),
            symlink_file_identity(dir),
            symlink_file_identity(parent),
        ) {
            if dir_id.volume_id == parent_id.volume_id {
                let sibling_path = parent.join(flipped_leaf);
                match symlink_file_identity(&sibling_path) {
                    Ok(sib_id) if sib_id == dir_id => return false,
                    Ok(_) => return true,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => return true,
                    Err(_) => {}
                }
            }
        }
    }

    default_case_sensitive
}

#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
fn read_tokio_stream_into<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    eof_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> impl std::future::Future<Output = std::io::Result<()>> {
    struct StreamAbortGuard {
        failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
        saw_eof: bool,
    }

    impl StreamAbortGuard {
        fn mark_eof(&mut self) {
            self.saw_eof = true;
        }
    }

    impl Drop for StreamAbortGuard {
        fn drop(&mut self) {
            if !self.saw_eof {
                self.failed_flag
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        }
    }

    // 在进入 async 状态机前构造守卫，确保即便任务在首次 poll 前被 abort/Drop 也能可靠置位读取失败
    let mut guard = StreamAbortGuard {
        failed_flag,
        saw_eof: false,
    };

    async move {
        let mut buf = [0u8; 8192];
        loop {
            let n = std::future::poll_fn(|cx| {
                let mut read_buf = tokio::io::ReadBuf::new(&mut buf);
                match std::pin::Pin::new(&mut reader).poll_read(cx, &mut read_buf) {
                    std::task::Poll::Ready(Ok(())) => {
                        std::task::Poll::Ready(Ok(read_buf.filled().len()))
                    }
                    std::task::Poll::Ready(Err(err)) => std::task::Poll::Ready(Err(err)),
                    std::task::Poll::Pending => std::task::Poll::Pending,
                }
            })
            .await;

            match n {
                Ok(0) => {
                    guard.mark_eof();
                    eof_flag.store(true, std::sync::atomic::Ordering::Release);
                    break;
                }
                Ok(count) => {
                    let mut sink_guard = sink
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    sink_guard.extend_from_slice(&buf[..count]);
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    guard
                        .failed_flag
                        .store(true, std::sync::atomic::Ordering::Release);
                    return Err(err);
                }
            }
        }
        drop(guard);
        Ok(())
    }
}

/// 增量流式消费异步子进程管道字节块（消费后立即释放读取缓冲，避免长克隆无限累积内存）
#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
fn read_tokio_stream_with_consumer<R, F>(
    mut reader: R,
    mut on_chunk: F,
    eof_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> impl std::future::Future<Output = std::io::Result<()>>
where
    R: tokio::io::AsyncRead + Unpin,
    F: FnMut(&[u8]) + Send + 'static,
{
    struct StreamAbortGuard {
        failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
        saw_eof: bool,
    }

    impl StreamAbortGuard {
        fn mark_eof(&mut self) {
            self.saw_eof = true;
        }
    }

    impl Drop for StreamAbortGuard {
        fn drop(&mut self) {
            if !self.saw_eof {
                self.failed_flag
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        }
    }

    let mut guard = StreamAbortGuard {
        failed_flag,
        saw_eof: false,
    };

    async move {
        let mut buf = [0u8; 8192];
        loop {
            let n = std::future::poll_fn(|cx| {
                let mut read_buf = tokio::io::ReadBuf::new(&mut buf);
                match std::pin::Pin::new(&mut reader).poll_read(cx, &mut read_buf) {
                    std::task::Poll::Ready(Ok(())) => {
                        std::task::Poll::Ready(Ok(read_buf.filled().len()))
                    }
                    std::task::Poll::Ready(Err(err)) => std::task::Poll::Ready(Err(err)),
                    std::task::Poll::Pending => std::task::Poll::Pending,
                }
            })
            .await;

            match n {
                Ok(0) => {
                    guard.mark_eof();
                    eof_flag.store(true, std::sync::atomic::Ordering::Release);
                    break;
                }
                Ok(count) => {
                    on_chunk(&buf[..count]);
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    guard
                        .failed_flag
                        .store(true, std::sync::atomic::Ordering::Release);
                    return Err(err);
                }
            }
        }
        drop(guard);
        Ok(())
    }
}

/// 展开受监管 POSIX 后代 PID 集合：
/// 仅当 `root_identity == ProcessIdentityState::Matched` 时才允许以数字 `root_pid` 或 `pgid == root_pid` 展开；
/// 若根已退出、已被 PID 复用或无法核验，禁止以该数字 PID/PGID 展开，仅以经双因子高熵令牌验证的 `env_matched_pids` 展开。
#[allow(dead_code)]
fn compute_posix_descendants(
    rows: &[PsTreeRow],
    env_matched_pids: &[u32],
    root_pid: u32,
    root_identity: ProcessIdentityState,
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

    if root_identity == ProcessIdentityState::Matched {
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
    }

    for &pid in env_matched_pids {
        if pid <= 1 || pid == self_pid || pid == root_pid {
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
                if child_pid <= 1 || child_pid == self_pid || child_pid == root_pid {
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

/// 判断 POSIX 文件/目录权限位是否具备 world-writable 标志（`mode & 0o002 != 0`）
#[allow(dead_code)]
fn is_unix_mode_world_writable(mode: u32) -> bool {
    (mode & 0o002) != 0
}

/// 校验并规范化 Windows `SystemRoot` 环境变量：
/// 缺失或为空时缺省 `C:\Windows`；显式指定时必须是本地 ASCII 盘符绝对路径且禁止包含控制字符、UNC 前缀或 `..` 目录穿越段。
#[allow(dead_code)]
fn parse_windows_system_root(raw: Option<&str>) -> Result<String, String> {
    const DEFAULT_SYSTEM_ROOT: &str = r"C:\Windows";
    let Some(value) = raw else {
        return Ok(DEFAULT_SYSTEM_ROOT.to_string());
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_SYSTEM_ROOT.to_string());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("SystemRoot 环境变量包含非法控制字符".to_string());
    }
    let bytes = trimmed.as_bytes();
    let has_drive_prefix = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if !has_drive_prefix {
        return Err(format!(
            "SystemRoot 环境变量不是受信任的本地驱动器绝对路径: '{trimmed}'"
        ));
    }
    if trimmed.split(['\\', '/']).any(|seg| seg == "..") {
        return Err(format!(
            "SystemRoot 环境变量不允许包含上级目录穿越段 '..': '{trimmed}'"
        ));
    }
    let normalized = trimmed.replace('/', "\\");
    let without_trailing = normalized.trim_end_matches('\\');
    if without_trailing.len() == 2 && without_trailing.as_bytes()[1] == b':' {
        Ok(format!("{without_trailing}\\"))
    } else {
        Ok(without_trailing.to_string())
    }
}

/// 基于 `SystemRoot` 环境变量值构造严格校验后的 Windows `System32` 目录路径字符串
#[allow(dead_code)]
fn build_windows_system32_path_checked(raw: Option<&str>) -> Result<String, String> {
    let root = parse_windows_system_root(raw)?;
    if root.ends_with('\\') {
        Ok(format!("{root}System32"))
    } else {
        Ok(format!("{root}\\System32"))
    }
}

/// 基于 `SystemRoot` 环境变量值构造受信任 Windows `System32` 目录（非法值安全回退至 `C:\Windows\System32`）
#[allow(dead_code)]
fn build_windows_system32_path_fallback(raw: Option<&str>) -> String {
    build_windows_system32_path_checked(raw).unwrap_or_else(|_| r"C:\Windows\System32".to_string())
}

/// Win32 `GetSystemDirectoryW` 宽字符缓冲区安全上限（匹配 Win32 扩展路径上限 32767 + NUL）
#[allow(dead_code)]
const MAX_WINDOWS_SYSTEM_DIR_WIDE_LEN: usize = 32_768;

/// 通过可注入的 Win32 宽字符目录查询回调执行动态扩容、截断校验与错误返回
#[allow(dead_code)]
fn query_windows_system_directory_wide_with(
    initial_cap: usize,
    mut query_fn: impl FnMut(&mut [u16]) -> Result<u32, String>,
) -> Result<Vec<u16>, String> {
    let mut cap = initial_cap.clamp(1, MAX_WINDOWS_SYSTEM_DIR_WIDE_LEN);
    for _ in 0..4 {
        let mut buf = vec![0u16; cap];
        let written = query_fn(&mut buf)?;
        if written == 0 {
            return Err("Win32 GetSystemDirectoryW 返回空长度".to_string());
        }
        let written_usize = written as usize;
        if written_usize < buf.len() {
            if buf[written_usize] != 0 {
                return Err(
                    "Win32 GetSystemDirectoryW 输出缺少 NUL 终止符，疑似发生截断".to_string(),
                );
            }
            let slice = &buf[..written_usize];
            if slice.is_empty() || slice.contains(&0) {
                return Err("Win32 GetSystemDirectoryW 返回包含嵌入 NUL 的非法系统目录".to_string());
            }
            return Ok(slice.to_vec());
        }
        // written >= buf.len() 表示缓冲区不足或可能截断；按所需长度 + 1 动态扩容重试
        let next_cap = written_usize.saturating_add(1);
        if next_cap > MAX_WINDOWS_SYSTEM_DIR_WIDE_LEN {
            return Err(format!(
                "Win32 GetSystemDirectoryW 所需缓冲区长度 {next_cap} 超过安全上限 {MAX_WINDOWS_SYSTEM_DIR_WIDE_LEN}"
            ));
        }
        cap = next_cap;
    }
    Err("Win32 GetSystemDirectoryW 在多次动态扩容后仍发生缓冲区不足或截断".to_string())
}

/// 校验并规范化 Win32 `GetSystemDirectoryW` 返回的 UTF-16 系统目录，返回 `(system32_dir, windows_root_dir)`
#[allow(dead_code)]
fn parse_windows_system_directory(raw_wide: &[u16]) -> Result<(String, Option<String>), String> {
    if raw_wide.is_empty() {
        return Err("Win32 GetSystemDirectoryW 返回空系统目录路径".to_string());
    }
    if raw_wide.contains(&0) {
        return Err("Win32 GetSystemDirectoryW 系统目录路径包含嵌入 NUL".to_string());
    }
    let decoded = String::from_utf16(raw_wide)
        .map_err(|_| "Win32 GetSystemDirectoryW 返回非法 UTF-16 系统目录路径".to_string())?;
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        return Err("Win32 GetSystemDirectoryW 返回纯空白系统目录路径".to_string());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Win32 GetSystemDirectoryW 返回包含控制字符的非法路径".to_string());
    }
    let bytes = trimmed.as_bytes();
    let has_drive_prefix = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if !has_drive_prefix {
        return Err(format!(
            "Win32 GetSystemDirectoryW 返回非本地驱动器绝对路径: '{trimmed}'"
        ));
    }
    if trimmed.split(['\\', '/']).any(|seg| seg == "..") {
        return Err(format!(
            "Win32 GetSystemDirectoryW 返回路径不允许包含 '..': '{trimmed}'"
        ));
    }
    let normalized = trimmed.replace('/', "\\");
    let without_trailing = normalized.trim_end_matches('\\');
    let system_dir = if without_trailing.len() == 2 && without_trailing.as_bytes()[1] == b':' {
        format!("{without_trailing}\\")
    } else {
        without_trailing.to_string()
    };

    let windows_root = system_dir.rfind('\\').and_then(|idx| {
        if idx <= 2 {
            None
        } else {
            Some(system_dir[..idx].to_string())
        }
    });
    Ok((system_dir, windows_root))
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
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, RawHandle};
    use std::os::windows::process::{CommandExt, ExitStatusExt};

    use super::{
        apply_windows_os_policy_to, PlatformOsAdapter, PlatformTarget, ProcessCommandAdapter,
        ProcessPolicy, WindowsSupervisionOps,
    };

    type WinHandle = RawHandle;
    const INVALID_HANDLE_VALUE: WinHandle = (-1isize) as WinHandle;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION_CLASS: u32 = 1;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    // PROCESS_SET_QUOTA (0x0100) | PROCESS_TERMINATE (0x0001) | SYNCHRONIZE (0x0010_0000)
    const PROCESS_ASSIGN_JOB_ACCESS: u32 = 0x0010_0101;
    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
    const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
    const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const OPEN_EXISTING: u32 = 3;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 0x0000_0102;
    #[allow(dead_code)]
    const INFINITE: u32 = u32::MAX;
    const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
    const ERROR_ACCESS_DENIED: i32 = 5;

    static SPAWN_HANDLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)]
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
    #[allow(dead_code)]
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
    #[allow(dead_code)]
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
    #[allow(dead_code)]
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

    #[repr(C)]
    #[allow(dead_code)]
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: *mut std::ffi::c_void,
        b_inherit_handle: i32,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct StartupInfoW {
        cb: u32,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: u32,
        dw_y: u32,
        dw_x_size: u32,
        dw_y_size: u32,
        dw_x_count_chars: u32,
        dw_y_count_chars: u32,
        dw_fill_attribute: u32,
        dw_flags: u32,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: WinHandle,
        h_std_output: WinHandle,
        h_std_error: WinHandle,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct StartupInfoExW {
        startup_info: StartupInfoW,
        lp_attribute_list: *mut std::ffi::c_void,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct ProcessInformation {
        h_process: WinHandle,
        h_thread: WinHandle,
        dw_process_id: u32,
        dw_thread_id: u32,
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
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *const SecurityAttributes,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: WinHandle,
        ) -> WinHandle;
        fn CreatePipe(
            h_read_pipe: *mut WinHandle,
            h_write_pipe: *mut WinHandle,
            lp_pipe_attributes: *const SecurityAttributes,
            n_size: u32,
        ) -> i32;
        fn SetHandleInformation(h_object: WinHandle, dw_mask: u32, dw_flags: u32) -> i32;
        fn InitializeProcThreadAttributeList(
            lp_attribute_list: *mut std::ffi::c_void,
            dw_attribute_count: u32,
            dw_flags: u32,
            lp_size: *mut usize,
        ) -> i32;
        fn UpdateProcThreadAttribute(
            lp_attribute_list: *mut std::ffi::c_void,
            dw_flags: u32,
            attribute: usize,
            lp_value: *const std::ffi::c_void,
            cb_size: usize,
            lp_previous_value: *mut std::ffi::c_void,
            lp_return_size: *mut usize,
        ) -> i32;
        fn DeleteProcThreadAttributeList(lp_attribute_list: *mut std::ffi::c_void);
        fn CreateProcessW(
            lp_application_name: *const u16,
            lp_command_line: *mut u16,
            lp_process_attributes: *const SecurityAttributes,
            lp_thread_attributes: *const SecurityAttributes,
            b_inherit_handles: i32,
            dw_creation_flags: u32,
            lp_environment: *const u16,
            lp_current_directory: *const u16,
            lp_startup_info: *const StartupInfoExW,
            lp_process_information: *mut ProcessInformation,
        ) -> i32;
        fn ResumeThread(h_thread: WinHandle) -> u32;
        fn TerminateProcess(h_process: WinHandle, u_exit_code: u32) -> i32;
        fn WaitForSingleObject(h_handle: WinHandle, dw_milliseconds: u32) -> u32;
        #[allow(dead_code)]
        fn WaitForMultipleObjects(
            n_count: u32,
            lp_handles: *const WinHandle,
            b_wait_all: i32,
            dw_milliseconds: u32,
        ) -> u32;
        fn GetExitCodeProcess(h_process: WinHandle, lp_exit_code: *mut u32) -> i32;
        #[allow(dead_code)]
        fn CreateEventW(
            lp_event_attributes: *const SecurityAttributes,
            b_manual_reset: i32,
            b_initial_state: i32,
            lp_name: *const u16,
        ) -> WinHandle;
        #[allow(dead_code)]
        fn SetEvent(h_event: WinHandle) -> i32;
        fn MoveFileExW(
            lp_existing_file_name: *const u16,
            lp_new_file_name: *const u16,
            dw_flags: u32,
        ) -> i32;
        fn GetFileInformationByHandle(
            h_file: WinHandle,
            lp_file_information: *mut ByHandleFileInformation,
        ) -> i32;
        fn GetFinalPathNameByHandleW(
            h_file: WinHandle,
            lpsz_file_path: *mut u16,
            cch_file_path: u32,
            dw_flags: u32,
        ) -> u32;
        fn GetSystemDirectoryW(lp_buffer: *mut u16, u_size: u32) -> u32;
        fn GetFileType(h_file: WinHandle) -> u32;
        fn SetFileInformationByHandle(
            h_file: WinHandle,
            file_information_class: u32,
            lp_file_information: *const std::ffi::c_void,
            dw_buffer_size: u32,
        ) -> i32;
    }

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const VOLUME_NAME_DOS: u32 = 0x0;
    const DELETE_ACCESS: u32 = 0x0001_0000;
    const GENERIC_WRITE_ACCESS: u32 = 0x4000_0000;
    const CREATE_NEW_DISP: u32 = 1;
    const FILE_TYPE_DISK: u32 = 0x0001;
    const FILE_RENAME_INFO_CLASS: u32 = 3;
    const FILE_DISPOSITION_INFO_CLASS: u32 = 4;
    const ERROR_FILE_EXISTS_WIN32: i32 = 80;
    const ERROR_ALREADY_EXISTS_WIN32: i32 = 183;

    #[repr(C)]
    struct FileDispositionInfo {
        delete_file: u8,
    }

    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)]
    struct ByHandleFileInformation {
        dw_file_attributes: u32,
        ft_creation_time: WinFileTime,
        ft_last_access_time: WinFileTime,
        ft_last_write_time: WinFileTime,
        dw_volume_serial_number: u32,
        n_file_size_high: u32,
        n_file_size_low: u32,
        n_number_of_links: u32,
        n_file_index_high: u32,
        n_file_index_low: u32,
    }

    struct OwnedWinHandle(WinHandle);

    unsafe impl Send for OwnedWinHandle {}
    unsafe impl Sync for OwnedWinHandle {}

    impl OwnedWinHandle {
        fn raw(&self) -> WinHandle {
            self.0
        }

        fn into_raw(mut self) -> WinHandle {
            let raw = self.0;
            self.0 = std::ptr::null_mut();
            raw
        }
    }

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

    struct AttrListGuard {
        storage: Vec<usize>,
        initialized: bool,
    }

    impl Drop for AttrListGuard {
        fn drop(&mut self) {
            if self.initialized {
                unsafe {
                    DeleteProcThreadAttributeList(
                        self.storage.as_mut_ptr().cast::<std::ffi::c_void>(),
                    );
                }
                self.initialized = false;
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

    fn os_str_to_wide_no_nul(s: &std::ffi::OsStr) -> std::io::Result<Vec<u16>> {
        let wide: Vec<u16> = s.encode_wide().collect();
        if wide.contains(&0) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Windows process argument/environment contains embedded NUL",
            ));
        }
        Ok(wide)
    }

    fn os_str_to_wide_nul(s: &std::ffi::OsStr) -> std::io::Result<Vec<u16>> {
        let mut wide = os_str_to_wide_no_nul(s)?;
        wide.push(0);
        Ok(wide)
    }

    fn push_windows_quoted_arg(out: &mut Vec<u16>, units: &[u16]) {
        out.push(b'"' as u16);
        let mut backslashes = 0usize;
        for &u in units {
            if u == b'\\' as u16 {
                backslashes += 1;
                out.push(u);
            } else if u == b'"' as u16 {
                for _ in 0..=backslashes {
                    out.push(b'\\' as u16);
                }
                out.push(u);
                backslashes = 0;
            } else {
                backslashes = 0;
                out.push(u);
            }
        }
        for _ in 0..backslashes {
            out.push(b'\\' as u16);
        }
        out.push(b'"' as u16);
    }

    fn build_windows_command_line(cmd: &std::process::Command) -> std::io::Result<Vec<u16>> {
        let mut out = Vec::new();
        let prog_wide = os_str_to_wide_no_nul(cmd.get_program())?;
        if prog_wide.contains(&(b'"' as u16)) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Windows executable path contains embedded quote",
            ));
        }
        let prog_needs_quotes = prog_wide.is_empty()
            || prog_wide
                .iter()
                .any(|&u| u == b' ' as u16 || u == b'\t' as u16);
        if prog_needs_quotes {
            push_windows_quoted_arg(&mut out, &prog_wide);
        } else {
            out.extend_from_slice(&prog_wide);
        }

        for arg in cmd.get_args() {
            out.push(b' ' as u16);
            let arg_wide = os_str_to_wide_no_nul(arg)?;
            let needs_quotes = arg_wide.is_empty()
                || arg_wide
                    .iter()
                    .any(|&u| u == b' ' as u16 || u == b'\t' as u16 || u == b'"' as u16);
            if needs_quotes {
                push_windows_quoted_arg(&mut out, &arg_wide);
            } else {
                out.extend_from_slice(&arg_wide);
            }
        }
        out.push(0);
        Ok(out)
    }

    fn build_windows_environment_block(
        cmd: &std::process::Command,
        env_cleared: bool,
    ) -> std::io::Result<(Vec<u16>, Option<std::ffi::OsString>)> {
        use std::os::windows::ffi::OsStringExt;

        let parent_env: Vec<(Vec<u16>, Vec<u16>)> = if env_cleared {
            Vec::new()
        } else {
            std::env::vars_os()
                .filter_map(|(k, v)| {
                    let k_w = os_str_to_wide_no_nul(&k).ok()?;
                    let v_w = os_str_to_wide_no_nul(&v).ok()?;
                    Some((k_w, v_w))
                })
                .collect()
        };

        let mut cmd_env = Vec::new();
        for (k, v_opt) in cmd.get_envs() {
            let k_w = os_str_to_wide_no_nul(k)?;
            let v_w = v_opt.map(os_str_to_wide_no_nul).transpose()?;
            cmd_env.push((k_w, v_w));
        }

        let (block, effective_path_wide) =
            super::build_windows_env_block_from_wide(parent_env, cmd_env, env_cleared)?;
        let effective_path = effective_path_wide.map(|v_w| std::ffi::OsString::from_wide(&v_w));
        Ok((block, effective_path))
    }

    fn resolve_windows_program_path(
        program: &std::ffi::OsStr,
        cwd: Option<&std::path::Path>,
        effective_path: Option<&std::ffi::OsStr>,
    ) -> Option<std::path::PathBuf> {
        let prog_wide: Vec<u16> = program.encode_wide().collect();
        let has_sep_or_drive = prog_wide
            .iter()
            .any(|&u| u == b'/' as u16 || u == b'\\' as u16 || u == b':' as u16);
        if has_sep_or_drive {
            let prog_path = std::path::Path::new(program);
            let candidate = if prog_path.is_relative() {
                match cwd {
                    Some(dir) => dir.join(prog_path),
                    None => prog_path.to_path_buf(),
                }
            } else {
                prog_path.to_path_buf()
            };
            if std::fs::metadata(&candidate).is_ok_and(|m| m.is_file()) {
                return Some(candidate);
            }
            if candidate.extension().is_none() {
                let mut with_exe = candidate.into_os_string();
                with_exe.push(".exe");
                let exe_path = std::path::PathBuf::from(with_exe);
                if std::fs::metadata(&exe_path).is_ok_and(|m| m.is_file()) {
                    return Some(exe_path);
                }
            }
            return None;
        }

        let has_dot = prog_wide.contains(&(b'.' as u16));
        let mut search_dirs: Vec<std::path::PathBuf> = effective_path
            .map(std::env::split_paths)
            .into_iter()
            .flatten()
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        if let Ok((system32_dir, _)) = query_windows_system_directory() {
            search_dirs.push(system32_dir);
        }
        for dir in search_dirs {
            let direct = dir.join(program);
            if std::fs::metadata(&direct).is_ok_and(|m| m.is_file()) {
                return Some(direct);
            }
            if !has_dot {
                let mut with_exe = std::ffi::OsString::from(program);
                with_exe.push(".exe");
                let exe_path = dir.join(with_exe);
                if std::fs::metadata(&exe_path).is_ok_and(|m| m.is_file()) {
                    return Some(exe_path);
                }
            }
        }
        None
    }

    struct WindowsSpawnedProcess {
        h_process: OwnedWinHandle,
        pid: u32,
        job: WindowsJobHandle,
        stdout_file: std::fs::File,
        stderr_file: std::fs::File,
    }

    fn spawn_windows_suspended_and_assign_job(
        cmd: &std::process::Command,
        env_cleared: bool,
    ) -> std::io::Result<WindowsSpawnedProcess> {
        let job = WindowsJobHandle::create_kill_on_close()?;
        let (env_block, effective_path) = build_windows_environment_block(cmd, env_cleared)?;
        let app_name_wide = resolve_windows_program_path(
            cmd.get_program(),
            cmd.get_current_dir(),
            effective_path.as_deref(),
        )
        .map(|resolved| os_str_to_wide_nul(resolved.as_os_str()))
        .transpose()?;
        let mut cmd_line_wide = build_windows_command_line(cmd)?;
        let cwd_wide = cmd
            .get_current_dir()
            .map(|dir| os_str_to_wide_nul(dir.as_os_str()))
            .transpose()?;

        let non_inherit_sa = SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: std::ptr::null_mut(),
            b_inherit_handle: 0,
        };
        let nul_wide: Vec<u16> = "\\\\.\\NUL\0".encode_utf16().collect();
        let raw_stdin = unsafe {
            CreateFileW(
                nul_wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                &non_inherit_sa,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if raw_stdin.is_null() || raw_stdin == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let h_stdin = OwnedWinHandle(raw_stdin);

        let mut stdout_read_raw: WinHandle = std::ptr::null_mut();
        let mut stdout_write_raw: WinHandle = std::ptr::null_mut();
        if unsafe {
            CreatePipe(
                &mut stdout_read_raw,
                &mut stdout_write_raw,
                &non_inherit_sa,
                0,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let stdout_read = OwnedWinHandle(stdout_read_raw);
        let stdout_write = OwnedWinHandle(stdout_write_raw);

        let mut stderr_read_raw: WinHandle = std::ptr::null_mut();
        let mut stderr_write_raw: WinHandle = std::ptr::null_mut();
        if unsafe {
            CreatePipe(
                &mut stderr_read_raw,
                &mut stderr_write_raw,
                &non_inherit_sa,
                0,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let stderr_read = OwnedWinHandle(stderr_read_raw);
        let stderr_write = OwnedWinHandle(stderr_write_raw);

        let mut pi = ProcessInformation {
            h_process: std::ptr::null_mut(),
            h_thread: std::ptr::null_mut(),
            dw_process_id: 0,
            dw_thread_id: 0,
        };

        let create_result = {
            let _spawn_guard = SPAWN_HANDLE_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            for h in [h_stdin.raw(), stdout_write.raw(), stderr_write.raw()] {
                let ok =
                    unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
                if ok == 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }

            let mut handle_list: [WinHandle; 3] =
                [h_stdin.raw(), stdout_write.raw(), stderr_write.raw()];
            let mut attr_size: usize = 0;
            let size_ok = unsafe {
                InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attr_size)
            };
            if size_ok == 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER) || attr_size == 0 {
                    return Err(err);
                }
            }
            let word_len = attr_size.div_ceil(std::mem::size_of::<usize>()).max(1);
            let mut attr_guard = AttrListGuard {
                storage: vec![0usize; word_len],
                initialized: false,
            };
            let list_ptr = attr_guard.storage.as_mut_ptr().cast::<std::ffi::c_void>();
            if unsafe { InitializeProcThreadAttributeList(list_ptr, 1, 0, &mut attr_size) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            attr_guard.initialized = true;

            let attr_ok = unsafe {
                UpdateProcThreadAttribute(
                    list_ptr,
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                    handle_list.as_mut_ptr().cast::<std::ffi::c_void>(),
                    std::mem::size_of_val(&handle_list),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if attr_ok == 0 {
                return Err(std::io::Error::last_os_error());
            }

            let startup_info = StartupInfoExW {
                startup_info: StartupInfoW {
                    cb: std::mem::size_of::<StartupInfoExW>() as u32,
                    lp_reserved: std::ptr::null_mut(),
                    lp_desktop: std::ptr::null_mut(),
                    lp_title: std::ptr::null_mut(),
                    dw_x: 0,
                    dw_y: 0,
                    dw_x_size: 0,
                    dw_y_size: 0,
                    dw_x_count_chars: 0,
                    dw_y_count_chars: 0,
                    dw_fill_attribute: 0,
                    dw_flags: STARTF_USESTDHANDLES,
                    w_show_window: 0,
                    cb_reserved2: 0,
                    lp_reserved2: std::ptr::null_mut(),
                    h_std_input: h_stdin.raw(),
                    h_std_output: stdout_write.raw(),
                    h_std_error: stderr_write.raw(),
                },
                lp_attribute_list: list_ptr,
            };

            let creation_flags = CREATE_SUSPENDED
                | super::CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT;

            let ok = unsafe {
                CreateProcessW(
                    app_name_wide
                        .as_ref()
                        .map_or(std::ptr::null(), |v| v.as_ptr()),
                    cmd_line_wide.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    creation_flags,
                    env_block.as_ptr(),
                    cwd_wide.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
                    &startup_info,
                    &mut pi,
                )
            };
            let res = if ok == 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            };
            drop(attr_guard);
            drop(h_stdin);
            drop(stdout_write);
            drop(stderr_write);
            res
        };
        create_result?;

        let h_process = OwnedWinHandle(pi.h_process);
        let h_thread = OwnedWinHandle(pi.h_thread);

        if unsafe { AssignProcessToJobObject(job.handle, h_process.raw()) } == 0 {
            let err = std::io::Error::last_os_error();
            unsafe {
                let _ = TerminateProcess(h_process.raw(), 1);
            }
            return Err(err);
        }

        if unsafe { ResumeThread(h_thread.raw()) } == u32::MAX {
            let err = std::io::Error::last_os_error();
            unsafe {
                let _ = TerminateProcess(h_process.raw(), 1);
            }
            return Err(err);
        }
        drop(h_thread);

        let stdout_file = unsafe { std::fs::File::from_raw_handle(stdout_read.into_raw()) };
        let stderr_file = unsafe { std::fs::File::from_raw_handle(stderr_read.into_raw()) };

        Ok(WindowsSpawnedProcess {
            h_process,
            pid: pi.dw_process_id,
            job,
            stdout_file,
            stderr_file,
        })
    }

    fn try_wait_win_handle(
        h_process: WinHandle,
        cached: &mut Option<std::process::ExitStatus>,
    ) -> std::io::Result<Option<std::process::ExitStatus>> {
        if let Some(status) = *cached {
            return Ok(Some(status));
        }
        let wait_rc = unsafe { WaitForSingleObject(h_process, 0) };
        if wait_rc == WAIT_OBJECT_0 {
            let mut code: u32 = 0;
            if unsafe { GetExitCodeProcess(h_process, &mut code) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let status = std::process::ExitStatus::from_raw(code);
            *cached = Some(status);
            Ok(Some(status))
        } else if wait_rc == WAIT_TIMEOUT {
            Ok(None)
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    fn kill_win_handle(
        h_process: WinHandle,
        cached: &Option<std::process::ExitStatus>,
    ) -> std::io::Result<()> {
        if cached.is_some() || unsafe { WaitForSingleObject(h_process, 0) } == WAIT_OBJECT_0 {
            return Ok(());
        }
        if unsafe { TerminateProcess(h_process, 1) } != 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_ACCESS_DENIED)
            && unsafe { WaitForSingleObject(h_process, 0) } == WAIT_OBJECT_0
        {
            return Ok(());
        }
        Err(err)
    }

    #[allow(dead_code)]
    pub(crate) struct OsSupervisedStdChild {
        h_process: OwnedWinHandle,
        pid: u32,
        stdout_file: Option<std::fs::File>,
        stderr_file: Option<std::fs::File>,
        exit_status: Option<std::process::ExitStatus>,
    }

    #[allow(dead_code)]
    pub(crate) fn spawn_supervised_std(
        mut cmd: std::process::Command,
        _token: super::ProcessTreeToken,
    ) -> std::io::Result<(OsSupervisedStdChild, OsProcessTreeState)> {
        let env_cleared = super::is_command_env_cleared(&mut cmd);
        let spawned = spawn_windows_suspended_and_assign_job(&cmd, env_cleared)?;
        let state = OsProcessTreeState::from_assigned_job(spawned.pid, spawned.job);
        let child = OsSupervisedStdChild {
            h_process: spawned.h_process,
            pid: spawned.pid,
            stdout_file: Some(spawned.stdout_file),
            stderr_file: Some(spawned.stderr_file),
            exit_status: None,
        };
        Ok((child, state))
    }

    #[allow(dead_code)]
    impl OsSupervisedStdChild {
        pub(crate) fn id(&self) -> u32 {
            self.pid
        }

        pub(crate) fn take_stdout(&mut self) -> Option<std::fs::File> {
            self.stdout_file.take()
        }

        pub(crate) fn take_stderr(&mut self) -> Option<std::fs::File> {
            self.stderr_file.take()
        }

        pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            try_wait_win_handle(self.h_process.raw(), &mut self.exit_status)
        }

        pub(crate) fn kill(&mut self) -> std::io::Result<()> {
            kill_win_handle(self.h_process.raw(), &self.exit_status)
        }
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    pub(crate) struct OsSupervisedAsyncChild {
        h_process: std::sync::Arc<OwnedWinHandle>,
        pid: u32,
        stdout_file: Option<std::fs::File>,
        stderr_file: Option<std::fs::File>,
        exit_status: Option<std::process::ExitStatus>,
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    pub(crate) fn spawn_supervised_async(
        mut cmd: std::process::Command,
        _token: super::ProcessTreeToken,
    ) -> std::io::Result<(OsSupervisedAsyncChild, OsProcessTreeState)> {
        let env_cleared = super::is_command_env_cleared(&mut cmd);
        let spawned = spawn_windows_suspended_and_assign_job(&cmd, env_cleared)?;
        let state = OsProcessTreeState::from_assigned_job(spawned.pid, spawned.job);
        let child = OsSupervisedAsyncChild {
            h_process: std::sync::Arc::new(spawned.h_process),
            pid: spawned.pid,
            stdout_file: Some(spawned.stdout_file),
            stderr_file: Some(spawned.stderr_file),
            exit_status: None,
        };
        Ok((child, state))
    }

    #[cfg(not(platform_branch_harness))]
    fn spawn_dedicated_file_reader(
        thread_name: &'static str,
        mut file: std::fs::File,
        sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        eof_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
        failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> tokio::task::JoinHandle<std::io::Result<()>> {
        let (tx, rx) = tokio::sync::oneshot::channel::<std::io::Result<()>>();
        let thread_eof = std::sync::Arc::clone(&eof_flag);
        let thread_failed = std::sync::Arc::clone(&failed_flag);
        let spawn_res = std::thread::Builder::new()
            .name(thread_name.to_string())
            .spawn(move || {
                use std::io::Read;

                struct ThreadFailGuard {
                    failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
                    saw_eof: bool,
                }

                impl Drop for ThreadFailGuard {
                    fn drop(&mut self) {
                        if !self.saw_eof {
                            self.failed_flag
                                .store(true, std::sync::atomic::Ordering::Release);
                        }
                    }
                }

                let mut guard = ThreadFailGuard {
                    failed_flag: thread_failed,
                    saw_eof: false,
                };
                let mut buf = [0u8; 8192];
                let outcome = loop {
                    match file.read(&mut buf) {
                        Ok(0) => {
                            guard.saw_eof = true;
                            thread_eof.store(true, std::sync::atomic::Ordering::Release);
                            break Ok(());
                        }
                        Ok(n) => {
                            let mut sink_guard = sink
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            sink_guard.extend_from_slice(&buf[..n]);
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(err) => {
                            guard
                                .failed_flag
                                .store(true, std::sync::atomic::Ordering::Release);
                            break Err(err);
                        }
                    }
                };
                let _ = tx.send(outcome);
            });

        match spawn_res {
            Ok(_join_handle) => {
                let abort_guard =
                    super::TaskAbortGuard::new(eof_flag, std::sync::Arc::clone(&failed_flag));
                tokio::spawn(async move {
                    let result = match rx.await {
                        Ok(res) => res,
                        Err(_) => {
                            failed_flag.store(true, std::sync::atomic::Ordering::Release);
                            Err(std::io::Error::other(
                                "Windows pipe reader thread exited without reporting EOF",
                            ))
                        }
                    };
                    abort_guard.mark_completed();
                    result
                })
            }
            Err(err) => {
                failed_flag.store(true, std::sync::atomic::Ordering::Release);
                tokio::spawn(async move {
                    Err(std::io::Error::new(
                        err.kind(),
                        format!(
                            "Failed to spawn dedicated Windows reader thread '{thread_name}': {err}"
                        ),
                    ))
                })
            }
        }
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    fn spawn_dedicated_file_reader_with_consumer<F>(
        thread_name: &'static str,
        mut file: std::fs::File,
        mut on_chunk: F,
        eof_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
        failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> tokio::task::JoinHandle<std::io::Result<()>>
    where
        F: FnMut(&[u8]) + Send + 'static,
    {
        let (tx, rx) = tokio::sync::oneshot::channel::<std::io::Result<()>>();
        let thread_eof = std::sync::Arc::clone(&eof_flag);
        let thread_failed = std::sync::Arc::clone(&failed_flag);
        let spawn_res = std::thread::Builder::new()
            .name(thread_name.to_string())
            .spawn(move || {
                use std::io::Read;

                struct ThreadFailGuard {
                    failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
                    saw_eof: bool,
                }

                impl Drop for ThreadFailGuard {
                    fn drop(&mut self) {
                        if !self.saw_eof {
                            self.failed_flag
                                .store(true, std::sync::atomic::Ordering::Release);
                        }
                    }
                }

                let mut guard = ThreadFailGuard {
                    failed_flag: thread_failed,
                    saw_eof: false,
                };
                let mut buf = [0u8; 8192];
                let outcome = loop {
                    match file.read(&mut buf) {
                        Ok(0) => {
                            guard.saw_eof = true;
                            thread_eof.store(true, std::sync::atomic::Ordering::Release);
                            break Ok(());
                        }
                        Ok(n) => {
                            on_chunk(&buf[..n]);
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(err) => {
                            guard
                                .failed_flag
                                .store(true, std::sync::atomic::Ordering::Release);
                            break Err(err);
                        }
                    }
                };
                let _ = tx.send(outcome);
            });

        match spawn_res {
            Ok(_join_handle) => {
                let abort_guard =
                    super::TaskAbortGuard::new(eof_flag, std::sync::Arc::clone(&failed_flag));
                tokio::spawn(async move {
                    let result = match rx.await {
                        Ok(res) => res,
                        Err(_) => {
                            failed_flag.store(true, std::sync::atomic::Ordering::Release);
                            Err(std::io::Error::other(
                                "Windows streaming pipe reader thread exited without reporting EOF",
                            ))
                        }
                    };
                    abort_guard.mark_completed();
                    result
                })
            }
            Err(err) => {
                failed_flag.store(true, std::sync::atomic::Ordering::Release);
                tokio::spawn(async move {
                    Err(std::io::Error::new(
                        err.kind(),
                        format!(
                            "Failed to spawn dedicated Windows streaming reader thread '{thread_name}': {err}"
                        ),
                    ))
                })
            }
        }
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    impl OsSupervisedAsyncChild {
        pub(crate) fn id(&self) -> Option<u32> {
            Some(self.pid)
        }

        pub(crate) fn spawn_stdout_reader(
            &mut self,
            sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
            let file = self.stdout_file.take()?;
            Some(spawn_dedicated_file_reader(
                "turret-win-stdout",
                file,
                sink,
                monitor.stdout_flag(),
                monitor.stdout_failed_flag(),
            ))
        }

        pub(crate) fn spawn_stderr_reader(
            &mut self,
            sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
            let file = self.stderr_file.take()?;
            Some(spawn_dedicated_file_reader(
                "turret-win-stderr",
                file,
                sink,
                monitor.stderr_flag(),
                monitor.stderr_failed_flag(),
            ))
        }

        pub(crate) fn spawn_stdout_consumer<F>(
            &mut self,
            on_chunk: F,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
        where
            F: FnMut(&[u8]) + Send + 'static,
        {
            let file = self.stdout_file.take()?;
            Some(spawn_dedicated_file_reader_with_consumer(
                "turret-win-stdout-stream",
                file,
                on_chunk,
                monitor.stdout_flag(),
                monitor.stdout_failed_flag(),
            ))
        }

        pub(crate) fn spawn_stderr_consumer<F>(
            &mut self,
            on_chunk: F,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
        where
            F: FnMut(&[u8]) + Send + 'static,
        {
            let file = self.stderr_file.take()?;
            Some(spawn_dedicated_file_reader_with_consumer(
                "turret-win-stderr-stream",
                file,
                on_chunk,
                monitor.stderr_flag(),
                monitor.stderr_failed_flag(),
            ))
        }

        pub(crate) async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
            if let Some(status) = self.exit_status {
                return Ok(status);
            }
            let raw_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if raw_event.is_null() || raw_event == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            let abort_event = std::sync::Arc::new(OwnedWinHandle(raw_event));

            struct WaitAbortGuard {
                abort_event: std::sync::Arc<OwnedWinHandle>,
                completed: bool,
            }
            impl WaitAbortGuard {
                fn mark_completed(mut self) {
                    self.completed = true;
                }
            }
            impl Drop for WaitAbortGuard {
                fn drop(&mut self) {
                    if !self.completed {
                        unsafe {
                            let _ = SetEvent(self.abort_event.raw());
                        }
                    }
                }
            }

            let drop_guard = WaitAbortGuard {
                abort_event: std::sync::Arc::clone(&abort_event),
                completed: false,
            };
            let h_process = std::sync::Arc::clone(&self.h_process);
            let (tx, rx) = tokio::sync::oneshot::channel::<std::io::Result<u32>>();
            std::thread::Builder::new()
                .name("turret-win-wait".to_string())
                .spawn(move || {
                    let handles = [h_process.raw(), abort_event.raw()];
                    let wait_rc =
                        unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                    let res = if wait_rc == WAIT_OBJECT_0 {
                        let mut code: u32 = 0;
                        if unsafe { GetExitCodeProcess(h_process.raw(), &mut code) } == 0 {
                            Err(std::io::Error::last_os_error())
                        } else {
                            Ok(code)
                        }
                    } else if wait_rc == WAIT_OBJECT_0 + 1 {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::Interrupted,
                            "Windows process wait aborted",
                        ))
                    } else {
                        Err(std::io::Error::last_os_error())
                    };
                    let _ = tx.send(res);
                })
                .map_err(|err| {
                    std::io::Error::new(
                        err.kind(),
                        format!("Failed to spawn dedicated Windows wait thread: {err}"),
                    )
                })?;

            let wait_res = rx.await.map_err(|_| {
                std::io::Error::other("Windows process wait thread exited without result")
            })?;

            drop_guard.mark_completed();
            let code = wait_res?;
            let status = std::process::ExitStatus::from_raw(code);
            self.exit_status = Some(status);
            Ok(status)
        }

        pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            try_wait_win_handle(self.h_process.raw(), &mut self.exit_status)
        }

        pub(crate) fn start_kill(&mut self) -> std::io::Result<()> {
            kill_win_handle(self.h_process.raw(), &self.exit_status)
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

    impl WindowsSupervisionOps for WindowsSyncOps<'_> {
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

    pub(super) fn sample_reap_bound() -> Option<super::ProcessStartTime> {
        None
    }

    impl OsProcessTreeState {
        pub(crate) fn new(_token: super::ProcessTreeToken) -> Self {
            Self {
                job: WindowsJobHandle::create_kill_on_close().ok(),
                job_assigned: false,
                root_pid: None,
            }
        }

        fn from_assigned_job(pid: u32, job: WindowsJobHandle) -> Self {
            Self {
                job: Some(job),
                job_assigned: true,
                root_pid: Some(pid),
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

        pub(crate) fn record_root_exited_early(&mut self) {}

        pub(super) fn record_root_exited_early_with_bound(
            &mut self,
            _bound: Option<super::ProcessStartTime>,
        ) {
        }

        #[allow(dead_code)]
        pub(crate) fn has_reap_bound(&self) -> bool {
            false
        }

        #[allow(dead_code)]
        pub(super) fn recorded_reap_bound(&self) -> Option<super::ProcessStartTime> {
            None
        }

        #[allow(dead_code)]
        pub(crate) fn has_root_start_time(&self) -> bool {
            self.root_pid.is_some()
        }

        pub(crate) fn snapshot_descendants(&self) -> std::io::Result<Vec<u32>> {
            Ok(Vec::new())
        }

        pub(crate) fn terminate_tree_sync(
            &mut self,
            root_exited_early: bool,
            _grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            try_reap();
            let Some(pid) = self.root_pid.filter(|&p| p > 0) else {
                return super::finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
                    "Windows",
                    0,
                    pipe_monitor,
                    0,
                );
            };
            let policy = super::WindowsSupervisionPolicy {
                root_exited_early,
                job_assigned: self.job_assigned,
                confirm_timeout,
                poll_interval: std::time::Duration::from_millis(15),
            };
            let mut ops = WindowsSyncOps { state: self };

            if let Some(outcome) = super::start_windows_termination_step(&mut ops, pid, policy) {
                if outcome == super::TerminationOutcome::ConfirmedExited {
                    if pipe_monitor.has_read_failure() {
                        try_reap();
                        return super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.read_failure_diagnostic("Windows", pid),
                        );
                    }
                    if pipe_monitor.all_pipes_eof() {
                        try_reap();
                        return super::TerminationOutcome::ConfirmedExited;
                    }
                    let pipe_deadline = confirm_timeout.min(std::time::Duration::from_millis(200));
                    let start = std::time::Instant::now();
                    let mut last_probe_err: Option<String> = None;
                    loop {
                        try_reap();
                        if pipe_monitor.has_read_failure() {
                            try_reap();
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("Windows", pid),
                            );
                        }
                        let alive = ops.is_tree_alive(pid);
                        if matches!(alive, Ok(false)) && pipe_monitor.all_pipes_eof() {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                        if let Err(err) = alive {
                            last_probe_err = Some(err.to_string());
                        }
                        let elapsed = start.elapsed();
                        if elapsed >= pipe_deadline {
                            try_reap();
                            return super::TerminationOutcome::ExitUnconfirmed(
                                match last_probe_err {
                                    Some(detail) => format!(
                                        "Windows process tree pid {pid} exit unconfirmed: {detail}"
                                    ),
                                    None => pipe_monitor.eof_timeout_diagnostic(
                                        "Windows",
                                        pid,
                                        pipe_deadline.as_millis(),
                                    ),
                                },
                            );
                        }
                        let remaining = pipe_deadline.saturating_sub(elapsed);
                        std::thread::sleep(policy.poll_interval.min(remaining));
                    }
                }
                try_reap();
                return outcome;
            }

            let start = std::time::Instant::now();
            let mut last_probe_err = None;
            loop {
                try_reap();
                let elapsed = start.elapsed();
                match super::poll_windows_termination_step(
                    &mut ops,
                    pid,
                    policy,
                    elapsed,
                    &mut last_probe_err,
                ) {
                    super::WindowsPollDecision::Done(
                        super::TerminationOutcome::ConfirmedExited,
                    ) => {
                        if pipe_monitor.has_read_failure() {
                            try_reap();
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("Windows", pid),
                            );
                        }
                        if pipe_monitor.all_pipes_eof() {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                        if elapsed >= confirm_timeout {
                            try_reap();
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.eof_timeout_diagnostic(
                                    "Windows",
                                    pid,
                                    confirm_timeout.as_millis(),
                                ),
                            );
                        }
                        let remaining = confirm_timeout.saturating_sub(elapsed);
                        std::thread::sleep(policy.poll_interval.min(remaining));
                    }
                    super::WindowsPollDecision::Done(outcome) => {
                        try_reap();
                        return outcome;
                    }
                    super::WindowsPollDecision::ContinueAfter(dur) => {
                        std::thread::sleep(dur);
                    }
                }
            }
        }

        #[cfg(not(platform_branch_harness))]
        pub(crate) async fn terminate_tree_async(
            &mut self,
            root_exited_early: bool,
            _grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            try_reap();
            let Some(pid) = self.root_pid.filter(|&p| p > 0) else {
                return super::finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
                    "Windows",
                    0,
                    pipe_monitor,
                    0,
                );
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
                    if outcome == super::TerminationOutcome::ConfirmedExited {
                        if pipe_monitor.has_read_failure() {
                            try_reap();
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("Windows", pid),
                            );
                        }
                        if pipe_monitor.all_pipes_eof() {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                        let pipe_deadline =
                            confirm_timeout.min(std::time::Duration::from_millis(200));
                        let start = tokio::time::Instant::now();
                        let mut last_probe_err: Option<String> = None;
                        loop {
                            try_reap();
                            if pipe_monitor.has_read_failure() {
                                try_reap();
                                return super::TerminationOutcome::ExitUnconfirmed(
                                    pipe_monitor.read_failure_diagnostic("Windows", pid),
                                );
                            }
                            let alive = ops.is_tree_alive(pid);
                            if matches!(alive, Ok(false)) && pipe_monitor.all_pipes_eof() {
                                try_reap();
                                return super::TerminationOutcome::ConfirmedExited;
                            }
                            if let Err(err) = alive {
                                last_probe_err = Some(err.to_string());
                            }
                            let elapsed = start.elapsed();
                            if elapsed >= pipe_deadline {
                                try_reap();
                                return super::TerminationOutcome::ExitUnconfirmed(
                                    match last_probe_err {
                                        Some(detail) => format!(
                                            "Windows process tree pid {pid} exit unconfirmed: {detail}"
                                        ),
                                        None => pipe_monitor.eof_timeout_diagnostic(
                                            "Windows",
                                            pid,
                                            pipe_deadline.as_millis(),
                                        ),
                                    },
                                );
                            }
                            let remaining = pipe_deadline.saturating_sub(elapsed);
                            tokio::time::sleep(policy.poll_interval.min(remaining)).await;
                        }
                    }
                    try_reap();
                    return outcome;
                }
                let start = tokio::time::Instant::now();
                let mut last_probe_err = None;
                let outcome = loop {
                    try_reap();
                    let elapsed = start.elapsed();
                    match super::poll_windows_termination_step(
                        &mut ops,
                        pid,
                        policy,
                        elapsed,
                        &mut last_probe_err,
                    ) {
                        super::WindowsPollDecision::Done(
                            super::TerminationOutcome::ConfirmedExited,
                        ) => {
                            if pipe_monitor.has_read_failure() {
                                break super::TerminationOutcome::ExitUnconfirmed(
                                    pipe_monitor.read_failure_diagnostic("Windows", pid),
                                );
                            }
                            if pipe_monitor.all_pipes_eof() {
                                break super::TerminationOutcome::ConfirmedExited;
                            }
                            if elapsed >= confirm_timeout {
                                break super::TerminationOutcome::ExitUnconfirmed(
                                    pipe_monitor.eof_timeout_diagnostic(
                                        "Windows",
                                        pid,
                                        confirm_timeout.as_millis(),
                                    ),
                                );
                            }
                            let remaining = confirm_timeout.saturating_sub(elapsed);
                            tokio::time::sleep(policy.poll_interval.min(remaining)).await;
                        }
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
                Ok(Ok(super::ProcessSignalOutcome::AlreadyExited)) => {
                    try_reap();
                    return super::TerminationOutcome::ExitUnconfirmed(format!(
                        "Windows process pid {pid} already exited without Job Object supervision; descendant exit unconfirmed"
                    ));
                }
                Ok(Ok(super::ProcessSignalOutcome::Signaled)) if root_exited_early => {
                    try_reap();
                    return super::TerminationOutcome::ExitUnconfirmed(format!(
                        "Root process pid {pid} exited before Job Object assignment; descendant exit unconfirmed"
                    ));
                }
                Ok(Ok(super::ProcessSignalOutcome::Signaled)) => {}
            }

            let start = tokio::time::Instant::now();
            let mut last_probe_err: Option<String> = None;
            let mut last_observed_exited = false;
            loop {
                try_reap();
                match tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    is_process_group_alive_async(pid),
                )
                .await
                {
                    Ok(Ok(false)) => {
                        last_observed_exited = true;
                        last_probe_err = None;
                        if pipe_monitor.has_read_failure() {
                            try_reap();
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("Windows", pid),
                            );
                        }
                        if pipe_monitor.all_pipes_eof() {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                    }
                    Ok(Ok(true)) => {
                        last_observed_exited = false;
                    }
                    Ok(Err(err)) => {
                        last_observed_exited = false;
                        last_probe_err = Some(err.to_string());
                    }
                    Err(_) => {
                        last_observed_exited = false;
                        last_probe_err = Some("tasklist probe timed out".to_string());
                    }
                }
                let elapsed = start.elapsed();
                if elapsed >= confirm_timeout {
                    try_reap();
                    if pipe_monitor.has_read_failure() && last_observed_exited {
                        return super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.read_failure_diagnostic("Windows", pid),
                        );
                    }
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                        Some(detail) => format!(
                            "Windows process tree pid {pid} liveness probe failed persistently: {detail}"
                        ),
                        None if last_observed_exited && !pipe_monitor.all_pipes_eof() => {
                            pipe_monitor.eof_timeout_diagnostic(
                                "Windows",
                                pid,
                                confirm_timeout.as_millis(),
                            )
                        }
                        None => format!(
                            "Windows process tree pid {pid} exit unconfirmed after {}ms confirmation timeout (pipes_eof={})",
                            confirm_timeout.as_millis(),
                            pipe_monitor.all_pipes_eof()
                        ),
                    });
                }
                let remaining = confirm_timeout.saturating_sub(elapsed);
                tokio::time::sleep(policy.poll_interval.min(remaining)).await;
            }
        }

        #[cfg(not(platform_branch_harness))]
        pub(crate) async fn confirm_tree_exited_async(
            &mut self,
            _root_exited_early: bool,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            try_reap();
            let Some(pid) = self.root_pid.filter(|&p| p > 0) else {
                return super::finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
                    "Windows",
                    0,
                    pipe_monitor,
                    0,
                );
            };
            if !self.job_assigned {
                return super::TerminationOutcome::ExitUnconfirmed(format!(
                    "Windows process pid {pid} has no Job Object supervision; descendant exit unconfirmed"
                ));
            }
            let Some(job) = self.job.as_ref() else {
                return super::TerminationOutcome::ExitUnconfirmed(format!(
                    "Missing Windows Job Object handle for pid {pid}; descendant exit unconfirmed"
                ));
            };
            let poll_interval = std::time::Duration::from_millis(15);
            let start = tokio::time::Instant::now();
            let mut last_probe_err: Option<String> = None;
            loop {
                try_reap();
                if pipe_monitor.has_read_failure() {
                    return super::TerminationOutcome::ExitUnconfirmed(
                        pipe_monitor.read_failure_diagnostic("Windows", pid),
                    );
                }
                match job.active_processes() {
                    Ok(0) => {
                        if pipe_monitor.all_pipes_eof() {
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        last_probe_err = Some(err.to_string());
                    }
                }
                let elapsed = start.elapsed();
                if elapsed >= confirm_timeout {
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                        Some(detail) => format!(
                            "Windows process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                            confirm_timeout.as_millis()
                        ),
                        None if !pipe_monitor.all_pipes_eof() => pipe_monitor
                            .eof_timeout_diagnostic("Windows", pid, confirm_timeout.as_millis()),
                        None => format!(
                            "Windows Job Object for pid {pid} still has active descendant process(es) after {}ms",
                            confirm_timeout.as_millis()
                        ),
                    });
                }
                let remaining = confirm_timeout.saturating_sub(elapsed);
                tokio::time::sleep(poll_interval.min(remaining)).await;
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

    /// 通过 Win32 `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)` 原地原子替换文件，绝不先删除旧目标文件
    pub(crate) fn atomic_replace_file(
        src: &std::path::Path,
        dst: &std::path::Path,
    ) -> std::io::Result<()> {
        if src.as_os_str().is_empty() || dst.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "原子替换的源路径与目标路径不能为空",
            ));
        }
        let src_wide = os_str_to_wide_nul(src.as_os_str())?;
        let dst_wide = os_str_to_wide_nul(dst.as_os_str())?;
        // SAFETY: src_wide 与 dst_wide 均为不含嵌入 NUL 且以 NUL 结尾的有效 UTF-16 路径缓冲，仅在同步调用期间借用
        let ok = unsafe {
            MoveFileExW(
                src_wide.as_ptr(),
                dst_wide.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    fn windows_path_starts_with_ci(candidate: &std::path::Path, base: &std::path::Path) -> bool {
        let cand_lower = candidate.to_string_lossy().to_ascii_lowercase();
        let base_lower = base.to_string_lossy().to_ascii_lowercase();
        let cand_norm = cand_lower.trim_end_matches('\\');
        let base_norm = base_lower.trim_end_matches('\\');
        if cand_norm == base_norm {
            return true;
        }
        cand_norm
            .strip_prefix(base_norm)
            .is_some_and(|rest| rest.starts_with('\\'))
    }

    /// 校验单个 Windows 候选 `curl.exe` 路径：必须存在、为常规文件、非目录、非符号链接且拒绝不可信重解析
    #[allow(dead_code)]
    pub(crate) fn validate_trusted_curl_candidate(
        candidate: &std::path::Path,
        trusted_dirs: &[&std::path::Path],
    ) -> Result<std::path::PathBuf, String> {
        use std::os::windows::fs::MetadataExt;

        if !candidate.is_absolute() {
            return Err(format!(
                "拒绝非绝对路径 Windows curl 候选: '{}'",
                candidate.display()
            ));
        }

        let symlink_meta = std::fs::symlink_metadata(candidate).map_err(|err| {
            format!(
                "受信任 Windows curl 路径 '{}' 不存在或不可访问: {err}",
                candidate.display()
            )
        })?;
        if symlink_meta.file_type().is_dir() {
            return Err(format!(
                "拒绝目录路径作为 Windows curl 可执行文件: '{}'",
                candidate.display()
            ));
        }
        if symlink_meta.file_type().is_symlink() {
            return Err(format!(
                "拒绝符号链接作为受信任 Windows curl 可执行文件: '{}'",
                candidate.display()
            ));
        }

        let is_reparse = (symlink_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
        let canonical = std::fs::canonicalize(candidate).map_err(|err| {
            format!(
                "规范化 Windows curl 路径 '{}' 失败: {err}",
                candidate.display()
            )
        })?;

        let mut canonical_trusted_dirs = Vec::with_capacity(trusted_dirs.len());
        for &dir in trusted_dirs {
            if let Ok(canon_dir) = std::fs::canonicalize(dir) {
                canonical_trusted_dirs.push(canon_dir);
            }
        }
        if canonical_trusted_dirs.is_empty() {
            return Err(format!(
                "无法解析受信任 Windows 系统目录，拒绝使用 '{}'",
                candidate.display()
            ));
        }

        let in_trusted_dir = canonical_trusted_dirs
            .iter()
            .any(|dir| windows_path_starts_with_ci(&canonical, dir));
        if !in_trusted_dir {
            return Err(format!(
                "拒绝重解析或重定向到受信任目录之外的 Windows curl 路径: '{}' (规范路径 '{}')",
                candidate.display(),
                canonical.display()
            ));
        }

        if is_reparse {
            let parent_canon = candidate
                .parent()
                .and_then(|p| std::fs::canonicalize(p).ok())
                .ok_or_else(|| {
                    format!(
                        "无法核验重解析 Windows curl 父目录: '{}'",
                        candidate.display()
                    )
                })?;
            if !windows_path_starts_with_ci(&canonical, &parent_canon) {
                return Err(format!(
                    "拒绝不可信重解析点 Windows curl 路径: '{}' -> '{}'",
                    candidate.display(),
                    canonical.display()
                ));
            }
        }

        let target_meta = std::fs::metadata(&canonical).map_err(|err| {
            format!(
                "无法读取规范 Windows curl 路径 '{}' 元数据: {err}",
                canonical.display()
            )
        })?;
        if !target_meta.is_file() {
            return Err(format!(
                "拒绝非常规文件 Windows curl 路径: '{}'",
                canonical.display()
            ));
        }

        Ok(candidate.to_path_buf())
    }

    /// 通过 `kernel32.dll` 的 Win32 FFI `GetSystemDirectoryW` 获取操作系统真实系统目录
    /// （支持动态缓冲区扩容与截断校验，绝不信任可被劫持的继承环境变量 `SystemRoot`）
    fn query_windows_system_directory(
    ) -> Result<(std::path::PathBuf, Option<std::path::PathBuf>), String> {
        let wide = super::query_windows_system_directory_wide_with(260, |buf| {
            let cap = u32::try_from(buf.len())
                .map_err(|_| "Win32 GetSystemDirectoryW 缓冲区长度超出 u32 范围".to_string())?;
            // SAFETY: buf.as_mut_ptr() 指向长度为 cap 的有效可写 UTF-16 缓冲区，仅在同步调用期间借用
            let rc = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), cap) };
            if rc == 0 {
                return Err(format!(
                    "调用 Win32 GetSystemDirectoryW 获取系统目录失败: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(rc)
        })?;
        let (system32_str, windows_root_opt) = super::parse_windows_system_directory(&wide)?;
        Ok((
            std::path::PathBuf::from(system32_str),
            windows_root_opt.map(std::path::PathBuf::from),
        ))
    }

    /// 仅通过 Win32 `GetSystemDirectoryW` 获取操作系统真实系统目录并校验 `<System32>\curl.exe`
    /// （绝不信任可被劫持的继承环境变量 `SystemRoot`）
    pub(crate) fn resolve_trusted_curl_binary() -> Result<std::path::PathBuf, String> {
        use std::os::windows::fs::MetadataExt;

        let (system32_dir, windows_root_opt) = query_windows_system_directory()?;
        let candidate = system32_dir.join("curl.exe");

        if let Some(ref system_root_dir) = windows_root_opt {
            let root_meta = std::fs::symlink_metadata(system_root_dir).map_err(|err| {
                format!(
                    "Windows 系统根目录 '{}' 不存在或不可访问: {err}",
                    system_root_dir.display()
                )
            })?;
            if !root_meta.is_dir()
                || root_meta.file_type().is_symlink()
                || (root_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            {
                return Err(format!(
                    "拒绝无效或重解析点形式的 Windows 系统根目录: '{}'",
                    system_root_dir.display()
                ));
            }
        }

        let sys32_meta = std::fs::symlink_metadata(&system32_dir).map_err(|err| {
            format!(
                "Windows System32 目录 '{}' 不存在或不可访问: {err}",
                system32_dir.display()
            )
        })?;
        if !sys32_meta.is_dir()
            || sys32_meta.file_type().is_symlink()
            || (sys32_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        {
            return Err(format!(
                "拒绝无效或重解析点形式的 System32 目录: '{}'",
                system32_dir.display()
            ));
        }

        let winsxs_dir = windows_root_opt.map(|root| root.join("WinSxS"));
        let mut trusted_dirs: Vec<&std::path::Path> = vec![system32_dir.as_path()];
        if let Some(ref winsxs) = winsxs_dir {
            trusted_dirs.push(winsxs.as_path());
        }
        validate_trusted_curl_candidate(&candidate, &trusted_dirs)
    }

    /// 返回通过 Win32 `GetSystemDirectoryW` 获取的 Windows 最小受信任系统目录（绝不信任环境变量 `SystemRoot`）
    pub(crate) fn trusted_curl_path_env() -> String {
        query_windows_system_directory()
            .map(|(system32_dir, _)| system32_dir.to_string_lossy().into_owned())
            .unwrap_or_else(|_| r"C:\Windows\System32".to_string())
    }

    #[allow(dead_code)]
    pub(crate) fn read_regular_file_nonblocking(
        path: &std::path::Path,
    ) -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        use std::os::windows::io::AsRawHandle;

        let meta = std::fs::metadata(path)?;
        if !meta.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Path is not a regular file",
            ));
        }
        let mut file = std::fs::OpenOptions::new().read(true).open(path)?;
        // SAFETY: file.as_raw_handle() 为刚刚成功打开的有效 Windows 文件句柄
        let file_type = unsafe { GetFileType(file.as_raw_handle() as HANDLE) };
        if file_type != FILE_TYPE_DISK {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Opened Windows handle is not a disk regular file",
            ));
        }
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)?;
        Ok(buf)
    }

    #[allow(dead_code)]
    pub(crate) fn create_file_symlink_for_test(
        target: &std::path::Path,
        link: &std::path::Path,
    ) -> std::io::Result<()> {
        std::os::windows::fs::symlink_file(target, link)
    }

    #[allow(dead_code)]
    pub(crate) fn create_dir_reparse_or_symlink_for_test(
        target_dir: &std::path::Path,
        link: &std::path::Path,
    ) -> std::io::Result<()> {
        let template_spec = super::build_git_command_spec(
            super::PlatformTarget::Windows,
            None,
            &[],
            None,
            super::AuthMode::BackgroundNonInteractive,
            super::PathResolutionMode::BuiltinFastPaths,
        );
        let os_spec = super::OsCommandSpec {
            program: std::ffi::OsString::from("cmd.exe"),
            args: vec![
                std::ffi::OsString::from("/C"),
                std::ffi::OsString::from("mklink"),
                std::ffi::OsString::from("/J"),
                super::strip_windows_verbatim_prefix(link).into_os_string(),
                super::strip_windows_verbatim_prefix(target_dir).into_os_string(),
            ],
            cwd: link.parent().map(std::path::Path::to_path_buf),
            policy: template_spec.policy,
        };
        let out = super::build_std_command_os(&os_spec).output()?;
        if out.status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "Windows mklink /J failed: stdout={}, stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )))
        }
    }

    #[allow(dead_code)]
    const CRED_TYPE_GENERIC: u32 = 1;
    #[allow(dead_code)]
    const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;
    #[allow(dead_code)]
    const ERROR_NOT_FOUND_WIN32: i32 = 1168;
    #[allow(dead_code)]
    const ERROR_NO_SUCH_LOGON_SESSION: i32 = 1312;
    #[allow(dead_code)]
    const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
    #[allow(dead_code)]
    const ERROR_NOT_SUPPORTED_WIN32: i32 = 50;
    #[allow(dead_code)]
    const RPC_S_SERVER_UNAVAILABLE: i32 = 1722;
    #[allow(dead_code)]
    const ERROR_INVALID_PARAMETER_WIN32: i32 = 87;

    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)]
    struct WinFileTime {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct CredentialW {
        flags: u32,
        cred_type: u32,
        target_name: *mut u16,
        comment: *mut u16,
        last_written: WinFileTime,
        credential_blob_size: u32,
        credential_blob: *mut u8,
        persist: u32,
        attribute_count: u32,
        attributes: *mut std::ffi::c_void,
        target_alias: *mut u16,
        user_name: *mut u16,
    }

    #[allow(dead_code)]
    #[link(name = "advapi32")]
    extern "system" {
        fn CredWriteW(credential: *mut CredentialW, flags: u32) -> i32;
        fn CredReadW(
            target_name: *const u16,
            cred_type: u32,
            flags: u32,
            credential: *mut *mut CredentialW,
        ) -> i32;
        fn CredDeleteW(target_name: *const u16, cred_type: u32, flags: u32) -> i32;
        fn CredFree(buffer: *mut std::ffi::c_void);
    }

    #[allow(dead_code)]
    struct WinCredGuard(*mut CredentialW);

    impl Drop for WinCredGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: 指针由 Win32 CredReadW 分配且仅在此释放一次
                unsafe {
                    CredFree(self.0.cast::<std::ffi::c_void>());
                }
                self.0 = std::ptr::null_mut();
            }
        }
    }

    #[allow(dead_code)]
    struct ZeroizeVecGuard(Vec<u8>);

    impl Drop for ZeroizeVecGuard {
        fn drop(&mut self) {
            for byte in self.0.iter_mut() {
                // SAFETY: byte 来自有效可变引用，write_volatile 防止编译器擦除优化
                unsafe {
                    std::ptr::write_volatile(std::ptr::from_mut(byte), 0u8);
                }
            }
            for slot in self.0.spare_capacity_mut() {
                // SAFETY: slot 指向已分配容量内的有效槽位
                unsafe {
                    std::ptr::write_volatile(slot.as_mut_ptr(), 0u8);
                }
            }
            std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
            self.0.clear();
        }
    }

    #[allow(dead_code)]
    fn map_win32_cred_error(code: i32) -> super::NativeKeychainError {
        match code {
            ERROR_NOT_FOUND_WIN32 => super::NativeKeychainError::NotFound,
            ERROR_ACCESS_DENIED | ERROR_NO_SUCH_LOGON_SESSION | ERROR_PRIVILEGE_NOT_HELD => {
                super::NativeKeychainError::AccessDenied(code)
            }
            ERROR_NOT_SUPPORTED_WIN32 | RPC_S_SERVER_UNAVAILABLE => {
                super::NativeKeychainError::Unavailable(code)
            }
            other => super::NativeKeychainError::Io(other),
        }
    }

    #[allow(dead_code)]
    fn last_win32_cred_error() -> super::NativeKeychainError {
        let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
        map_win32_cred_error(code)
    }

    #[allow(dead_code)]
    fn encode_utf16_nul(raw: &str) -> Result<Vec<u16>, super::NativeKeychainError> {
        if raw.contains('\0') {
            return Err(super::NativeKeychainError::Io(
                ERROR_INVALID_PARAMETER_WIN32,
            ));
        }
        let mut wide: Vec<u16> = raw.encode_utf16().collect();
        wide.push(0);
        Ok(wide)
    }

    #[allow(dead_code)]
    fn build_windows_cred_target(
        service: &str,
        account: &str,
    ) -> Result<Vec<u16>, super::NativeKeychainError> {
        let target = format!("{service}:{account}");
        encode_utf16_nul(&target)
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_set_secret(
        service: &str,
        account: &str,
        secret: &[u8],
    ) -> Result<(), super::NativeKeychainError> {
        let mut target_wide = build_windows_cred_target(service, account)?;
        let mut user_wide = encode_utf16_nul(account)?;
        let blob_size = u32::try_from(secret.len())
            .map_err(|_| super::NativeKeychainError::Io(ERROR_INVALID_PARAMETER_WIN32))?;
        let mut blob_guard = ZeroizeVecGuard(secret.to_vec());
        let blob_ptr = if blob_size == 0 {
            std::ptr::null_mut()
        } else {
            blob_guard.0.as_mut_ptr()
        };
        let mut cred = CredentialW {
            flags: 0,
            cred_type: CRED_TYPE_GENERIC,
            target_name: target_wide.as_mut_ptr(),
            comment: std::ptr::null_mut(),
            last_written: WinFileTime::default(),
            credential_blob_size: blob_size,
            credential_blob: blob_ptr,
            persist: CRED_PERSIST_LOCAL_MACHINE,
            attribute_count: 0,
            attributes: std::ptr::null_mut(),
            target_alias: std::ptr::null_mut(),
            user_name: user_wide.as_mut_ptr(),
        };
        // SAFETY: target_wide / user_wide 以 NUL 结尾，blob_guard 在 CredWriteW 返回后才 Drop 擦除
        let ok = unsafe { CredWriteW(&mut cred, 0) };
        let result = if ok != 0 {
            Ok(())
        } else {
            Err(last_win32_cred_error())
        };
        drop(blob_guard);
        result
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_get_secret(
        service: &str,
        account: &str,
    ) -> Result<Vec<u8>, super::NativeKeychainError> {
        let target_wide = build_windows_cred_target(service, account)?;
        let mut cred_ptr: *mut CredentialW = std::ptr::null_mut();
        // SAFETY: target_wide 为 NUL 结尾 UTF-16 串，输出指针由 WinCredGuard 保证释放
        let ok = unsafe { CredReadW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
        if ok == 0 {
            let err = last_win32_cred_error();
            let _guard = WinCredGuard(cred_ptr);
            return Err(err);
        }
        let guard = WinCredGuard(cred_ptr);
        if guard.0.is_null() {
            return Err(super::NativeKeychainError::Io(
                ERROR_INVALID_PARAMETER_WIN32,
            ));
        }
        // SAFETY: CredReadW 成功返回非空 CREDENTIALW 指针，受 guard 生命周期保护
        let cred = unsafe { &*guard.0 };
        let len = usize::try_from(cred.credential_blob_size)
            .map_err(|_| super::NativeKeychainError::Io(ERROR_INVALID_PARAMETER_WIN32))?;
        if len == 0 {
            return Ok(Vec::new());
        }
        if cred.credential_blob.is_null() {
            return Err(super::NativeKeychainError::Io(
                ERROR_INVALID_PARAMETER_WIN32,
            ));
        }
        // SAFETY: credential_blob 非空且长度由 Win32 CredReadW 保证有效
        let bytes = unsafe { std::slice::from_raw_parts(cred.credential_blob, len).to_vec() };
        Ok(bytes)
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_delete_secret(
        service: &str,
        account: &str,
    ) -> Result<(), super::NativeKeychainError> {
        let target_wide = build_windows_cred_target(service, account)?;
        // SAFETY: target_wide 为有效 NUL 结尾 UTF-16 串
        let ok = unsafe { CredDeleteW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok != 0 {
            Ok(())
        } else {
            Err(last_win32_cred_error())
        }
    }

    /// 读取路径自身底层文件/目录身份（不跟随重解析点与符号链接）
    pub(crate) fn symlink_file_identity(
        path: &std::path::Path,
    ) -> std::io::Result<super::FileIdentity> {
        if path.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Path must not be empty when querying file identity",
            ));
        }
        let path_wide = os_str_to_wide_nul(path.as_os_str())?;
        // SAFETY: path_wide 为不含嵌入 NUL 且以 NUL 结尾的有效 UTF-16 路径缓冲
        let raw_handle = unsafe {
            CreateFileW(
                path_wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let handle = OwnedWinHandle(raw_handle);
        let mut info = ByHandleFileInformation::default();
        // SAFETY: handle 为有效内核文件/目录句柄，info 具备精确 Win32 ABI 布局
        let ok = unsafe { GetFileInformationByHandle(handle.raw(), &mut info) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let file_id_low =
            (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low);
        Ok(super::FileIdentity {
            volume_id: u64::from(info.dw_volume_serial_number),
            file_id_high: 0,
            file_id_low,
        })
    }

    /// 检测路径自身是否为符号链接或任意 Windows 重解析点（含 Junction、Mount Point、AppExecLink 等，绝不跟随目标）
    pub(crate) fn is_symlink_or_reparse_point(path: &std::path::Path) -> std::io::Result<bool> {
        use std::os::windows::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path)?;
        Ok(meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0)
    }

    /// 通过 Win32 `GetFinalPathNameByHandleW` 直接向内核反查已打开句柄当前对应的最终规范路径（UTF-16 单元序列）
    fn query_final_path_by_handle(handle: WinHandle) -> std::io::Result<Vec<u16>> {
        let needed =
            unsafe { GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, VOLUME_NAME_DOS) };
        if needed == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut buf = vec![0u16; (needed as usize).saturating_add(1)];
        let written = unsafe {
            GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), buf.len() as u32, VOLUME_NAME_DOS)
        };
        if written == 0 || (written as usize) >= buf.len() {
            return Err(std::io::Error::last_os_error());
        }
        buf.truncate(written as usize);
        Ok(buf)
    }

    /// 以不跟随重解析点且不含 `FILE_SHARE_DELETE` 的方式打开单个目录句柄并核验其为真实非重解析点目录
    fn open_single_pinned_dir_handle_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<(OwnedWinHandle, super::FileIdentity)> {
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
        let path_wide = os_str_to_wide_nul(path.as_os_str())?;
        // SAFETY: path_wide 为 NUL 结尾有效 UTF-16 路径；仅授予 FILE_SHARE_READ | FILE_SHARE_WRITE
        // （不含 FILE_SHARE_DELETE），确保当前打开的目录对象自身在句柄存活期间不可被删除或重命名；
        // 同时携带 FILE_FLAG_OPEN_REPARSE_POINT 绝不跟随 Junction/Mount Point/符号链接。
        let raw_handle = unsafe {
            CreateFileW(
                path_wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let handle = OwnedWinHandle(raw_handle);
        let mut info = ByHandleFileInformation::default();
        // SAFETY: handle 为有效内核目录句柄，info 具备精确 Win32 ABI 布局
        let ok = unsafe { GetFileInformationByHandle(handle.raw(), &mut info) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing Windows reparse point when pinning directory",
            ));
        }
        if (info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing non-directory when pinning directory",
            ));
        }
        let file_id_low =
            (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low);
        Ok((
            handle,
            super::FileIdentity {
                volume_id: u64::from(info.dw_volume_serial_number),
                file_id_high: 0,
                file_id_low,
            },
        ))
    }

    /// 以不跟随任何重解析点的方式内核级打开常规文件句柄并返回 `(RegularFileNoFollowInfo, File)`：
    /// - `allow_delete_share = false`：仅授予 `FILE_SHARE_READ`（不含 `FILE_SHARE_WRITE | FILE_SHARE_DELETE`），用于原子校验并读取字节；
    /// - `allow_delete_share = true`：仅授予 `FILE_SHARE_READ | FILE_SHARE_DELETE`（不含 `FILE_SHARE_WRITE`），阻止外部原地修改同时允许 Git 原子替换。
    fn open_regular_file_handle_nofollow(
        path: &std::path::Path,
        allow_delete_share: bool,
    ) -> std::io::Result<(super::RegularFileNoFollowInfo, std::fs::File)> {
        const FILE_ATTRIBUTE_READONLY: u32 = 0x0001;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
        if path.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Path must not be empty when verifying regular file identity",
            ));
        }
        // 打开句柄前先执行非跟随元数据检查，防止打开重解析点、目录或命名管道端点
        {
            use std::os::windows::fs::MetadataExt;
            let pre_meta = std::fs::symlink_metadata(path)?;
            if pre_meta.file_type().is_symlink()
                || (pre_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Refusing Windows reparse point when expecting regular file",
                ));
            }
            if !pre_meta.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Refusing non-regular file when expecting regular file",
                ));
            }
        }
        let path_wide = os_str_to_wide_nul(path.as_os_str())?;
        let share_mode = if allow_delete_share {
            FILE_SHARE_READ | FILE_SHARE_DELETE
        } else {
            FILE_SHARE_READ
        };
        // SAFETY: path_wide 为不含嵌入 NUL 且以 NUL 结尾的有效 UTF-16 路径缓冲；
        // 仅设 FILE_FLAG_OPEN_REPARSE_POINT（不设 FILE_FLAG_BACKUP_SEMANTICS），拒绝目录且绝不跟随重解析点
        let raw_handle = unsafe {
            CreateFileW(
                path_wide.as_ptr(),
                GENERIC_READ,
                share_mode,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let handle = OwnedWinHandle(raw_handle);
        // SAFETY: handle 为有效打开句柄，拒绝管道/字符设备等非磁盘文件类型
        if unsafe { GetFileType(handle.raw()) } != FILE_TYPE_DISK {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing non-disk Windows handle (pipe/device) when expecting regular file",
            ));
        }
        let mut info = ByHandleFileInformation::default();
        // SAFETY: handle 为有效内核文件句柄，info 具备精确 Win32 ABI 布局
        let ok = unsafe { GetFileInformationByHandle(handle.raw(), &mut info) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing Windows reparse point when expecting regular file",
            ));
        }
        if (info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing directory when expecting regular file",
            ));
        }
        let file_id_low =
            (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low);
        let file_info = super::RegularFileNoFollowInfo {
            identity: super::FileIdentity {
                volume_id: u64::from(info.dw_volume_serial_number),
                file_id_high: 0,
                file_id_low,
            },
            nlink: u64::from(info.n_number_of_links),
            readonly: (info.dw_file_attributes & FILE_ATTRIBUTE_READONLY) != 0,
        };
        // SAFETY: handle.into_raw() 移交唯一所有权给 std::fs::File
        let file = unsafe { std::fs::File::from_raw_handle(handle.into_raw()) };
        Ok((file_info, file))
    }

    /// 以不跟随任何重解析点的方式内核级打开常规文件句柄并核验文件属性、硬链接数与节点身份（拒绝目录、符号链接与全部重解析点）
    pub(crate) fn inspect_regular_file_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<super::RegularFileNoFollowInfo> {
        const FILE_ATTRIBUTE_READONLY: u32 = 0x0001;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
        if path.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Path must not be empty when verifying regular file identity",
            ));
        }
        {
            use std::os::windows::fs::MetadataExt;
            let pre_meta = std::fs::symlink_metadata(path)?;
            if pre_meta.file_type().is_symlink()
                || (pre_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Refusing Windows reparse point when expecting regular file",
                ));
            }
            if !pre_meta.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Refusing non-regular file when expecting regular file",
                ));
            }
        }
        let path_wide = os_str_to_wide_nul(path.as_os_str())?;
        // 优先尝试仅 FILE_SHARE_READ（不允许并发写删）；若遇到无读权限或共享冲突再降级仅查元数据（desired_access = 0）
        let raw_handle = unsafe {
            let h = CreateFileW(
                path_wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            );
            if !h.is_null() && h != INVALID_HANDLE_VALUE {
                h
            } else {
                CreateFileW(
                    path_wide.as_ptr(),
                    0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OPEN_REPARSE_POINT,
                    std::ptr::null_mut(),
                )
            }
        };
        if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let handle = OwnedWinHandle(raw_handle);
        // SAFETY: handle 为有效打开句柄，拒绝管道/设备等非磁盘文件
        if unsafe { GetFileType(handle.raw()) } != FILE_TYPE_DISK {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing non-disk Windows handle when inspecting regular file",
            ));
        }
        let mut info = ByHandleFileInformation::default();
        // SAFETY: handle 为有效内核文件句柄，info 具备精确 Win32 ABI 布局
        let ok = unsafe { GetFileInformationByHandle(handle.raw(), &mut info) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing Windows reparse point when expecting regular file",
            ));
        }
        if (info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing directory when expecting regular file",
            ));
        }
        let file_id_low =
            (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low);
        Ok(super::RegularFileNoFollowInfo {
            identity: super::FileIdentity {
                volume_id: u64::from(info.dw_volume_serial_number),
                file_id_high: 0,
                file_id_low,
            },
            nlink: u64::from(info.n_number_of_links),
            readonly: (info.dw_file_attributes & FILE_ATTRIBUTE_READONLY) != 0,
        })
    }

    /// 以不跟随任何重解析点的方式内核级打开常规文件句柄并核验文件属性与节点身份（拒绝目录、符号链接与全部重解析点）
    pub(crate) fn open_regular_file_identity_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<super::FileIdentity> {
        inspect_regular_file_nofollow(path).map(|info| info.identity)
    }

    /// Windows 钉住目录句柄：
    /// - 以不含 `FILE_SHARE_DELETE` 的共享模式同时持有目标目录与全部已打开祖先目录句柄，按 Win32 `CreateFileW` 对象级共享语义阻止整条目录链对象在持有期间被删除或重命名；
    /// - 每次子项访问与子进程绑定均经 `GetFinalPathNameByHandleW` 校验内核句柄最终路径未漂移；
    /// - 注意：目录句柄本身无法替代对独立 `git.exe` 进程内部路径解析的约束，仍须配合写前/启动边界/写后非跟随校验与既有 `config` 无写共享句柄共同生效。
    pub(crate) struct OsPinnedDirectory {
        handle: OwnedWinHandle,
        _ancestor_handles: Vec<OwnedWinHandle>,
        path: std::path::PathBuf,
        final_path_wide: Vec<u16>,
        identity: super::FileIdentity,
    }

    impl OsPinnedDirectory {
        pub(crate) fn identity(&self) -> super::FileIdentity {
            self.identity
        }

        pub(crate) fn path(&self) -> &std::path::Path {
            &self.path
        }

        fn verify_pinned_handle_unchanged(&self) -> std::io::Result<()> {
            let live_final = query_final_path_by_handle(self.handle.raw())?;
            if live_final != self.final_path_wide {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Pinned Windows directory final handle path drifted",
                ));
            }
            let live_dir_id = symlink_file_identity(&self.path)?;
            if live_dir_id != self.identity {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Pinned directory identity drifted on path during verification",
                ));
            }
            Ok(())
        }

        pub(crate) fn inspect_child_entry_nofollow(
            &self,
            name: &str,
        ) -> std::io::Result<Option<super::PinnedChildEntryInfo>> {
            self.verify_pinned_handle_unchanged()?;
            let child_path = self.path.join(name);
            let meta = match std::fs::symlink_metadata(&child_path) {
                Ok(m) => m,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(err) => return Err(err),
            };
            if is_symlink_or_reparse_point(&child_path)? {
                return Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse));
            }
            if !meta.file_type().is_file() {
                return Ok(Some(super::PinnedChildEntryInfo::OtherFileType));
            }
            let info = inspect_regular_file_nofollow(&child_path)?;
            Ok(Some(super::PinnedChildEntryInfo::RegularFile(info)))
        }

        pub(crate) fn open_child_regular_file_nofollow(
            &self,
            name: &str,
            allow_delete_share: bool,
        ) -> std::io::Result<Option<(super::RegularFileNoFollowInfo, std::fs::File)>> {
            self.open_child_regular_file_nofollow_os(std::ffi::OsStr::new(name), allow_delete_share)
        }

        pub(crate) fn open_child_regular_file_nofollow_os(
            &self,
            name: &std::ffi::OsStr,
            allow_delete_share: bool,
        ) -> std::io::Result<Option<(super::RegularFileNoFollowInfo, std::fs::File)>> {
            self.verify_pinned_handle_unchanged()?;
            let child_path = self.path.join(name);
            match open_regular_file_handle_nofollow(&child_path, allow_delete_share) {
                Ok(pair) => Ok(Some(pair)),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err(err),
            }
        }

        pub(crate) fn unlink_child_file_nofollow(
            &self,
            name: &std::ffi::OsStr,
            expected_identity: Option<super::FileIdentity>,
        ) -> std::io::Result<()> {
            const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
            self.verify_pinned_handle_unchanged()?;
            let child_path = self.path.join(name);
            let child_wide = os_str_to_wide_nul(child_path.as_os_str())?;
            // SAFETY: 打开直接子文件句柄（不跟随重解析点、不授予写/删共享），核对身份后经同一句柄标记删除
            let raw_handle = unsafe {
                CreateFileW(
                    child_wide.as_ptr(),
                    DELETE_ACCESS,
                    FILE_SHARE_READ,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OPEN_REPARSE_POINT,
                    std::ptr::null_mut(),
                )
            };
            if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            let handle = OwnedWinHandle(raw_handle);
            let mut info = ByHandleFileInformation::default();
            if unsafe { GetFileInformationByHandle(handle.raw(), &mut info) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if (info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Refusing to unlink directory entry via unlink_child_file_nofollow",
                ));
            }
            if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Refusing to unlink reparse point via unlink_child_file_nofollow",
                ));
            }
            if let Some(exp) = expected_identity {
                let actual = super::FileIdentity {
                    volume_id: u64::from(info.dw_volume_serial_number),
                    file_id_high: 0,
                    file_id_low: (u64::from(info.n_file_index_high) << 32)
                        | u64::from(info.n_file_index_low),
                };
                if actual != exp || info.n_number_of_links != 1 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Child file identity or link count drifted before handle-anchored delete",
                    ));
                }
            }
            let disp = FileDispositionInfo { delete_file: 1 };
            let ok = unsafe {
                SetFileInformationByHandle(
                    handle.raw(),
                    FILE_DISPOSITION_INFO_CLASS,
                    std::ptr::from_ref(&disp).cast::<std::ffi::c_void>(),
                    std::mem::size_of::<FileDispositionInfo>() as u32,
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        pub(crate) fn rmdir_child_dir_nofollow(
            &self,
            name: &std::ffi::OsStr,
            expected_identity: super::FileIdentity,
        ) -> std::io::Result<()> {
            const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
            self.verify_pinned_handle_unchanged()?;
            let child_path = self.path.join(name);
            let child_wide = os_str_to_wide_nul(child_path.as_os_str())?;
            let raw_handle = unsafe {
                CreateFileW(
                    child_wide.as_ptr(),
                    DELETE_ACCESS,
                    FILE_SHARE_READ,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                    std::ptr::null_mut(),
                )
            };
            if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            let handle = OwnedWinHandle(raw_handle);
            let mut info = ByHandleFileInformation::default();
            if unsafe { GetFileInformationByHandle(handle.raw(), &mut info) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                || (info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) == 0
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Refusing to rmdir non-directory or reparse point",
                ));
            }
            let actual = super::FileIdentity {
                volume_id: u64::from(info.dw_volume_serial_number),
                file_id_high: 0,
                file_id_low: (u64::from(info.n_file_index_high) << 32)
                    | u64::from(info.n_file_index_low),
            };
            if actual != expected_identity {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child directory identity drifted before handle-anchored rmdir",
                ));
            }
            let disp = FileDispositionInfo { delete_file: 1 };
            let ok = unsafe {
                SetFileInformationByHandle(
                    handle.raw(),
                    FILE_DISPOSITION_INFO_CLASS,
                    std::ptr::from_ref(&disp).cast::<std::ffi::c_void>(),
                    std::mem::size_of::<FileDispositionInfo>() as u32,
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        pub(crate) fn acquire_local_config_write_lock(
            &self,
            expected_config_identity: Option<super::FileIdentity>,
        ) -> Result<OsPinnedLocalConfigWriteLock, super::LocalConfigLockError> {
            use std::io::Read;
            use std::os::windows::io::FromRawHandle;

            self.verify_pinned_handle_unchanged()
                .map_err(|err| super::LocalConfigLockError::TargetDrifted(err.to_string()))?;

            // 1. 先检查并持有基线 config 的只读独占删除/写入保护句柄（dwShareMode = FILE_SHARE_READ）
            let mut baseline_guard_file: Option<std::fs::File> = None;
            let mut baseline_bytes: Option<Vec<u8>> = None;
            let mut baseline_identity: Option<super::FileIdentity> = None;
            match self.inspect_child_entry_nofollow("config") {
                Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)) => {
                    return Err(super::LocalConfigLockError::ConfigSymlink);
                }
                Ok(Some(super::PinnedChildEntryInfo::OtherFileType)) => {
                    return Err(super::LocalConfigLockError::ConfigNotRegular);
                }
                Ok(Some(super::PinnedChildEntryInfo::RegularFile(_))) => {
                    let Some(exp_id) = expected_config_identity else {
                        return Err(super::LocalConfigLockError::ConfigDrifted);
                    };
                    let opened = self
                        .open_child_regular_file_nofollow("config", false)
                        .map_err(super::LocalConfigLockError::Io)?;
                    let Some((info, mut file)) = opened else {
                        return Err(super::LocalConfigLockError::ConfigDrifted);
                    };
                    if info.nlink != 1 {
                        return Err(super::LocalConfigLockError::ConfigHardlinked);
                    }
                    if info.identity != exp_id {
                        return Err(super::LocalConfigLockError::ConfigDrifted);
                    }
                    let mut buf = Vec::new();
                    file.read_to_end(&mut buf)
                        .map_err(super::LocalConfigLockError::Io)?;
                    baseline_guard_file = Some(file);
                    baseline_bytes = Some(buf);
                    baseline_identity = Some(info.identity);
                }
                Ok(None) => {
                    if expected_config_identity.is_some() {
                        return Err(super::LocalConfigLockError::ConfigDrifted);
                    }
                }
                Err(err) => return Err(super::LocalConfigLockError::Io(err)),
            }

            // 2. 独占创建 common_dir\config.lock（CREATE_NEW + dwShareMode=0 + DELETE 权限，防止外部访问与替换）
            let lock_path = self.path.join("config.lock");
            let lock_wide = os_str_to_wide_nul(lock_path.as_os_str())
                .map_err(super::LocalConfigLockError::Io)?;
            let raw_lock = unsafe {
                CreateFileW(
                    lock_wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE_ACCESS | DELETE_ACCESS,
                    0,
                    std::ptr::null(),
                    CREATE_NEW_DISP,
                    FILE_FLAG_OPEN_REPARSE_POINT,
                    std::ptr::null_mut(),
                )
            };
            if raw_lock.is_null() || raw_lock == INVALID_HANDLE_VALUE {
                let err = std::io::Error::last_os_error();
                if matches!(
                    err.raw_os_error(),
                    Some(ERROR_FILE_EXISTS_WIN32) | Some(ERROR_ALREADY_EXISTS_WIN32)
                ) {
                    return match self.inspect_child_entry_nofollow("config.lock") {
                        Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)) => {
                            Err(super::LocalConfigLockError::LockSymlink)
                        }
                        Ok(Some(super::PinnedChildEntryInfo::OtherFileType)) => {
                            Err(super::LocalConfigLockError::LockNotRegular)
                        }
                        _ => Err(super::LocalConfigLockError::AlreadyLocked),
                    };
                }
                return Err(super::LocalConfigLockError::Io(err));
            }
            let lock_owned = OwnedWinHandle(raw_lock);
            let mut lock_info = ByHandleFileInformation::default();
            if unsafe { GetFileInformationByHandle(lock_owned.raw(), &mut lock_info) } == 0 {
                return Err(super::LocalConfigLockError::Io(
                    std::io::Error::last_os_error(),
                ));
            }
            let lock_identity = super::FileIdentity {
                volume_id: u64::from(lock_info.dw_volume_serial_number),
                file_id_high: 0,
                file_id_low: (u64::from(lock_info.n_file_index_high) << 32)
                    | u64::from(lock_info.n_file_index_low),
            };
            // SAFETY: lock_owned 移交唯一所有权给 std::fs::File
            let lock_file = unsafe { std::fs::File::from_raw_handle(lock_owned.into_raw()) };

            // 重新打开一份独立目录钉住句柄随事务锁存活
            let dir_pin = open_pinned_directory_nofollow(&self.path)
                .map_err(|err| super::LocalConfigLockError::TargetDrifted(err.to_string()))?;
            if dir_pin.identity != self.identity {
                return Err(super::LocalConfigLockError::TargetDrifted(
                    "common_dir identity changed while acquiring config lock".to_string(),
                ));
            }

            Ok(OsPinnedLocalConfigWriteLock {
                dir_pin,
                baseline_guard_file,
                baseline_bytes,
                baseline_identity,
                lock_file: Some(lock_file),
                lock_identity,
                committed: false,
            })
        }

        pub(crate) fn bind_command_cwd(
            &self,
            cmd: &mut std::process::Command,
        ) -> std::io::Result<()> {
            self.verify_pinned_handle_unchanged()?;
            cmd.current_dir(&self.path);
            Ok(())
        }

        pub(crate) fn bind_strict_identity_command_cwd(
            &self,
            cmd: &mut std::process::Command,
            expected_ancestors_and_dir: &[(std::path::PathBuf, super::FileIdentity)],
            expected_config_identity: Option<super::FileIdentity>,
        ) -> std::io::Result<()> {
            self.verify_pinned_handle_unchanged()?;
            for (anc_path, expected_id) in expected_ancestors_and_dir {
                if is_symlink_or_reparse_point(anc_path)? {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Ancestor path became reparse point before Windows command bind",
                    ));
                }
                if symlink_file_identity(anc_path)? != *expected_id {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Ancestor directory identity drifted before Windows command bind",
                    ));
                }
            }
            if self.inspect_child_entry_nofollow("config.lock")?.is_some() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "Unexpected config.lock present before Windows command bind",
                ));
            }
            match (
                self.inspect_child_entry_nofollow("config")?,
                expected_config_identity,
            ) {
                (None, None) => {}
                (Some(super::PinnedChildEntryInfo::RegularFile(info)), Some(exp))
                    if info.identity == exp && info.nlink == 1 => {}
                _ => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Config file identity or link state drifted before Windows command bind",
                    ));
                }
            }
            cmd.current_dir(&self.path);
            Ok(())
        }
    }

    /// Windows 钉住配置事务锁：贯穿执行期持有目录链无删除句柄、基线 `config` 只读共享句柄与独占 `config.lock` 句柄，
    /// 提交时以 `SetFileInformationByHandle(FileRenameInfo)` 在已打开句柄上原子替换目标，放弃时仅标记自有独占句柄删除。
    pub(crate) struct OsPinnedLocalConfigWriteLock {
        dir_pin: OsPinnedDirectory,
        baseline_guard_file: Option<std::fs::File>,
        baseline_bytes: Option<Vec<u8>>,
        baseline_identity: Option<super::FileIdentity>,
        lock_file: Option<std::fs::File>,
        lock_identity: super::FileIdentity,
        committed: bool,
    }

    impl OsPinnedLocalConfigWriteLock {
        pub(crate) fn baseline_bytes(&self) -> Option<&[u8]> {
            self.baseline_bytes.as_deref()
        }

        pub(crate) fn baseline_identity(&self) -> Option<super::FileIdentity> {
            self.baseline_identity
        }

        pub(crate) fn lock_identity(&self) -> super::FileIdentity {
            self.lock_identity
        }

        pub(crate) fn write_staged_bytes(
            &mut self,
            new_bytes: &[u8],
        ) -> Result<(), super::LocalConfigLockError> {
            use std::io::{Seek, SeekFrom, Write};
            let lock_file = self
                .lock_file
                .as_mut()
                .ok_or(super::LocalConfigLockError::LockReplacedDuringWrite)?;
            lock_file
                .seek(SeekFrom::Start(0))
                .map_err(super::LocalConfigLockError::Io)?;
            lock_file
                .set_len(0)
                .map_err(super::LocalConfigLockError::Io)?;
            lock_file
                .write_all(new_bytes)
                .map_err(super::LocalConfigLockError::Io)?;
            lock_file
                .sync_all()
                .map_err(super::LocalConfigLockError::Io)?;
            Ok(())
        }

        fn mark_exclusive_lock_delete_on_close(&mut self) {
            use std::os::windows::io::AsRawHandle;
            if let Some(lock_file) = self.lock_file.take() {
                let disp = FileDispositionInfo { delete_file: 1 };
                let _ = unsafe {
                    SetFileInformationByHandle(
                        lock_file.as_raw_handle(),
                        FILE_DISPOSITION_INFO_CLASS,
                        std::ptr::from_ref(&disp).cast::<std::ffi::c_void>(),
                        std::mem::size_of::<FileDispositionInfo>() as u32,
                    )
                };
                drop(lock_file);
            }
        }

        pub(crate) fn commit<F>(
            mut self,
            verify_target: F,
        ) -> Result<super::FileIdentity, super::LocalConfigLockError>
        where
            F: Fn() -> Result<(), String>,
        {
            use std::os::windows::io::AsRawHandle;

            verify_target().map_err(super::LocalConfigLockError::TargetDrifted)?;
            self.dir_pin
                .verify_pinned_handle_unchanged()
                .map_err(|err| super::LocalConfigLockError::TargetDrifted(err.to_string()))?;

            // 复核当前 config 状态（基线仍由 baseline_guard_file 阻止写删；无基线时确保目标未被新建）
            match (
                self.dir_pin.inspect_child_entry_nofollow("config"),
                self.baseline_identity,
            ) {
                (Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)), _) => {
                    return Err(super::LocalConfigLockError::ConfigSymlink);
                }
                (Ok(Some(super::PinnedChildEntryInfo::OtherFileType)), _) => {
                    return Err(super::LocalConfigLockError::ConfigNotRegular);
                }
                (Ok(Some(super::PinnedChildEntryInfo::RegularFile(info))), Some(exp)) => {
                    if info.nlink != 1 {
                        return Err(super::LocalConfigLockError::ConfigHardlinked);
                    }
                    if info.identity != exp {
                        return Err(super::LocalConfigLockError::ConfigDrifted);
                    }
                }
                (Ok(None), None) => {}
                (Ok(_), _) => return Err(super::LocalConfigLockError::ConfigDrifted),
                (Err(err), _) => return Err(super::LocalConfigLockError::Io(err)),
            }

            let target_path = self.dir_pin.path.join("config");
            let target_wide: Vec<u16> = target_path.as_os_str().encode_wide().collect();
            if target_wide.contains(&0) {
                return Err(super::LocalConfigLockError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Target config path contains embedded NUL",
                )));
            }
            let byte_len = u32::try_from(target_wide.len().saturating_mul(2)).map_err(|_| {
                super::LocalConfigLockError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Target config path too long",
                ))
            })?;

            // 构造对齐的 FILE_RENAME_INFO 结构体（64-bit / 32-bit 兼容：头含 ReplaceIfExists + RootDirectory + FileNameLength + UTF-16 FileName）
            #[repr(C)]
            struct FileRenameInfoHeader {
                replace_if_exists: u8,
                _pad: [u8; std::mem::size_of::<usize>() - 1],
                root_directory: WinHandle,
                file_name_length: u32,
            }
            let header_size = std::mem::size_of::<FileRenameInfoHeader>();
            let total_size = header_size + target_wide.len() * 2 + 2;
            let mut raw_buf = vec![0usize; total_size.div_ceil(std::mem::size_of::<usize>())];
            let header = FileRenameInfoHeader {
                replace_if_exists: if self.baseline_identity.is_some() {
                    1
                } else {
                    0
                },
                _pad: [0u8; std::mem::size_of::<usize>() - 1],
                root_directory: std::ptr::null_mut(),
                file_name_length: byte_len,
            };
            unsafe {
                let dst_bytes = raw_buf.as_mut_ptr().cast::<u8>();
                std::ptr::copy_nonoverlapping(
                    std::ptr::from_ref(&header).cast::<u8>(),
                    dst_bytes,
                    header_size,
                );
                std::ptr::copy_nonoverlapping(
                    target_wide.as_ptr().cast::<u8>(),
                    dst_bytes.add(header_size),
                    target_wide.len() * 2,
                );
            }

            // 仅在调用内核 FileRenameInfo 前瞬间释放只读共享基线句柄
            drop(self.baseline_guard_file.take());
            let lock_file = self
                .lock_file
                .as_ref()
                .ok_or(super::LocalConfigLockError::LockReplacedDuringWrite)?;
            let ok = unsafe {
                SetFileInformationByHandle(
                    lock_file.as_raw_handle(),
                    FILE_RENAME_INFO_CLASS,
                    raw_buf.as_ptr().cast::<std::ffi::c_void>(),
                    total_size as u32,
                )
            };
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                if matches!(
                    err.raw_os_error(),
                    Some(ERROR_FILE_EXISTS_WIN32) | Some(ERROR_ALREADY_EXISTS_WIN32)
                ) {
                    return Err(super::LocalConfigLockError::ConfigDrifted);
                }
                return Err(super::LocalConfigLockError::Io(err));
            }
            drop(self.lock_file.take());
            self.committed = true;

            // 提交后复核目标文件节点身份严格等于 lock_identity
            let committed_info = inspect_regular_file_nofollow(&target_path)
                .map_err(super::LocalConfigLockError::Io)?;
            if committed_info.identity != self.lock_identity {
                return Err(super::LocalConfigLockError::ConfigDrifted);
            }
            Ok(self.lock_identity)
        }

        pub(crate) fn abort(mut self) {
            self.mark_exclusive_lock_delete_on_close();
            self.committed = true;
        }
    }

    impl Drop for OsPinnedLocalConfigWriteLock {
        fn drop(&mut self) {
            if !self.committed {
                self.mark_exclusive_lock_delete_on_close();
            }
        }
    }

    /// 以非跟随重解析点且不含 `FILE_SHARE_DELETE` 的方式打开目标目录及其整条祖先目录链句柄，并记录内核最终规范路径
    pub(crate) fn open_pinned_directory_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<OsPinnedDirectory> {
        if path.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Path must not be empty when pinning directory",
            ));
        }
        let canonical = std::fs::canonicalize(path)?;
        let (handle, identity) = open_single_pinned_dir_handle_nofollow(&canonical)?;
        let final_path_wide = query_final_path_by_handle(handle.raw())?;

        // 沿规范路径向上逐级以不含 FILE_SHARE_DELETE 方式钉住全部祖先目录（跳过无法打开的卷根外权限受限顶层时若非盘符根则拒绝）
        let mut ancestor_handles = Vec::new();
        let mut cur = canonical.parent();
        while let Some(anc) = cur {
            if anc.as_os_str().is_empty() {
                break;
            }
            match open_single_pinned_dir_handle_nofollow(anc) {
                Ok((anc_handle, _)) => ancestor_handles.push(anc_handle),
                Err(err) => {
                    // 仅允许在最顶层盘符根本身（parent 为 None）因卷权限不可打开时跳过，其余任意中间祖先必须成功钉住且非重解析点
                    if anc.parent().is_some() {
                        return Err(err);
                    }
                    break;
                }
            }
            cur = anc.parent();
        }

        // 二次核验路径与已打开句柄身份完全一致，杜绝打开祖先链期间的路径漂移
        if is_symlink_or_reparse_point(path)?
            || symlink_file_identity(path)? != identity
            || query_final_path_by_handle(handle.raw())? != final_path_wide
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Directory path drifted while pinning ancestor chain",
            ));
        }

        Ok(OsPinnedDirectory {
            handle,
            _ancestor_handles: ancestor_handles,
            path: canonical,
            final_path_wide,
            identity,
        })
    }

    /// 通过 Win32 `MoveFileExW(flags = 0)` 执行原子无覆盖目录交付（不带 `MOVEFILE_REPLACE_EXISTING`）
    pub(crate) fn rename_dir_no_replace(
        from: &std::path::Path,
        to: &std::path::Path,
    ) -> std::io::Result<()> {
        if from.as_os_str().is_empty() || to.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "原子无覆盖目录重命名的源路径与目标路径不能为空",
            ));
        }
        let src_wide = os_str_to_wide_nul(from.as_os_str())?;
        let dst_wide = os_str_to_wide_nul(to.as_os_str())?;
        // SAFETY: src_wide 与 dst_wide 均为以 NUL 结尾的有效 UTF-16 路径，flags=0 严禁覆盖已有目标
        let ok = unsafe { MoveFileExW(src_wide.as_ptr(), dst_wide.as_ptr(), 0) };
        if ok != 0 {
            Ok(())
        } else {
            let err = std::io::Error::last_os_error();
            // Windows NTFS 对已存在目标目录执行 MoveFileExW(flags=0) 时可能返回 ERROR_ACCESS_DENIED (5)，
            // 仅在原子调用失败后核验目标已存在时归类为 AlreadyExists，绝不弱化原子性
            if err.raw_os_error() == Some(ERROR_ACCESS_DENIED)
                && std::fs::symlink_metadata(to).is_ok()
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!(
                        "目标路径 '{}' 已存在，原子无覆盖目录交付被拒绝",
                        to.display()
                    ),
                ));
            }
            Err(err)
        }
    }

    /// 只读探测指定已存在目录所在 Windows 卷/目录是否区分大小写（默认不区分大小写，支持每目录大小写敏感属性）
    pub(crate) fn is_dir_case_sensitive(dir: &std::path::Path) -> bool {
        super::probe_dir_case_sensitivity_readonly(dir, false)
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
    const ENOMEM: i32 = 12;
    const CTL_KERN: std::ffi::c_int = 1;
    const KERN_PROCARGS2: std::ffi::c_int = 49;
    const PROC_PIDTBSDINFO: std::ffi::c_int = 3;
    const RENAME_SWAP_DARWIN: std::ffi::c_uint = 0x0000_0002;
    const RENAME_EXCL: std::ffi::c_uint = 0x0000_0004;
    const PC_CASE_SENSITIVE: std::ffi::c_int = 11;
    const O_WRONLY_DARWIN: std::ffi::c_int = 0x0001;
    const O_NONBLOCK_DARWIN: std::ffi::c_int = 0x0004;
    const O_NOFOLLOW_DARWIN: std::ffi::c_int = 0x0100;
    const O_CREAT_DARWIN: std::ffi::c_int = 0x0200;
    const O_EXCL_DARWIN: std::ffi::c_int = 0x0800;
    const O_DIRECTORY_DARWIN: std::ffi::c_int = 0x0010_0000;
    const O_CLOEXEC_DARWIN: std::ffi::c_int = 0x0100_0000;
    const F_GETFL_DARWIN: std::ffi::c_int = 3;
    const F_SETFL_DARWIN: std::ffi::c_int = 4;
    const AT_FDCWD_DARWIN: std::ffi::c_int = -2;
    const AT_REMOVEDIR_DARWIN: std::ffi::c_int = 0x0080;
    const ENOENT_DARWIN: i32 = 2;
    const EEXIST_DARWIN: i32 = 17;
    const EXDEV_DARWIN: i32 = 18;
    const ENOTDIR_DARWIN: i32 = 20;
    const EISDIR_DARWIN: i32 = 21;
    const EINVAL_DARWIN: i32 = 22;
    const ENOTSUP_DARWIN: i32 = 45;
    const ELOOP_DARWIN: i32 = 62;
    const ENOSYS_DARWIN: i32 = 78;

    /// macOS `<sys/proc_info.h>` 中 `struct proc_bsdinfo` 的精确 ABI 布局（固定 136 字节，aarch64/x86_64 零偏差）
    #[repr(C)]
    #[allow(dead_code)]
    struct ProcBsdInfo {
        pbi_flags: u32,
        pbi_status: u32,
        pbi_xstatus: u32,
        pbi_pid: u32,
        pbi_ppid: u32,
        pbi_uid: u32,
        pbi_gid: u32,
        pbi_ruid: u32,
        pbi_rgid: u32,
        pbi_svuid: u32,
        pbi_svgid: u32,
        rfu_1: u32,
        pbi_comm: [u8; 16],
        pbi_name: [u8; 32],
        pbi_nfiles: u32,
        pbi_pgid: u32,
        pbi_pjobc: u32,
        e_tdev: u32,
        e_tpgid: u32,
        pbi_nice: i32,
        pbi_start_tvsec: u64,
        pbi_start_tvusec: u64,
    }

    const _: () = {
        assert!(std::mem::size_of::<ProcBsdInfo>() == 136);
        assert!(std::mem::offset_of!(ProcBsdInfo, pbi_pid) == 12);
        assert!(std::mem::offset_of!(ProcBsdInfo, pbi_comm) == 48);
        assert!(std::mem::offset_of!(ProcBsdInfo, pbi_name) == 64);
        assert!(std::mem::offset_of!(ProcBsdInfo, pbi_nfiles) == 96);
        assert!(std::mem::offset_of!(ProcBsdInfo, pbi_nice) == 116);
        assert!(std::mem::offset_of!(ProcBsdInfo, pbi_start_tvsec) == 120);
        assert!(std::mem::offset_of!(ProcBsdInfo, pbi_start_tvusec) == 128);
    };

    extern "C" {
        fn access(path: *const std::ffi::c_char, mode: std::ffi::c_int) -> std::ffi::c_int;
        fn kill(pid: std::ffi::c_int, sig: std::ffi::c_int) -> std::ffi::c_int;
        fn getpgrp() -> std::ffi::c_int;
        fn getpgid(pid: std::ffi::c_int) -> std::ffi::c_int;
        fn geteuid() -> u32;
        fn sysctl(
            name: *mut std::ffi::c_int,
            namelen: u32,
            oldp: *mut std::ffi::c_void,
            oldlenp: *mut usize,
            newp: *const std::ffi::c_void,
            newlen: usize,
        ) -> std::ffi::c_int;
        fn proc_pidinfo(
            pid: std::ffi::c_int,
            flavor: std::ffi::c_int,
            arg: u64,
            buffer: *mut std::ffi::c_void,
            buffersize: std::ffi::c_int,
        ) -> std::ffi::c_int;
        fn renamex_np(
            from: *const std::ffi::c_char,
            to: *const std::ffi::c_char,
            flags: std::ffi::c_uint,
        ) -> std::ffi::c_int;
        fn renameatx_np(
            fromfd: std::ffi::c_int,
            from: *const std::ffi::c_char,
            tofd: std::ffi::c_int,
            to: *const std::ffi::c_char,
            flags: std::ffi::c_uint,
        ) -> std::ffi::c_int;
        fn pathconf(path: *const std::ffi::c_char, name: std::ffi::c_int) -> std::ffi::c_long;
        fn fchdir(fd: std::ffi::c_int) -> std::ffi::c_int;
        fn openat(
            dirfd: std::ffi::c_int,
            path: *const std::ffi::c_char,
            oflag: std::ffi::c_int,
            ...
        ) -> std::ffi::c_int;
        fn fcntl(fd: std::ffi::c_int, cmd: std::ffi::c_int, ...) -> std::ffi::c_int;
        fn unlinkat(
            dirfd: std::ffi::c_int,
            path: *const std::ffi::c_char,
            flag: std::ffi::c_int,
        ) -> std::ffi::c_int;
    }

    /// 清除已确认常规文件描述符上的 `O_NONBLOCK` 标志，确保后续常规读写语义正常
    fn clear_fd_nonblock_darwin(fd: std::ffi::c_int) -> std::io::Result<()> {
        // SAFETY: fd 为有效已打开文件描述符，F_GETFL / F_SETFL 符合 Darwin ABI
        let flags = unsafe { fcntl(fd, F_GETFL_DARWIN) };
        if flags < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (flags & O_NONBLOCK_DARWIN) != 0 {
            let cleared = flags & !O_NONBLOCK_DARWIN;
            if unsafe { fcntl(fd, F_SETFL_DARWIN, cleared) } < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }

    fn read_proc_bsd_info(pid: u32) -> Option<ProcBsdInfo> {
        let raw_pid = std::ffi::c_int::try_from(pid).ok()?;
        if raw_pid <= 0 {
            return None;
        }
        let mut info = std::mem::MaybeUninit::<ProcBsdInfo>::zeroed();
        let expected_size = std::mem::size_of::<ProcBsdInfo>() as std::ffi::c_int;
        let rc = unsafe {
            proc_pidinfo(
                raw_pid,
                PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast::<std::ffi::c_void>(),
                expected_size,
            )
        };
        if rc != expected_size {
            return None;
        }
        let info = unsafe { info.assume_init() };
        if info.pbi_pid != pid {
            return None;
        }
        Some(info)
    }

    fn read_process_start_time(pid: u32) -> Option<super::ProcessStartTime> {
        let info = read_proc_bsd_info(pid)?;
        Some(super::ProcessStartTime::MacOs {
            sec: info.pbi_start_tvsec,
            usec: info.pbi_start_tvusec,
        })
    }

    fn current_wall_start_time() -> Option<super::ProcessStartTime> {
        let dur = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some(super::ProcessStartTime::MacOs {
            sec: dur.as_secs(),
            usec: u64::from(dur.subsec_micros()),
        })
    }

    pub(super) fn sample_reap_bound() -> Option<super::ProcessStartTime> {
        current_wall_start_time()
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

    fn query_process_identity_state(
        pid: u32,
        recorded_start: Option<super::ProcessStartTime>,
    ) -> super::ProcessIdentityState {
        let initial_alive = probe_pid_alive(pid).map_err(|_| ());
        if initial_alive != Ok(true) {
            return super::classify_process_identity_state(initial_alive, recorded_start, None);
        }
        if let Some(current_start) = read_process_start_time(pid) {
            return super::classify_process_identity_state(
                Ok(true),
                recorded_start,
                Some(current_start),
            );
        }
        // 读取启动时间失败后复查内核存活态：仅当内核明确返回 ESRCH（Ok(false)）才判定 DefinitelyExited；
        // 进程仍存活或探活出错一律保留为 Unverifiable，严禁折叠为已退出。
        let recheck_alive = probe_pid_alive(pid).map_err(|_| ());
        super::classify_process_identity_state(recheck_alive, recorded_start, None)
    }

    fn macos_pid_has_tree_tokens(pid: u32, token: &super::ProcessTreeToken) -> bool {
        if token.tree_id.is_empty() || token.nonce.is_empty() {
            return false;
        }
        let Ok(raw_pid) = std::ffi::c_int::try_from(pid) else {
            return false;
        };
        if raw_pid <= 1 {
            return false;
        }
        let mut mib = [CTL_KERN, KERN_PROCARGS2, raw_pid];
        let mut size: usize = 0;
        let rc = unsafe {
            sysctl(
                mib.as_mut_ptr(),
                3,
                std::ptr::null_mut(),
                &mut size,
                std::ptr::null(),
                0,
            )
        };
        if rc != 0 || size < 4 {
            return false;
        }
        let mut buf_size = size;
        for attempt in 0..2 {
            let mut buf = vec![0u8; buf_size];
            let mut actual_size = buf.len();
            let rc2 = unsafe {
                sysctl(
                    mib.as_mut_ptr(),
                    3,
                    buf.as_mut_ptr().cast::<std::ffi::c_void>(),
                    &mut actual_size,
                    std::ptr::null(),
                    0,
                )
            };
            if rc2 == 0 {
                let used = actual_size.min(buf.len());
                buf.truncate(used);
                return super::parse_macos_procargs2_has_tree_tokens(
                    &buf,
                    &token.tree_id,
                    &token.nonce,
                );
            }
            let err = std::io::Error::last_os_error();
            if attempt == 0 && err.raw_os_error() == Some(ENOMEM) {
                buf_size = buf_size.saturating_mul(2).max(4096);
                continue;
            }
            return false;
        }
        false
    }

    fn snapshot_ps_tree_rows(
        timeout: std::time::Duration,
    ) -> std::io::Result<Vec<super::PsTreeRow>> {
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
        Ok(super::parse_ps_tree_output(&tree_out.stdout))
    }

    fn macos_pid_env_stripped(pid: u32) -> bool {
        let Ok(raw_pid) = std::ffi::c_int::try_from(pid) else {
            return false;
        };
        if raw_pid <= 1 {
            return false;
        }
        let mut mib = [CTL_KERN, KERN_PROCARGS2, raw_pid];
        let mut size: usize = 0;
        let rc = unsafe {
            sysctl(
                mib.as_mut_ptr(),
                3,
                std::ptr::null_mut(),
                &mut size,
                std::ptr::null(),
                0,
            )
        };
        if rc != 0 || size < 4 {
            return false;
        }
        let mut buf_size = size;
        for attempt in 0..2 {
            let mut buf = vec![0u8; buf_size];
            let mut actual_size = buf.len();
            let rc2 = unsafe {
                sysctl(
                    mib.as_mut_ptr(),
                    3,
                    buf.as_mut_ptr().cast::<std::ffi::c_void>(),
                    &mut actual_size,
                    std::ptr::null(),
                    0,
                )
            };
            if rc2 == 0 {
                let used = actual_size.min(buf.len());
                return super::parse_macos_procargs2_env_stripped(&buf[..used]);
            }
            let err = std::io::Error::last_os_error();
            if attempt == 0 && err.raw_os_error() == Some(ENOMEM) {
                buf_size = buf_size.saturating_mul(2).max(4096);
                continue;
            }
            return false;
        }
        false
    }

    fn snapshot_descendants_with_identity(
        root_pid: u32,
        root_identity: super::ProcessIdentityState,
        root_start_bound: Option<super::ProcessStartTime>,
        root_exact_start: Option<super::ProcessStartTime>,
        root_reap_wall_bound: Option<super::ProcessStartTime>,
        token: &super::ProcessTreeToken,
        timeout: std::time::Duration,
    ) -> std::io::Result<Vec<(u32, super::ProcessStartTime)>> {
        let Some(root_start) = root_start_bound else {
            return Ok(Vec::new());
        };
        let rows = snapshot_ps_tree_rows(timeout)?;
        let self_pid = std::process::id();
        let own_pgid = current_pgrp();
        let self_euid = unsafe { geteuid() };
        let has_token = !token.tree_id.is_empty() && !token.nonce.is_empty();
        let mut env_pids = Vec::new();
        let mut discovered_starts = std::collections::HashMap::new();

        for &row in &rows {
            if row.pid <= 1 || row.pid == self_pid || own_pgid == Some(row.pgid) {
                continue;
            }
            let Some(bsd_info) = read_proc_bsd_info(row.pid) else {
                continue;
            };
            let cand_start = super::ProcessStartTime::MacOs {
                sec: bsd_info.pbi_start_tvsec,
                usec: bsd_info.pbi_start_tvusec,
            };
            // 冻结首次发现候选时读取的 cand_start，严禁在后续过滤阶段丢弃并重读覆盖基线；
            // 即使早于根进程也先记录基线，避免后续 ppid/pgid 候选因缺失基线被误判为 Unverifiable
            discovered_starts.insert(row.pid, cand_start);
            if !cand_start.is_not_older_than_root(root_start) {
                continue;
            }

            let token_matched = has_token && macos_pid_has_tree_tokens(row.pid, token);
            let sip_eligible_prefilter = !token_matched
                && root_identity == super::ProcessIdentityState::DefinitelyExited
                && row.pgid == root_pid
                && row.pid != root_pid
                && bsd_info.pbi_pgid == root_pid
                && bsd_info.pbi_uid == self_euid
                && matches!(
                    (root_exact_start, root_reap_wall_bound),
                    (Some(lower), Some(upper))
                        if cand_start.is_within_root_lifetime_bounds(lower, upper)
                );
            let sip_matched = sip_eligible_prefilter
                && super::can_admit_macos_sip_stripped_candidate(
                    root_identity,
                    row,
                    root_pid,
                    macos_pid_env_stripped(row.pid),
                    Some(bsd_info.pbi_uid),
                    self_euid,
                    cand_start,
                    root_exact_start,
                    root_reap_wall_bound,
                );

            if (token_matched || sip_matched)
                && read_process_start_time(row.pid) == Some(cand_start)
            {
                env_pids.push(row.pid);
            }
        }

        let candidates = super::compute_posix_descendants(
            &rows,
            &env_pids,
            root_pid,
            root_identity,
            self_pid,
            own_pgid,
        );
        let mut filtered = Vec::with_capacity(candidates.len());
        for pid in candidates {
            if pid <= 1 || pid == self_pid {
                continue;
            }
            let Some(pg) = getpgid_checked(pid) else {
                continue;
            };
            if own_pgid == Some(pg) {
                continue;
            }
            let first_start = discovered_starts.get(&pid).copied();
            let (probe_alive, current_start) = match read_process_start_time(pid) {
                Some(ts) => (Ok(true), Some(ts)),
                None => match probe_pid_alive(pid) {
                    Ok(false) => (Ok(false), None),
                    Ok(true) => (Ok(true), None),
                    Err(err) => return Err(err),
                },
            };
            match super::verify_candidate_descendant_identity(
                first_start,
                probe_alive,
                current_start,
                root_start,
            ) {
                super::CandidateIdentityCheck::Keep(baseline_start) => {
                    filtered.push((pid, baseline_start));
                }
                super::CandidateIdentityCheck::Skip => continue,
                super::CandidateIdentityCheck::Unverifiable => {
                    return Err(std::io::Error::other(format!(
                        "unable to verify candidate descendant process pid {pid} identity"
                    )));
                }
            }
        }
        Ok(filtered)
    }

    /// 仅在尚未锁定回收上界时单调写入一次，严禁以更晚时刻覆盖或放宽上界
    fn record_reap_bound_once(
        slot: &std::sync::Arc<std::sync::Mutex<Option<super::ProcessStartTime>>>,
        bound: Option<super::ProcessStartTime>,
    ) {
        let Some(ts) = bound else {
            return;
        };
        let mut guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_none() {
            *guard = Some(ts);
        }
    }

    #[allow(dead_code)]
    pub(crate) struct OsSupervisedStdChild {
        child: std::process::Child,
        stdout: Option<std::fs::File>,
        stderr: Option<std::fs::File>,
        reap_bound: std::sync::Arc<std::sync::Mutex<Option<super::ProcessStartTime>>>,
    }

    #[allow(dead_code)]
    pub(crate) fn spawn_supervised_std(
        mut cmd: std::process::Command,
        token: super::ProcessTreeToken,
    ) -> std::io::Result<(OsSupervisedStdChild, OsProcessTreeState)> {
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn()?;
        let mut state = OsProcessTreeState::new(token);
        state.attach_pid(child.id());
        let reap_bound = state.reap_bound_handle();
        let stdout = child
            .stdout
            .take()
            .map(|s| std::fs::File::from(std::os::unix::io::OwnedFd::from(s)));
        let stderr = child
            .stderr
            .take()
            .map(|s| std::fs::File::from(std::os::unix::io::OwnedFd::from(s)));
        Ok((
            OsSupervisedStdChild {
                child,
                stdout,
                stderr,
                reap_bound,
            },
            state,
        ))
    }

    #[allow(dead_code)]
    impl OsSupervisedStdChild {
        pub(crate) fn id(&self) -> u32 {
            self.child.id()
        }

        pub(crate) fn take_stdout(&mut self) -> Option<std::fs::File> {
            self.stdout.take()
        }

        pub(crate) fn take_stderr(&mut self) -> Option<std::fs::File> {
            self.stderr.take()
        }

        pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            // 先于内核 waitpid 采样回收上界，确保记录时刻严格 <= 实际内核回收时刻
            let pre_reap_bound = current_wall_start_time();
            let result = self.child.try_wait()?;
            if result.is_some() {
                record_reap_bound_once(&self.reap_bound, pre_reap_bound);
            }
            Ok(result)
        }

        pub(crate) fn kill(&mut self) -> std::io::Result<()> {
            self.child.kill()
        }
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    pub(crate) struct OsSupervisedAsyncChild {
        child: tokio::process::Child,
        reap_bound: std::sync::Arc<std::sync::Mutex<Option<super::ProcessStartTime>>>,
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    pub(crate) fn spawn_supervised_async(
        cmd: std::process::Command,
        token: super::ProcessTreeToken,
    ) -> std::io::Result<(OsSupervisedAsyncChild, OsProcessTreeState)> {
        let mut tokio_cmd = tokio::process::Command::from(cmd);
        tokio_cmd
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let child = tokio_cmd.spawn()?;
        let mut state = OsProcessTreeState::new(token);
        if let Some(pid) = child.id() {
            state.attach_pid(pid);
        }
        let reap_bound = state.reap_bound_handle();
        Ok((OsSupervisedAsyncChild { child, reap_bound }, state))
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    impl OsSupervisedAsyncChild {
        pub(crate) fn id(&self) -> Option<u32> {
            self.child.id()
        }

        pub(crate) fn spawn_stdout_reader(
            &mut self,
            sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
            let stream = self.child.stdout.take()?;
            Some(tokio::spawn(super::read_tokio_stream_into(
                stream,
                sink,
                monitor.stdout_flag(),
                monitor.stdout_failed_flag(),
            )))
        }

        pub(crate) fn spawn_stderr_reader(
            &mut self,
            sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
            let stream = self.child.stderr.take()?;
            Some(tokio::spawn(super::read_tokio_stream_into(
                stream,
                sink,
                monitor.stderr_flag(),
                monitor.stderr_failed_flag(),
            )))
        }

        pub(crate) fn spawn_stdout_consumer<F>(
            &mut self,
            on_chunk: F,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
        where
            F: FnMut(&[u8]) + Send + 'static,
        {
            let stream = self.child.stdout.take()?;
            Some(tokio::spawn(super::read_tokio_stream_with_consumer(
                stream,
                on_chunk,
                monitor.stdout_flag(),
                monitor.stdout_failed_flag(),
            )))
        }

        pub(crate) fn spawn_stderr_consumer<F>(
            &mut self,
            on_chunk: F,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
        where
            F: FnMut(&[u8]) + Send + 'static,
        {
            let stream = self.child.stderr.take()?;
            Some(tokio::spawn(super::read_tokio_stream_with_consumer(
                stream,
                on_chunk,
                monitor.stderr_flag(),
                monitor.stderr_failed_flag(),
            )))
        }

        pub(crate) async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
            // 每次 poll 实际调用 waitpid(WNOHANG) 前采样上界：Pending 时丢弃（不锁死早退时间戳），
            // 仅在真正回收子进程的同一次 poll 中写入，保证严格 <= 内核回收时刻且覆盖等待期间派生的合法孤儿
            let reap_bound = &self.reap_bound;
            let mut wait_fut = std::pin::pin!(self.child.wait());
            std::future::poll_fn(|cx| {
                let pre_reap_bound = current_wall_start_time();
                match std::future::Future::poll(wait_fut.as_mut(), cx) {
                    std::task::Poll::Ready(Ok(status)) => {
                        record_reap_bound_once(reap_bound, pre_reap_bound);
                        std::task::Poll::Ready(Ok(status))
                    }
                    other => other,
                }
            })
            .await
        }

        pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            let pre_reap_bound = current_wall_start_time();
            let result = self.child.try_wait()?;
            if result.is_some() {
                record_reap_bound_once(&self.reap_bound, pre_reap_bound);
            }
            Ok(result)
        }

        pub(crate) fn start_kill(&mut self) -> std::io::Result<()> {
            self.child.start_kill()
        }
    }

    pub(crate) struct OsProcessTreeState {
        root_pid: Option<u32>,
        root_start_time: Option<super::ProcessStartTime>,
        fallback_root_start_time: Option<super::ProcessStartTime>,
        last_matched_wall: Option<super::ProcessStartTime>,
        reap_bound: std::sync::Arc<std::sync::Mutex<Option<super::ProcessStartTime>>>,
        token: super::ProcessTreeToken,
        tracked_pids: std::collections::BTreeMap<u32, super::ProcessStartTime>,
    }

    impl OsProcessTreeState {
        pub(crate) fn new(token: super::ProcessTreeToken) -> Self {
            Self {
                root_pid: None,
                root_start_time: None,
                fallback_root_start_time: current_wall_start_time(),
                last_matched_wall: None,
                reap_bound: std::sync::Arc::new(std::sync::Mutex::new(None)),
                token,
                tracked_pids: std::collections::BTreeMap::new(),
            }
        }

        #[allow(dead_code)]
        fn reap_bound_handle(
            &self,
        ) -> std::sync::Arc<std::sync::Mutex<Option<super::ProcessStartTime>>> {
            std::sync::Arc::clone(&self.reap_bound)
        }

        fn current_reap_bound(&self) -> Option<super::ProcessStartTime> {
            *self
                .reap_bound
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        pub(crate) fn root_pid(&self) -> Option<u32> {
            self.root_pid
        }

        pub(crate) fn attach_pid(&mut self, pid: u32) {
            self.root_pid = Some(pid);
            self.root_start_time = read_process_start_time(pid);
            self.last_matched_wall = None;
            let mut guard = self
                .reap_bound
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = None;
        }

        /// 在根进程提前退出/回收瞬间单调锁定回收时刻上界（首次写入后永不放宽）
        pub(crate) fn record_root_exited_early(&mut self) {
            record_reap_bound_once(&self.reap_bound, current_wall_start_time());
        }

        /// 使用回收前采样的精确上界单调锁定回收时刻（严格不晚于内核回收时刻，首次写入后永不放宽）
        pub(super) fn record_root_exited_early_with_bound(
            &mut self,
            bound: Option<super::ProcessStartTime>,
        ) {
            record_reap_bound_once(&self.reap_bound, bound);
        }

        #[allow(dead_code)]
        pub(crate) fn has_reap_bound(&self) -> bool {
            self.current_reap_bound().is_some()
        }

        #[allow(dead_code)]
        pub(super) fn recorded_reap_bound(&self) -> Option<super::ProcessStartTime> {
            self.current_reap_bound()
        }

        #[allow(dead_code)]
        pub(crate) fn has_root_start_time(&self) -> bool {
            self.root_start_time.is_some()
        }

        fn effective_root_start_bound(&self) -> Option<super::ProcessStartTime> {
            self.root_start_time.or(self.fallback_root_start_time)
        }

        /// 查询根进程四态身份并在严格受控条件下单调锁定回收时刻上界：
        /// - 一旦 `root_exited_early == true` 或已有更早回收上界，绝不以当前墙钟放宽上界；
        /// - 严禁在观测到 `DefinitelyExited | Changed` 后再采样当前墙钟，仅使用回收前已实证 `Matched` 时的采样上界。
        fn query_root_identity_and_maybe_record_reap_bound(
            &mut self,
            root_pid: u32,
            root_exited_early: bool,
            root_observed_matched: &mut bool,
            pre_reap_wall_candidate: Option<super::ProcessStartTime>,
        ) -> super::ProcessIdentityState {
            let before_probe_wall = if !root_exited_early {
                current_wall_start_time()
            } else {
                None
            };
            let state = query_process_identity_state(root_pid, self.root_start_time);
            if !root_exited_early && state == super::ProcessIdentityState::Matched {
                *root_observed_matched = true;
                if before_probe_wall.is_some() {
                    self.last_matched_wall = before_probe_wall;
                }
            }
            let recorded = self.current_reap_bound();
            let candidate = if recorded.is_none()
                && !root_exited_early
                && *root_observed_matched
                && matches!(
                    state,
                    super::ProcessIdentityState::DefinitelyExited
                        | super::ProcessIdentityState::Changed
                ) {
                pre_reap_wall_candidate.or(self.last_matched_wall)
            } else {
                None
            };
            let resolved = super::resolve_effective_reap_wall_bound(
                recorded,
                root_exited_early,
                *root_observed_matched,
                state,
                candidate,
            );
            if recorded.is_none() && resolved.is_some() {
                record_reap_bound_once(&self.reap_bound, resolved);
            }
            state
        }

        /// 在不放宽既有回收上界的前提下先采样回收前时间上界、再执行 `try_reap` 并返回当前根进程四态身份
        fn reap_and_query_root_identity<F: FnMut()>(
            &mut self,
            root_pid: u32,
            root_exited_early: bool,
            root_observed_matched: &mut bool,
            try_reap: &mut F,
        ) -> super::ProcessIdentityState {
            let mut pre_reap_wall = None;
            if !root_exited_early {
                let before_probe_wall = current_wall_start_time();
                if query_process_identity_state(root_pid, self.root_start_time)
                    == super::ProcessIdentityState::Matched
                {
                    *root_observed_matched = true;
                    // 仅在实证根进程尚未被回收的瞬间先采样上界再执行 try_reap()，
                    // 确保记录上界严格 <= 实际内核回收时刻，不受回收后调度延迟影响。
                    let sampled = current_wall_start_time().or(before_probe_wall);
                    if sampled.is_some() {
                        self.last_matched_wall = sampled;
                    }
                    pre_reap_wall = sampled;
                }
            }
            try_reap();
            self.query_root_identity_and_maybe_record_reap_bound(
                root_pid,
                root_exited_early,
                root_observed_matched,
                pre_reap_wall,
            )
        }

        pub(crate) fn snapshot_descendants(&self) -> std::io::Result<Vec<u32>> {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                return Ok(Vec::new());
            };
            let root_identity = query_process_identity_state(pid, self.root_start_time);
            snapshot_descendants_with_identity(
                pid,
                root_identity,
                self.effective_root_start_bound(),
                self.root_start_time,
                self.current_reap_bound(),
                &self.token,
                std::time::Duration::from_millis(200),
            )
            .map(|items| items.into_iter().map(|(desc, _)| desc).collect())
        }

        fn signal_tree(
            &mut self,
            root_pid: u32,
            sig: std::ffi::c_int,
            root_exited_early: bool,
            root_observed_matched: &mut bool,
        ) -> std::io::Result<()> {
            let self_pid = std::process::id();
            let own_pgid = current_pgrp();
            let mut first_err: Option<std::io::Error> = None;

            let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                root_pid,
                root_exited_early,
                root_observed_matched,
                None,
            );
            if super::should_signal_root_pgid(root_pid, root_pid, self_pid, own_pgid, root_identity)
            {
                if let Err(err) = send_signal_pgid(root_pid, sig) {
                    first_err = Some(err);
                }
            }

            // 脱组后代严禁发送进程组信号；发送信号前必须二次核验 `(pid, cand_start)` 未漂移；
            // `Unverifiable` 严禁发信号且保留追踪以阻止后续误报 ConfirmedExited。
            let targets: Vec<(u32, super::ProcessStartTime)> =
                self.tracked_pids.iter().map(|(&p, &s)| (p, s)).collect();
            let mut stale_pids = Vec::new();
            for (desc, recorded_start) in targets {
                if desc <= 1 || desc == self_pid {
                    stale_pids.push(desc);
                    continue;
                }
                let identity = query_process_identity_state(desc, Some(recorded_start));
                match super::decide_tracked_target_action(identity) {
                    super::TrackedTargetDecision::SignalAndKeep => {
                        let Some(pgid) = getpgid_checked(desc) else {
                            continue;
                        };
                        if own_pgid == Some(pgid) {
                            stale_pids.push(desc);
                            continue;
                        }
                        let recheck_identity =
                            query_process_identity_state(desc, Some(recorded_start));
                        match super::decide_tracked_target_action(recheck_identity) {
                            super::TrackedTargetDecision::SignalAndKeep => {
                                if let Err(err) = send_signal_pid(desc, sig) {
                                    if first_err.is_none() {
                                        first_err = Some(err);
                                    }
                                }
                            }
                            super::TrackedTargetDecision::RemoveWithoutSignal => {
                                stale_pids.push(desc);
                            }
                            super::TrackedTargetDecision::KeepWithoutSignalUnverifiable => {}
                        }
                    }
                    super::TrackedTargetDecision::RemoveWithoutSignal => {
                        stale_pids.push(desc);
                    }
                    super::TrackedTargetDecision::KeepWithoutSignalUnverifiable => {}
                }
            }
            for stale in stale_pids {
                self.tracked_pids.remove(&stale);
            }

            match first_err {
                Some(err) => Err(err),
                None => Ok(()),
            }
        }

        fn check_all_targets_exited(
            &mut self,
            root_pid: u32,
            root_exited_early: bool,
            root_observed_matched: &mut bool,
            last_probe_err: &mut Option<String>,
        ) -> bool {
            let self_pid = std::process::id();
            let own_pgid = current_pgrp();
            let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                root_pid,
                root_exited_early,
                root_observed_matched,
                None,
            );
            let pgid_alive = match super::evaluate_root_pgid_exit_state(
                root_pid,
                self_pid,
                own_pgid,
                root_identity,
                || probe_pgid_alive(root_pid).map_err(|err| err.to_string()),
            ) {
                super::RootPgidExitCheck::Exited => false,
                super::RootPgidExitCheck::StillAliveOwned => true,
                super::RootPgidExitCheck::Unconfirmed(detail) => {
                    *last_probe_err = Some(detail);
                    true
                }
            };
            let mut still_alive = std::collections::BTreeMap::new();
            for (&desc, &recorded_start) in &self.tracked_pids {
                let identity = query_process_identity_state(desc, Some(recorded_start));
                match super::decide_tracked_target_action(identity) {
                    super::TrackedTargetDecision::SignalAndKeep => {
                        still_alive.insert(desc, recorded_start);
                    }
                    super::TrackedTargetDecision::RemoveWithoutSignal => {}
                    super::TrackedTargetDecision::KeepWithoutSignalUnverifiable => {
                        *last_probe_err = Some(format!(
                            "unable to verify descendant process pid {desc} identity"
                        ));
                        still_alive.insert(desc, recorded_start);
                    }
                }
            }
            self.tracked_pids = still_alive;
            !pgid_alive && self.tracked_pids.is_empty()
        }

        pub(crate) fn terminate_tree_sync(
            &mut self,
            root_exited_early: bool,
            grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                try_reap();
                return super::finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
                    "POSIX",
                    0,
                    pipe_monitor,
                    0,
                );
            };
            let scan_timeout = std::time::Duration::from_millis(200);
            let poll_interval = std::time::Duration::from_millis(15);
            let mut scan_err: Option<String> = None;
            let mut pipe_tracker = super::PosixPipeConfirmationTracker::default();
            let mut root_observed_matched = false;

            let initial_root_identity = self.reap_and_query_root_identity(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                &mut try_reap,
            );
            match snapshot_descendants_with_identity(
                pid,
                initial_root_identity,
                self.effective_root_start_bound(),
                self.root_start_time,
                self.current_reap_bound(),
                &self.token,
                scan_timeout,
            ) {
                Ok(descendants) => {
                    for (d, ts) in descendants {
                        self.tracked_pids.entry(d).or_insert(ts);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            let mut probe_err = None;
            let initial_exited = self.check_all_targets_exited(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                &mut probe_err,
            );
            if scan_err.is_none() {
                scan_err = probe_err;
            }

            if initial_exited && scan_err.is_none() {
                if let Some(outcome) =
                    pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                {
                    try_reap();
                    return outcome;
                }
                let pipe_deadline = confirm_timeout.min(std::time::Duration::from_millis(200));
                let pipe_start = std::time::Instant::now();
                loop {
                    let root_identity = self.reap_and_query_root_identity(
                        pid,
                        root_exited_early,
                        &mut root_observed_matched,
                        &mut try_reap,
                    );
                    if pipe_monitor.has_read_failure() {
                        try_reap();
                        return super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.read_failure_diagnostic("POSIX", pid),
                        );
                    }
                    match snapshot_descendants_with_identity(
                        pid,
                        root_identity,
                        self.effective_root_start_bound(),
                        self.root_start_time,
                        self.current_reap_bound(),
                        &self.token,
                        scan_timeout,
                    ) {
                        Ok(more) if more.is_empty() => {
                            let mut fast_probe_err = None;
                            if self.check_all_targets_exited(
                                pid,
                                root_exited_early,
                                &mut root_observed_matched,
                                &mut fast_probe_err,
                            ) {
                                if let Some(outcome) = pipe_tracker.evaluate_when_tracked_empty(
                                    "POSIX",
                                    pid,
                                    pipe_monitor,
                                ) {
                                    try_reap();
                                    return outcome;
                                }
                            } else {
                                scan_err = fast_probe_err;
                                break;
                            }
                        }
                        Ok(more) => {
                            for (d, ts) in more {
                                self.tracked_pids.entry(d).or_insert(ts);
                            }
                            break;
                        }
                        Err(err) => {
                            scan_err = Some(err.to_string());
                            break;
                        }
                    }
                    let elapsed = pipe_start.elapsed();
                    if elapsed >= pipe_deadline {
                        try_reap();
                        let detail = if pipe_monitor.has_read_failure() {
                            pipe_monitor.read_failure_diagnostic("POSIX", pid)
                        } else if pipe_monitor.all_pipes_eof()
                            && pipe_tracker.unknown_holder_observed()
                        {
                            super::unknown_pipe_holder_diagnostic("POSIX", pid)
                        } else {
                            pipe_monitor.eof_timeout_diagnostic(
                                "POSIX",
                                pid,
                                pipe_deadline.as_millis(),
                            )
                        };
                        return super::TerminationOutcome::ExitUnconfirmed(detail);
                    }
                    std::thread::sleep(poll_interval.min(pipe_deadline.saturating_sub(elapsed)));
                }
            }

            let term_err = self
                .signal_tree(pid, SIGTERM, root_exited_early, &mut root_observed_matched)
                .err();

            let grace_start = std::time::Instant::now();
            loop {
                let _ = self.reap_and_query_root_identity(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut try_reap,
                );
                let mut loop_err = None;
                if self.check_all_targets_exited(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut loop_err,
                ) {
                    let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                        pid,
                        root_exited_early,
                        &mut root_observed_matched,
                        None,
                    );
                    match snapshot_descendants_with_identity(
                        pid,
                        root_identity,
                        self.effective_root_start_bound(),
                        self.root_start_time,
                        self.current_reap_bound(),
                        &self.token,
                        scan_timeout,
                    ) {
                        Ok(more) if more.is_empty() => {
                            scan_err = None;
                            if let Some(outcome) =
                                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                            {
                                try_reap();
                                return outcome;
                            }
                        }
                        Ok(more) => {
                            scan_err = None;
                            for (d, ts) in more {
                                self.tracked_pids.entry(d).or_insert(ts);
                            }
                        }
                        Err(err) => {
                            scan_err = Some(err.to_string());
                        }
                    }
                } else if loop_err.is_some() {
                    scan_err = loop_err;
                }
                let elapsed = grace_start.elapsed();
                if elapsed >= grace {
                    break;
                }
                std::thread::sleep(poll_interval.min(grace.saturating_sub(elapsed)));
            }

            let pre_kill_root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                None,
            );
            match snapshot_descendants_with_identity(
                pid,
                pre_kill_root_identity,
                self.effective_root_start_bound(),
                self.root_start_time,
                self.current_reap_bound(),
                &self.token,
                scan_timeout,
            ) {
                Ok(more) => {
                    for (d, ts) in more {
                        self.tracked_pids.entry(d).or_insert(ts);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            if let Err(kill_err) =
                self.signal_tree(pid, SIGKILL, root_exited_early, &mut root_observed_matched)
            {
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
                let _ = self.reap_and_query_root_identity(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut try_reap,
                );
                let mut iter_probe_err = None;
                let targets_exited = self.check_all_targets_exited(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut iter_probe_err,
                );
                if targets_exited {
                    let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                        pid,
                        root_exited_early,
                        &mut root_observed_matched,
                        None,
                    );
                    match snapshot_descendants_with_identity(
                        pid,
                        root_identity,
                        self.effective_root_start_bound(),
                        self.root_start_time,
                        self.current_reap_bound(),
                        &self.token,
                        scan_timeout,
                    ) {
                        Ok(more) if more.is_empty() => {
                            last_probe_err = None;
                            if let Some(outcome) =
                                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                            {
                                try_reap();
                                return outcome;
                            }
                        }
                        Ok(more) => {
                            last_probe_err = None;
                            for (d, ts) in more {
                                self.tracked_pids.entry(d).or_insert(ts);
                            }
                            if let Err(kill_err) = self.signal_tree(
                                pid,
                                SIGKILL,
                                root_exited_early,
                                &mut root_observed_matched,
                            ) {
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
                    if targets_exited && last_probe_err.is_none() {
                        if pipe_monitor.has_read_failure() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("POSIX", pid),
                            );
                        }
                        if !pipe_monitor.all_pipes_eof() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.eof_timeout_diagnostic(
                                    "POSIX",
                                    pid,
                                    confirm_timeout.as_millis(),
                                ),
                            );
                        }
                        if pipe_tracker.unknown_holder_observed() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                super::unknown_pipe_holder_diagnostic("POSIX", pid),
                            );
                        }
                    }
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                        Some(detail) => format!(
                            "POSIX process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                            confirm_timeout.as_millis()
                        ),
                        None => {
                            let remaining: Vec<u32> = self.tracked_pids.keys().copied().collect();
                            format!(
                                "POSIX process tree pid {pid} still has live processes after {}ms SIGKILL confirmation timeout (remaining={remaining:?})",
                                confirm_timeout.as_millis()
                            )
                        }
                    });
                }
                std::thread::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed)));
            }
        }

        #[cfg(not(platform_branch_harness))]
        pub(crate) async fn terminate_tree_async(
            &mut self,
            root_exited_early: bool,
            grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                try_reap();
                return super::finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
                    "POSIX",
                    0,
                    pipe_monitor,
                    0,
                );
            };
            let scan_timeout = std::time::Duration::from_millis(200);
            let poll_interval = std::time::Duration::from_millis(15);
            let mut scan_err: Option<String> = None;
            let mut pipe_tracker = super::PosixPipeConfirmationTracker::default();
            let mut root_observed_matched = false;

            let initial_root_identity = self.reap_and_query_root_identity(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                &mut try_reap,
            );
            match snapshot_descendants_with_identity(
                pid,
                initial_root_identity,
                self.effective_root_start_bound(),
                self.root_start_time,
                self.current_reap_bound(),
                &self.token,
                scan_timeout,
            ) {
                Ok(descendants) => {
                    for (d, ts) in descendants {
                        self.tracked_pids.entry(d).or_insert(ts);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            let mut probe_err = None;
            let initial_exited = self.check_all_targets_exited(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                &mut probe_err,
            );
            if scan_err.is_none() {
                scan_err = probe_err;
            }

            if initial_exited && scan_err.is_none() {
                // 必须在任何 yield_now().await 之前同步锁定 unknown_holder_observed，防止未知持管者在 yield 期间关管被误判 ConfirmedExited
                if let Some(outcome) =
                    pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                {
                    try_reap();
                    return outcome;
                }
                tokio::task::yield_now().await;
                let pipe_deadline = confirm_timeout.min(std::time::Duration::from_millis(200));
                let pipe_start = tokio::time::Instant::now();
                loop {
                    let root_identity = self.reap_and_query_root_identity(
                        pid,
                        root_exited_early,
                        &mut root_observed_matched,
                        &mut try_reap,
                    );
                    if pipe_monitor.has_read_failure() {
                        try_reap();
                        return super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.read_failure_diagnostic("POSIX", pid),
                        );
                    }
                    match snapshot_descendants_with_identity(
                        pid,
                        root_identity,
                        self.effective_root_start_bound(),
                        self.root_start_time,
                        self.current_reap_bound(),
                        &self.token,
                        scan_timeout,
                    ) {
                        Ok(more) if more.is_empty() => {
                            let mut fast_probe_err = None;
                            if self.check_all_targets_exited(
                                pid,
                                root_exited_early,
                                &mut root_observed_matched,
                                &mut fast_probe_err,
                            ) {
                                if let Some(outcome) = pipe_tracker.evaluate_when_tracked_empty(
                                    "POSIX",
                                    pid,
                                    pipe_monitor,
                                ) {
                                    try_reap();
                                    return outcome;
                                }
                            } else {
                                scan_err = fast_probe_err;
                                break;
                            }
                        }
                        Ok(more) => {
                            for (d, ts) in more {
                                self.tracked_pids.entry(d).or_insert(ts);
                            }
                            break;
                        }
                        Err(err) => {
                            scan_err = Some(err.to_string());
                            break;
                        }
                    }
                    let elapsed = pipe_start.elapsed();
                    if elapsed >= pipe_deadline {
                        try_reap();
                        let detail = if pipe_monitor.has_read_failure() {
                            pipe_monitor.read_failure_diagnostic("POSIX", pid)
                        } else if pipe_monitor.all_pipes_eof()
                            && pipe_tracker.unknown_holder_observed()
                        {
                            super::unknown_pipe_holder_diagnostic("POSIX", pid)
                        } else {
                            pipe_monitor.eof_timeout_diagnostic(
                                "POSIX",
                                pid,
                                pipe_deadline.as_millis(),
                            )
                        };
                        return super::TerminationOutcome::ExitUnconfirmed(detail);
                    }
                    tokio::time::sleep(poll_interval.min(pipe_deadline.saturating_sub(elapsed)))
                        .await;
                }
            }

            let term_err = self
                .signal_tree(pid, SIGTERM, root_exited_early, &mut root_observed_matched)
                .err();

            let grace_start = tokio::time::Instant::now();
            loop {
                let _ = self.reap_and_query_root_identity(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut try_reap,
                );
                let mut loop_err = None;
                if self.check_all_targets_exited(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut loop_err,
                ) {
                    let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                        pid,
                        root_exited_early,
                        &mut root_observed_matched,
                        None,
                    );
                    match snapshot_descendants_with_identity(
                        pid,
                        root_identity,
                        self.effective_root_start_bound(),
                        self.root_start_time,
                        self.current_reap_bound(),
                        &self.token,
                        scan_timeout,
                    ) {
                        Ok(more) if more.is_empty() => {
                            scan_err = None;
                            // 先同步判定并锁定 unknown_holder_observed，严禁先 yield 再判定
                            if let Some(outcome) =
                                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                            {
                                try_reap();
                                return outcome;
                            }
                            tokio::task::yield_now().await;
                        }
                        Ok(more) => {
                            scan_err = None;
                            for (d, ts) in more {
                                self.tracked_pids.entry(d).or_insert(ts);
                            }
                        }
                        Err(err) => {
                            scan_err = Some(err.to_string());
                        }
                    }
                } else if loop_err.is_some() {
                    scan_err = loop_err;
                }
                let elapsed = grace_start.elapsed();
                if elapsed >= grace {
                    break;
                }
                tokio::time::sleep(poll_interval.min(grace.saturating_sub(elapsed))).await;
            }

            let pre_kill_root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                None,
            );
            match snapshot_descendants_with_identity(
                pid,
                pre_kill_root_identity,
                self.effective_root_start_bound(),
                self.root_start_time,
                self.current_reap_bound(),
                &self.token,
                scan_timeout,
            ) {
                Ok(more) => {
                    for (d, ts) in more {
                        self.tracked_pids.entry(d).or_insert(ts);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            if let Err(kill_err) =
                self.signal_tree(pid, SIGKILL, root_exited_early, &mut root_observed_matched)
            {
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
                let _ = self.reap_and_query_root_identity(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut try_reap,
                );
                let mut iter_probe_err = None;
                let targets_exited = self.check_all_targets_exited(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut iter_probe_err,
                );
                if targets_exited {
                    let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                        pid,
                        root_exited_early,
                        &mut root_observed_matched,
                        None,
                    );
                    match snapshot_descendants_with_identity(
                        pid,
                        root_identity,
                        self.effective_root_start_bound(),
                        self.root_start_time,
                        self.current_reap_bound(),
                        &self.token,
                        scan_timeout,
                    ) {
                        Ok(more) if more.is_empty() => {
                            last_probe_err = None;
                            // 先同步判定并锁定 unknown_holder_observed，严禁先 yield 再判定
                            if let Some(outcome) =
                                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                            {
                                try_reap();
                                return outcome;
                            }
                            tokio::task::yield_now().await;
                        }
                        Ok(more) => {
                            last_probe_err = None;
                            for (d, ts) in more {
                                self.tracked_pids.entry(d).or_insert(ts);
                            }
                            if let Err(kill_err) = self.signal_tree(
                                pid,
                                SIGKILL,
                                root_exited_early,
                                &mut root_observed_matched,
                            ) {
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
                    if targets_exited && last_probe_err.is_none() {
                        if pipe_monitor.has_read_failure() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("POSIX", pid),
                            );
                        }
                        if !pipe_monitor.all_pipes_eof() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.eof_timeout_diagnostic(
                                    "POSIX",
                                    pid,
                                    confirm_timeout.as_millis(),
                                ),
                            );
                        }
                        if pipe_tracker.unknown_holder_observed() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                super::unknown_pipe_holder_diagnostic("POSIX", pid),
                            );
                        }
                    }
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                        Some(detail) => format!(
                            "POSIX process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                            confirm_timeout.as_millis()
                        ),
                        None => {
                            let remaining: Vec<u32> = self.tracked_pids.keys().copied().collect();
                            format!(
                                "POSIX process tree pid {pid} still has live processes after {}ms SIGKILL confirmation timeout (remaining={remaining:?})",
                                confirm_timeout.as_millis()
                            )
                        }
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
            // Drop 阶段严禁以当前墙钟补写或放宽回收上界，仅沿用已锁定的 reap_bound
            let mut allow_capture = false;
            let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                pid,
                true,
                &mut allow_capture,
                None,
            );
            if super::should_signal_root_pgid(pid, pid, self_pid, own_pgid, root_identity) {
                let _ = send_signal_pgid(pid, SIGKILL);
            }
            let scan_timeout = std::time::Duration::from_millis(120);
            if let Ok(more) = snapshot_descendants_with_identity(
                pid,
                root_identity,
                self.effective_root_start_bound(),
                self.root_start_time,
                self.current_reap_bound(),
                &self.token,
                scan_timeout,
            ) {
                for (d, ts) in more {
                    self.tracked_pids.entry(d).or_insert(ts);
                }
            }
            let _ = self.signal_tree(pid, SIGKILL, true, &mut allow_capture);
        }

        #[cfg(not(platform_branch_harness))]
        pub(crate) async fn confirm_tree_exited_async(
            &mut self,
            root_exited_early: bool,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                try_reap();
                return super::finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
                    "POSIX",
                    0,
                    pipe_monitor,
                    0,
                );
            };
            let scan_timeout = std::time::Duration::from_millis(200);
            let poll_interval = std::time::Duration::from_millis(15);
            let start = tokio::time::Instant::now();
            let mut pipe_tracker = super::PosixPipeConfirmationTracker::default();
            let mut root_observed_matched = false;
            let mut last_probe_err: Option<String> = None;

            loop {
                let root_identity = self.reap_and_query_root_identity(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut try_reap,
                );
                if pipe_monitor.has_read_failure() {
                    try_reap();
                    return super::TerminationOutcome::ExitUnconfirmed(
                        pipe_monitor.read_failure_diagnostic("POSIX", pid),
                    );
                }
                match snapshot_descendants_with_identity(
                    pid,
                    root_identity,
                    self.effective_root_start_bound(),
                    self.root_start_time,
                    self.current_reap_bound(),
                    &self.token,
                    scan_timeout,
                ) {
                    Ok(more) => {
                        for (d, ts) in more {
                            self.tracked_pids.entry(d).or_insert(ts);
                        }
                        let mut iter_probe_err = None;
                        let targets_exited = self.check_all_targets_exited(
                            pid,
                            root_exited_early,
                            &mut root_observed_matched,
                            &mut iter_probe_err,
                        );
                        if targets_exited && iter_probe_err.is_none() {
                            last_probe_err = None;
                            if let Some(outcome) =
                                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                            {
                                try_reap();
                                return outcome;
                            }
                        } else if iter_probe_err.is_some() {
                            last_probe_err = iter_probe_err;
                        }
                    }
                    Err(err) => {
                        last_probe_err = Some(err.to_string());
                    }
                }
                let elapsed = start.elapsed();
                if elapsed >= confirm_timeout {
                    try_reap();
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                        Some(detail) => format!(
                            "POSIX process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                            confirm_timeout.as_millis()
                        ),
                        None if !pipe_monitor.all_pipes_eof() => pipe_monitor
                            .eof_timeout_diagnostic("POSIX", pid, confirm_timeout.as_millis()),
                        None if pipe_tracker.unknown_holder_observed() => {
                            super::unknown_pipe_holder_diagnostic("POSIX", pid)
                        }
                        None => {
                            let remaining: Vec<u32> = self.tracked_pids.keys().copied().collect();
                            format!(
                                "POSIX process tree pid {pid} still has live descendant process(es) after {}ms (remaining={remaining:?})",
                                confirm_timeout.as_millis()
                            )
                        }
                    });
                }
                tokio::time::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed)))
                    .await;
            }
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

    /// 通过 POSIX `rename(2)` 原地原子替换文件（绝不先删除旧目标文件），并尽力同步父目录元数据
    pub(crate) fn atomic_replace_file(
        src: &std::path::Path,
        dst: &std::path::Path,
    ) -> std::io::Result<()> {
        if src.as_os_str().is_empty() || dst.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "原子替换的源路径与目标路径不能为空",
            ));
        }
        std::fs::rename(src, dst)?;
        if let Some(parent) = dst.parent() {
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    }

    const MACOS_TRUSTED_CURL_CANDIDATES: &[&str] = &[
        "/usr/bin/curl",
        "/opt/homebrew/bin/curl",
        "/usr/local/bin/curl",
    ];
    const MACOS_TRUSTED_CURL_DIRS: &[&str] = &["/usr/bin", "/bin", "/opt/homebrew", "/usr/local"];

    /// 校验单个 macOS 候选 `curl` 路径：
    /// 必须存在、父目录非 world-writable、规范路径仍位于受信任系统目录、为常规文件、具真实可执行权限且自身与所在目录均非 world-writable。
    #[allow(dead_code)]
    pub(crate) fn validate_trusted_curl_candidate(
        candidate: &std::path::Path,
        trusted_dirs: &[&std::path::Path],
    ) -> Result<std::path::PathBuf, String> {
        use std::os::unix::fs::PermissionsExt;

        if !candidate.is_absolute() {
            return Err(format!(
                "拒绝非绝对路径 curl 候选: '{}'",
                candidate.display()
            ));
        }
        let _symlink_meta = std::fs::symlink_metadata(candidate).map_err(|err| {
            format!(
                "候选 curl 路径 '{}' 不存在或不可访问: {err}",
                candidate.display()
            )
        })?;
        let candidate_parent = candidate
            .parent()
            .ok_or_else(|| format!("候选 curl 路径 '{}' 缺少父目录", candidate.display()))?;
        let candidate_parent_meta = std::fs::metadata(candidate_parent).map_err(|err| {
            format!(
                "无法读取候选 curl 父目录 '{}' 元数据: {err}",
                candidate_parent.display()
            )
        })?;
        if !candidate_parent_meta.is_dir() {
            return Err(format!(
                "候选 curl 父路径 '{}' 不是目录",
                candidate_parent.display()
            ));
        }
        if super::is_unix_mode_world_writable(candidate_parent_meta.permissions().mode()) {
            return Err(format!(
                "拒绝位于 world-writable 目录 '{}' 下的 curl 候选 '{}'",
                candidate_parent.display(),
                candidate.display()
            ));
        }

        let canonical = std::fs::canonicalize(candidate)
            .map_err(|err| format!("规范化候选 curl 路径 '{}' 失败: {err}", candidate.display()))?;

        let mut canonical_trusted_dirs = Vec::with_capacity(trusted_dirs.len());
        for &dir in trusted_dirs {
            if let Ok(canon_dir) = std::fs::canonicalize(dir) {
                canonical_trusted_dirs.push(canon_dir);
            } else if dir.is_absolute() {
                canonical_trusted_dirs.push(dir.to_path_buf());
            }
        }

        let matched_trusted_root = canonical_trusted_dirs
            .iter()
            .filter(|dir| canonical.starts_with(dir))
            .max_by_key(|dir| dir.components().count())
            .cloned()
            .ok_or_else(|| {
                format!(
                    "拒绝指向受信任系统目录之外的 curl 规范路径: '{}' (来源 '{}')",
                    canonical.display(),
                    candidate.display()
                )
            })?;

        let target_meta = std::fs::metadata(&canonical).map_err(|err| {
            format!(
                "无法读取规范 curl 路径 '{}' 元数据: {err}",
                canonical.display()
            )
        })?;
        if !target_meta.is_file() {
            return Err(format!(
                "拒绝非常规文件 curl 路径: '{}'",
                canonical.display()
            ));
        }
        if super::is_unix_mode_world_writable(target_meta.permissions().mode()) {
            return Err(format!(
                "拒绝 world-writable 的 curl 可执行文件: '{}'",
                canonical.display()
            ));
        }
        if !is_executable_file(&canonical) {
            return Err(format!(
                "候选 curl 文件 '{}' 不具备可执行权限",
                canonical.display()
            ));
        }

        let mut cursor = canonical.parent();
        while let Some(dir) = cursor {
            let dir_meta = std::fs::metadata(dir).map_err(|err| {
                format!(
                    "无法读取规范 curl 祖先目录 '{}' 元数据: {err}",
                    dir.display()
                )
            })?;
            if !dir_meta.is_dir() {
                return Err(format!("规范 curl 祖先路径 '{}' 不是目录", dir.display()));
            }
            if super::is_unix_mode_world_writable(dir_meta.permissions().mode()) {
                return Err(format!(
                    "拒绝位于 world-writable 规范目录 '{}' 内的 curl: '{}'",
                    dir.display(),
                    canonical.display()
                ));
            }
            if dir == matched_trusted_root.as_path() {
                break;
            }
            cursor = dir.parent();
        }

        Ok(canonical)
    }

    /// 仅从 macOS 受信任系统绝对路径列表解析并校验 `curl` 可执行文件
    pub(crate) fn resolve_trusted_curl_binary() -> Result<std::path::PathBuf, String> {
        let trusted_dirs: Vec<&std::path::Path> = MACOS_TRUSTED_CURL_DIRS
            .iter()
            .map(std::path::Path::new)
            .collect();
        let mut errors = Vec::new();
        for &candidate in MACOS_TRUSTED_CURL_CANDIDATES {
            match validate_trusted_curl_candidate(std::path::Path::new(candidate), &trusted_dirs) {
                Ok(path) => return Ok(path),
                Err(err) => errors.push(err),
            }
        }
        Err(format!(
            "未在 macOS 受信任系统路径中找到可用的 curl 可执行文件: {}",
            errors.join("; ")
        ))
    }

    /// 返回 macOS 最小受信任固定系统 PATH（不包含任意宿主可写目录）
    pub(crate) fn trusted_curl_path_env() -> String {
        "/usr/bin:/bin".to_string()
    }

    /// 非阻塞读取常规文件内容（允许跟随指向普通文件的符号链接，但以 `O_NONBLOCK` 打开并经 `fstat` 拒绝 FIFO/socket/设备与目录，RES-R1-P1-11）
    pub(crate) fn read_regular_file_nonblocking(
        path: &std::path::Path,
    ) -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;

        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Opened descriptor is not a regular file",
            ));
        }
        clear_fd_nonblock_darwin(file.as_raw_fd())?;
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)?;
        Ok(buf)
    }

    #[allow(dead_code)]
    pub(crate) fn create_file_symlink_for_test(
        target: &std::path::Path,
        link: &std::path::Path,
    ) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    #[allow(dead_code)]
    pub(crate) fn create_dir_reparse_or_symlink_for_test(
        target_dir: &std::path::Path,
        link: &std::path::Path,
    ) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target_dir, link)
    }

    #[allow(dead_code)]
    const ERR_SEC_SUCCESS: i32 = 0;
    #[allow(dead_code)]
    const ERR_SEC_UNIMPLEMENTED: i32 = -4;
    #[allow(dead_code)]
    const ERR_SEC_PARAM: i32 = -50;
    #[allow(dead_code)]
    const ERR_SEC_WR_PERM: i32 = -61;
    #[allow(dead_code)]
    const ERR_SEC_USER_CANCELED: i32 = -128;
    #[allow(dead_code)]
    const ERR_SEC_NOT_AVAILABLE: i32 = -25291;
    #[allow(dead_code)]
    const ERR_SEC_READ_ONLY: i32 = -25292;
    #[allow(dead_code)]
    const ERR_SEC_AUTH_FAILED: i32 = -25293;
    #[allow(dead_code)]
    const ERR_SEC_NO_SUCH_KEYCHAIN: i32 = -25294;
    #[allow(dead_code)]
    const ERR_SEC_DUPLICATE_ITEM: i32 = -25299;
    #[allow(dead_code)]
    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
    #[allow(dead_code)]
    const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25308;
    #[allow(dead_code)]
    const ERR_SEC_MISSING_ENTITLEMENT: i32 = -34018;

    #[allow(dead_code)]
    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecKeychainFindGenericPassword(
            keychain_or_array: *const std::ffi::c_void,
            service_name_length: u32,
            service_name: *const std::ffi::c_char,
            account_name_length: u32,
            account_name: *const std::ffi::c_char,
            password_length: *mut u32,
            password_data: *mut *mut std::ffi::c_void,
            item_ref: *mut *mut std::ffi::c_void,
        ) -> i32;

        fn SecKeychainAddGenericPassword(
            keychain: *mut std::ffi::c_void,
            service_name_length: u32,
            service_name: *const std::ffi::c_char,
            account_name_length: u32,
            account_name: *const std::ffi::c_char,
            password_length: u32,
            password_data: *const std::ffi::c_void,
            item_ref: *mut *mut std::ffi::c_void,
        ) -> i32;

        fn SecKeychainItemModifyAttributesAndData(
            item_ref: *mut std::ffi::c_void,
            attr_list: *const std::ffi::c_void,
            length: u32,
            data: *const std::ffi::c_void,
        ) -> i32;

        fn SecKeychainItemDelete(item_ref: *mut std::ffi::c_void) -> i32;

        fn SecKeychainItemFreeContent(
            attr_list: *mut std::ffi::c_void,
            data: *mut std::ffi::c_void,
        ) -> i32;
    }

    #[allow(dead_code)]
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *const std::ffi::c_void);
    }

    #[allow(dead_code)]
    struct SecItemRefGuard(*mut std::ffi::c_void);

    impl Drop for SecItemRefGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: item_ref 由 Security.framework 持有引用返回且仅在此释放一次
                unsafe {
                    CFRelease(self.0.cast_const());
                }
                self.0 = std::ptr::null_mut();
            }
        }
    }

    #[allow(dead_code)]
    struct SecContentGuard(*mut std::ffi::c_void);

    impl Drop for SecContentGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: data 指针由 SecKeychainFindGenericPassword 分配且仅在此释放一次
                unsafe {
                    let _ = SecKeychainItemFreeContent(std::ptr::null_mut(), self.0);
                }
                self.0 = std::ptr::null_mut();
            }
        }
    }

    #[allow(dead_code)]
    fn map_macos_sec_status(status: i32) -> super::NativeKeychainError {
        match status {
            ERR_SEC_ITEM_NOT_FOUND => super::NativeKeychainError::NotFound,
            ERR_SEC_USER_CANCELED
            | ERR_SEC_AUTH_FAILED
            | ERR_SEC_INTERACTION_NOT_ALLOWED
            | ERR_SEC_READ_ONLY
            | ERR_SEC_WR_PERM
            | ERR_SEC_MISSING_ENTITLEMENT => super::NativeKeychainError::AccessDenied(status),
            ERR_SEC_NOT_AVAILABLE | ERR_SEC_NO_SUCH_KEYCHAIN | ERR_SEC_UNIMPLEMENTED => {
                super::NativeKeychainError::Unavailable(status)
            }
            other => super::NativeKeychainError::Io(other),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_set_secret(
        service: &str,
        account: &str,
        secret: &[u8],
    ) -> Result<(), super::NativeKeychainError> {
        let service_len = u32::try_from(service.len())
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        let account_len = u32::try_from(account.len())
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        let secret_len = u32::try_from(secret.len())
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        let secret_ptr = if secret.is_empty() {
            std::ptr::null()
        } else {
            secret.as_ptr().cast::<std::ffi::c_void>()
        };

        // SAFETY: 传入长度与有效切片指针精确匹配，Security.framework 仅同步只读访问输入缓冲
        let add_status = unsafe {
            SecKeychainAddGenericPassword(
                std::ptr::null_mut(),
                service_len,
                service.as_ptr().cast::<std::ffi::c_char>(),
                account_len,
                account.as_ptr().cast::<std::ffi::c_char>(),
                secret_len,
                secret_ptr,
                std::ptr::null_mut(),
            )
        };
        if add_status == ERR_SEC_SUCCESS {
            return Ok(());
        }
        if add_status != ERR_SEC_DUPLICATE_ITEM {
            return Err(map_macos_sec_status(add_status));
        }

        let mut raw_item: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: 仅请求 item_ref 以执行原地更新，password_length 与 password_data 传空指针
        let find_status = unsafe {
            SecKeychainFindGenericPassword(
                std::ptr::null(),
                service_len,
                service.as_ptr().cast::<std::ffi::c_char>(),
                account_len,
                account.as_ptr().cast::<std::ffi::c_char>(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut raw_item,
            )
        };
        let item_guard = SecItemRefGuard(raw_item);
        if find_status != ERR_SEC_SUCCESS {
            return Err(map_macos_sec_status(find_status));
        }
        if item_guard.0.is_null() {
            return Err(super::NativeKeychainError::Io(ERR_SEC_ITEM_NOT_FOUND));
        }
        // SAFETY: item_guard.0 非空有效，secret_ptr 与 secret_len 对应调用期间有效只读切片
        let modify_status = unsafe {
            SecKeychainItemModifyAttributesAndData(
                item_guard.0,
                std::ptr::null(),
                secret_len,
                secret_ptr,
            )
        };
        if modify_status == ERR_SEC_SUCCESS {
            Ok(())
        } else {
            Err(map_macos_sec_status(modify_status))
        }
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_get_secret(
        service: &str,
        account: &str,
    ) -> Result<Vec<u8>, super::NativeKeychainError> {
        let service_len = u32::try_from(service.len())
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        let account_len = u32::try_from(account.len())
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        let mut password_len: u32 = 0;
        let mut password_data: *mut std::ffi::c_void = std::ptr::null_mut();

        // SAFETY: 传入有效长度与输出指针，password_data 由 SecContentGuard 确保释放
        let status = unsafe {
            SecKeychainFindGenericPassword(
                std::ptr::null(),
                service_len,
                service.as_ptr().cast::<std::ffi::c_char>(),
                account_len,
                account.as_ptr().cast::<std::ffi::c_char>(),
                &mut password_len,
                &mut password_data,
                std::ptr::null_mut(),
            )
        };
        let content_guard = SecContentGuard(password_data);
        if status != ERR_SEC_SUCCESS {
            return Err(map_macos_sec_status(status));
        }
        let len = usize::try_from(password_len)
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        if len == 0 {
            return Ok(Vec::new());
        }
        if content_guard.0.is_null() {
            return Err(super::NativeKeychainError::Io(ERR_SEC_PARAM));
        }
        // SAFETY: status == ERR_SEC_SUCCESS 且 len > 0、指针非空，受 content_guard 生命周期保护
        let bytes =
            unsafe { std::slice::from_raw_parts(content_guard.0.cast::<u8>(), len).to_vec() };
        Ok(bytes)
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_delete_secret(
        service: &str,
        account: &str,
    ) -> Result<(), super::NativeKeychainError> {
        let service_len = u32::try_from(service.len())
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        let account_len = u32::try_from(account.len())
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        let mut raw_item: *mut std::ffi::c_void = std::ptr::null_mut();

        // SAFETY: 仅获取 item_ref 用于删除，返回后由 SecItemRefGuard 调用 CFRelease 释放
        let find_status = unsafe {
            SecKeychainFindGenericPassword(
                std::ptr::null(),
                service_len,
                service.as_ptr().cast::<std::ffi::c_char>(),
                account_len,
                account.as_ptr().cast::<std::ffi::c_char>(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut raw_item,
            )
        };
        let item_guard = SecItemRefGuard(raw_item);
        if find_status != ERR_SEC_SUCCESS {
            return Err(map_macos_sec_status(find_status));
        }
        if item_guard.0.is_null() {
            return Err(super::NativeKeychainError::NotFound);
        }
        // SAFETY: item_guard.0 非空有效，删除后仍由 SecItemRefGuard 执行 CFRelease
        let del_status = unsafe { SecKeychainItemDelete(item_guard.0) };
        if del_status == ERR_SEC_SUCCESS {
            Ok(())
        } else {
            Err(map_macos_sec_status(del_status))
        }
    }

    /// 读取路径自身底层 `(dev, ino)` 文件系统节点身份（使用 `symlink_metadata`，绝不跟随符号链接）
    pub(crate) fn symlink_file_identity(
        path: &std::path::Path,
    ) -> std::io::Result<super::FileIdentity> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path)?;
        Ok(super::FileIdentity {
            volume_id: meta.dev(),
            file_id_high: 0,
            file_id_low: meta.ino(),
        })
    }

    /// 检测路径自身是否为符号链接（绝不跟随链接目标）
    pub(crate) fn is_symlink_or_reparse_point(path: &std::path::Path) -> std::io::Result<bool> {
        let meta = std::fs::symlink_metadata(path)?;
        Ok(meta.file_type().is_symlink())
    }

    /// 以 macOS 内核 `O_NOFOLLOW` 标志打开常规文件并核对文件描述符与路径节点身份一致（拒绝符号链接、目录与打开瞬间掉包）
    pub(crate) fn inspect_regular_file_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<super::RegularFileNoFollowInfo> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let meta_before = std::fs::symlink_metadata(path)?;
        if meta_before.file_type().is_symlink() || !meta_before.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Expected a regular non-symlink file",
            ));
        }
        let id_before = super::FileIdentity {
            volume_id: meta_before.dev(),
            file_id_high: 0,
            file_id_low: meta_before.ino(),
        };
        match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW_DARWIN | O_NONBLOCK_DARWIN)
            .open(path)
        {
            Ok(file) => {
                let fd_meta = file.metadata()?;
                if !fd_meta.file_type().is_file() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Opened descriptor is not a regular file",
                    ));
                }
                let fd_id = super::FileIdentity {
                    volume_id: fd_meta.dev(),
                    file_id_high: 0,
                    file_id_low: fd_meta.ino(),
                };
                if fd_id != id_before {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "File identity changed between lstat and open(O_NOFOLLOW)",
                    ));
                }
                let meta_after = std::fs::symlink_metadata(path)?;
                if meta_after.file_type().is_symlink()
                    || !meta_after.file_type().is_file()
                    || meta_after.dev() != id_before.volume_id
                    || meta_after.ino() != id_before.file_id_low
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Path replaced or became symlink during identity verification",
                    ));
                }
                Ok(super::RegularFileNoFollowInfo {
                    identity: fd_id,
                    nlink: fd_meta.nlink(),
                    readonly: fd_meta.permissions().readonly(),
                })
            }
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                // 只读或无读权限文件允许在二次 lstat 严格一致且仍为非链接普通文件时返回身份，交由上层只读校验分类
                let meta_after = std::fs::symlink_metadata(path)?;
                if meta_after.file_type().is_symlink()
                    || !meta_after.file_type().is_file()
                    || meta_after.dev() != id_before.volume_id
                    || meta_after.ino() != id_before.file_id_low
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Unreadable path changed or became symlink during verification",
                    ));
                }
                Ok(super::RegularFileNoFollowInfo {
                    identity: id_before,
                    nlink: meta_after.nlink(),
                    readonly: meta_after.permissions().readonly(),
                })
            }
            Err(err) => Err(err),
        }
    }

    /// 非跟随校验常规文件并核对已打开文件描述符与路径节点身份一致（拒绝符号链接、目录与打开瞬间掉包）
    pub(crate) fn open_regular_file_identity_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<super::FileIdentity> {
        inspect_regular_file_nofollow(path).map(|info| info.identity)
    }

    /// macOS 钉住目录句柄：持有经 `O_NOFOLLOW | O_DIRECTORY` 打开的目录 fd，支持 `openat` 非跟随子项校验与 `fchdir` 子进程绑定
    pub(crate) struct OsPinnedDirectory {
        dir_file: std::fs::File,
        path: std::path::PathBuf,
        identity: super::FileIdentity,
    }

    impl OsPinnedDirectory {
        pub(crate) fn identity(&self) -> super::FileIdentity {
            self.identity
        }

        pub(crate) fn path(&self) -> &std::path::Path {
            &self.path
        }

        pub(crate) fn inspect_child_entry_nofollow(
            &self,
            name: &str,
        ) -> std::io::Result<Option<super::PinnedChildEntryInfo>> {
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let c_name = std::ffi::CString::new(name).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child entry name contains NUL byte",
                )
            })?;
            // SAFETY: self.dir_file 为已核验的目录描述符，c_name 为有效 NUL 结尾文件名，
            // 传入 O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK 原子拒绝符号链接且绝不阻塞于无写端 FIFO
            let fd = unsafe {
                openat(
                    self.dir_file.as_raw_fd(),
                    c_name.as_ptr(),
                    O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
                )
            };
            if fd >= 0 {
                // SAFETY: fd 为刚刚由 openat 成功返回的独占有效文件描述符
                let file = unsafe { std::fs::File::from_raw_fd(fd) };
                let meta = file.metadata()?;
                if meta.file_type().is_file() {
                    return Ok(Some(super::PinnedChildEntryInfo::RegularFile(
                        super::RegularFileNoFollowInfo {
                            identity: super::FileIdentity {
                                volume_id: meta.dev(),
                                file_id_high: 0,
                                file_id_low: meta.ino(),
                            },
                            nlink: meta.nlink(),
                            readonly: meta.permissions().readonly(),
                        },
                    )));
                }
                return Ok(Some(super::PinnedChildEntryInfo::OtherFileType));
            }
            let err = std::io::Error::last_os_error();
            match err.raw_os_error() {
                Some(ENOENT_DARWIN) => Ok(None),
                Some(ELOOP_DARWIN) => Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)),
                Some(EISDIR_DARWIN) => Ok(Some(super::PinnedChildEntryInfo::OtherFileType)),
                _ if err.kind() == std::io::ErrorKind::PermissionDenied => {
                    // 无读权限文件时复核目录路径未偏移，再执行 symlink_metadata 分类
                    let live_dir_id = symlink_file_identity(&self.path)?;
                    if live_dir_id != self.identity {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "Pinned directory identity drifted on path during unreadable child check",
                        ));
                    }
                    let meta = std::fs::symlink_metadata(self.path.join(name))?;
                    if meta.file_type().is_symlink() {
                        Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse))
                    } else if meta.file_type().is_file() {
                        Ok(Some(super::PinnedChildEntryInfo::RegularFile(
                            super::RegularFileNoFollowInfo {
                                identity: super::FileIdentity {
                                    volume_id: meta.dev(),
                                    file_id_high: 0,
                                    file_id_low: meta.ino(),
                                },
                                nlink: meta.nlink(),
                                readonly: meta.permissions().readonly(),
                            },
                        )))
                    } else {
                        Ok(Some(super::PinnedChildEntryInfo::OtherFileType))
                    }
                }
                _ => Err(err),
            }
        }

        pub(crate) fn open_child_regular_file_nofollow(
            &self,
            name: &str,
            allow_delete_share: bool,
        ) -> std::io::Result<Option<(super::RegularFileNoFollowInfo, std::fs::File)>> {
            self.open_child_regular_file_nofollow_os(std::ffi::OsStr::new(name), allow_delete_share)
        }

        pub(crate) fn open_child_regular_file_nofollow_os(
            &self,
            name: &std::ffi::OsStr,
            _allow_delete_share: bool,
        ) -> std::io::Result<Option<(super::RegularFileNoFollowInfo, std::fs::File)>> {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let c_name = std::ffi::CString::new(name.as_bytes()).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child entry name contains NUL byte",
                )
            })?;
            // SAFETY: self.dir_file 为已核验目录 fd，c_name 为 NUL 结尾文件名，
            // O_NOFOLLOW|O_CLOEXEC|O_NONBLOCK 原子拒绝符号链接且绝不阻塞于无写端 FIFO
            let fd = unsafe {
                openat(
                    self.dir_file.as_raw_fd(),
                    c_name.as_ptr(),
                    O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
                )
            };
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(ENOENT_DARWIN) {
                    return Ok(None);
                }
                if matches!(err.raw_os_error(), Some(ELOOP_DARWIN) | Some(EISDIR_DARWIN)) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!(
                            "Refusing non-regular or symlink child '{}': {err}",
                            name.to_string_lossy()
                        ),
                    ));
                }
                return Err(err);
            }
            // SAFETY: fd 为 openat 返回的独占有效描述符
            let file = unsafe { std::fs::File::from_raw_fd(fd) };
            let meta = file.metadata()?;
            if !meta.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("Child '{}' is not a regular file", name.to_string_lossy()),
                ));
            }
            clear_fd_nonblock_darwin(file.as_raw_fd())?;
            let info = super::RegularFileNoFollowInfo {
                identity: super::FileIdentity {
                    volume_id: meta.dev(),
                    file_id_high: 0,
                    file_id_low: meta.ino(),
                },
                nlink: meta.nlink(),
                readonly: meta.permissions().readonly(),
            };
            Ok(Some((info, file)))
        }

        pub(crate) fn unlink_child_file_nofollow(
            &self,
            name: &std::ffi::OsStr,
            expected_identity: Option<super::FileIdentity>,
        ) -> std::io::Result<()> {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let c_name = std::ffi::CString::new(name.as_bytes()).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child entry name contains NUL byte",
                )
            })?;
            let dir_fd = self.dir_file.as_raw_fd();
            if let Some(exp_id) = expected_identity {
                let fd = unsafe {
                    openat(
                        dir_fd,
                        c_name.as_ptr(),
                        O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
                    )
                };
                if fd >= 0 {
                    let file = unsafe { std::fs::File::from_raw_fd(fd) };
                    let meta = file.metadata()?;
                    if !meta.file_type().is_file()
                        || meta.nlink() != 1
                        || meta.dev() != exp_id.volume_id
                        || meta.ino() != exp_id.file_id_low
                    {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "Child file identity or link count drifted before unlinkat",
                        ));
                    }
                } else {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::PermissionDenied {
                        let live_dir_id = symlink_file_identity(&self.path)?;
                        if live_dir_id != self.identity {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "Pinned directory drifted before unreadable child unlinkat",
                            ));
                        }
                        let meta = std::fs::symlink_metadata(self.path.join(name))?;
                        if !meta.file_type().is_file()
                            || meta.nlink() != 1
                            || meta.dev() != exp_id.volume_id
                            || meta.ino() != exp_id.file_id_low
                        {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "Unreadable child file identity drifted before unlinkat",
                            ));
                        }
                    } else {
                        return Err(err);
                    }
                }
            }
            // SAFETY: 锚定在已核验 dir_fd 与单层文件名上执行 unlinkat(..., 0)，绝不跨越路径重解析
            if unsafe { unlinkat(dir_fd, c_name.as_ptr(), 0) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        pub(crate) fn rmdir_child_dir_nofollow(
            &self,
            name: &std::ffi::OsStr,
            expected_identity: super::FileIdentity,
        ) -> std::io::Result<()> {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let c_name = std::ffi::CString::new(name.as_bytes()).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child directory name contains NUL byte",
                )
            })?;
            let dir_fd = self.dir_file.as_raw_fd();
            let fd = unsafe {
                openat(
                    dir_fd,
                    c_name.as_ptr(),
                    O_NOFOLLOW_DARWIN | O_DIRECTORY_DARWIN | O_CLOEXEC_DARWIN,
                )
            };
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                if matches!(
                    err.raw_os_error(),
                    Some(ELOOP_DARWIN) | Some(ENOTDIR_DARWIN)
                ) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Refusing to rmdir symlink or non-directory child",
                    ));
                }
                return Err(err);
            }
            {
                let child_dir = unsafe { std::fs::File::from_raw_fd(fd) };
                let meta = child_dir.metadata()?;
                if !meta.file_type().is_dir()
                    || meta.dev() != expected_identity.volume_id
                    || meta.ino() != expected_identity.file_id_low
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Child directory identity drifted before unlinkat(AT_REMOVEDIR)",
                    ));
                }
            }
            // SAFETY: 锚定在已核验 dir_fd 上原子删除空目录
            if unsafe { unlinkat(dir_fd, c_name.as_ptr(), AT_REMOVEDIR_DARWIN) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        pub(crate) fn acquire_local_config_write_lock(
            &self,
            expected_config_identity: Option<super::FileIdentity>,
        ) -> Result<OsPinnedLocalConfigWriteLock, super::LocalConfigLockError> {
            use std::io::Read;
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let dir_fd = self.dir_file.as_raw_fd();
            // 1. 核验并读取基线 config（全流程使用非阻塞 O_NOFOLLOW|O_NONBLOCK，拒绝符号链接、FIFO 与多硬链接）
            let mut baseline_bytes: Option<Vec<u8>> = None;
            let mut baseline_identity: Option<super::FileIdentity> = None;
            let mut lock_mode: u32 = 0o644;
            match self.inspect_child_entry_nofollow("config") {
                Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)) => {
                    return Err(super::LocalConfigLockError::ConfigSymlink);
                }
                Ok(Some(super::PinnedChildEntryInfo::OtherFileType)) => {
                    return Err(super::LocalConfigLockError::ConfigNotRegular);
                }
                Ok(Some(super::PinnedChildEntryInfo::RegularFile(_))) => {
                    let Some(exp_id) = expected_config_identity else {
                        return Err(super::LocalConfigLockError::ConfigDrifted);
                    };
                    let opened = self
                        .open_child_regular_file_nofollow("config", false)
                        .map_err(super::LocalConfigLockError::Io)?;
                    let Some((info, mut file)) = opened else {
                        return Err(super::LocalConfigLockError::ConfigDrifted);
                    };
                    if info.nlink != 1 {
                        return Err(super::LocalConfigLockError::ConfigHardlinked);
                    }
                    if info.identity != exp_id {
                        return Err(super::LocalConfigLockError::ConfigDrifted);
                    }
                    if let Ok(meta) = file.metadata() {
                        lock_mode = meta.permissions().mode() & 0o777;
                    }
                    let mut buf = Vec::new();
                    file.read_to_end(&mut buf)
                        .map_err(super::LocalConfigLockError::Io)?;
                    baseline_bytes = Some(buf);
                    baseline_identity = Some(info.identity);
                }
                Ok(None) => {
                    if expected_config_identity.is_some() {
                        return Err(super::LocalConfigLockError::ConfigDrifted);
                    }
                }
                Err(err) => return Err(super::LocalConfigLockError::Io(err)),
            }

            // 2. 在已钉住 dir_fd 内原子独占创建 config.lock（O_WRONLY|O_CREAT|O_EXCL|O_NOFOLLOW|O_CLOEXEC|O_NONBLOCK）
            let c_lock = std::ffi::CString::new("config.lock").expect("static cstr");
            let lock_fd = unsafe {
                openat(
                    dir_fd,
                    c_lock.as_ptr(),
                    O_WRONLY_DARWIN
                        | O_CREAT_DARWIN
                        | O_EXCL_DARWIN
                        | O_NOFOLLOW_DARWIN
                        | O_CLOEXEC_DARWIN
                        | O_NONBLOCK_DARWIN,
                    lock_mode as std::ffi::c_uint,
                )
            };
            if lock_fd < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(EEXIST_DARWIN) {
                    return match self.inspect_child_entry_nofollow("config.lock") {
                        Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)) => {
                            Err(super::LocalConfigLockError::LockSymlink)
                        }
                        Ok(Some(super::PinnedChildEntryInfo::OtherFileType)) => {
                            Err(super::LocalConfigLockError::LockNotRegular)
                        }
                        _ => Err(super::LocalConfigLockError::AlreadyLocked),
                    };
                }
                return Err(super::LocalConfigLockError::Io(err));
            }
            let lock_file = unsafe { std::fs::File::from_raw_fd(lock_fd) };
            let lock_meta = lock_file
                .metadata()
                .map_err(super::LocalConfigLockError::Io)?;
            if !lock_meta.file_type().is_file() {
                return Err(super::LocalConfigLockError::LockNotRegular);
            }
            clear_fd_nonblock_darwin(lock_file.as_raw_fd())
                .map_err(super::LocalConfigLockError::Io)?;
            let lock_identity = super::FileIdentity {
                volume_id: lock_meta.dev(),
                file_id_high: 0,
                file_id_low: lock_meta.ino(),
            };
            let cloned_dir = self
                .dir_file
                .try_clone()
                .map_err(super::LocalConfigLockError::Io)?;
            Ok(OsPinnedLocalConfigWriteLock {
                dir_file: cloned_dir,
                dir_path: self.path.clone(),
                dir_identity: self.identity,
                baseline_bytes,
                baseline_identity,
                lock_file: Some(lock_file),
                lock_identity,
                committed: false,
            })
        }

        pub(crate) fn bind_command_cwd(
            &self,
            cmd: &mut std::process::Command,
        ) -> std::io::Result<()> {
            use std::os::unix::io::AsRawFd;
            use std::os::unix::process::CommandExt;

            let cloned_dir = self.dir_file.try_clone()?;
            // SAFETY: pre_exec 闭包仅调用 POSIX async-signal-safe 的 fchdir(2) 与 errno 读取；
            // cloned_dir 带有 O_CLOEXEC，exec 后由内核自动关闭，零描述符泄漏
            unsafe {
                cmd.pre_exec(move || {
                    if fchdir(cloned_dir.as_raw_fd()) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            Ok(())
        }

        pub(crate) fn bind_strict_identity_command_cwd(
            &self,
            cmd: &mut std::process::Command,
            expected_ancestors_and_dir: &[(std::path::PathBuf, super::FileIdentity)],
            expected_config_identity: Option<super::FileIdentity>,
        ) -> std::io::Result<()> {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};
            use std::os::unix::process::CommandExt;

            let cloned_dir = self.dir_file.try_clone()?;
            let mut ancestor_checks = Vec::with_capacity(expected_ancestors_and_dir.len());
            for (anc_path, anc_id) in expected_ancestors_and_dir {
                let c_path =
                    std::ffi::CString::new(anc_path.as_os_str().as_bytes()).map_err(|_| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "Ancestor path contains NUL byte",
                        )
                    })?;
                ancestor_checks.push((c_path, *anc_id));
            }
            let c_lock_name = std::ffi::CString::new("config.lock").expect("static cstr");
            let c_cfg_name = std::ffi::CString::new("config").expect("static cstr");

            // SAFETY: pre_exec 闭包内仅调用 async-signal-safe 的 fchdir / openat / fstat / close 系统调用，
            // 全部 CString 均在 fork 前完成分配，闭包内零堆分配、零锁。
            unsafe {
                cmd.pre_exec(move || {
                    let dir_fd = cloned_dir.as_raw_fd();
                    if fchdir(dir_fd) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    // 1. 紧邻 execve 前按非跟随 O_NOFOLLOW|O_DIRECTORY 复核全部祖先目录与目标目录节点身份
                    for (c_path, expected_id) in &ancestor_checks {
                        let fd = openat(
                            AT_FDCWD_DARWIN,
                            c_path.as_ptr(),
                            O_NOFOLLOW_DARWIN | O_DIRECTORY_DARWIN | O_CLOEXEC_DARWIN,
                        );
                        if fd < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        let dir_obj = std::fs::File::from_raw_fd(fd);
                        let meta = dir_obj.metadata()?;
                        if !meta.file_type().is_dir()
                            || meta.dev() != expected_id.volume_id
                            || meta.ino() != expected_id.file_id_low
                        {
                            return Err(std::io::Error::from_raw_os_error(EXDEV_DARWIN));
                        }
                    }
                    // 2. 紧邻 execve 前核对 config.lock 必须不存在（加 O_NONBLOCK 杜绝无写端 FIFO 卡死 pre_exec）
                    let lock_fd = openat(
                        dir_fd,
                        c_lock_name.as_ptr(),
                        O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
                    );
                    if lock_fd >= 0 {
                        let _lock_file = std::fs::File::from_raw_fd(lock_fd);
                        return Err(std::io::Error::from_raw_os_error(EEXIST_DARWIN));
                    }
                    let lock_err = std::io::Error::last_os_error();
                    if lock_err.raw_os_error() != Some(ENOENT_DARWIN) {
                        return Err(lock_err);
                    }
                    // 3. 紧邻 execve 前核对 config 节点身份、常规文件类型与单硬链接（O_NONBLOCK 永不阻塞 FIFO）
                    let cfg_fd = openat(
                        dir_fd,
                        c_cfg_name.as_ptr(),
                        O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
                    );
                    match expected_config_identity {
                        Some(exp_id) => {
                            if cfg_fd < 0 {
                                return Err(std::io::Error::last_os_error());
                            }
                            let cfg_file = std::fs::File::from_raw_fd(cfg_fd);
                            let meta = cfg_file.metadata()?;
                            if !meta.file_type().is_file()
                                || meta.nlink() != 1
                                || meta.dev() != exp_id.volume_id
                                || meta.ino() != exp_id.file_id_low
                            {
                                return Err(std::io::Error::from_raw_os_error(EXDEV_DARWIN));
                            }
                        }
                        None => {
                            if cfg_fd >= 0 {
                                let _cfg_file = std::fs::File::from_raw_fd(cfg_fd);
                                return Err(std::io::Error::from_raw_os_error(EEXIST_DARWIN));
                            }
                            let cfg_err = std::io::Error::last_os_error();
                            if cfg_err.raw_os_error() != Some(ENOENT_DARWIN) {
                                return Err(cfg_err);
                            }
                        }
                    }
                    Ok(())
                });
            }
            Ok(())
        }
    }

    /// macOS 钉住目录配置事务锁：通过 `renameatx_np(dir_fd, "config.lock", dir_fd, "config", RENAME_SWAP / RENAME_EXCL)`
    /// 在已钉住 `dir_fd` 上实现非跟随原子提交与换出旧节点全字节复核，任何窗口内漂移均立即原子换回。
    pub(crate) struct OsPinnedLocalConfigWriteLock {
        dir_file: std::fs::File,
        dir_path: std::path::PathBuf,
        dir_identity: super::FileIdentity,
        baseline_bytes: Option<Vec<u8>>,
        baseline_identity: Option<super::FileIdentity>,
        lock_file: Option<std::fs::File>,
        lock_identity: super::FileIdentity,
        committed: bool,
    }

    impl OsPinnedLocalConfigWriteLock {
        pub(crate) fn baseline_bytes(&self) -> Option<&[u8]> {
            self.baseline_bytes.as_deref()
        }

        pub(crate) fn baseline_identity(&self) -> Option<super::FileIdentity> {
            self.baseline_identity
        }

        pub(crate) fn lock_identity(&self) -> super::FileIdentity {
            self.lock_identity
        }

        pub(crate) fn write_staged_bytes(
            &mut self,
            new_bytes: &[u8],
        ) -> Result<(), super::LocalConfigLockError> {
            use std::io::{Seek, SeekFrom, Write};
            let lock_file = self
                .lock_file
                .as_mut()
                .ok_or(super::LocalConfigLockError::LockReplacedDuringWrite)?;
            lock_file
                .seek(SeekFrom::Start(0))
                .map_err(super::LocalConfigLockError::Io)?;
            lock_file
                .set_len(0)
                .map_err(super::LocalConfigLockError::Io)?;
            lock_file
                .write_all(new_bytes)
                .map_err(super::LocalConfigLockError::Io)?;
            lock_file
                .sync_all()
                .map_err(super::LocalConfigLockError::Io)?;
            Ok(())
        }

        fn temp_dir_view(&self) -> Result<OsPinnedDirectory, std::io::Error> {
            Ok(OsPinnedDirectory {
                dir_file: self.dir_file.try_clone()?,
                path: self.dir_path.clone(),
                identity: self.dir_identity,
            })
        }

        fn inspect_and_read_entry_exact(
            dir_view: &OsPinnedDirectory,
            name: &str,
        ) -> Result<Option<(super::RegularFileNoFollowInfo, Vec<u8>)>, super::LocalConfigLockError>
        {
            use std::io::Read;
            match dir_view.inspect_child_entry_nofollow(name) {
                Ok(None) => Ok(None),
                Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)) => {
                    Err(super::LocalConfigLockError::ConfigSymlink)
                }
                Ok(Some(super::PinnedChildEntryInfo::OtherFileType)) => {
                    Err(super::LocalConfigLockError::ConfigNotRegular)
                }
                Ok(Some(super::PinnedChildEntryInfo::RegularFile(_))) => {
                    let opened = dir_view
                        .open_child_regular_file_nofollow(name, false)
                        .map_err(super::LocalConfigLockError::Io)?;
                    let Some((info, mut file)) = opened else {
                        return Ok(None);
                    };
                    let mut buf = Vec::new();
                    file.read_to_end(&mut buf)
                        .map_err(super::LocalConfigLockError::Io)?;
                    Ok(Some((info, buf)))
                }
                Err(err) => Err(super::LocalConfigLockError::Io(err)),
            }
        }

        fn cleanup_owned_lock_file(&mut self) {
            use std::os::unix::io::AsRawFd;
            drop(self.lock_file.take());
            let Ok(dir_view) = self.temp_dir_view() else {
                return;
            };
            if let Ok(Some(super::PinnedChildEntryInfo::RegularFile(info))) =
                dir_view.inspect_child_entry_nofollow("config.lock")
            {
                if info.identity == self.lock_identity && info.nlink == 1 {
                    let c_lock = std::ffi::CString::new("config.lock").expect("static cstr");
                    let _ = unsafe { unlinkat(self.dir_file.as_raw_fd(), c_lock.as_ptr(), 0) };
                }
            }
        }

        pub(crate) fn commit<F>(
            mut self,
            verify_target: F,
        ) -> Result<super::FileIdentity, super::LocalConfigLockError>
        where
            F: Fn() -> Result<(), String>,
        {
            use std::os::unix::io::AsRawFd;

            // 1. 提交前复核目录路径链与目标仓库身份未漂移
            verify_target().map_err(super::LocalConfigLockError::TargetDrifted)?;
            let dir_view = self
                .temp_dir_view()
                .map_err(super::LocalConfigLockError::Io)?;

            // 2. 复核 config.lock 仍是本次独占创建的节点且单硬链接（若已被外部替换，绝不删除外来锁）
            match dir_view.inspect_child_entry_nofollow("config.lock") {
                Ok(Some(super::PinnedChildEntryInfo::RegularFile(info)))
                    if info.identity == self.lock_identity && info.nlink == 1 => {}
                Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)) => {
                    self.committed = true;
                    return Err(super::LocalConfigLockError::LockSymlink);
                }
                _ => {
                    self.committed = true;
                    return Err(super::LocalConfigLockError::LockReplacedDuringWrite);
                }
            }

            // 3. 复核提交临界点 config 的完整身份、单硬链接与逐字节内容
            match (
                Self::inspect_and_read_entry_exact(&dir_view, "config")?,
                self.baseline_identity,
                self.baseline_bytes.as_deref(),
            ) {
                (Some((info, bytes)), Some(exp_id), Some(exp_bytes)) => {
                    if info.nlink != 1 {
                        return Err(super::LocalConfigLockError::ConfigHardlinked);
                    }
                    if info.identity != exp_id || bytes.as_slice() != exp_bytes {
                        return Err(super::LocalConfigLockError::ConfigDrifted);
                    }
                }
                (None, None, None) => {}
                _ => return Err(super::LocalConfigLockError::ConfigDrifted),
            }

            // 关闭已刷盘锁句柄并准备原子交换
            drop(self.lock_file.take());
            let dir_fd = self.dir_file.as_raw_fd();
            let c_lock = std::ffi::CString::new("config.lock").expect("static cstr");
            let c_cfg = std::ffi::CString::new("config").expect("static cstr");

            if let (Some(exp_id), Some(exp_bytes)) =
                (self.baseline_identity, self.baseline_bytes.as_deref())
            {
                // SAFETY: 均在已钉住的同一 dir_fd 内原子交换目录项，绝不跟随符号链接
                let rc = unsafe {
                    renameatx_np(
                        dir_fd,
                        c_lock.as_ptr(),
                        dir_fd,
                        c_cfg.as_ptr(),
                        RENAME_SWAP_DARWIN,
                    )
                };
                if rc != 0 {
                    let err = std::io::Error::last_os_error();
                    return match err.raw_os_error() {
                        Some(ENOTSUP_DARWIN) | Some(ENOSYS_DARWIN) | Some(EINVAL_DARWIN) => Err(
                            super::LocalConfigLockError::AtomicCommitUnsupported(err.to_string()),
                        ),
                        Some(ENOENT_DARWIN) => Err(super::LocalConfigLockError::ConfigDrifted),
                        _ => Err(super::LocalConfigLockError::Io(err)),
                    };
                }

                // 交换后立即核验被换到 "config.lock" 位置的旧条目仍精确等于预期基线，且目录链未在纳秒窗内漂移
                let swapped_check = Self::inspect_and_read_entry_exact(&dir_view, "config.lock")
                    .and_then(|entry| match entry {
                        Some((info, bytes)) => {
                            if info.nlink != 1 {
                                Err(super::LocalConfigLockError::ConfigHardlinked)
                            } else if info.identity != exp_id || bytes.as_slice() != exp_bytes {
                                Err(super::LocalConfigLockError::ConfigDrifted)
                            } else {
                                Ok(())
                            }
                        }
                        None => Err(super::LocalConfigLockError::ConfigDrifted),
                    })
                    .and_then(|()| {
                        verify_target().map_err(super::LocalConfigLockError::TargetDrifted)
                    });

                if let Err(post_err) = swapped_check {
                    // 极窄窗口内发现漂移/符号链接/目录搬移：立即原子换回原状，再由 Drop 清理自有 config.lock
                    let _ = unsafe {
                        renameatx_np(
                            dir_fd,
                            c_lock.as_ptr(),
                            dir_fd,
                            c_cfg.as_ptr(),
                            RENAME_SWAP_DARWIN,
                        )
                    };
                    return Err(post_err);
                }

                // 换出旧基线验证无误：移除旧条目并落盘目录元数据
                let _ = unsafe { unlinkat(dir_fd, c_lock.as_ptr(), 0) };
                let _ = self.dir_file.sync_all();
                self.committed = true;
                Ok(self.lock_identity)
            } else {
                // 基线不存在：使用 RENAME_EXCL 原子无覆盖创建 config
                let rc = unsafe {
                    renameatx_np(dir_fd, c_lock.as_ptr(), dir_fd, c_cfg.as_ptr(), RENAME_EXCL)
                };
                if rc != 0 {
                    let err = std::io::Error::last_os_error();
                    return match err.raw_os_error() {
                        Some(ENOTSUP_DARWIN) | Some(ENOSYS_DARWIN) | Some(EINVAL_DARWIN) => Err(
                            super::LocalConfigLockError::AtomicCommitUnsupported(err.to_string()),
                        ),
                        Some(EEXIST_DARWIN) => {
                            match dir_view.inspect_child_entry_nofollow("config") {
                                Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)) => {
                                    Err(super::LocalConfigLockError::ConfigSymlink)
                                }
                                Ok(Some(super::PinnedChildEntryInfo::OtherFileType)) => {
                                    Err(super::LocalConfigLockError::ConfigNotRegular)
                                }
                                _ => Err(super::LocalConfigLockError::ConfigDrifted),
                            }
                        }
                        _ => Err(super::LocalConfigLockError::Io(err)),
                    };
                }
                if let Err(drift_msg) = verify_target() {
                    // 若目录在纳秒窗内已搬移，撤销刚写入的新 config
                    if let Ok(Some(super::PinnedChildEntryInfo::RegularFile(info))) =
                        dir_view.inspect_child_entry_nofollow("config")
                    {
                        if info.identity == self.lock_identity && info.nlink == 1 {
                            let _ = unsafe { unlinkat(dir_fd, c_cfg.as_ptr(), 0) };
                        }
                    }
                    self.committed = true;
                    return Err(super::LocalConfigLockError::TargetDrifted(drift_msg));
                }
                let _ = self.dir_file.sync_all();
                self.committed = true;
                Ok(self.lock_identity)
            }
        }

        pub(crate) fn abort(mut self) {
            self.cleanup_owned_lock_file();
            self.committed = true;
        }
    }

    impl Drop for OsPinnedLocalConfigWriteLock {
        fn drop(&mut self) {
            if !self.committed {
                self.cleanup_owned_lock_file();
            }
        }
    }

    /// 以 `O_NOFOLLOW | O_DIRECTORY` 原子打开常规目录描述符并核验与路径节点身份一致
    pub(crate) fn open_pinned_directory_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<OsPinnedDirectory> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

        let meta_before = std::fs::symlink_metadata(path)?;
        if meta_before.file_type().is_symlink() || !meta_before.file_type().is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Expected a regular non-symlink directory",
            ));
        }
        let dir_file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW_DARWIN | O_DIRECTORY_DARWIN)
            .open(path)?;
        let fd_meta = dir_file.metadata()?;
        if !fd_meta.file_type().is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Opened descriptor is not a directory",
            ));
        }
        let fd_id = super::FileIdentity {
            volume_id: fd_meta.dev(),
            file_id_high: 0,
            file_id_low: fd_meta.ino(),
        };
        if fd_id.volume_id != meta_before.dev() || fd_id.file_id_low != meta_before.ino() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Directory identity changed between lstat and open(O_NOFOLLOW|O_DIRECTORY)",
            ));
        }
        let meta_after = std::fs::symlink_metadata(path)?;
        if meta_after.file_type().is_symlink()
            || !meta_after.file_type().is_dir()
            || meta_after.dev() != fd_id.volume_id
            || meta_after.ino() != fd_id.file_id_low
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Directory path drifted or became symlink during pinning",
            ));
        }
        Ok(OsPinnedDirectory {
            dir_file,
            path: path.to_path_buf(),
            identity: fd_id,
        })
    }

    /// 通过 macOS 原生 `renamex_np(..., RENAME_EXCL)` 执行原子无覆盖目录交付（目标存在哪怕为空目录亦原子失败，绝不回退 `fs::rename`）
    pub(crate) fn rename_dir_no_replace(
        from: &std::path::Path,
        to: &std::path::Path,
    ) -> std::io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        if from.as_os_str().is_empty() || to.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "原子无覆盖目录重命名的源路径与目标路径不能为空",
            ));
        }
        let c_from = std::ffi::CString::new(from.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "源路径包含非法 NUL 字节")
        })?;
        let c_to = std::ffi::CString::new(to.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "目标路径包含非法 NUL 字节",
            )
        })?;
        // SAFETY: c_from 与 c_to 均为 NUL 结尾的有效 C 字符串，RENAME_EXCL 保证内核级原子无覆盖语义
        let rc = unsafe { renamex_np(c_from.as_ptr(), c_to.as_ptr(), RENAME_EXCL) };
        if rc == 0 {
            if let Some(parent) = to.parent() {
                if let Ok(dir) = std::fs::File::open(parent) {
                    let _ = dir.sync_all();
                }
            }
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    /// 通过 macOS `pathconf(_PC_CASE_SENSITIVE)` 探测目标目录所在卷的实际大小写敏感性（异常时降级只读节点比对）
    pub(crate) fn is_dir_case_sensitive(dir: &std::path::Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c_path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) {
            // SAFETY: c_path 为有效 NUL 结尾路径，PC_CASE_SENSITIVE (=11) 为 Darwin 标准常量
            let rc = unsafe { pathconf(c_path.as_ptr(), PC_CASE_SENSITIVE) };
            if rc == 1 {
                return true;
            }
            if rc == 0 {
                return false;
            }
        }
        super::probe_dir_case_sensitivity_readonly(dir, false)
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
    const SC_CLK_TCK: std::ffi::c_int = 2;
    const AT_FDCWD: std::ffi::c_int = -100;
    const AT_REMOVEDIR_LINUX: std::ffi::c_int = 0x200;
    const RENAME_NOREPLACE: std::ffi::c_uint = 1;
    const RENAME_EXCHANGE_LINUX: std::ffi::c_uint = 2;
    const ENOENT_LINUX: i32 = 2;
    const EEXIST_LINUX: i32 = 17;
    const EXDEV_LINUX: i32 = 18;
    const ENOTDIR_LINUX: i32 = 20;
    const EISDIR_LINUX: i32 = 21;
    const EINVAL: i32 = 22;
    const ENOSYS: i32 = 38;
    const ELOOP_LINUX: i32 = 40;
    const EOPNOTSUPP: i32 = 95;
    const O_WRONLY_LINUX: std::ffi::c_int = 0o1;
    const O_CREAT_LINUX: std::ffi::c_int = 0o0100;
    const O_EXCL_LINUX: std::ffi::c_int = 0o0200;
    const O_NONBLOCK_LINUX: std::ffi::c_int = 0o4000;
    const O_CLOEXEC_LINUX: std::ffi::c_int = 0o200_0000;
    const F_GETFL_LINUX: std::ffi::c_int = 3;
    const F_SETFL_LINUX: std::ffi::c_int = 4;

    /// 运行时依据 `std::env::consts::ARCH` 返回 Linux 内核冻结 ABI 常量 `(O_DIRECTORY, O_NOFOLLOW)`（零新增平台 `#[cfg]`）
    fn linux_open_dir_nofollow_flags() -> (std::ffi::c_int, std::ffi::c_int) {
        match std::env::consts::ARCH {
            "aarch64" | "arm" | "powerpc" | "powerpc64" => (0o004_0000, 0o010_0000),
            _ => (0o020_0000, 0o040_0000),
        }
    }

    extern "C" {
        fn access(path: *const std::ffi::c_char, mode: std::ffi::c_int) -> std::ffi::c_int;
        fn kill(pid: std::ffi::c_int, sig: std::ffi::c_int) -> std::ffi::c_int;
        fn getpgrp() -> std::ffi::c_int;
        fn getpgid(pid: std::ffi::c_int) -> std::ffi::c_int;
        fn geteuid() -> u32;
        fn sysconf(name: std::ffi::c_int) -> std::ffi::c_long;
        fn renameat2(
            olddirfd: std::ffi::c_int,
            oldpath: *const std::ffi::c_char,
            newdirfd: std::ffi::c_int,
            newpath: *const std::ffi::c_char,
            flags: std::ffi::c_uint,
        ) -> std::ffi::c_int;
        fn fchdir(fd: std::ffi::c_int) -> std::ffi::c_int;
        fn openat(
            dirfd: std::ffi::c_int,
            pathname: *const std::ffi::c_char,
            flags: std::ffi::c_int,
            ...
        ) -> std::ffi::c_int;
        fn fcntl(fd: std::ffi::c_int, cmd: std::ffi::c_int, ...) -> std::ffi::c_int;
        fn unlinkat(
            dirfd: std::ffi::c_int,
            pathname: *const std::ffi::c_char,
            flags: std::ffi::c_int,
        ) -> std::ffi::c_int;
    }

    fn clear_fd_nonblock_linux(fd: std::ffi::c_int) -> std::io::Result<()> {
        let flags = unsafe { fcntl(fd, F_GETFL_LINUX) };
        if flags < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (flags & O_NONBLOCK_LINUX) != 0 {
            let cleared = flags & !O_NONBLOCK_LINUX;
            if unsafe { fcntl(fd, F_SETFL_LINUX, cleared) } < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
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

    fn read_process_start_time(pid: u32) -> Option<super::ProcessStartTime> {
        if pid == 0 {
            return None;
        }
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let starttime = super::parse_linux_proc_stat_starttime(&stat)?;
        Some(super::ProcessStartTime::LinuxJiffies(starttime))
    }

    fn current_wall_start_time() -> Option<super::ProcessStartTime> {
        let ticks_per_sec = unsafe { sysconf(SC_CLK_TCK) };
        let clk_tck = u64::try_from(ticks_per_sec).ok()?;
        if clk_tck == 0 {
            return None;
        }
        let uptime = std::fs::read_to_string("/proc/uptime").ok()?;
        let jiffies = super::parse_linux_uptime_to_jiffies(&uptime, clk_tck)?;
        Some(super::ProcessStartTime::LinuxJiffies(jiffies))
    }

    pub(super) fn sample_reap_bound() -> Option<super::ProcessStartTime> {
        current_wall_start_time()
    }

    fn query_process_identity_state(
        pid: u32,
        recorded_start: Option<super::ProcessStartTime>,
    ) -> super::ProcessIdentityState {
        let initial_alive = probe_pid_alive(pid).map_err(|_| ());
        if initial_alive != Ok(true) {
            return super::classify_process_identity_state(initial_alive, recorded_start, None);
        }
        if let Some(current_start) = read_process_start_time(pid) {
            return super::classify_process_identity_state(
                Ok(true),
                recorded_start,
                Some(current_start),
            );
        }
        // 读取启动时间失败后复查内核存活态：仅当内核明确返回 ESRCH（Ok(false)）才判定 DefinitelyExited；
        // 进程仍存活或探活出错一律保留为 Unverifiable，严禁折叠为已退出。
        let recheck_alive = probe_pid_alive(pid).map_err(|_| ());
        super::classify_process_identity_state(recheck_alive, recorded_start, None)
    }

    fn scan_proc_environ_pids(
        rows: &[super::PsTreeRow],
        root_start: super::ProcessStartTime,
        token: &super::ProcessTreeToken,
        self_pid: u32,
        own_pgid: Option<u32>,
    ) -> (
        Vec<u32>,
        std::collections::HashMap<u32, super::ProcessStartTime>,
    ) {
        let has_token = !token.tree_id.is_empty() && !token.nonce.is_empty();
        let mut matched = Vec::new();
        let mut discovered_starts = std::collections::HashMap::new();
        for &row in rows {
            if row.pid <= 1 || row.pid == self_pid || own_pgid == Some(row.pgid) {
                continue;
            }
            let Some(cand_start) = read_process_start_time(row.pid) else {
                continue;
            };
            // 冻结首次发现候选时读取的 cand_start，禁止在后续过滤阶段丢弃并重读覆盖身份基线；
            // 即使早于根进程也先记录基线，避免后续 ppid/pgid 候选因缺失基线被误判为 Unverifiable
            discovered_starts.insert(row.pid, cand_start);
            if !cand_start.is_not_older_than_root(root_start) {
                continue;
            }
            if !has_token {
                continue;
            }
            let Ok(env_bytes) = std::fs::read(format!("/proc/{}/environ", row.pid)) else {
                continue;
            };
            if super::parse_proc_environ_has_tree_tokens(&env_bytes, &token.tree_id, &token.nonce)
                && read_process_start_time(row.pid) == Some(cand_start)
            {
                matched.push(row.pid);
            }
        }
        (matched, discovered_starts)
    }

    fn snapshot_ps_tree_rows(
        timeout: std::time::Duration,
    ) -> std::io::Result<Vec<super::PsTreeRow>> {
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
        Ok(super::parse_ps_tree_output(&tree_out.stdout))
    }

    fn snapshot_descendants_with_identity(
        root_pid: u32,
        root_identity: super::ProcessIdentityState,
        root_start_bound: Option<super::ProcessStartTime>,
        token: &super::ProcessTreeToken,
        timeout: std::time::Duration,
    ) -> std::io::Result<Vec<(u32, super::ProcessStartTime)>> {
        let Some(root_start) = root_start_bound else {
            return Ok(Vec::new());
        };
        let rows = snapshot_ps_tree_rows(timeout)?;
        let self_pid = std::process::id();
        let own_pgid = current_pgrp();
        let (env_pids, discovered_starts) =
            scan_proc_environ_pids(&rows, root_start, token, self_pid, own_pgid);

        let candidates = super::compute_posix_descendants(
            &rows,
            &env_pids,
            root_pid,
            root_identity,
            self_pid,
            own_pgid,
        );
        let mut filtered = Vec::with_capacity(candidates.len());
        for pid in candidates {
            if pid <= 1 || pid == self_pid {
                continue;
            }
            let Some(pg) = getpgid_checked(pid) else {
                continue;
            };
            if own_pgid == Some(pg) {
                continue;
            }
            let first_start = discovered_starts.get(&pid).copied();
            let (probe_alive, current_start) = match read_process_start_time(pid) {
                Some(ts) => (Ok(true), Some(ts)),
                None => match probe_pid_alive(pid) {
                    Ok(false) => (Ok(false), None),
                    Ok(true) => (Ok(true), None),
                    Err(err) => return Err(err),
                },
            };
            match super::verify_candidate_descendant_identity(
                first_start,
                probe_alive,
                current_start,
                root_start,
            ) {
                super::CandidateIdentityCheck::Keep(baseline_start) => {
                    filtered.push((pid, baseline_start));
                }
                super::CandidateIdentityCheck::Skip => continue,
                super::CandidateIdentityCheck::Unverifiable => {
                    return Err(std::io::Error::other(format!(
                        "unable to verify candidate descendant process pid {pid} identity"
                    )));
                }
            }
        }
        Ok(filtered)
    }

    /// 仅在尚未锁定回收上界时单调写入一次，严禁以更晚时刻覆盖或放宽上界
    fn record_reap_bound_once(
        slot: &std::sync::Arc<std::sync::Mutex<Option<super::ProcessStartTime>>>,
        bound: Option<super::ProcessStartTime>,
    ) {
        let Some(ts) = bound else {
            return;
        };
        let mut guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_none() {
            *guard = Some(ts);
        }
    }

    #[allow(dead_code)]
    pub(crate) struct OsSupervisedStdChild {
        child: std::process::Child,
        stdout: Option<std::fs::File>,
        stderr: Option<std::fs::File>,
        reap_bound: std::sync::Arc<std::sync::Mutex<Option<super::ProcessStartTime>>>,
    }

    #[allow(dead_code)]
    pub(crate) fn spawn_supervised_std(
        mut cmd: std::process::Command,
        token: super::ProcessTreeToken,
    ) -> std::io::Result<(OsSupervisedStdChild, OsProcessTreeState)> {
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn()?;
        let mut state = OsProcessTreeState::new(token);
        state.attach_pid(child.id());
        let reap_bound = state.reap_bound_handle();
        let stdout = child
            .stdout
            .take()
            .map(|s| std::fs::File::from(std::os::unix::io::OwnedFd::from(s)));
        let stderr = child
            .stderr
            .take()
            .map(|s| std::fs::File::from(std::os::unix::io::OwnedFd::from(s)));
        Ok((
            OsSupervisedStdChild {
                child,
                stdout,
                stderr,
                reap_bound,
            },
            state,
        ))
    }

    #[allow(dead_code)]
    impl OsSupervisedStdChild {
        pub(crate) fn id(&self) -> u32 {
            self.child.id()
        }

        pub(crate) fn take_stdout(&mut self) -> Option<std::fs::File> {
            self.stdout.take()
        }

        pub(crate) fn take_stderr(&mut self) -> Option<std::fs::File> {
            self.stderr.take()
        }

        pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            // 先于内核 waitpid 采样回收上界，确保记录时刻严格 <= 实际内核回收时刻
            let pre_reap_bound = current_wall_start_time();
            let result = self.child.try_wait()?;
            if result.is_some() {
                record_reap_bound_once(&self.reap_bound, pre_reap_bound);
            }
            Ok(result)
        }

        pub(crate) fn kill(&mut self) -> std::io::Result<()> {
            self.child.kill()
        }
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    pub(crate) struct OsSupervisedAsyncChild {
        child: tokio::process::Child,
        reap_bound: std::sync::Arc<std::sync::Mutex<Option<super::ProcessStartTime>>>,
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    pub(crate) fn spawn_supervised_async(
        cmd: std::process::Command,
        token: super::ProcessTreeToken,
    ) -> std::io::Result<(OsSupervisedAsyncChild, OsProcessTreeState)> {
        let mut tokio_cmd = tokio::process::Command::from(cmd);
        tokio_cmd
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let child = tokio_cmd.spawn()?;
        let mut state = OsProcessTreeState::new(token);
        if let Some(pid) = child.id() {
            state.attach_pid(pid);
        }
        let reap_bound = state.reap_bound_handle();
        Ok((OsSupervisedAsyncChild { child, reap_bound }, state))
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    impl OsSupervisedAsyncChild {
        pub(crate) fn id(&self) -> Option<u32> {
            self.child.id()
        }

        pub(crate) fn spawn_stdout_reader(
            &mut self,
            sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
            let stream = self.child.stdout.take()?;
            Some(tokio::spawn(super::read_tokio_stream_into(
                stream,
                sink,
                monitor.stdout_flag(),
                monitor.stdout_failed_flag(),
            )))
        }

        pub(crate) fn spawn_stderr_reader(
            &mut self,
            sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
            let stream = self.child.stderr.take()?;
            Some(tokio::spawn(super::read_tokio_stream_into(
                stream,
                sink,
                monitor.stderr_flag(),
                monitor.stderr_failed_flag(),
            )))
        }

        pub(crate) fn spawn_stdout_consumer<F>(
            &mut self,
            on_chunk: F,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
        where
            F: FnMut(&[u8]) + Send + 'static,
        {
            let stream = self.child.stdout.take()?;
            Some(tokio::spawn(super::read_tokio_stream_with_consumer(
                stream,
                on_chunk,
                monitor.stdout_flag(),
                monitor.stdout_failed_flag(),
            )))
        }

        pub(crate) fn spawn_stderr_consumer<F>(
            &mut self,
            on_chunk: F,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
        where
            F: FnMut(&[u8]) + Send + 'static,
        {
            let stream = self.child.stderr.take()?;
            Some(tokio::spawn(super::read_tokio_stream_with_consumer(
                stream,
                on_chunk,
                monitor.stderr_flag(),
                monitor.stderr_failed_flag(),
            )))
        }

        pub(crate) async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
            // 每次 poll 实际调用 waitpid(WNOHANG) 前采样上界：Pending 时丢弃（不锁死早退时间戳），
            // 仅在真正回收子进程的同一次 poll 中写入，保证严格 <= 内核回收时刻且覆盖等待期间派生的合法孤儿
            let reap_bound = &self.reap_bound;
            let mut wait_fut = std::pin::pin!(self.child.wait());
            std::future::poll_fn(|cx| {
                let pre_reap_bound = current_wall_start_time();
                match std::future::Future::poll(wait_fut.as_mut(), cx) {
                    std::task::Poll::Ready(Ok(status)) => {
                        record_reap_bound_once(reap_bound, pre_reap_bound);
                        std::task::Poll::Ready(Ok(status))
                    }
                    other => other,
                }
            })
            .await
        }

        pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            let pre_reap_bound = current_wall_start_time();
            let result = self.child.try_wait()?;
            if result.is_some() {
                record_reap_bound_once(&self.reap_bound, pre_reap_bound);
            }
            Ok(result)
        }

        pub(crate) fn start_kill(&mut self) -> std::io::Result<()> {
            self.child.start_kill()
        }
    }

    pub(crate) struct OsProcessTreeState {
        root_pid: Option<u32>,
        root_start_time: Option<super::ProcessStartTime>,
        fallback_root_start_time: Option<super::ProcessStartTime>,
        last_matched_wall: Option<super::ProcessStartTime>,
        reap_bound: std::sync::Arc<std::sync::Mutex<Option<super::ProcessStartTime>>>,
        token: super::ProcessTreeToken,
        tracked_pids: std::collections::BTreeMap<u32, super::ProcessStartTime>,
    }

    impl OsProcessTreeState {
        pub(crate) fn new(token: super::ProcessTreeToken) -> Self {
            Self {
                root_pid: None,
                root_start_time: None,
                fallback_root_start_time: read_process_start_time(std::process::id()),
                last_matched_wall: None,
                reap_bound: std::sync::Arc::new(std::sync::Mutex::new(None)),
                token,
                tracked_pids: std::collections::BTreeMap::new(),
            }
        }

        #[allow(dead_code)]
        fn reap_bound_handle(
            &self,
        ) -> std::sync::Arc<std::sync::Mutex<Option<super::ProcessStartTime>>> {
            std::sync::Arc::clone(&self.reap_bound)
        }

        fn current_reap_bound(&self) -> Option<super::ProcessStartTime> {
            *self
                .reap_bound
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        pub(crate) fn root_pid(&self) -> Option<u32> {
            self.root_pid
        }

        pub(crate) fn attach_pid(&mut self, pid: u32) {
            self.root_pid = Some(pid);
            self.root_start_time = read_process_start_time(pid);
            self.last_matched_wall = None;
            let mut guard = self
                .reap_bound
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = None;
        }

        /// 在根进程提前退出/回收瞬间单调锁定回收时刻上界（首次写入后永不放宽）
        pub(crate) fn record_root_exited_early(&mut self) {
            record_reap_bound_once(&self.reap_bound, current_wall_start_time());
        }

        /// 使用回收前采样的精确上界单调锁定回收时刻（严格不晚于内核回收时刻，首次写入后永不放宽）
        pub(super) fn record_root_exited_early_with_bound(
            &mut self,
            bound: Option<super::ProcessStartTime>,
        ) {
            record_reap_bound_once(&self.reap_bound, bound);
        }

        #[allow(dead_code)]
        pub(crate) fn has_reap_bound(&self) -> bool {
            self.current_reap_bound().is_some()
        }

        #[allow(dead_code)]
        pub(super) fn recorded_reap_bound(&self) -> Option<super::ProcessStartTime> {
            self.current_reap_bound()
        }

        #[allow(dead_code)]
        pub(crate) fn has_root_start_time(&self) -> bool {
            self.root_start_time.is_some()
        }

        fn effective_root_start_bound(&self) -> Option<super::ProcessStartTime> {
            self.root_start_time.or(self.fallback_root_start_time)
        }

        /// 查询根进程四态身份并在严格受控条件下单调锁定回收时刻上界：
        /// - 一旦 `root_exited_early == true` 或已有更早回收上界，绝不以当前墙钟放宽上界；
        /// - 严禁在观测到 `DefinitelyExited | Changed` 后再采样当前墙钟，仅使用回收前已实证 `Matched` 时的采样上界。
        fn query_root_identity_and_maybe_record_reap_bound(
            &mut self,
            root_pid: u32,
            root_exited_early: bool,
            root_observed_matched: &mut bool,
            pre_reap_wall_candidate: Option<super::ProcessStartTime>,
        ) -> super::ProcessIdentityState {
            let before_probe_wall = if !root_exited_early {
                current_wall_start_time()
            } else {
                None
            };
            let state = query_process_identity_state(root_pid, self.root_start_time);
            if !root_exited_early && state == super::ProcessIdentityState::Matched {
                *root_observed_matched = true;
                if before_probe_wall.is_some() {
                    self.last_matched_wall = before_probe_wall;
                }
            }
            let recorded = self.current_reap_bound();
            let candidate = if recorded.is_none()
                && !root_exited_early
                && *root_observed_matched
                && matches!(
                    state,
                    super::ProcessIdentityState::DefinitelyExited
                        | super::ProcessIdentityState::Changed
                ) {
                pre_reap_wall_candidate.or(self.last_matched_wall)
            } else {
                None
            };
            let resolved = super::resolve_effective_reap_wall_bound(
                recorded,
                root_exited_early,
                *root_observed_matched,
                state,
                candidate,
            );
            if recorded.is_none() && resolved.is_some() {
                record_reap_bound_once(&self.reap_bound, resolved);
            }
            state
        }

        /// 在不放宽既有回收上界的前提下先采样回收前时间上界、再执行 `try_reap` 并返回当前根进程四态身份
        fn reap_and_query_root_identity<F: FnMut()>(
            &mut self,
            root_pid: u32,
            root_exited_early: bool,
            root_observed_matched: &mut bool,
            try_reap: &mut F,
        ) -> super::ProcessIdentityState {
            let mut pre_reap_wall = None;
            if !root_exited_early {
                let before_probe_wall = current_wall_start_time();
                if query_process_identity_state(root_pid, self.root_start_time)
                    == super::ProcessIdentityState::Matched
                {
                    *root_observed_matched = true;
                    // 仅在实证根进程尚未被回收的瞬间先采样上界再执行 try_reap()，
                    // 确保记录上界严格 <= 实际内核回收时刻，不受回收后调度延迟影响。
                    let sampled = current_wall_start_time().or(before_probe_wall);
                    if sampled.is_some() {
                        self.last_matched_wall = sampled;
                    }
                    pre_reap_wall = sampled;
                }
            }
            try_reap();
            self.query_root_identity_and_maybe_record_reap_bound(
                root_pid,
                root_exited_early,
                root_observed_matched,
                pre_reap_wall,
            )
        }

        pub(crate) fn snapshot_descendants(&self) -> std::io::Result<Vec<u32>> {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                return Ok(Vec::new());
            };
            let root_identity = query_process_identity_state(pid, self.root_start_time);
            snapshot_descendants_with_identity(
                pid,
                root_identity,
                self.effective_root_start_bound(),
                &self.token,
                std::time::Duration::from_millis(200),
            )
            .map(|items| items.into_iter().map(|(desc, _)| desc).collect())
        }

        fn signal_tree(
            &mut self,
            root_pid: u32,
            sig: std::ffi::c_int,
            root_exited_early: bool,
            root_observed_matched: &mut bool,
        ) -> std::io::Result<()> {
            let self_pid = std::process::id();
            let own_pgid = current_pgrp();
            let mut first_err: Option<std::io::Error> = None;

            let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                root_pid,
                root_exited_early,
                root_observed_matched,
                None,
            );
            if super::should_signal_root_pgid(root_pid, root_pid, self_pid, own_pgid, root_identity)
            {
                if let Err(err) = send_signal_pgid(root_pid, sig) {
                    first_err = Some(err);
                }
            }

            // 脱组后代严禁发送进程组信号；发送信号前必须二次核验 `(pid, cand_start)` 未漂移；
            // `Unverifiable` 严禁发信号且保留追踪以阻止后续误报 ConfirmedExited。
            let targets: Vec<(u32, super::ProcessStartTime)> =
                self.tracked_pids.iter().map(|(&p, &s)| (p, s)).collect();
            let mut stale_pids = Vec::new();
            for (desc, recorded_start) in targets {
                if desc <= 1 || desc == self_pid {
                    stale_pids.push(desc);
                    continue;
                }
                let identity = query_process_identity_state(desc, Some(recorded_start));
                match super::decide_tracked_target_action(identity) {
                    super::TrackedTargetDecision::SignalAndKeep => {
                        let Some(pgid) = getpgid_checked(desc) else {
                            continue;
                        };
                        if own_pgid == Some(pgid) {
                            stale_pids.push(desc);
                            continue;
                        }
                        let recheck_identity =
                            query_process_identity_state(desc, Some(recorded_start));
                        match super::decide_tracked_target_action(recheck_identity) {
                            super::TrackedTargetDecision::SignalAndKeep => {
                                if let Err(err) = send_signal_pid(desc, sig) {
                                    if first_err.is_none() {
                                        first_err = Some(err);
                                    }
                                }
                            }
                            super::TrackedTargetDecision::RemoveWithoutSignal => {
                                stale_pids.push(desc);
                            }
                            super::TrackedTargetDecision::KeepWithoutSignalUnverifiable => {}
                        }
                    }
                    super::TrackedTargetDecision::RemoveWithoutSignal => {
                        stale_pids.push(desc);
                    }
                    super::TrackedTargetDecision::KeepWithoutSignalUnverifiable => {}
                }
            }
            for stale in stale_pids {
                self.tracked_pids.remove(&stale);
            }

            match first_err {
                Some(err) => Err(err),
                None => Ok(()),
            }
        }

        fn check_all_targets_exited(
            &mut self,
            root_pid: u32,
            root_exited_early: bool,
            root_observed_matched: &mut bool,
            last_probe_err: &mut Option<String>,
        ) -> bool {
            let self_pid = std::process::id();
            let own_pgid = current_pgrp();
            let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                root_pid,
                root_exited_early,
                root_observed_matched,
                None,
            );
            let pgid_alive = match super::evaluate_root_pgid_exit_state(
                root_pid,
                self_pid,
                own_pgid,
                root_identity,
                || probe_pgid_alive(root_pid).map_err(|err| err.to_string()),
            ) {
                super::RootPgidExitCheck::Exited => false,
                super::RootPgidExitCheck::StillAliveOwned => true,
                super::RootPgidExitCheck::Unconfirmed(detail) => {
                    *last_probe_err = Some(detail);
                    true
                }
            };
            let mut still_alive = std::collections::BTreeMap::new();
            for (&desc, &recorded_start) in &self.tracked_pids {
                let identity = query_process_identity_state(desc, Some(recorded_start));
                match super::decide_tracked_target_action(identity) {
                    super::TrackedTargetDecision::SignalAndKeep => {
                        still_alive.insert(desc, recorded_start);
                    }
                    super::TrackedTargetDecision::RemoveWithoutSignal => {}
                    super::TrackedTargetDecision::KeepWithoutSignalUnverifiable => {
                        *last_probe_err = Some(format!(
                            "unable to verify descendant process pid {desc} identity"
                        ));
                        still_alive.insert(desc, recorded_start);
                    }
                }
            }
            self.tracked_pids = still_alive;
            !pgid_alive && self.tracked_pids.is_empty()
        }

        pub(crate) fn terminate_tree_sync(
            &mut self,
            root_exited_early: bool,
            grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                try_reap();
                return super::finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
                    "POSIX",
                    0,
                    pipe_monitor,
                    0,
                );
            };
            let scan_timeout = std::time::Duration::from_millis(200);
            let poll_interval = std::time::Duration::from_millis(15);
            let mut scan_err: Option<String> = None;
            let mut pipe_tracker = super::PosixPipeConfirmationTracker::default();
            let mut root_observed_matched = false;

            let initial_root_identity = self.reap_and_query_root_identity(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                &mut try_reap,
            );
            match snapshot_descendants_with_identity(
                pid,
                initial_root_identity,
                self.effective_root_start_bound(),
                &self.token,
                scan_timeout,
            ) {
                Ok(descendants) => {
                    for (d, ts) in descendants {
                        self.tracked_pids.entry(d).or_insert(ts);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            let mut probe_err = None;
            let initial_exited = self.check_all_targets_exited(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                &mut probe_err,
            );
            if scan_err.is_none() {
                scan_err = probe_err;
            }

            if initial_exited && scan_err.is_none() {
                if let Some(outcome) =
                    pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                {
                    try_reap();
                    return outcome;
                }
                let pipe_deadline = confirm_timeout.min(std::time::Duration::from_millis(200));
                let pipe_start = std::time::Instant::now();
                loop {
                    let root_identity = self.reap_and_query_root_identity(
                        pid,
                        root_exited_early,
                        &mut root_observed_matched,
                        &mut try_reap,
                    );
                    if pipe_monitor.has_read_failure() {
                        try_reap();
                        return super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.read_failure_diagnostic("POSIX", pid),
                        );
                    }
                    match snapshot_descendants_with_identity(
                        pid,
                        root_identity,
                        self.effective_root_start_bound(),
                        &self.token,
                        scan_timeout,
                    ) {
                        Ok(more) if more.is_empty() => {
                            let mut fast_probe_err = None;
                            if self.check_all_targets_exited(
                                pid,
                                root_exited_early,
                                &mut root_observed_matched,
                                &mut fast_probe_err,
                            ) {
                                if let Some(outcome) = pipe_tracker.evaluate_when_tracked_empty(
                                    "POSIX",
                                    pid,
                                    pipe_monitor,
                                ) {
                                    try_reap();
                                    return outcome;
                                }
                            } else {
                                scan_err = fast_probe_err;
                                break;
                            }
                        }
                        Ok(more) => {
                            for (d, ts) in more {
                                self.tracked_pids.entry(d).or_insert(ts);
                            }
                            break;
                        }
                        Err(err) => {
                            scan_err = Some(err.to_string());
                            break;
                        }
                    }
                    let elapsed = pipe_start.elapsed();
                    if elapsed >= pipe_deadline {
                        try_reap();
                        let detail = if pipe_monitor.has_read_failure() {
                            pipe_monitor.read_failure_diagnostic("POSIX", pid)
                        } else if pipe_monitor.all_pipes_eof()
                            && pipe_tracker.unknown_holder_observed()
                        {
                            super::unknown_pipe_holder_diagnostic("POSIX", pid)
                        } else {
                            pipe_monitor.eof_timeout_diagnostic(
                                "POSIX",
                                pid,
                                pipe_deadline.as_millis(),
                            )
                        };
                        return super::TerminationOutcome::ExitUnconfirmed(detail);
                    }
                    std::thread::sleep(poll_interval.min(pipe_deadline.saturating_sub(elapsed)));
                }
            }

            let term_err = self
                .signal_tree(pid, SIGTERM, root_exited_early, &mut root_observed_matched)
                .err();

            let grace_start = std::time::Instant::now();
            loop {
                let _ = self.reap_and_query_root_identity(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut try_reap,
                );
                let mut loop_err = None;
                if self.check_all_targets_exited(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut loop_err,
                ) {
                    let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                        pid,
                        root_exited_early,
                        &mut root_observed_matched,
                        None,
                    );
                    match snapshot_descendants_with_identity(
                        pid,
                        root_identity,
                        self.effective_root_start_bound(),
                        &self.token,
                        scan_timeout,
                    ) {
                        Ok(more) if more.is_empty() => {
                            scan_err = None;
                            if let Some(outcome) =
                                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                            {
                                try_reap();
                                return outcome;
                            }
                        }
                        Ok(more) => {
                            scan_err = None;
                            for (d, ts) in more {
                                self.tracked_pids.entry(d).or_insert(ts);
                            }
                        }
                        Err(err) => {
                            scan_err = Some(err.to_string());
                        }
                    }
                } else if loop_err.is_some() {
                    scan_err = loop_err;
                }
                let elapsed = grace_start.elapsed();
                if elapsed >= grace {
                    break;
                }
                std::thread::sleep(poll_interval.min(grace.saturating_sub(elapsed)));
            }

            let pre_kill_root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                None,
            );
            match snapshot_descendants_with_identity(
                pid,
                pre_kill_root_identity,
                self.effective_root_start_bound(),
                &self.token,
                scan_timeout,
            ) {
                Ok(more) => {
                    for (d, ts) in more {
                        self.tracked_pids.entry(d).or_insert(ts);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            if let Err(kill_err) =
                self.signal_tree(pid, SIGKILL, root_exited_early, &mut root_observed_matched)
            {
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
                let _ = self.reap_and_query_root_identity(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut try_reap,
                );
                let mut iter_probe_err = None;
                let targets_exited = self.check_all_targets_exited(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut iter_probe_err,
                );
                if targets_exited {
                    let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                        pid,
                        root_exited_early,
                        &mut root_observed_matched,
                        None,
                    );
                    match snapshot_descendants_with_identity(
                        pid,
                        root_identity,
                        self.effective_root_start_bound(),
                        &self.token,
                        scan_timeout,
                    ) {
                        Ok(more) if more.is_empty() => {
                            last_probe_err = None;
                            if let Some(outcome) =
                                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                            {
                                try_reap();
                                return outcome;
                            }
                        }
                        Ok(more) => {
                            last_probe_err = None;
                            for (d, ts) in more {
                                self.tracked_pids.entry(d).or_insert(ts);
                            }
                            if let Err(kill_err) = self.signal_tree(
                                pid,
                                SIGKILL,
                                root_exited_early,
                                &mut root_observed_matched,
                            ) {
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
                    if targets_exited && last_probe_err.is_none() {
                        if pipe_monitor.has_read_failure() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("POSIX", pid),
                            );
                        }
                        if !pipe_monitor.all_pipes_eof() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.eof_timeout_diagnostic(
                                    "POSIX",
                                    pid,
                                    confirm_timeout.as_millis(),
                                ),
                            );
                        }
                        if pipe_tracker.unknown_holder_observed() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                super::unknown_pipe_holder_diagnostic("POSIX", pid),
                            );
                        }
                    }
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                        Some(detail) => format!(
                            "POSIX process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                            confirm_timeout.as_millis()
                        ),
                        None => {
                            let remaining: Vec<u32> = self.tracked_pids.keys().copied().collect();
                            format!(
                                "POSIX process tree pid {pid} still has live processes after {}ms SIGKILL confirmation timeout (remaining={remaining:?})",
                                confirm_timeout.as_millis()
                            )
                        }
                    });
                }
                std::thread::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed)));
            }
        }

        #[cfg(not(platform_branch_harness))]
        pub(crate) async fn terminate_tree_async(
            &mut self,
            root_exited_early: bool,
            grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                try_reap();
                return super::finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
                    "POSIX",
                    0,
                    pipe_monitor,
                    0,
                );
            };
            let scan_timeout = std::time::Duration::from_millis(200);
            let poll_interval = std::time::Duration::from_millis(15);
            let mut scan_err: Option<String> = None;
            let mut pipe_tracker = super::PosixPipeConfirmationTracker::default();
            let mut root_observed_matched = false;

            let initial_root_identity = self.reap_and_query_root_identity(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                &mut try_reap,
            );
            match snapshot_descendants_with_identity(
                pid,
                initial_root_identity,
                self.effective_root_start_bound(),
                &self.token,
                scan_timeout,
            ) {
                Ok(descendants) => {
                    for (d, ts) in descendants {
                        self.tracked_pids.entry(d).or_insert(ts);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            let mut probe_err = None;
            let initial_exited = self.check_all_targets_exited(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                &mut probe_err,
            );
            if scan_err.is_none() {
                scan_err = probe_err;
            }

            if initial_exited && scan_err.is_none() {
                // 必须在任何 yield_now().await 之前同步锁定 unknown_holder_observed，防止未知持管者在 yield 期间关管被误判 ConfirmedExited
                if let Some(outcome) =
                    pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                {
                    try_reap();
                    return outcome;
                }
                tokio::task::yield_now().await;
                let pipe_deadline = confirm_timeout.min(std::time::Duration::from_millis(200));
                let pipe_start = tokio::time::Instant::now();
                loop {
                    let root_identity = self.reap_and_query_root_identity(
                        pid,
                        root_exited_early,
                        &mut root_observed_matched,
                        &mut try_reap,
                    );
                    if pipe_monitor.has_read_failure() {
                        try_reap();
                        return super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.read_failure_diagnostic("POSIX", pid),
                        );
                    }
                    match snapshot_descendants_with_identity(
                        pid,
                        root_identity,
                        self.effective_root_start_bound(),
                        &self.token,
                        scan_timeout,
                    ) {
                        Ok(more) if more.is_empty() => {
                            let mut fast_probe_err = None;
                            if self.check_all_targets_exited(
                                pid,
                                root_exited_early,
                                &mut root_observed_matched,
                                &mut fast_probe_err,
                            ) {
                                if let Some(outcome) = pipe_tracker.evaluate_when_tracked_empty(
                                    "POSIX",
                                    pid,
                                    pipe_monitor,
                                ) {
                                    try_reap();
                                    return outcome;
                                }
                            } else {
                                scan_err = fast_probe_err;
                                break;
                            }
                        }
                        Ok(more) => {
                            for (d, ts) in more {
                                self.tracked_pids.entry(d).or_insert(ts);
                            }
                            break;
                        }
                        Err(err) => {
                            scan_err = Some(err.to_string());
                            break;
                        }
                    }
                    let elapsed = pipe_start.elapsed();
                    if elapsed >= pipe_deadline {
                        try_reap();
                        let detail = if pipe_monitor.has_read_failure() {
                            pipe_monitor.read_failure_diagnostic("POSIX", pid)
                        } else if pipe_monitor.all_pipes_eof()
                            && pipe_tracker.unknown_holder_observed()
                        {
                            super::unknown_pipe_holder_diagnostic("POSIX", pid)
                        } else {
                            pipe_monitor.eof_timeout_diagnostic(
                                "POSIX",
                                pid,
                                pipe_deadline.as_millis(),
                            )
                        };
                        return super::TerminationOutcome::ExitUnconfirmed(detail);
                    }
                    tokio::time::sleep(poll_interval.min(pipe_deadline.saturating_sub(elapsed)))
                        .await;
                }
            }

            let term_err = self
                .signal_tree(pid, SIGTERM, root_exited_early, &mut root_observed_matched)
                .err();

            let grace_start = tokio::time::Instant::now();
            loop {
                let _ = self.reap_and_query_root_identity(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut try_reap,
                );
                let mut loop_err = None;
                if self.check_all_targets_exited(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut loop_err,
                ) {
                    let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                        pid,
                        root_exited_early,
                        &mut root_observed_matched,
                        None,
                    );
                    match snapshot_descendants_with_identity(
                        pid,
                        root_identity,
                        self.effective_root_start_bound(),
                        &self.token,
                        scan_timeout,
                    ) {
                        Ok(more) if more.is_empty() => {
                            scan_err = None;
                            // 先同步判定并锁定 unknown_holder_observed，严禁先 yield 再判定
                            if let Some(outcome) =
                                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                            {
                                try_reap();
                                return outcome;
                            }
                            tokio::task::yield_now().await;
                        }
                        Ok(more) => {
                            scan_err = None;
                            for (d, ts) in more {
                                self.tracked_pids.entry(d).or_insert(ts);
                            }
                        }
                        Err(err) => {
                            scan_err = Some(err.to_string());
                        }
                    }
                } else if loop_err.is_some() {
                    scan_err = loop_err;
                }
                let elapsed = grace_start.elapsed();
                if elapsed >= grace {
                    break;
                }
                tokio::time::sleep(poll_interval.min(grace.saturating_sub(elapsed))).await;
            }

            let pre_kill_root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                None,
            );
            match snapshot_descendants_with_identity(
                pid,
                pre_kill_root_identity,
                self.effective_root_start_bound(),
                &self.token,
                scan_timeout,
            ) {
                Ok(more) => {
                    for (d, ts) in more {
                        self.tracked_pids.entry(d).or_insert(ts);
                    }
                }
                Err(err) => {
                    scan_err = Some(err.to_string());
                }
            }

            if let Err(kill_err) =
                self.signal_tree(pid, SIGKILL, root_exited_early, &mut root_observed_matched)
            {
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
                let _ = self.reap_and_query_root_identity(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut try_reap,
                );
                let mut iter_probe_err = None;
                let targets_exited = self.check_all_targets_exited(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut iter_probe_err,
                );
                if targets_exited {
                    let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                        pid,
                        root_exited_early,
                        &mut root_observed_matched,
                        None,
                    );
                    match snapshot_descendants_with_identity(
                        pid,
                        root_identity,
                        self.effective_root_start_bound(),
                        &self.token,
                        scan_timeout,
                    ) {
                        Ok(more) if more.is_empty() => {
                            last_probe_err = None;
                            // 先同步判定并锁定 unknown_holder_observed，严禁先 yield 再判定
                            if let Some(outcome) =
                                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                            {
                                try_reap();
                                return outcome;
                            }
                            tokio::task::yield_now().await;
                        }
                        Ok(more) => {
                            last_probe_err = None;
                            for (d, ts) in more {
                                self.tracked_pids.entry(d).or_insert(ts);
                            }
                            if let Err(kill_err) = self.signal_tree(
                                pid,
                                SIGKILL,
                                root_exited_early,
                                &mut root_observed_matched,
                            ) {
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
                    if targets_exited && last_probe_err.is_none() {
                        if pipe_monitor.has_read_failure() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("POSIX", pid),
                            );
                        }
                        if !pipe_monitor.all_pipes_eof() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.eof_timeout_diagnostic(
                                    "POSIX",
                                    pid,
                                    confirm_timeout.as_millis(),
                                ),
                            );
                        }
                        if pipe_tracker.unknown_holder_observed() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                super::unknown_pipe_holder_diagnostic("POSIX", pid),
                            );
                        }
                    }
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                        Some(detail) => format!(
                            "POSIX process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                            confirm_timeout.as_millis()
                        ),
                        None => {
                            let remaining: Vec<u32> = self.tracked_pids.keys().copied().collect();
                            format!(
                                "POSIX process tree pid {pid} still has live processes after {}ms SIGKILL confirmation timeout (remaining={remaining:?})",
                                confirm_timeout.as_millis()
                            )
                        }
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
            // Drop 阶段严禁以当前墙钟补写或放宽回收上界，仅沿用已锁定的 reap_bound
            let mut allow_capture = false;
            let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                pid,
                true,
                &mut allow_capture,
                None,
            );
            if super::should_signal_root_pgid(pid, pid, self_pid, own_pgid, root_identity) {
                let _ = send_signal_pgid(pid, SIGKILL);
            }
            let scan_timeout = std::time::Duration::from_millis(120);
            if let Ok(more) = snapshot_descendants_with_identity(
                pid,
                root_identity,
                self.effective_root_start_bound(),
                &self.token,
                scan_timeout,
            ) {
                for (d, ts) in more {
                    self.tracked_pids.entry(d).or_insert(ts);
                }
            }
            let _ = self.signal_tree(pid, SIGKILL, true, &mut allow_capture);
        }

        #[cfg(not(platform_branch_harness))]
        pub(crate) async fn confirm_tree_exited_async(
            &mut self,
            root_exited_early: bool,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                try_reap();
                return super::finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
                    "POSIX",
                    0,
                    pipe_monitor,
                    0,
                );
            };
            let scan_timeout = std::time::Duration::from_millis(200);
            let poll_interval = std::time::Duration::from_millis(15);
            let start = tokio::time::Instant::now();
            let mut pipe_tracker = super::PosixPipeConfirmationTracker::default();
            let mut root_observed_matched = false;
            let mut last_probe_err: Option<String> = None;

            loop {
                let root_identity = self.reap_and_query_root_identity(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut try_reap,
                );
                if pipe_monitor.has_read_failure() {
                    try_reap();
                    return super::TerminationOutcome::ExitUnconfirmed(
                        pipe_monitor.read_failure_diagnostic("POSIX", pid),
                    );
                }
                match snapshot_descendants_with_identity(
                    pid,
                    root_identity,
                    self.effective_root_start_bound(),
                    &self.token,
                    scan_timeout,
                ) {
                    Ok(more) => {
                        for (d, ts) in more {
                            self.tracked_pids.entry(d).or_insert(ts);
                        }
                        let mut iter_probe_err = None;
                        let targets_exited = self.check_all_targets_exited(
                            pid,
                            root_exited_early,
                            &mut root_observed_matched,
                            &mut iter_probe_err,
                        );
                        if targets_exited && iter_probe_err.is_none() {
                            last_probe_err = None;
                            if let Some(outcome) =
                                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                            {
                                try_reap();
                                return outcome;
                            }
                        } else if iter_probe_err.is_some() {
                            last_probe_err = iter_probe_err;
                        }
                    }
                    Err(err) => {
                        last_probe_err = Some(err.to_string());
                    }
                }
                let elapsed = start.elapsed();
                if elapsed >= confirm_timeout {
                    try_reap();
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                        Some(detail) => format!(
                            "POSIX process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                            confirm_timeout.as_millis()
                        ),
                        None if !pipe_monitor.all_pipes_eof() => pipe_monitor
                            .eof_timeout_diagnostic("POSIX", pid, confirm_timeout.as_millis()),
                        None if pipe_tracker.unknown_holder_observed() => {
                            super::unknown_pipe_holder_diagnostic("POSIX", pid)
                        }
                        None => {
                            let remaining: Vec<u32> = self.tracked_pids.keys().copied().collect();
                            format!(
                                "POSIX process tree pid {pid} still has live descendant process(es) after {}ms (remaining={remaining:?})",
                                confirm_timeout.as_millis()
                            )
                        }
                    });
                }
                tokio::time::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed)))
                    .await;
            }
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

    /// 通过 POSIX `rename(2)` 原地原子替换文件（绝不先删除旧目标文件），并尽力同步父目录元数据
    pub(crate) fn atomic_replace_file(
        src: &std::path::Path,
        dst: &std::path::Path,
    ) -> std::io::Result<()> {
        if src.as_os_str().is_empty() || dst.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "原子替换的源路径与目标路径不能为空",
            ));
        }
        std::fs::rename(src, dst)?;
        if let Some(parent) = dst.parent() {
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    }

    const LINUX_TRUSTED_CURL_CANDIDATES: &[&str] =
        &["/usr/bin/curl", "/bin/curl", "/usr/local/bin/curl"];
    const LINUX_TRUSTED_CURL_DIRS: &[&str] = &["/usr/bin", "/bin", "/usr/local"];

    /// 校验单个 Linux 候选 `curl` 路径：
    /// 必须存在、父目录非 world-writable、规范路径仍位于受信任系统目录、为常规文件、具真实可执行权限且自身与所在目录均非 world-writable。
    #[allow(dead_code)]
    pub(crate) fn validate_trusted_curl_candidate(
        candidate: &std::path::Path,
        trusted_dirs: &[&std::path::Path],
    ) -> Result<std::path::PathBuf, String> {
        use std::os::unix::fs::PermissionsExt;

        if !candidate.is_absolute() {
            return Err(format!(
                "拒绝非绝对路径 curl 候选: '{}'",
                candidate.display()
            ));
        }
        let _symlink_meta = std::fs::symlink_metadata(candidate).map_err(|err| {
            format!(
                "候选 curl 路径 '{}' 不存在或不可访问: {err}",
                candidate.display()
            )
        })?;
        let candidate_parent = candidate
            .parent()
            .ok_or_else(|| format!("候选 curl 路径 '{}' 缺少父目录", candidate.display()))?;
        let candidate_parent_meta = std::fs::metadata(candidate_parent).map_err(|err| {
            format!(
                "无法读取候选 curl 父目录 '{}' 元数据: {err}",
                candidate_parent.display()
            )
        })?;
        if !candidate_parent_meta.is_dir() {
            return Err(format!(
                "候选 curl 父路径 '{}' 不是目录",
                candidate_parent.display()
            ));
        }
        if super::is_unix_mode_world_writable(candidate_parent_meta.permissions().mode()) {
            return Err(format!(
                "拒绝位于 world-writable 目录 '{}' 下的 curl 候选 '{}'",
                candidate_parent.display(),
                candidate.display()
            ));
        }

        let canonical = std::fs::canonicalize(candidate)
            .map_err(|err| format!("规范化候选 curl 路径 '{}' 失败: {err}", candidate.display()))?;

        let mut canonical_trusted_dirs = Vec::with_capacity(trusted_dirs.len());
        for &dir in trusted_dirs {
            if let Ok(canon_dir) = std::fs::canonicalize(dir) {
                canonical_trusted_dirs.push(canon_dir);
            } else if dir.is_absolute() {
                canonical_trusted_dirs.push(dir.to_path_buf());
            }
        }

        let matched_trusted_root = canonical_trusted_dirs
            .iter()
            .filter(|dir| canonical.starts_with(dir))
            .max_by_key(|dir| dir.components().count())
            .cloned()
            .ok_or_else(|| {
                format!(
                    "拒绝指向受信任系统目录之外的 curl 规范路径: '{}' (来源 '{}')",
                    canonical.display(),
                    candidate.display()
                )
            })?;

        let target_meta = std::fs::metadata(&canonical).map_err(|err| {
            format!(
                "无法读取规范 curl 路径 '{}' 元数据: {err}",
                canonical.display()
            )
        })?;
        if !target_meta.is_file() {
            return Err(format!(
                "拒绝非常规文件 curl 路径: '{}'",
                canonical.display()
            ));
        }
        if super::is_unix_mode_world_writable(target_meta.permissions().mode()) {
            return Err(format!(
                "拒绝 world-writable 的 curl 可执行文件: '{}'",
                canonical.display()
            ));
        }
        if !is_executable_file(&canonical) {
            return Err(format!(
                "候选 curl 文件 '{}' 不具备可执行权限",
                canonical.display()
            ));
        }

        let mut cursor = canonical.parent();
        while let Some(dir) = cursor {
            let dir_meta = std::fs::metadata(dir).map_err(|err| {
                format!(
                    "无法读取规范 curl 祖先目录 '{}' 元数据: {err}",
                    dir.display()
                )
            })?;
            if !dir_meta.is_dir() {
                return Err(format!("规范 curl 祖先路径 '{}' 不是目录", dir.display()));
            }
            if super::is_unix_mode_world_writable(dir_meta.permissions().mode()) {
                return Err(format!(
                    "拒绝位于 world-writable 规范目录 '{}' 内的 curl: '{}'",
                    dir.display(),
                    canonical.display()
                ));
            }
            if dir == matched_trusted_root.as_path() {
                break;
            }
            cursor = dir.parent();
        }

        Ok(canonical)
    }

    /// 仅从 Linux 受信任系统绝对路径列表解析并校验 `curl` 可执行文件
    pub(crate) fn resolve_trusted_curl_binary() -> Result<std::path::PathBuf, String> {
        let trusted_dirs: Vec<&std::path::Path> = LINUX_TRUSTED_CURL_DIRS
            .iter()
            .map(std::path::Path::new)
            .collect();
        let mut errors = Vec::new();
        for &candidate in LINUX_TRUSTED_CURL_CANDIDATES {
            match validate_trusted_curl_candidate(std::path::Path::new(candidate), &trusted_dirs) {
                Ok(path) => return Ok(path),
                Err(err) => errors.push(err),
            }
        }
        Err(format!(
            "未在 Linux 受信任系统路径中找到可用的 curl 可执行文件: {}",
            errors.join("; ")
        ))
    }

    /// 返回 Linux 最小受信任固定系统 PATH（不包含任意宿主可写目录）
    pub(crate) fn trusted_curl_path_env() -> String {
        "/usr/bin:/bin".to_string()
    }

    /// 非阻塞读取常规文件内容（允许跟随指向普通文件的符号链接，但以 `O_NONBLOCK` 打开并经 `fstat` 拒绝 FIFO/socket/设备与目录，RES-R1-P1-11）
    pub(crate) fn read_regular_file_nonblocking(
        path: &std::path::Path,
    ) -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;

        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_CLOEXEC_LINUX | O_NONBLOCK_LINUX)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Opened descriptor is not a regular file",
            ));
        }
        clear_fd_nonblock_linux(file.as_raw_fd())?;
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)?;
        Ok(buf)
    }

    #[allow(dead_code)]
    pub(crate) fn create_file_symlink_for_test(
        target: &std::path::Path,
        link: &std::path::Path,
    ) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    #[allow(dead_code)]
    pub(crate) fn create_dir_reparse_or_symlink_for_test(
        target_dir: &std::path::Path,
        link: &std::path::Path,
    ) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target_dir, link)
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_set_secret(
        _service: &str,
        _account: &str,
        _secret: &[u8],
    ) -> Result<(), super::NativeKeychainError> {
        Err(super::NativeKeychainError::Unavailable(-1))
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_get_secret(
        _service: &str,
        _account: &str,
    ) -> Result<Vec<u8>, super::NativeKeychainError> {
        Err(super::NativeKeychainError::Unavailable(-1))
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_delete_secret(
        _service: &str,
        _account: &str,
    ) -> Result<(), super::NativeKeychainError> {
        Err(super::NativeKeychainError::Unavailable(-1))
    }

    /// 读取路径自身底层 `(dev, ino)` 文件系统节点身份（使用 `symlink_metadata`，绝不跟随符号链接）
    pub(crate) fn symlink_file_identity(
        path: &std::path::Path,
    ) -> std::io::Result<super::FileIdentity> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path)?;
        Ok(super::FileIdentity {
            volume_id: meta.dev(),
            file_id_high: 0,
            file_id_low: meta.ino(),
        })
    }

    /// 检测路径自身是否为符号链接（绝不跟随链接目标）
    pub(crate) fn is_symlink_or_reparse_point(path: &std::path::Path) -> std::io::Result<bool> {
        let meta = std::fs::symlink_metadata(path)?;
        Ok(meta.file_type().is_symlink())
    }

    /// 非跟随校验常规文件（经父目录句柄 `/proc/self/fd` 锚定并核对前后 `lstat` 与 `fstat` 节点身份、硬链接数一致）
    pub(crate) fn inspect_regular_file_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<super::RegularFileNoFollowInfo> {
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::AsRawFd;

        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::FromRawFd;

        let (_, o_nofollow) = linux_open_dir_nofollow_flags();
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "Path contains NUL byte")
        })?;
        // SAFETY: c_path 为 NUL 结尾有效路径，openat(AT_FDCWD, ..., O_NOFOLLOW|O_CLOEXEC|O_NONBLOCK) 原子拒绝符号链接且不阻塞于 FIFO
        let fd = unsafe {
            openat(
                AT_FDCWD,
                c_path.as_ptr(),
                o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
            )
        };
        if fd >= 0 {
            // SAFETY: fd 为 openat 返回的独占有效描述符
            let file = unsafe { std::fs::File::from_raw_fd(fd) };
            let fd_meta = file.metadata()?;
            if !fd_meta.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Opened descriptor is not a regular file",
                ));
            }
            return Ok(super::RegularFileNoFollowInfo {
                identity: super::FileIdentity {
                    volume_id: fd_meta.dev(),
                    file_id_high: 0,
                    file_id_low: fd_meta.ino(),
                },
                nlink: fd_meta.nlink(),
                readonly: fd_meta.permissions().readonly(),
            });
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ELOOP_LINUX) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Expected a regular non-symlink file",
            ));
        }
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            let meta_after = std::fs::symlink_metadata(path)?;
            if meta_after.file_type().is_symlink() || !meta_after.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Expected a regular non-symlink file",
                ));
            }
            return Ok(super::RegularFileNoFollowInfo {
                identity: super::FileIdentity {
                    volume_id: meta_after.dev(),
                    file_id_high: 0,
                    file_id_low: meta_after.ino(),
                },
                nlink: meta_after.nlink(),
                readonly: meta_after.permissions().readonly(),
            });
        }
        Err(err)
    }

    /// 非跟随校验常规文件并核对已打开文件描述符与路径节点身份一致（拒绝符号链接、目录与打开瞬间掉包）
    pub(crate) fn open_regular_file_identity_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<super::FileIdentity> {
        inspect_regular_file_nofollow(path).map(|info| info.identity)
    }

    /// Linux 钉住目录句柄：持有经 `O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC` 打开的目录 fd，经 `openat` 原子非跟随校验子项并通过 `fchdir` 绑定子进程
    pub(crate) struct OsPinnedDirectory {
        dir_file: std::fs::File,
        path: std::path::PathBuf,
        identity: super::FileIdentity,
    }

    impl OsPinnedDirectory {
        pub(crate) fn identity(&self) -> super::FileIdentity {
            self.identity
        }

        pub(crate) fn path(&self) -> &std::path::Path {
            &self.path
        }

        pub(crate) fn inspect_child_entry_nofollow(
            &self,
            name: &str,
        ) -> std::io::Result<Option<super::PinnedChildEntryInfo>> {
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let (_, o_nofollow) = linux_open_dir_nofollow_flags();
            let c_name = std::ffi::CString::new(name).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child entry name contains NUL byte",
                )
            })?;
            // SAFETY: self.dir_file 为已核验目录 fd，c_name 为有效 NUL 结尾文件名，O_NOFOLLOW|O_CLOEXEC|O_NONBLOCK 原子拒绝符号链接且不阻塞 FIFO
            let fd = unsafe {
                openat(
                    self.dir_file.as_raw_fd(),
                    c_name.as_ptr(),
                    o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
                )
            };
            if fd >= 0 {
                // SAFETY: fd 为 openat 返回的独占有效描述符
                let file = unsafe { std::fs::File::from_raw_fd(fd) };
                let meta = file.metadata()?;
                if meta.file_type().is_file() {
                    return Ok(Some(super::PinnedChildEntryInfo::RegularFile(
                        super::RegularFileNoFollowInfo {
                            identity: super::FileIdentity {
                                volume_id: meta.dev(),
                                file_id_high: 0,
                                file_id_low: meta.ino(),
                            },
                            nlink: meta.nlink(),
                            readonly: meta.permissions().readonly(),
                        },
                    )));
                }
                return Ok(Some(super::PinnedChildEntryInfo::OtherFileType));
            }
            let err = std::io::Error::last_os_error();
            match err.raw_os_error() {
                Some(ENOENT_LINUX) => Ok(None),
                Some(ELOOP_LINUX) => Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)),
                Some(EISDIR_LINUX) => Ok(Some(super::PinnedChildEntryInfo::OtherFileType)),
                _ if err.kind() == std::io::ErrorKind::PermissionDenied => {
                    let proc_child = std::path::PathBuf::from(format!(
                        "/proc/self/fd/{}",
                        self.dir_file.as_raw_fd()
                    ))
                    .join(name);
                    let meta = std::fs::symlink_metadata(&proc_child)?;
                    if meta.file_type().is_symlink() {
                        Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse))
                    } else if meta.file_type().is_file() {
                        Ok(Some(super::PinnedChildEntryInfo::RegularFile(
                            super::RegularFileNoFollowInfo {
                                identity: super::FileIdentity {
                                    volume_id: meta.dev(),
                                    file_id_high: 0,
                                    file_id_low: meta.ino(),
                                },
                                nlink: meta.nlink(),
                                readonly: meta.permissions().readonly(),
                            },
                        )))
                    } else {
                        Ok(Some(super::PinnedChildEntryInfo::OtherFileType))
                    }
                }
                _ => Err(err),
            }
        }

        pub(crate) fn open_child_regular_file_nofollow(
            &self,
            name: &str,
            allow_delete_share: bool,
        ) -> std::io::Result<Option<(super::RegularFileNoFollowInfo, std::fs::File)>> {
            self.open_child_regular_file_nofollow_os(std::ffi::OsStr::new(name), allow_delete_share)
        }

        pub(crate) fn open_child_regular_file_nofollow_os(
            &self,
            name: &std::ffi::OsStr,
            _allow_delete_share: bool,
        ) -> std::io::Result<Option<(super::RegularFileNoFollowInfo, std::fs::File)>> {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let (_, o_nofollow) = linux_open_dir_nofollow_flags();
            let c_name = std::ffi::CString::new(name.as_bytes()).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child entry name contains NUL byte",
                )
            })?;
            // SAFETY: self.dir_file 为已核验目录 fd，c_name 为有效 NUL 结尾文件名，O_NOFOLLOW|O_CLOEXEC|O_NONBLOCK 拒绝符号链接且不阻塞 FIFO
            let fd = unsafe {
                openat(
                    self.dir_file.as_raw_fd(),
                    c_name.as_ptr(),
                    o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
                )
            };
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(ENOENT_LINUX) {
                    return Ok(None);
                }
                if matches!(err.raw_os_error(), Some(ELOOP_LINUX) | Some(EISDIR_LINUX)) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!(
                            "Refusing non-regular or symlink child '{}': {err}",
                            name.to_string_lossy()
                        ),
                    ));
                }
                return Err(err);
            }
            // SAFETY: fd 为 openat 返回的独占有效描述符
            let file = unsafe { std::fs::File::from_raw_fd(fd) };
            let meta = file.metadata()?;
            if !meta.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("Child '{}' is not a regular file", name.to_string_lossy()),
                ));
            }
            clear_fd_nonblock_linux(file.as_raw_fd())?;
            let info = super::RegularFileNoFollowInfo {
                identity: super::FileIdentity {
                    volume_id: meta.dev(),
                    file_id_high: 0,
                    file_id_low: meta.ino(),
                },
                nlink: meta.nlink(),
                readonly: meta.permissions().readonly(),
            };
            Ok(Some((info, file)))
        }

        pub(crate) fn unlink_child_file_nofollow(
            &self,
            name: &std::ffi::OsStr,
            expected_identity: Option<super::FileIdentity>,
        ) -> std::io::Result<()> {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let (_, o_nofollow) = linux_open_dir_nofollow_flags();
            let c_name = std::ffi::CString::new(name.as_bytes()).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child entry name contains NUL byte",
                )
            })?;
            let dir_fd = self.dir_file.as_raw_fd();
            if let Some(exp_id) = expected_identity {
                let fd = unsafe {
                    openat(
                        dir_fd,
                        c_name.as_ptr(),
                        o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
                    )
                };
                if fd >= 0 {
                    let file = unsafe { std::fs::File::from_raw_fd(fd) };
                    let meta = file.metadata()?;
                    if !meta.file_type().is_file()
                        || meta.nlink() != 1
                        || meta.dev() != exp_id.volume_id
                        || meta.ino() != exp_id.file_id_low
                    {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "Child file identity or link count drifted before unlinkat",
                        ));
                    }
                } else {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::PermissionDenied {
                        let proc_child =
                            std::path::PathBuf::from(format!("/proc/self/fd/{dir_fd}")).join(name);
                        let meta = std::fs::symlink_metadata(&proc_child)?;
                        if !meta.file_type().is_file()
                            || meta.nlink() != 1
                            || meta.dev() != exp_id.volume_id
                            || meta.ino() != exp_id.file_id_low
                        {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "Unreadable child file identity drifted before unlinkat",
                            ));
                        }
                    } else {
                        return Err(err);
                    }
                }
            }
            if unsafe { unlinkat(dir_fd, c_name.as_ptr(), 0) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        pub(crate) fn rmdir_child_dir_nofollow(
            &self,
            name: &std::ffi::OsStr,
            expected_identity: super::FileIdentity,
        ) -> std::io::Result<()> {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let (o_directory, o_nofollow) = linux_open_dir_nofollow_flags();
            let c_name = std::ffi::CString::new(name.as_bytes()).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child directory name contains NUL byte",
                )
            })?;
            let dir_fd = self.dir_file.as_raw_fd();
            let fd = unsafe {
                openat(
                    dir_fd,
                    c_name.as_ptr(),
                    o_nofollow | o_directory | O_CLOEXEC_LINUX,
                )
            };
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                if matches!(err.raw_os_error(), Some(ELOOP_LINUX) | Some(ENOTDIR_LINUX)) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Refusing to rmdir symlink or non-directory child",
                    ));
                }
                return Err(err);
            }
            {
                let child_dir = unsafe { std::fs::File::from_raw_fd(fd) };
                let meta = child_dir.metadata()?;
                if !meta.file_type().is_dir()
                    || meta.dev() != expected_identity.volume_id
                    || meta.ino() != expected_identity.file_id_low
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Child directory identity drifted before unlinkat(AT_REMOVEDIR)",
                    ));
                }
            }
            if unsafe { unlinkat(dir_fd, c_name.as_ptr(), AT_REMOVEDIR_LINUX) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        pub(crate) fn acquire_local_config_write_lock(
            &self,
            expected_config_identity: Option<super::FileIdentity>,
        ) -> Result<OsPinnedLocalConfigWriteLock, super::LocalConfigLockError> {
            use std::io::Read;
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let (_, o_nofollow) = linux_open_dir_nofollow_flags();
            let dir_fd = self.dir_file.as_raw_fd();
            let mut baseline_bytes: Option<Vec<u8>> = None;
            let mut baseline_identity: Option<super::FileIdentity> = None;
            let mut lock_mode: u32 = 0o644;
            match self.inspect_child_entry_nofollow("config") {
                Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)) => {
                    return Err(super::LocalConfigLockError::ConfigSymlink);
                }
                Ok(Some(super::PinnedChildEntryInfo::OtherFileType)) => {
                    return Err(super::LocalConfigLockError::ConfigNotRegular);
                }
                Ok(Some(super::PinnedChildEntryInfo::RegularFile(_))) => {
                    let Some(exp_id) = expected_config_identity else {
                        return Err(super::LocalConfigLockError::ConfigDrifted);
                    };
                    let opened = self
                        .open_child_regular_file_nofollow("config", false)
                        .map_err(super::LocalConfigLockError::Io)?;
                    let Some((info, mut file)) = opened else {
                        return Err(super::LocalConfigLockError::ConfigDrifted);
                    };
                    if info.nlink != 1 {
                        return Err(super::LocalConfigLockError::ConfigHardlinked);
                    }
                    if info.identity != exp_id {
                        return Err(super::LocalConfigLockError::ConfigDrifted);
                    }
                    if let Ok(meta) = file.metadata() {
                        lock_mode = meta.permissions().mode() & 0o777;
                    }
                    let mut buf = Vec::new();
                    file.read_to_end(&mut buf)
                        .map_err(super::LocalConfigLockError::Io)?;
                    baseline_bytes = Some(buf);
                    baseline_identity = Some(info.identity);
                }
                Ok(None) => {
                    if expected_config_identity.is_some() {
                        return Err(super::LocalConfigLockError::ConfigDrifted);
                    }
                }
                Err(err) => return Err(super::LocalConfigLockError::Io(err)),
            }

            let c_lock = std::ffi::CString::new("config.lock").expect("static cstr");
            let lock_fd = unsafe {
                openat(
                    dir_fd,
                    c_lock.as_ptr(),
                    O_WRONLY_LINUX
                        | O_CREAT_LINUX
                        | O_EXCL_LINUX
                        | o_nofollow
                        | O_CLOEXEC_LINUX
                        | O_NONBLOCK_LINUX,
                    lock_mode as std::ffi::c_uint,
                )
            };
            if lock_fd < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(EEXIST_LINUX) {
                    return match self.inspect_child_entry_nofollow("config.lock") {
                        Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)) => {
                            Err(super::LocalConfigLockError::LockSymlink)
                        }
                        Ok(Some(super::PinnedChildEntryInfo::OtherFileType)) => {
                            Err(super::LocalConfigLockError::LockNotRegular)
                        }
                        _ => Err(super::LocalConfigLockError::AlreadyLocked),
                    };
                }
                return Err(super::LocalConfigLockError::Io(err));
            }
            let lock_file = unsafe { std::fs::File::from_raw_fd(lock_fd) };
            let lock_meta = lock_file
                .metadata()
                .map_err(super::LocalConfigLockError::Io)?;
            if !lock_meta.file_type().is_file() {
                return Err(super::LocalConfigLockError::LockNotRegular);
            }
            clear_fd_nonblock_linux(lock_file.as_raw_fd())
                .map_err(super::LocalConfigLockError::Io)?;
            let lock_identity = super::FileIdentity {
                volume_id: lock_meta.dev(),
                file_id_high: 0,
                file_id_low: lock_meta.ino(),
            };
            let cloned_dir = self
                .dir_file
                .try_clone()
                .map_err(super::LocalConfigLockError::Io)?;
            Ok(OsPinnedLocalConfigWriteLock {
                dir_file: cloned_dir,
                dir_path: self.path.clone(),
                dir_identity: self.identity,
                baseline_bytes,
                baseline_identity,
                lock_file: Some(lock_file),
                lock_identity,
                committed: false,
            })
        }

        pub(crate) fn bind_command_cwd(
            &self,
            cmd: &mut std::process::Command,
        ) -> std::io::Result<()> {
            use std::os::unix::io::AsRawFd;
            use std::os::unix::process::CommandExt;

            let cloned_dir = self.dir_file.try_clone()?;
            // SAFETY: pre_exec 闭包仅调用 POSIX async-signal-safe 的 fchdir(2) 与 errno 读取；
            // cloned_dir 默认带有 O_CLOEXEC，exec 后自动关闭
            unsafe {
                cmd.pre_exec(move || {
                    if fchdir(cloned_dir.as_raw_fd()) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            Ok(())
        }

        pub(crate) fn bind_strict_identity_command_cwd(
            &self,
            cmd: &mut std::process::Command,
            expected_ancestors_and_dir: &[(std::path::PathBuf, super::FileIdentity)],
            expected_config_identity: Option<super::FileIdentity>,
        ) -> std::io::Result<()> {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};
            use std::os::unix::process::CommandExt;

            let (o_directory, o_nofollow) = linux_open_dir_nofollow_flags();
            let cloned_dir = self.dir_file.try_clone()?;
            let mut ancestor_checks = Vec::with_capacity(expected_ancestors_and_dir.len());
            for (anc_path, anc_id) in expected_ancestors_and_dir {
                let c_path =
                    std::ffi::CString::new(anc_path.as_os_str().as_bytes()).map_err(|_| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "Ancestor path contains NUL byte",
                        )
                    })?;
                ancestor_checks.push((c_path, *anc_id));
            }
            let c_lock_name = std::ffi::CString::new("config.lock").expect("static cstr");
            let c_cfg_name = std::ffi::CString::new("config").expect("static cstr");

            // SAFETY: pre_exec 闭包仅调用 async-signal-safe 的 fchdir / openat / fstat / close 系统调用，零堆分配。
            unsafe {
                cmd.pre_exec(move || {
                    let dir_fd = cloned_dir.as_raw_fd();
                    if fchdir(dir_fd) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    for (c_path, expected_id) in &ancestor_checks {
                        let fd = openat(
                            AT_FDCWD,
                            c_path.as_ptr(),
                            o_nofollow | o_directory | O_CLOEXEC_LINUX,
                        );
                        if fd < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        let dir_obj = std::fs::File::from_raw_fd(fd);
                        let meta = dir_obj.metadata()?;
                        if !meta.file_type().is_dir()
                            || meta.dev() != expected_id.volume_id
                            || meta.ino() != expected_id.file_id_low
                        {
                            return Err(std::io::Error::from_raw_os_error(EXDEV_LINUX));
                        }
                    }
                    let lock_fd = openat(
                        dir_fd,
                        c_lock_name.as_ptr(),
                        o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
                    );
                    if lock_fd >= 0 {
                        let _lock_file = std::fs::File::from_raw_fd(lock_fd);
                        return Err(std::io::Error::from_raw_os_error(EEXIST_LINUX));
                    }
                    let lock_err = std::io::Error::last_os_error();
                    if lock_err.raw_os_error() != Some(ENOENT_LINUX) {
                        return Err(lock_err);
                    }
                    let cfg_fd = openat(
                        dir_fd,
                        c_cfg_name.as_ptr(),
                        o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
                    );
                    match expected_config_identity {
                        Some(exp_id) => {
                            if cfg_fd < 0 {
                                return Err(std::io::Error::last_os_error());
                            }
                            let cfg_file = std::fs::File::from_raw_fd(cfg_fd);
                            let meta = cfg_file.metadata()?;
                            if !meta.file_type().is_file()
                                || meta.nlink() != 1
                                || meta.dev() != exp_id.volume_id
                                || meta.ino() != exp_id.file_id_low
                            {
                                return Err(std::io::Error::from_raw_os_error(EXDEV_LINUX));
                            }
                        }
                        None => {
                            if cfg_fd >= 0 {
                                let _cfg_file = std::fs::File::from_raw_fd(cfg_fd);
                                return Err(std::io::Error::from_raw_os_error(EEXIST_LINUX));
                            }
                            let cfg_err = std::io::Error::last_os_error();
                            if cfg_err.raw_os_error() != Some(ENOENT_LINUX) {
                                return Err(cfg_err);
                            }
                        }
                    }
                    Ok(())
                });
            }
            Ok(())
        }
    }

    /// Linux 钉住目录配置事务锁：通过 `renameat2(dir_fd, "config.lock", dir_fd, "config", RENAME_EXCHANGE / RENAME_NOREPLACE)`
    /// 在已钉住 `dir_fd` 上实现非跟随原子提交与换出旧节点全字节复核，任何漂移均立即原子换回。
    pub(crate) struct OsPinnedLocalConfigWriteLock {
        dir_file: std::fs::File,
        dir_path: std::path::PathBuf,
        dir_identity: super::FileIdentity,
        baseline_bytes: Option<Vec<u8>>,
        baseline_identity: Option<super::FileIdentity>,
        lock_file: Option<std::fs::File>,
        lock_identity: super::FileIdentity,
        committed: bool,
    }

    impl OsPinnedLocalConfigWriteLock {
        pub(crate) fn baseline_bytes(&self) -> Option<&[u8]> {
            self.baseline_bytes.as_deref()
        }

        pub(crate) fn baseline_identity(&self) -> Option<super::FileIdentity> {
            self.baseline_identity
        }

        pub(crate) fn lock_identity(&self) -> super::FileIdentity {
            self.lock_identity
        }

        pub(crate) fn write_staged_bytes(
            &mut self,
            new_bytes: &[u8],
        ) -> Result<(), super::LocalConfigLockError> {
            use std::io::{Seek, SeekFrom, Write};
            let lock_file = self
                .lock_file
                .as_mut()
                .ok_or(super::LocalConfigLockError::LockReplacedDuringWrite)?;
            lock_file
                .seek(SeekFrom::Start(0))
                .map_err(super::LocalConfigLockError::Io)?;
            lock_file
                .set_len(0)
                .map_err(super::LocalConfigLockError::Io)?;
            lock_file
                .write_all(new_bytes)
                .map_err(super::LocalConfigLockError::Io)?;
            lock_file
                .sync_all()
                .map_err(super::LocalConfigLockError::Io)?;
            Ok(())
        }

        fn temp_dir_view(&self) -> Result<OsPinnedDirectory, std::io::Error> {
            Ok(OsPinnedDirectory {
                dir_file: self.dir_file.try_clone()?,
                path: self.dir_path.clone(),
                identity: self.dir_identity,
            })
        }

        fn inspect_and_read_entry_exact(
            dir_view: &OsPinnedDirectory,
            name: &str,
        ) -> Result<Option<(super::RegularFileNoFollowInfo, Vec<u8>)>, super::LocalConfigLockError>
        {
            use std::io::Read;
            match dir_view.inspect_child_entry_nofollow(name) {
                Ok(None) => Ok(None),
                Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)) => {
                    Err(super::LocalConfigLockError::ConfigSymlink)
                }
                Ok(Some(super::PinnedChildEntryInfo::OtherFileType)) => {
                    Err(super::LocalConfigLockError::ConfigNotRegular)
                }
                Ok(Some(super::PinnedChildEntryInfo::RegularFile(_))) => {
                    let opened = dir_view
                        .open_child_regular_file_nofollow(name, false)
                        .map_err(super::LocalConfigLockError::Io)?;
                    let Some((info, mut file)) = opened else {
                        return Ok(None);
                    };
                    let mut buf = Vec::new();
                    file.read_to_end(&mut buf)
                        .map_err(super::LocalConfigLockError::Io)?;
                    Ok(Some((info, buf)))
                }
                Err(err) => Err(super::LocalConfigLockError::Io(err)),
            }
        }

        fn cleanup_owned_lock_file(&mut self) {
            use std::os::unix::io::AsRawFd;
            drop(self.lock_file.take());
            let Ok(dir_view) = self.temp_dir_view() else {
                return;
            };
            if let Ok(Some(super::PinnedChildEntryInfo::RegularFile(info))) =
                dir_view.inspect_child_entry_nofollow("config.lock")
            {
                if info.identity == self.lock_identity && info.nlink == 1 {
                    let c_lock = std::ffi::CString::new("config.lock").expect("static cstr");
                    let _ = unsafe { unlinkat(self.dir_file.as_raw_fd(), c_lock.as_ptr(), 0) };
                }
            }
        }

        pub(crate) fn commit<F>(
            mut self,
            verify_target: F,
        ) -> Result<super::FileIdentity, super::LocalConfigLockError>
        where
            F: Fn() -> Result<(), String>,
        {
            use std::os::unix::io::AsRawFd;

            verify_target().map_err(super::LocalConfigLockError::TargetDrifted)?;
            let dir_view = self
                .temp_dir_view()
                .map_err(super::LocalConfigLockError::Io)?;

            match dir_view.inspect_child_entry_nofollow("config.lock") {
                Ok(Some(super::PinnedChildEntryInfo::RegularFile(info)))
                    if info.identity == self.lock_identity && info.nlink == 1 => {}
                Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)) => {
                    self.committed = true;
                    return Err(super::LocalConfigLockError::LockSymlink);
                }
                _ => {
                    self.committed = true;
                    return Err(super::LocalConfigLockError::LockReplacedDuringWrite);
                }
            }

            match (
                Self::inspect_and_read_entry_exact(&dir_view, "config")?,
                self.baseline_identity,
                self.baseline_bytes.as_deref(),
            ) {
                (Some((info, bytes)), Some(exp_id), Some(exp_bytes)) => {
                    if info.nlink != 1 {
                        return Err(super::LocalConfigLockError::ConfigHardlinked);
                    }
                    if info.identity != exp_id || bytes.as_slice() != exp_bytes {
                        return Err(super::LocalConfigLockError::ConfigDrifted);
                    }
                }
                (None, None, None) => {}
                _ => return Err(super::LocalConfigLockError::ConfigDrifted),
            }

            drop(self.lock_file.take());
            let dir_fd = self.dir_file.as_raw_fd();
            let c_lock = std::ffi::CString::new("config.lock").expect("static cstr");
            let c_cfg = std::ffi::CString::new("config").expect("static cstr");

            if let (Some(exp_id), Some(exp_bytes)) =
                (self.baseline_identity, self.baseline_bytes.as_deref())
            {
                let rc = unsafe {
                    renameat2(
                        dir_fd,
                        c_lock.as_ptr(),
                        dir_fd,
                        c_cfg.as_ptr(),
                        RENAME_EXCHANGE_LINUX,
                    )
                };
                if rc != 0 {
                    let err = std::io::Error::last_os_error();
                    return match err.raw_os_error() {
                        Some(EOPNOTSUPP) | Some(ENOSYS) | Some(EINVAL) => Err(
                            super::LocalConfigLockError::AtomicCommitUnsupported(err.to_string()),
                        ),
                        Some(ENOENT_LINUX) => Err(super::LocalConfigLockError::ConfigDrifted),
                        _ => Err(super::LocalConfigLockError::Io(err)),
                    };
                }

                let swapped_check = Self::inspect_and_read_entry_exact(&dir_view, "config.lock")
                    .and_then(|entry| match entry {
                        Some((info, bytes)) => {
                            if info.nlink != 1 {
                                Err(super::LocalConfigLockError::ConfigHardlinked)
                            } else if info.identity != exp_id || bytes.as_slice() != exp_bytes {
                                Err(super::LocalConfigLockError::ConfigDrifted)
                            } else {
                                Ok(())
                            }
                        }
                        None => Err(super::LocalConfigLockError::ConfigDrifted),
                    })
                    .and_then(|()| {
                        verify_target().map_err(super::LocalConfigLockError::TargetDrifted)
                    });

                if let Err(post_err) = swapped_check {
                    let _ = unsafe {
                        renameat2(
                            dir_fd,
                            c_lock.as_ptr(),
                            dir_fd,
                            c_cfg.as_ptr(),
                            RENAME_EXCHANGE_LINUX,
                        )
                    };
                    return Err(post_err);
                }

                let _ = unsafe { unlinkat(dir_fd, c_lock.as_ptr(), 0) };
                let _ = self.dir_file.sync_all();
                self.committed = true;
                Ok(self.lock_identity)
            } else {
                let rc = unsafe {
                    renameat2(
                        dir_fd,
                        c_lock.as_ptr(),
                        dir_fd,
                        c_cfg.as_ptr(),
                        RENAME_NOREPLACE,
                    )
                };
                if rc != 0 {
                    let err = std::io::Error::last_os_error();
                    return match err.raw_os_error() {
                        Some(EOPNOTSUPP) | Some(ENOSYS) | Some(EINVAL) => Err(
                            super::LocalConfigLockError::AtomicCommitUnsupported(err.to_string()),
                        ),
                        Some(EEXIST_LINUX) => match dir_view.inspect_child_entry_nofollow("config")
                        {
                            Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)) => {
                                Err(super::LocalConfigLockError::ConfigSymlink)
                            }
                            Ok(Some(super::PinnedChildEntryInfo::OtherFileType)) => {
                                Err(super::LocalConfigLockError::ConfigNotRegular)
                            }
                            _ => Err(super::LocalConfigLockError::ConfigDrifted),
                        },
                        _ => Err(super::LocalConfigLockError::Io(err)),
                    };
                }
                if let Err(drift_msg) = verify_target() {
                    if let Ok(Some(super::PinnedChildEntryInfo::RegularFile(info))) =
                        dir_view.inspect_child_entry_nofollow("config")
                    {
                        if info.identity == self.lock_identity && info.nlink == 1 {
                            let _ = unsafe { unlinkat(dir_fd, c_cfg.as_ptr(), 0) };
                        }
                    }
                    self.committed = true;
                    return Err(super::LocalConfigLockError::TargetDrifted(drift_msg));
                }
                let _ = self.dir_file.sync_all();
                self.committed = true;
                Ok(self.lock_identity)
            }
        }

        pub(crate) fn abort(mut self) {
            self.cleanup_owned_lock_file();
            self.committed = true;
        }
    }

    impl Drop for OsPinnedLocalConfigWriteLock {
        fn drop(&mut self) {
            if !self.committed {
                self.cleanup_owned_lock_file();
            }
        }
    }

    /// 以 `openat(AT_FDCWD, ..., O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC)` 原子打开并钉住常规目录描述符
    pub(crate) fn open_pinned_directory_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<OsPinnedDirectory> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::FromRawFd;

        let (o_directory, o_nofollow) = linux_open_dir_nofollow_flags();
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "Path contains NUL byte")
        })?;
        // SAFETY: c_path 为 NUL 结尾有效路径，O_NOFOLLOW|O_DIRECTORY|O_CLOEXEC 原子拒绝符号链接与非目录
        let fd = unsafe {
            openat(
                AT_FDCWD,
                c_path.as_ptr(),
                o_nofollow | o_directory | O_CLOEXEC_LINUX,
            )
        };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ELOOP_LINUX) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Expected a regular non-symlink directory",
                ));
            }
            return Err(err);
        }
        // SAFETY: fd 为 openat 返回的独占有效目录描述符
        let dir_file = unsafe { std::fs::File::from_raw_fd(fd) };
        let fd_meta = dir_file.metadata()?;
        if !fd_meta.file_type().is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Opened descriptor is not a directory",
            ));
        }
        let fd_id = super::FileIdentity {
            volume_id: fd_meta.dev(),
            file_id_high: 0,
            file_id_low: fd_meta.ino(),
        };
        let meta_after = std::fs::symlink_metadata(path)?;
        if meta_after.file_type().is_symlink()
            || !meta_after.file_type().is_dir()
            || meta_after.dev() != fd_id.volume_id
            || meta_after.ino() != fd_id.file_id_low
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Directory path drifted or became symlink during pinning",
            ));
        }
        Ok(OsPinnedDirectory {
            dir_file,
            path: path.to_path_buf(),
            identity: fd_id,
        })
    }

    /// 通过 Linux 原生 `renameat2(AT_FDCWD, ..., RENAME_NOREPLACE)` 执行原子无覆盖目录交付；
    /// 若内核或底层文件系统不支持原生无覆盖语义，明确返回 `Unsupported` 安全失败（绝不回退 `fs::rename`）
    pub(crate) fn rename_dir_no_replace(
        from: &std::path::Path,
        to: &std::path::Path,
    ) -> std::io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        if from.as_os_str().is_empty() || to.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "原子无覆盖目录重命名的源路径与目标路径不能为空",
            ));
        }
        let c_from = std::ffi::CString::new(from.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "源路径包含非法 NUL 字节")
        })?;
        let c_to = std::ffi::CString::new(to.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "目标路径包含非法 NUL 字节",
            )
        })?;
        // SAFETY: c_from 与 c_to 均为 NUL 结尾的有效 C 字符串，RENAME_NOREPLACE 保证原子无覆盖语义
        let rc = unsafe {
            renameat2(
                AT_FDCWD,
                c_from.as_ptr(),
                AT_FDCWD,
                c_to.as_ptr(),
                RENAME_NOREPLACE,
            )
        };
        if rc == 0 {
            if let Some(parent) = to.parent() {
                if let Ok(dir) = std::fs::File::open(parent) {
                    let _ = dir.sync_all();
                }
            }
            Ok(())
        } else {
            let err = std::io::Error::last_os_error();
            if matches!(
                err.raw_os_error(),
                Some(ENOSYS) | Some(EINVAL) | Some(EOPNOTSUPP)
            ) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    format!(
                        "renameat2(RENAME_NOREPLACE) unsupported by kernel or filesystem: {err}"
                    ),
                ));
            }
            Err(err)
        }
    }

    /// 只读探测指定已存在目录所在 Linux 卷/目录是否区分大小写（默认区分大小写，兼容挂载的不区分大小写卷或 casefold 目录）
    pub(crate) fn is_dir_case_sensitive(dir: &std::path::Path) -> bool {
        super::probe_dir_case_sensitivity_readonly(dir, true)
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
    pipe_monitor: PipeEofMonitor,
}

impl ProcessTreeHandle {
    /// 为待启动命令注入高熵双因子进程树追踪令牌并准备独立进程组
    pub fn prepare(cmd: &mut std::process::Command) -> Self {
        let token = next_process_tree_token();
        cmd.env(PROCESS_TREE_ID_ENV, &token.tree_id);
        cmd.env(PROCESS_TREE_NONCE_ENV, &token.nonce);
        prepare_process_group(cmd);
        Self {
            inner: os_adapter::OsProcessTreeState::new(token),
            pipe_monitor: PipeEofMonitor::unpiped(),
        }
    }

    /// 绑定已启动根进程的 PID（Windows 立即通过 `OpenProcess` 挂载到 Job Object）
    pub fn attach_pid(&mut self, pid: u32) {
        self.inner.attach_pid(pid);
    }

    /// 在调用 `try_wait` / `wait` 之前采样精确回收前时间上界快照（保证记录上界严格 <= 实际内核回收时刻）
    pub fn sample_pre_reap_bound() -> ReapBoundSnapshot {
        ReapBoundSnapshot::from_raw(os_adapter::sample_reap_bound())
    }

    /// 记录根进程已提前退出并被回收，单调锁定回收时刻上界（首次锁定后永不放宽）
    pub fn record_root_exited_early(&mut self) {
        self.inner.record_root_exited_early();
    }

    /// 使用调用方在 `try_wait` / `wait` 前采样的上界快照单调锁定回收时刻（严格不晚于内核回收时刻）
    pub fn record_root_exited_early_with_bound(&mut self, bound: ReapBoundSnapshot) {
        self.inner
            .record_root_exited_early_with_bound(bound.into_raw());
    }

    /// 在同步 `std::process::Child::try_wait()` 前先采样回收上界，仅在确认回收时单调锁定上界
    pub fn try_wait_std_child(
        &mut self,
        child: &mut std::process::Child,
    ) -> std::io::Result<Option<std::process::ExitStatus>> {
        let pre_reap_bound = Self::sample_pre_reap_bound();
        let result = child.try_wait()?;
        if result.is_some() {
            self.record_root_exited_early_with_bound(pre_reap_bound);
        }
        Ok(result)
    }

    /// 在异步 `tokio::process::Child::try_wait()` 前先采样回收上界，仅在确认回收时单调锁定上界
    #[cfg(not(platform_branch_harness))]
    pub fn try_wait_tokio_child(
        &mut self,
        child: &mut tokio::process::Child,
    ) -> std::io::Result<Option<std::process::ExitStatus>> {
        let pre_reap_bound = Self::sample_pre_reap_bound();
        let result = child.try_wait()?;
        if result.is_some() {
            self.record_root_exited_early_with_bound(pre_reap_bound);
        }
        Ok(result)
    }

    /// 包装异步 `tokio::process::Child::wait()`：每次 poll 调用底层 `waitpid(WNOHANG)` 前采样上界，
    /// `Pending` 时丢弃，仅在实际回收子进程的同一次 poll 中单调锁定，既不受回收后调度延迟影响也不漏杀等待期间派生的合法孤儿
    #[cfg(not(platform_branch_harness))]
    pub async fn wait_tokio_child(
        &mut self,
        child: &mut tokio::process::Child,
    ) -> std::io::Result<std::process::ExitStatus> {
        let mut wait_fut = std::pin::pin!(child.wait());
        std::future::poll_fn(|cx| {
            let pre_reap_bound = Self::sample_pre_reap_bound();
            match std::future::Future::poll(wait_fut.as_mut(), cx) {
                std::task::Poll::Ready(Ok(status)) => {
                    self.record_root_exited_early_with_bound(pre_reap_bound);
                    std::task::Poll::Ready(Ok(status))
                }
                other => other,
            }
        })
        .await
    }

    /// 返回是否已锁定根进程回收时刻上界
    #[allow(dead_code)]
    pub(crate) fn has_reap_bound(&self) -> bool {
        self.inner.has_reap_bound()
    }

    /// 返回当前已锁定的回收时刻上界快照（未锁定时为空快照）
    #[allow(dead_code)]
    pub(crate) fn recorded_reap_bound_snapshot(&self) -> ReapBoundSnapshot {
        ReapBoundSnapshot::from_raw(self.inner.recorded_reap_bound())
    }

    /// 返回是否已捕获根进程的精确启动时间戳
    #[allow(dead_code)]
    pub(crate) fn has_root_start_time(&self) -> bool {
        self.inner.has_root_start_time()
    }

    /// 绑定输出管道 EOF 观测器（作为整树退出确认前置条件）
    pub fn set_pipe_eof_monitor(&mut self, monitor: PipeEofMonitor) {
        self.pipe_monitor = monitor;
    }

    /// 返回当前关联的输出管道 EOF 观测器引用
    pub fn pipe_eof_monitor(&self) -> &PipeEofMonitor {
        &self.pipe_monitor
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
        self.inner.terminate_tree_sync(
            root_exited_early,
            grace,
            confirm_timeout,
            &self.pipe_monitor,
            try_reap,
        )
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
            .terminate_tree_async(
                root_exited_early,
                grace,
                confirm_timeout,
                &self.pipe_monitor,
                try_reap,
            )
            .await
    }

    /// 非破坏性确认整棵进程树与全部输出管道已完全退出（用于正常退出后复核是否存在关闭管道但仍存活的后代进程）
    #[cfg(not(platform_branch_harness))]
    pub async fn confirm_tree_exited_async(
        &mut self,
        root_exited_early: bool,
        confirm_timeout: std::time::Duration,
        try_reap: impl FnMut(),
    ) -> TerminationOutcome {
        self.inner
            .confirm_tree_exited_async(
                root_exited_early,
                confirm_timeout,
                &self.pipe_monitor,
                try_reap,
            )
            .await
    }

    /// Drop 阶段的同步 OS 级强杀兜底（零异步运行时依赖）
    pub fn drop_kill_sync(&mut self) {
        self.inner.drop_kill_sync();
    }
}

/// 受监管的同步子进程封装（Windows 在挂起态绑定 Job Object 后再恢复主线程，彻底消除竞态空窗）
#[allow(dead_code)]
pub(crate) struct SupervisedStdChild {
    inner: os_adapter::OsSupervisedStdChild,
}

/// 启动受监管同步子进程并原子绑定进程树句柄
#[allow(dead_code)]
pub(crate) fn spawn_supervised_std(
    mut cmd: std::process::Command,
) -> std::io::Result<(SupervisedStdChild, ProcessTreeHandle)> {
    let token = next_process_tree_token();
    cmd.env(PROCESS_TREE_ID_ENV, &token.tree_id);
    cmd.env(PROCESS_TREE_NONCE_ENV, &token.nonce);
    prepare_process_group(&mut cmd);
    let (inner, state) = os_adapter::spawn_supervised_std(cmd, token)?;
    let tree = ProcessTreeHandle {
        inner: state,
        pipe_monitor: PipeEofMonitor::unpiped(),
    };
    Ok((SupervisedStdChild { inner }, tree))
}

#[allow(dead_code)]
impl SupervisedStdChild {
    pub(crate) fn id(&self) -> u32 {
        self.inner.id()
    }

    pub(crate) fn take_stdout(&mut self) -> Option<std::fs::File> {
        self.inner.take_stdout()
    }

    pub(crate) fn take_stderr(&mut self) -> Option<std::fs::File> {
        self.inner.take_stderr()
    }

    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.inner.try_wait()
    }

    pub(crate) fn kill(&mut self) -> std::io::Result<()> {
        self.inner.kill()
    }
}

/// 受监管的异步子进程封装（Windows 基于 `CreateProcessW(CREATE_SUSPENDED)` + Job Object 零空窗启动）
#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
pub(crate) struct SupervisedAsyncChild {
    inner: os_adapter::OsSupervisedAsyncChild,
}

/// 启动受监管异步子进程并原子绑定进程树句柄
#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
pub(crate) fn spawn_supervised_async(
    mut cmd: std::process::Command,
) -> std::io::Result<(SupervisedAsyncChild, ProcessTreeHandle)> {
    let token = next_process_tree_token();
    cmd.env(PROCESS_TREE_ID_ENV, &token.tree_id);
    cmd.env(PROCESS_TREE_NONCE_ENV, &token.nonce);
    prepare_process_group(&mut cmd);
    let (inner, state) = os_adapter::spawn_supervised_async(cmd, token)?;
    let tree = ProcessTreeHandle {
        inner: state,
        pipe_monitor: PipeEofMonitor::unpiped(),
    };
    Ok((SupervisedAsyncChild { inner }, tree))
}

#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
impl SupervisedAsyncChild {
    pub(crate) fn id(&self) -> Option<u32> {
        self.inner.id()
    }

    pub(crate) fn spawn_stdout_reader(
        &mut self,
        sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        monitor: PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
        self.inner.spawn_stdout_reader(sink, monitor)
    }

    pub(crate) fn spawn_stderr_reader(
        &mut self,
        sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        monitor: PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
        self.inner.spawn_stderr_reader(sink, monitor)
    }

    pub(crate) fn spawn_stdout_consumer<F>(
        &mut self,
        on_chunk: F,
        monitor: PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
    where
        F: FnMut(&[u8]) + Send + 'static,
    {
        self.inner.spawn_stdout_consumer(on_chunk, monitor)
    }

    pub(crate) fn spawn_stderr_consumer<F>(
        &mut self,
        on_chunk: F,
        monitor: PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
    where
        F: FnMut(&[u8]) + Send + 'static,
    {
        self.inner.spawn_stderr_consumer(on_chunk, monitor)
    }

    pub(crate) async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.inner.wait().await
    }

    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.inner.try_wait()
    }

    pub(crate) fn start_kill(&mut self) -> std::io::Result<()> {
        self.inner.start_kill()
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

/// 通过平台原生语义将临时文件原子替换至目标路径（POSIX 使用 `rename(2)`，Windows 使用 `MoveFileExW`，绝不先删除旧目标文件）
pub fn atomic_replace_file(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    os_adapter::atomic_replace_file(src, dst)
}

/// 读取文件或目录自身底层文件系统节点身份（不跟随符号链接与重解析点）
pub fn symlink_file_identity(path: &std::path::Path) -> std::io::Result<FileIdentity> {
    os_adapter::symlink_file_identity(path)
}

/// 跨平台检测路径自身是否为符号链接或 Windows 重解析点（含 Junction、Mount Point 等，绝不跟随链接目标）
pub fn is_symlink_or_reparse_point(path: &std::path::Path) -> std::io::Result<bool> {
    os_adapter::is_symlink_or_reparse_point(path)
}

/// 跨平台以不跟随符号链接或重解析点的方式校验常规文件并读取底层身份、硬链接数与只读状态
pub fn inspect_regular_file_nofollow(
    path: &std::path::Path,
) -> std::io::Result<RegularFileNoFollowInfo> {
    os_adapter::inspect_regular_file_nofollow(path)
}

/// 跨平台以不跟随符号链接或重解析点的方式校验常规文件并读取其底层文件节点身份（拒绝目录与一切链接/重解析点）
pub fn open_regular_file_identity_nofollow(
    path: &std::path::Path,
) -> std::io::Result<FileIdentity> {
    os_adapter::open_regular_file_identity_nofollow(path)
}

/// 跨平台以不跟随符号链接与重解析点的方式打开并钉住目录句柄，贯穿写入期间固定目标目录身份
pub fn open_pinned_directory_nofollow(
    path: &std::path::Path,
) -> std::io::Result<PinnedDirectoryHandle> {
    Ok(PinnedDirectoryHandle {
        inner: os_adapter::open_pinned_directory_nofollow(path)?,
    })
}

/// 通过平台原生语义执行原子无覆盖目录交付（macOS `renamex_np(RENAME_EXCL)`、Windows `MoveFileExW(0)`、Linux `renameat2(RENAME_NOREPLACE)`，绝不回退非原子检查再 `fs::rename`）
pub fn rename_dir_no_replace(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    os_adapter::rename_dir_no_replace(from, to)
}

/// 探测指定已存在目录所在实际卷/目录的大小写敏感性（返回 `true` 表示区分大小写，`false` 表示不区分大小写）
pub fn is_dir_case_sensitive(dir: &std::path::Path) -> bool {
    os_adapter::is_dir_case_sensitive(dir)
}

/// 非阻塞读取常规文件内容：允许跟随指向普通文件的符号链接，但绝不在 FIFO/命名管道、socket 或设备节点上挂起（RES-R1-P1-11）
pub fn read_regular_file_nonblocking(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    os_adapter::read_regular_file_nonblocking(path)
}

/// 零阻塞元数据核验：若路径存在（含符号链接目标）且既非常规文件也非目录（例如 FIFO/命名管道、socket、字符/块设备），立即返回错误以防后续 Git 子进程或探测永久阻塞（RES-R1-P1-11）
pub fn reject_special_non_regular_entry(path: &std::path::Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(lmeta) => {
            if !lmeta.file_type().is_symlink()
                && !lmeta.file_type().is_file()
                && !lmeta.file_type().is_dir()
            {
                return Err(format!(
                    "Path '{}' is a special non-regular file (FIFO/socket/device)",
                    path.display()
                ));
            }
            if lmeta.file_type().is_symlink() {
                if let Ok(tmeta) = std::fs::metadata(path) {
                    if !tmeta.file_type().is_file() && !tmeta.file_type().is_dir() {
                        return Err(format!(
                            "Symlink '{}' targets a special non-regular file (FIFO/socket/device)",
                            path.display()
                        ));
                    }
                }
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Ok(()),
    }
}

/// 跨平台测试辅助：创建严格指向目标文件的符号链接（Windows 调用 `symlink_file`，绝不静默跳过或退化为目录联接）
pub fn create_file_symlink_for_test(
    target: &std::path::Path,
    link: &std::path::Path,
) -> std::io::Result<()> {
    os_adapter::create_file_symlink_for_test(target, link)
}

/// 跨平台测试辅助：创建指向目标目录的符号链接或 Windows 目录重解析点（`mklink /J`，强制 `CREATE_NO_WINDOW`）
pub fn create_dir_reparse_or_symlink_for_test(
    target_dir: &std::path::Path,
    link: &std::path::Path,
) -> std::io::Result<()> {
    os_adapter::create_dir_reparse_or_symlink_for_test(target_dir, link)
}

/// 解析平台受信任系统绝对路径下的 `curl` 可执行文件（校验存在、规范路径、常规文件与权限安全性，绝不盲信完整宿主 `PATH`）
pub fn resolve_trusted_curl_binary() -> Result<std::path::PathBuf, String> {
    os_adapter::resolve_trusted_curl_binary()
}

/// 返回供受信任 `curl` 子进程使用的最小受信任系统 `PATH` 环境变量值（不包含任意宿主可写目录）
pub fn trusted_curl_path_env() -> String {
    os_adapter::trusted_curl_path_env()
}

/// 操作系统原生进程内凭据 API 的受控错误分类与数字状态码（零系统诊断原文透传）
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeKeychainError {
    AccessDenied(i32),
    NotFound,
    Unavailable(i32),
    Io(i32),
}

/// 通过操作系统原生进程内凭据 API 写入或覆盖密钥（零子进程、零命令行参数、零环境变量传递）
#[allow(dead_code)]
pub(crate) fn os_keychain_set_secret(
    service: &str,
    account: &str,
    secret: &[u8],
) -> Result<(), NativeKeychainError> {
    os_adapter::keychain_set_secret(service, account, secret)
}

/// 通过操作系统原生进程内凭据 API 读取密钥（零子进程）
#[allow(dead_code)]
pub(crate) fn os_keychain_get_secret(
    service: &str,
    account: &str,
) -> Result<Vec<u8>, NativeKeychainError> {
    os_adapter::keychain_get_secret(service, account)
}

/// 通过操作系统原生进程内凭据 API 删除密钥（零子进程）
#[allow(dead_code)]
pub(crate) fn os_keychain_delete_secret(
    service: &str,
    account: &str,
) -> Result<(), NativeKeychainError> {
    os_adapter::keychain_delete_secret(service, account)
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

        // 7. 未绑定 Job Object 且 taskkill 返回 AlreadyExited（无论 root_exited_early 真假）-> 保守返回 ExitUnconfirmed
        for root_exited in [false, true] {
            let mut ops7 = MockWinOps {
                terminate_job_results: [].into(),
                fallback_results: [Ok(ProcessSignalOutcome::AlreadyExited)].into(),
                alive_results: [].into(),
                job_calls: 0,
                fallback_calls: 0,
                alive_calls: 0,
            };
            let out7 = execute_windows_termination_policy(
                &mut ops7,
                4242,
                WindowsSupervisionPolicy {
                    job_assigned: false,
                    root_exited_early: root_exited,
                    ..base_policy
                },
                |_| {},
            );
            assert!(
                matches!(out7, TerminationOutcome::ExitUnconfirmed(_)),
                "Expected ExitUnconfirmed when !job_assigned and AlreadyExited (root_exited_early={root_exited}), got {out7:?}"
            );
            assert_eq!(ops7.job_calls, 0);
            assert_eq!(ops7.fallback_calls, 1);
        }
    }

    #[test]
    fn pipe_eof_monitor_tracks_stdout_and_stderr_completion() {
        assert!(PipeEofMonitor::unpiped().all_pipes_eof());
        assert!(!PipeEofMonitor::unpiped().has_read_failure());
        assert!(PipeEofMonitor::new(false, false).all_pipes_eof());

        let monitor = PipeEofMonitor::new(true, true);
        assert!(!monitor.all_pipes_eof());
        assert!(!monitor.is_stdout_eof());
        assert!(!monitor.is_stderr_eof());
        assert!(!monitor.has_read_failure());

        monitor.mark_stdout_eof();
        assert!(monitor.is_stdout_eof());
        assert!(!monitor.is_stderr_eof());
        assert!(!monitor.all_pipes_eof());

        monitor.mark_stderr_eof();
        assert!(monitor.is_stderr_eof());
        assert!(monitor.all_pipes_eof());
        assert!(!monitor.has_read_failure());

        let stdout_only = PipeEofMonitor::new(true, false);
        assert!(!stdout_only.all_pipes_eof());
        stdout_only
            .stdout_flag()
            .store(true, std::sync::atomic::Ordering::Release);
        assert!(stdout_only.all_pipes_eof());
    }

    #[test]
    fn pipe_eof_monitor_distinguishes_read_failure_from_real_eof() {
        // 1. 纯读取失败绝不能置位 EOF 或通过 all_pipes_eof
        let fail_both = PipeEofMonitor::new(true, true);
        fail_both.mark_stdout_failed();
        assert!(fail_both.has_read_failure());
        assert!(fail_both.is_stdout_failed());
        assert!(!fail_both.is_stdout_eof());
        assert!(!fail_both.all_pipes_eof());
        fail_both.mark_stderr_failed();
        assert!(fail_both.is_stderr_failed());
        assert!(!fail_both.all_pipes_eof());

        // 2. 单通 EOF + 单通失败：绝不能视为全部 EOF 或 ConfirmedExited
        let one_eof_one_fail = PipeEofMonitor::new(true, true);
        one_eof_one_fail.mark_stdout_eof();
        one_eof_one_fail.mark_stderr_failed();
        assert!(one_eof_one_fail.is_stdout_eof());
        assert!(!one_eof_one_fail.is_stderr_eof());
        assert!(one_eof_one_fail.has_read_failure());
        assert!(!one_eof_one_fail.all_pipes_eof());

        let finalized_fail = finalize_termination_with_pipes(
            TerminationOutcome::ConfirmedExited,
            "Windows",
            4242,
            &one_eof_one_fail,
            200,
        );
        match finalized_fail {
            TerminationOutcome::ExitUnconfirmed(detail) => {
                assert!(detail.contains("exit unconfirmed"), "got: {detail}");
                assert!(detail.contains("pipe read failure"), "got: {detail}");
                assert!(detail.contains("stderr"), "got: {detail}");
            }
            other => panic!("expected ExitUnconfirmed on stderr read failure, got {other:?}"),
        }

        // 3. 防御性检查：即使某通道同时存在 EOF 与失败标记，all_pipes_eof 与 is_stdout_eof 仍为 false
        let defensive = PipeEofMonitor::new(true, true);
        defensive.mark_stdout_eof();
        defensive.mark_stderr_eof();
        defensive
            .stdout_failed_flag()
            .store(true, std::sync::atomic::Ordering::Release);
        assert!(defensive.has_read_failure());
        assert!(!defensive.is_stdout_eof());
        assert!(!defensive.all_pipes_eof());

        // 4. 异常 Drop 场景（读取守卫在未达 Ok(0) 时提前析构仅标记失败，绝不置 EOF）
        let dropped_monitor = PipeEofMonitor::new(true, true);
        dropped_monitor.mark_stderr_eof();
        {
            struct EarlyDropReaderGuard {
                monitor: PipeEofMonitor,
                saw_eof: bool,
            }
            impl Drop for EarlyDropReaderGuard {
                fn drop(&mut self) {
                    if !self.saw_eof {
                        self.monitor.mark_stdout_failed();
                    }
                }
            }
            let _guard = EarlyDropReaderGuard {
                monitor: dropped_monitor.clone(),
                saw_eof: false,
            };
        }
        assert!(dropped_monitor.has_read_failure());
        assert!(!dropped_monitor.is_stdout_eof());
        assert!(!dropped_monitor.all_pipes_eof());

        // 5. 未达 EOF 且无读取失败 -> 超时收敛为 ExitUnconfirmed（含 pipe/EOF 诊断）
        let pending_monitor = PipeEofMonitor::new(true, true);
        pending_monitor.mark_stdout_eof();
        let finalized_timeout = finalize_termination_with_pipes(
            TerminationOutcome::ConfirmedExited,
            "POSIX",
            4242,
            &pending_monitor,
            200,
        );
        match finalized_timeout {
            TerminationOutcome::ExitUnconfirmed(detail) => {
                assert!(detail.contains("exit unconfirmed"), "got: {detail}");
                assert!(
                    detail.contains("stdout/stderr pipes did not reach EOF"),
                    "got: {detail}"
                );
            }
            other => panic!("expected ExitUnconfirmed on pending pipe EOF, got {other:?}"),
        }

        // 6. 真实 POSIX 同步终止路径：即便短命子进程已退出，只要存在管道读取失败也绝不返回 ConfirmedExited
        if matches!(
            current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.args(["-c", "exit 0"]);
            let mut tree = ProcessTreeHandle::prepare(&mut cmd);
            let mut child = cmd.spawn().expect("spawn short sh for pipe failure check");
            tree.attach_pid(child.id());
            tree.set_pipe_eof_monitor(dropped_monitor);
            std::thread::sleep(std::time::Duration::from_millis(25));
            let outcome = tree.terminate_tree_sync(
                true,
                std::time::Duration::from_millis(100),
                std::time::Duration::from_millis(300),
                || {
                    let _ = child.try_wait();
                },
            );
            match outcome {
                TerminationOutcome::ExitUnconfirmed(detail) => {
                    assert!(detail.contains("exit unconfirmed"), "got: {detail}");
                    assert!(detail.contains("pipe read failure"), "got: {detail}");
                }
                other => {
                    panic!("expected ExitUnconfirmed when pipe read failed, got {other:?}");
                }
            }
        }
    }

    #[cfg(not(platform_branch_harness))]
    #[test]
    fn async_stream_reader_marks_failure_on_error_and_abort_never_eof() {
        struct ErrorStream(std::io::ErrorKind);
        impl tokio::io::AsyncRead for ErrorStream {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
                _buf: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Err(std::io::Error::new(self.0, "injected read error")))
            }
        }

        struct PendingStream(Option<tokio::sync::oneshot::Sender<()>>);
        impl tokio::io::AsyncRead for PendingStream {
            fn poll_read(
                mut self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
                _buf: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                if let Some(tx) = self.0.take() {
                    let _ = tx.send(());
                }
                std::task::Poll::Pending
            }
        }

        struct EofStream;
        impl tokio::io::AsyncRead for EofStream {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
                _buf: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Ok(()))
            }
        }

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            // 1. BrokenPipe 读取错误只标记 failed，绝不置 EOF
            let mon_bp = PipeEofMonitor::new(true, false);
            let sink_bp = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let res_bp = read_tokio_stream_into(
                ErrorStream(std::io::ErrorKind::BrokenPipe),
                sink_bp,
                mon_bp.stdout_flag(),
                mon_bp.stdout_failed_flag(),
            )
            .await;
            assert!(res_bp.is_err());
            assert!(mon_bp.has_read_failure());
            assert!(!mon_bp.is_stdout_eof());
            assert!(!mon_bp.all_pipes_eof());

            // 2. 普通 I/O 读取错误只标记 failed，绝不置 EOF
            let mon_io = PipeEofMonitor::new(true, false);
            let sink_io = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let res_io = read_tokio_stream_into(
                ErrorStream(std::io::ErrorKind::Other),
                sink_io,
                mon_io.stdout_flag(),
                mon_io.stdout_failed_flag(),
            )
            .await;
            assert!(res_io.is_err());
            assert!(mon_io.has_read_failure());
            assert!(!mon_io.is_stdout_eof());
            assert!(!mon_io.all_pipes_eof());

            // 3a. Future 在首次 poll 前被直接 Drop，守卫仍可靠标记 failed，绝不置 EOF
            let mon_drop = PipeEofMonitor::new(true, false);
            let sink_drop = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let unpolled_fut = read_tokio_stream_into(
                PendingStream(None),
                sink_drop,
                mon_drop.stdout_flag(),
                mon_drop.stdout_failed_flag(),
            );
            drop(unpolled_fut);
            assert!(mon_drop.has_read_failure());
            assert!(!mon_drop.is_stdout_eof());
            assert!(!mon_drop.all_pipes_eof());

            // 3b. 任务进入 poll 后被 abort，守卫可靠标记 failed，绝不置 EOF
            let mon_abort = PipeEofMonitor::new(true, false);
            let sink_abort = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let (polled_tx, polled_rx) = tokio::sync::oneshot::channel();
            let handle = tokio::spawn(read_tokio_stream_into(
                PendingStream(Some(polled_tx)),
                sink_abort,
                mon_abort.stdout_flag(),
                mon_abort.stdout_failed_flag(),
            ));
            let _ = polled_rx.await;
            handle.abort();
            let _ = handle.await;
            assert!(mon_abort.has_read_failure());
            assert!(!mon_abort.is_stdout_eof());
            assert!(!mon_abort.all_pipes_eof());

            // 4. 真实 Ok(0) 仅置 EOF，不置 failed
            let mon_ok = PipeEofMonitor::new(true, false);
            let sink_ok = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let res_ok = read_tokio_stream_into(
                EofStream,
                sink_ok,
                mon_ok.stdout_flag(),
                mon_ok.stdout_failed_flag(),
            )
            .await;
            assert!(res_ok.is_ok());
            assert!(!mon_ok.has_read_failure());
            assert!(mon_ok.is_stdout_eof());
            assert!(mon_ok.all_pipes_eof());
        });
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

        let env_pids = vec![200];
        let descendants = compute_posix_descendants(
            &rows,
            &env_pids,
            100,
            ProcessIdentityState::Matched,
            99,
            Some(500),
        );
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

    #[test]
    fn posix_native_env_parsers_require_dual_tokens_and_valid_envp_boundary() {
        fn build_procargs2(
            argc: i32,
            exec_path: &[u8],
            padding_nuls: usize,
            argv: &[&[u8]],
            envp: &[&[u8]],
        ) -> Vec<u8> {
            let mut buf = Vec::new();
            buf.extend_from_slice(&argc.to_le_bytes());
            buf.extend_from_slice(exec_path);
            buf.push(0);
            buf.resize(buf.len() + padding_nuls, 0);
            for arg in argv {
                buf.extend_from_slice(arg);
                buf.push(0);
            }
            for env in envp {
                buf.extend_from_slice(env);
                buf.push(0);
            }
            buf
        }

        // 1. 高熵双令牌生成器连续调用返回唯一非空令牌
        let tok1 = next_process_tree_token();
        let tok2 = next_process_tree_token();
        assert_ne!(tok1.tree_id, tok2.tree_id);
        assert_ne!(tok1.nonce, tok2.nonce);
        assert!(tok1.tree_id.len() >= 32);
        assert_eq!(tok1.nonce.len(), 32);

        // 2. macOS argc=2 原地拆分 argv 伪造反例（缺少 NONCE）绝不命中
        let split_argv_decoy = build_procargs2(
            2,
            b"/usr/bin/viewer",
            2,
            &[b"viewer", b"--option"],
            &[b"TURRET_PROCESS_TREE_ID=99-1", b"PATH=/usr/bin"],
        );
        assert!(!parse_macos_procargs2_has_tree_tokens(
            &split_argv_decoy,
            "99-1",
            "deadbeef01234567"
        ));

        // 3. argv 含伪装串且 envp 仅含不同前缀 99-10 -> 99-1 绝不命中
        let decoy_buf = build_procargs2(
            3,
            b"/usr/bin/viewer",
            3,
            &[
                b"viewer",
                b"TURRET_PROCESS_TREE_ID=99-1",
                b"TURRET_PROCESS_TREE_NONCE=nonce-a",
            ],
            &[
                b"PATH=/usr/bin",
                b"TURRET_PROCESS_TREE_ID=99-10",
                b"TURRET_PROCESS_TREE_NONCE=nonce-a",
            ],
        );
        assert!(!parse_macos_procargs2_has_tree_tokens(
            &decoy_buf, "99-1", "nonce-a"
        ));
        assert!(parse_macos_procargs2_has_tree_tokens(
            &decoy_buf, "99-10", "nonce-a"
        ));

        // 4. 仅含单个变量（仅 ID 或仅 NONCE）绝不命中
        let only_id = build_procargs2(
            1,
            b"/bin/sh",
            1,
            &[b"sh"],
            &[b"PATH=/usr/bin", b"TURRET_PROCESS_TREE_ID=99-1"],
        );
        assert!(!parse_macos_procargs2_has_tree_tokens(
            &only_id, "99-1", "nonce-a"
        ));
        let only_nonce = build_procargs2(
            1,
            b"/bin/sh",
            1,
            &[b"sh"],
            &[b"PATH=/usr/bin", b"TURRET_PROCESS_TREE_NONCE=nonce-a"],
        );
        assert!(!parse_macos_procargs2_has_tree_tokens(
            &only_nonce,
            "99-1",
            "nonce-a"
        ));

        // 5. 匹配项之前含非法 argv 残片（无 '='、空 key、以 '-' 开头选项、键含空格）绝不命中
        for illegal in [
            b"leftover_arg".as_slice(),
            b"=empty_key".as_slice(),
            b"--flag=val".as_slice(),
            b"bad key=val".as_slice(),
        ] {
            let poisoned = build_procargs2(
                2,
                b"/usr/bin/viewer",
                2,
                &[b"viewer", b"--option"],
                &[
                    illegal,
                    b"TURRET_PROCESS_TREE_ID=99-1",
                    b"TURRET_PROCESS_TREE_NONCE=nonce-a",
                ],
            );
            assert!(
                !parse_macos_procargs2_has_tree_tokens(&poisoned, "99-1", "nonce-a"),
                "illegal prefix {:?} must invalidate macOS envp match",
                String::from_utf8_lossy(illegal)
            );

            let mut linux_poisoned = Vec::new();
            linux_poisoned.extend_from_slice(b"PATH=/usr/bin\0");
            linux_poisoned.extend_from_slice(illegal);
            linux_poisoned.push(0);
            linux_poisoned.extend_from_slice(
                b"TURRET_PROCESS_TREE_ID=99-1\0TURRET_PROCESS_TREE_NONCE=nonce-a\0",
            );
            assert!(
                !parse_proc_environ_has_tree_tokens(&linux_poisoned, "99-1", "nonce-a"),
                "illegal prefix {:?} must invalidate Linux environ match",
                String::from_utf8_lossy(illegal)
            );
        }

        // 6. 完整双变量真实 envp（任意顺序）精确命中
        let hit_buf = build_procargs2(
            2,
            b"/bin/sh",
            2,
            &[b"sh", b"-c"],
            &[
                b"HOME=/tmp",
                b"TURRET_PROCESS_TREE_ID=99-1",
                b"TERM=xterm",
                b"TURRET_PROCESS_TREE_NONCE=nonce-a",
            ],
        );
        assert!(parse_macos_procargs2_has_tree_tokens(
            &hit_buf, "99-1", "nonce-a"
        ));

        let hit_reversed = build_procargs2(
            0,
            b"/bin/sh",
            1,
            &[],
            &[
                b"TURRET_PROCESS_TREE_NONCE=nonce-a",
                b"TURRET_PROCESS_TREE_ID=99-1",
            ],
        );
        assert!(parse_macos_procargs2_has_tree_tokens(
            &hit_reversed,
            "99-1",
            "nonce-a"
        ));

        // 边界情况：空令牌、截断缓冲
        assert!(!parse_macos_procargs2_has_tree_tokens(
            &hit_buf, "", "nonce-a"
        ));
        assert!(!parse_macos_procargs2_has_tree_tokens(&hit_buf, "99-1", ""));
        assert!(!parse_macos_procargs2_has_tree_tokens(
            &[1, 0, 0],
            "99-1",
            "nonce-a"
        ));
        assert!(!parse_macos_procargs2_has_tree_tokens(
            &hit_buf[..12],
            "99-1",
            "nonce-a"
        ));

        // 7. Linux /proc/<pid>/environ 双变量精确匹配与单变量拒绝
        let environ_decoy =
            b"PATH=/usr/bin\0ARG=TURRET_PROCESS_TREE_ID=99-1\0TURRET_PROCESS_TREE_ID=99-10\0TURRET_PROCESS_TREE_NONCE=nonce-a\0";
        assert!(!parse_proc_environ_has_tree_tokens(
            environ_decoy,
            "99-1",
            "nonce-a"
        ));
        assert!(parse_proc_environ_has_tree_tokens(
            environ_decoy,
            "99-10",
            "nonce-a"
        ));

        let environ_single = b"PATH=/usr/bin\0TURRET_PROCESS_TREE_ID=99-1\0";
        assert!(!parse_proc_environ_has_tree_tokens(
            environ_single,
            "99-1",
            "nonce-a"
        ));

        let environ_hit =
            b"PATH=/usr/bin\0TURRET_PROCESS_TREE_NONCE=nonce-a\0TURRET_PROCESS_TREE_ID=99-1\0";
        assert!(parse_proc_environ_has_tree_tokens(
            environ_hit,
            "99-1",
            "nonce-a"
        ));
        assert!(!parse_proc_environ_has_tree_tokens(
            environ_hit,
            "",
            "nonce-a"
        ));
        assert!(!parse_proc_environ_has_tree_tokens(environ_hit, "99-1", ""));
    }

    #[test]
    fn posix_process_identity_rejects_pid_reuse_and_detached_group_signals() {
        let mac_root = ProcessStartTime::MacOs {
            sec: 1_700_000_100,
            usec: 500_000,
        };
        let mac_same = ProcessStartTime::MacOs {
            sec: 1_700_000_100,
            usec: 500_000,
        };
        let mac_reused = ProcessStartTime::MacOs {
            sec: 1_700_000_100,
            usec: 500_001,
        };
        let mac_jitter_ok = ProcessStartTime::MacOs {
            sec: 1_700_000_099,
            usec: 0,
        };
        let mac_too_old = ProcessStartTime::MacOs {
            sec: 1_700_000_098,
            usec: 999_999,
        };

        // 1. 四态身份分类：严格区分 Matched / Changed / DefinitelyExited / Unverifiable，严禁将读取启动时间失败折叠为已退出
        assert_eq!(
            classify_process_identity_state(Ok(true), Some(mac_root), Some(mac_same)),
            ProcessIdentityState::Matched
        );
        assert_eq!(
            classify_process_identity_state(Ok(true), Some(mac_root), Some(mac_reused)),
            ProcessIdentityState::Changed
        );
        assert_eq!(
            classify_process_identity_state(Ok(false), Some(mac_root), None),
            ProcessIdentityState::DefinitelyExited
        );
        assert_eq!(
            classify_process_identity_state(Ok(false), None, None),
            ProcessIdentityState::DefinitelyExited
        );
        assert_eq!(
            classify_process_identity_state(Ok(true), Some(mac_root), None),
            ProcessIdentityState::Unverifiable
        );
        assert_eq!(
            classify_process_identity_state(Ok(true), None, Some(mac_same)),
            ProcessIdentityState::Unverifiable
        );
        assert_eq!(
            classify_process_identity_state(Err(()), Some(mac_root), None),
            ProcessIdentityState::Unverifiable
        );

        let linux_root = ProcessStartTime::LinuxJiffies(50_000);
        assert_eq!(
            classify_process_identity_state(
                Ok(true),
                Some(linux_root),
                Some(ProcessStartTime::LinuxJiffies(50_000))
            ),
            ProcessIdentityState::Matched
        );
        assert_eq!(
            classify_process_identity_state(
                Ok(true),
                Some(linux_root),
                Some(ProcessStartTime::LinuxJiffies(50_001))
            ),
            ProcessIdentityState::Changed
        );
        assert_eq!(
            classify_process_identity_state(Ok(true), Some(linux_root), None),
            ProcessIdentityState::Unverifiable
        );

        // 2. 仅 Matched 允许发信号；Unverifiable 拒绝发信号且必须保留追踪
        assert!(verify_process_identity_before_signal(
            ProcessIdentityState::Matched
        ));
        assert!(!verify_process_identity_before_signal(
            ProcessIdentityState::Changed
        ));
        assert!(!verify_process_identity_before_signal(
            ProcessIdentityState::DefinitelyExited
        ));
        assert!(!verify_process_identity_before_signal(
            ProcessIdentityState::Unverifiable
        ));
        assert_eq!(
            decide_tracked_target_action(ProcessIdentityState::Matched),
            TrackedTargetDecision::SignalAndKeep
        );
        assert_eq!(
            decide_tracked_target_action(ProcessIdentityState::DefinitelyExited),
            TrackedTargetDecision::RemoveWithoutSignal
        );
        assert_eq!(
            decide_tracked_target_action(ProcessIdentityState::Changed),
            TrackedTargetDecision::RemoveWithoutSignal
        );
        assert_eq!(
            decide_tracked_target_action(ProcessIdentityState::Unverifiable),
            TrackedTargetDecision::KeepWithoutSignalUnverifiable
        );

        // 3. 启动时间不早于根进程过滤（macOS 允许 1 秒抖动，Linux 严格 >=）
        assert!(mac_same.is_not_older_than_root(mac_root));
        assert!(mac_jitter_ok.is_not_older_than_root(mac_root));
        assert!(!mac_too_old.is_not_older_than_root(mac_root));
        assert!(ProcessStartTime::LinuxJiffies(50_000).is_not_older_than_root(linux_root));
        assert!(ProcessStartTime::LinuxJiffies(50_001).is_not_older_than_root(linux_root));
        assert!(!ProcessStartTime::LinuxJiffies(49_999).is_not_older_than_root(linux_root));

        // 4. 脱组后代（pgid != root_pid）与根非 Matched（已退出 / PID 复用 / 无法核验）一律禁止发送 PGID 信号
        assert!(!should_signal_root_pgid(
            200,
            100,
            99,
            Some(99),
            ProcessIdentityState::Matched
        ));
        assert!(!should_signal_root_pgid(
            100,
            100,
            99,
            Some(99),
            ProcessIdentityState::Changed
        ));
        assert!(!should_signal_root_pgid(
            100,
            100,
            99,
            Some(99),
            ProcessIdentityState::DefinitelyExited
        ));
        assert!(!should_signal_root_pgid(
            100,
            100,
            99,
            Some(99),
            ProcessIdentityState::Unverifiable
        ));
        assert!(!should_signal_root_pgid(
            99,
            99,
            99,
            Some(99),
            ProcessIdentityState::Matched
        ));
        assert!(!should_signal_root_pgid(
            1,
            1,
            99,
            Some(99),
            ProcessIdentityState::Matched
        ));
        assert!(should_signal_root_pgid(
            100,
            100,
            99,
            Some(99),
            ProcessIdentityState::Matched
        ));

        // 5. 根非 Matched 时，compute_posix_descendants 严禁以数字 root_pid 或 pgid == root_pid 展开无关进程，
        // 但仍精确保留经高熵双因子令牌验证的 env_matched_pids 及其合法子孙
        let ps_rows = vec![
            PsTreeRow {
                pid: 100,
                ppid: 1,
                pgid: 100,
            },
            PsTreeRow {
                pid: 101,
                ppid: 100,
                pgid: 100,
            },
            PsTreeRow {
                pid: 102,
                ppid: 1,
                pgid: 100,
            },
            PsTreeRow {
                pid: 200,
                ppid: 1,
                pgid: 200,
            },
            PsTreeRow {
                pid: 201,
                ppid: 200,
                pgid: 200,
            },
        ];
        for non_matched in [
            ProcessIdentityState::Changed,
            ProcessIdentityState::DefinitelyExited,
            ProcessIdentityState::Unverifiable,
        ] {
            let no_env = compute_posix_descendants(&ps_rows, &[], 100, non_matched, 99, Some(99));
            assert!(
                no_env.is_empty(),
                "non-matched root ({non_matched:?}) must not expand by numeric root_pid or pgid, got {no_env:?}"
            );

            let with_env =
                compute_posix_descendants(&ps_rows, &[200], 100, non_matched, 99, Some(99));
            assert_eq!(
                with_env,
                vec![200, 201],
                "env-token verified descendants should still be tracked when root is {non_matched:?}"
            );
        }

        let matched_expanded = compute_posix_descendants(
            &ps_rows,
            &[200],
            100,
            ProcessIdentityState::Matched,
            99,
            Some(99),
        );
        assert_eq!(matched_expanded, vec![101, 102, 200, 201]);
    }

    #[cfg(not(platform_branch_harness))]
    #[test]
    fn task_abort_guard_moves_into_async_task_and_never_drops_early() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            // 1. 外层构造守卫并移入 tokio::spawn，外层返回后任务未完成前绝不提前析构误置失败；正常完成后 mark_completed 保持未失败
            let eof_ok = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let failed_ok = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (tx_ok, rx_ok) = tokio::sync::oneshot::channel::<()>();

            let spawn_wrapped =
                |eof: std::sync::Arc<std::sync::atomic::AtomicBool>,
                 failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
                 rx: tokio::sync::oneshot::Receiver<()>| {
                    let abort_guard = TaskAbortGuard::new(eof, failed);
                    tokio::spawn(async move {
                        let _ = rx.await;
                        abort_guard.mark_completed();
                    })
                };

            let handle_ok = spawn_wrapped(
                std::sync::Arc::clone(&eof_ok),
                std::sync::Arc::clone(&failed_ok),
                rx_ok,
            );
            // 外层闭包已返回，守卫必须仍在异步任务内存活，未置位 failed_ok
            tokio::task::yield_now().await;
            assert!(
                !failed_ok.load(std::sync::atomic::Ordering::Acquire),
                "TaskAbortGuard must not drop before async task finishes"
            );
            eof_ok.store(true, std::sync::atomic::Ordering::Release);
            let _ = tx_ok.send(());
            handle_ok.await.expect("task ok joined");
            assert!(!failed_ok.load(std::sync::atomic::Ordering::Acquire));

            // 2. 任务在未达 EOF 前被 abort 时，守卫必须可靠置位 failed_flag
            let eof_abort = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let failed_abort = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (_tx_abort, rx_abort) = tokio::sync::oneshot::channel::<()>();
            let handle_abort = spawn_wrapped(
                std::sync::Arc::clone(&eof_abort),
                std::sync::Arc::clone(&failed_abort),
                rx_abort,
            );
            assert!(!failed_abort.load(std::sync::atomic::Ordering::Acquire));
            handle_abort.abort();
            let _ = handle_abort.await;
            assert!(
                failed_abort.load(std::sync::atomic::Ordering::Acquire),
                "aborting task before EOF must mark failed_flag"
            );

            // 3. 若已观测到真实 EOF，即便任务提前结束也不误置 failed_flag
            let eof_seen = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let failed_seen = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (_tx_seen, rx_seen) = tokio::sync::oneshot::channel::<()>();
            let handle_seen = spawn_wrapped(
                std::sync::Arc::clone(&eof_seen),
                std::sync::Arc::clone(&failed_seen),
                rx_seen,
            );
            handle_seen.abort();
            let _ = handle_seen.await;
            assert!(!failed_seen.load(std::sync::atomic::Ordering::Acquire));
        });
    }

    #[test]
    fn posix_pipe_confirmation_tracker_latches_unknown_holder_and_blocks_confirmed_exited() {
        // 1. 追踪集合为空时双管道已达真实 EOF -> 允许 ConfirmedExited
        let clean_monitor = PipeEofMonitor::new(true, true);
        clean_monitor.mark_stdout_eof();
        clean_monitor.mark_stderr_eof();
        let mut clean_tracker = PosixPipeConfirmationTracker::default();
        assert_eq!(
            clean_tracker.evaluate_when_tracked_empty("POSIX", 1234, &clean_monitor),
            Some(TerminationOutcome::ConfirmedExited)
        );
        assert!(!clean_tracker.unknown_holder_observed());

        // 2. 一旦在追踪集合为空时观测到管道未全 EOF -> 锁定 unknown_holder_observed = true；
        //    后续即便双管道到达 EOF，严禁升格为 ConfirmedExited，必须返回 ExitUnconfirmed
        let holder_monitor = PipeEofMonitor::new(true, true);
        holder_monitor.mark_stderr_eof();
        let mut holder_tracker = PosixPipeConfirmationTracker::default();
        assert_eq!(
            holder_tracker.evaluate_when_tracked_empty("POSIX", 1234, &holder_monitor),
            None
        );
        assert!(holder_tracker.unknown_holder_observed());

        holder_monitor.mark_stdout_eof();
        assert!(holder_monitor.all_pipes_eof());
        match holder_tracker.evaluate_when_tracked_empty("POSIX", 1234, &holder_monitor) {
            Some(TerminationOutcome::ExitUnconfirmed(detail)) => {
                assert!(detail.contains("untracked pipe holder"), "got: {detail}");
            }
            other => {
                panic!("expected ExitUnconfirmed after unknown_holder_observed, got {other:?}")
            }
        }

        // 3. 真实 POSIX 同步终止循环：根进程退出、无受追踪后代但管道初始未 EOF，随后延迟到达 EOF 仍必须返回 ExitUnconfirmed
        if matches!(
            current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.args(["-c", "exit 0"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut tree = ProcessTreeHandle::prepare(&mut cmd);
            let mut child = cmd
                .spawn()
                .expect("spawn short sh for unknown holder check");
            tree.attach_pid(child.id());

            // 确定性等待短命根进程完成退出与回收，避免固定 sleep 在高负载下未退出导致竞态
            let reap_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut reaped = false;
            while std::time::Instant::now() < reap_deadline {
                if tree
                    .try_wait_std_child(&mut child)
                    .expect("poll short sh exit")
                    .is_some()
                {
                    reaped = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(
                reaped,
                "short sh process should exit and be reaped before terminate_tree_sync"
            );

            let delayed_monitor = PipeEofMonitor::new(true, true);
            let monitor_check = delayed_monitor.clone();
            tree.set_pipe_eof_monitor(delayed_monitor.clone());

            // 确定性握手：第 1 次 try_reap 位于扫描与首次 evaluate_when_tracked_empty 之前；
            // 第 2 次 try_reap 进入管道等待循环时，unknown_holder_observed 已必定锁存，
            // 此时才放行未知持管者关闭管道，彻底消除高负载下 50ms 固定延迟的竞态假绿。
            let (holder_observed_tx, holder_observed_rx) = std::sync::mpsc::sync_channel::<()>(1);
            let (pipes_closed_tx, pipes_closed_rx) = std::sync::mpsc::sync_channel::<()>(1);
            let closer = std::thread::spawn(move || {
                let observed = holder_observed_rx
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .is_ok();
                delayed_monitor.mark_stdout_eof();
                delayed_monitor.mark_stderr_eof();
                let _ = pipes_closed_tx.send(());
                observed
            });

            let mut reap_calls = 0usize;
            let mut holder_observed_tx = Some(holder_observed_tx);
            let outcome = tree.terminate_tree_sync(
                true,
                std::time::Duration::from_millis(100),
                std::time::Duration::from_secs(2),
                || {
                    let _ = child.try_wait();
                    reap_calls += 1;
                    if reap_calls == 2 {
                        if let Some(tx) = holder_observed_tx.take() {
                            let _ = tx.send(());
                            let _ = pipes_closed_rx.recv_timeout(std::time::Duration::from_secs(2));
                        }
                    }
                },
            );
            let handshake_completed = closer.join().expect("delayed eof closer joined");
            assert!(
                handshake_completed,
                "closer thread must wait until terminate_tree_sync latched unknown pipe holder"
            );
            assert!(
                monitor_check.all_pipes_eof(),
                "delayed pipes must have reached EOF during terminate_tree_sync"
            );
            match outcome {
                TerminationOutcome::ExitUnconfirmed(detail) => {
                    assert!(
                        detail.contains("exit unconfirmed"),
                        "unexpected detail: {detail}"
                    );
                    assert!(
                        detail.contains("untracked pipe holder"),
                        "expected untracked pipe holder diagnostic after delayed EOF, got: {detail}"
                    );
                }
                other => panic!(
                    "expected ExitUnconfirmed when pipes reached EOF only after unknown holder was observed, got {other:?}"
                ),
            }
        }
    }

    #[test]
    fn trusted_curl_resolution_enforces_system_paths_and_rejects_untrusted_targets() {
        // 1. Windows SystemRoot 路径校验与缺省回退规则
        assert_eq!(
            build_windows_system32_path_checked(None).expect("default SystemRoot"),
            r"C:\Windows\System32"
        );
        assert_eq!(
            build_windows_system32_path_checked(Some("")).expect("empty SystemRoot"),
            r"C:\Windows\System32"
        );
        assert_eq!(
            build_windows_system32_path_checked(Some(r"D:\Windows\")).expect("custom SystemRoot"),
            r"D:\Windows\System32"
        );
        assert!(parse_windows_system_root(Some(r"\\attacker\share")).is_err());
        assert!(parse_windows_system_root(Some(r"C:\Windows\..\Temp")).is_err());
        assert!(parse_windows_system_root(Some(r"relative\Windows")).is_err());
        assert!(parse_windows_system_root(Some("C:\\Win\0dows")).is_err());
        assert_eq!(
            build_windows_system32_path_fallback(Some(r"\\attacker\share")),
            r"C:\Windows\System32"
        );

        // 2. Unix world-writable 位判定
        assert!(!is_unix_mode_world_writable(0o755));
        assert!(!is_unix_mode_world_writable(0o775));
        assert!(is_unix_mode_world_writable(0o757));
        assert!(is_unix_mode_world_writable(0o777));
        assert!(is_unix_mode_world_writable(0o1777));

        // 3. 受信任最小 PATH 检查
        let min_path = trusted_curl_path_env();
        assert!(!min_path.is_empty());
        match current_platform() {
            PlatformTarget::MacOs | PlatformTarget::Linux => {
                assert_eq!(min_path, "/usr/bin:/bin");
            }
            PlatformTarget::Windows => {
                assert!(
                    min_path.to_ascii_lowercase().ends_with(r"\system32"),
                    "unexpected Windows trusted PATH: {min_path}"
                );
            }
        }

        // 4. POSIX 本地文件系统安全校验矩阵（绝对路径、常规文件、可执行权限、world-writable 与符号链接逃逸）
        if matches!(
            current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            let tmp_root = ExclusiveTempDir::new_or_panic("turret-trusted-curl");
            let trusted_dir = tmp_root.path().join("trusted_sys");
            let trusted_sub = trusted_dir.join("cellar").join("bin");
            let outside_dir = tmp_root.path().join("outside_tmp");
            std::fs::create_dir_all(&trusted_sub).expect("create trusted_sub");
            std::fs::create_dir_all(&outside_dir).expect("create outside_dir");
            os_adapter::set_file_mode(&trusted_dir, 0o755).expect("chmod trusted_dir");
            os_adapter::set_file_mode(&trusted_dir.join("cellar"), 0o755).expect("chmod cellar");
            os_adapter::set_file_mode(&trusted_sub, 0o755).expect("chmod trusted_sub");
            os_adapter::set_file_mode(&outside_dir, 0o755).expect("chmod outside_dir");

            let trusted_dirs = [trusted_dir.as_path()];

            // 4a. 合法常规可执行文件
            let good_curl = trusted_dir.join("curl");
            std::fs::write(&good_curl, "#!/bin/sh\necho ok\n").expect("write good_curl");
            os_adapter::set_file_mode(&good_curl, 0o755).expect("chmod good_curl");
            let resolved_good =
                os_adapter::validate_trusted_curl_candidate(&good_curl, &trusted_dirs)
                    .expect("valid trusted curl must succeed");
            assert_eq!(
                resolved_good,
                std::fs::canonicalize(&good_curl).expect("canonical good_curl")
            );

            // 4b. 拒绝相对路径、不存在路径与目录
            assert!(os_adapter::validate_trusted_curl_candidate(
                std::path::Path::new("curl"),
                &trusted_dirs
            )
            .is_err());
            assert!(os_adapter::validate_trusted_curl_candidate(
                &trusted_dir.join("missing"),
                &trusted_dirs
            )
            .is_err());
            assert!(
                os_adapter::validate_trusted_curl_candidate(&trusted_sub, &trusted_dirs).is_err()
            );

            // 4c. 拒绝不可执行文件（0o644）与 world-writable 文件（0o777）
            let non_exec = trusted_dir.join("curl_non_exec");
            std::fs::write(&non_exec, "#!/bin/sh\n").expect("write non_exec");
            os_adapter::set_file_mode(&non_exec, 0o644).expect("chmod 0644");
            if os_adapter::is_non_root_user() {
                assert!(
                    os_adapter::validate_trusted_curl_candidate(&non_exec, &trusted_dirs).is_err()
                );
            }

            let writable_bin = trusted_dir.join("curl_world_writable");
            std::fs::write(&writable_bin, "#!/bin/sh\n").expect("write writable_bin");
            os_adapter::set_file_mode(&writable_bin, 0o777).expect("chmod 0777");
            assert!(
                os_adapter::validate_trusted_curl_candidate(&writable_bin, &trusted_dirs).is_err()
            );

            // 4d. 接受指向受信任目录内部的符号链接，拒绝逃逸到外部目录的符号链接
            let internal_real = trusted_sub.join("curl_real");
            std::fs::write(&internal_real, "#!/bin/sh\n").expect("write internal_real");
            os_adapter::set_file_mode(&internal_real, 0o755).expect("chmod internal_real");
            let internal_link = trusted_dir.join("curl_link_ok");
            os_adapter::create_file_symlink_for_test(&internal_real, &internal_link)
                .expect("create internal symlink");
            assert!(
                os_adapter::validate_trusted_curl_candidate(&internal_link, &trusted_dirs).is_ok()
            );

            let evil_target = outside_dir.join("evil_curl");
            std::fs::write(&evil_target, "#!/bin/sh\n").expect("write evil_target");
            os_adapter::set_file_mode(&evil_target, 0o755).expect("chmod evil_target");
            let escape_link = trusted_dir.join("curl_link_escape");
            os_adapter::create_file_symlink_for_test(&evil_target, &escape_link)
                .expect("create escape symlink");
            assert!(
                os_adapter::validate_trusted_curl_candidate(&escape_link, &trusted_dirs).is_err()
            );

            // 4e. 拒绝位于 world-writable 规范子目录与 world-writable 候选父目录内的可执行文件
            let writable_sub = trusted_dir.join("writable_sub");
            std::fs::create_dir_all(&writable_sub).expect("create writable_sub");
            let sub_bin = writable_sub.join("curl_in_writable");
            std::fs::write(&sub_bin, "#!/bin/sh\n").expect("write sub_bin");
            os_adapter::set_file_mode(&sub_bin, 0o755).expect("chmod sub_bin");
            os_adapter::set_file_mode(&writable_sub, 0o777).expect("chmod writable_sub 0777");
            let link_to_writable_sub = trusted_dir.join("curl_link_writable_dir");
            os_adapter::create_file_symlink_for_test(&sub_bin, &link_to_writable_sub)
                .expect("create writable_sub symlink");
            assert!(os_adapter::validate_trusted_curl_candidate(
                &link_to_writable_sub,
                &trusted_dirs
            )
            .is_err());
            assert!(os_adapter::validate_trusted_curl_candidate(
                &sub_bin,
                &[writable_sub.as_path()]
            )
            .is_err());
            // 恢复目录权限确保 ExclusiveTempDir 清理无阻
            os_adapter::set_file_mode(&writable_sub, 0o755).expect("restore writable_sub mode");
        }

        // 5. 若当前宿主已安装系统 curl，resolve_trusted_curl_binary 必须返回绝对路径且真实可执行
        if let Ok(resolved) = resolve_trusted_curl_binary() {
            assert!(resolved.is_absolute());
            assert!(is_executable_file(&resolved));
        }
    }

    #[test]
    fn linux_proc_stat_parser_handles_spaces_and_nested_parens_in_comm() {
        // comm 含空格与多层括号，字段 22（')' 后 0-based 第 19 项）为 987654321
        let stat_nested =
            "12345 (my (app) 1) S 100 100 100 0 -1 4194304 10 0 0 0 1 2 0 0 20 0 1 0 987654321 12345 100\n";
        assert_eq!(
            parse_linux_proc_stat_starttime(stat_nested),
            Some(987654321)
        );

        let stat_simple = "42 (git) R 1 42 42 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 424242 4096 10";
        assert_eq!(parse_linux_proc_stat_starttime(stat_simple), Some(424242));

        // 缺失 ')'、字段不足、非数字均返回 None
        assert_eq!(
            parse_linux_proc_stat_starttime("12345 no_paren S 1 2 3"),
            None
        );
        assert_eq!(
            parse_linux_proc_stat_starttime("12345 (short) S 1 2 3"),
            None
        );
        let stat_bad_num = "42 (git) R 1 42 42 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 not_a_num 4096 10";
        assert_eq!(parse_linux_proc_stat_starttime(stat_bad_num), None);
    }

    #[test]
    fn windows_env_block_respects_env_clear_and_strips_inherited_git_vars() {
        fn to_wide(s: &str) -> Vec<u16> {
            s.encode_utf16().collect()
        }

        fn decode_env_block(block: &[u16]) -> Vec<String> {
            let mut entries = Vec::new();
            let mut start = 0usize;
            for (idx, &unit) in block.iter().enumerate() {
                if unit == 0 {
                    if idx == start {
                        break;
                    }
                    entries.push(String::from_utf16_lossy(&block[start..idx]));
                    start = idx + 1;
                }
            }
            entries
        }

        // 1. 检测 Command::env_clear() 语义（包括后续调用 strip_unconfigured_inherited_git_env 与 cmd.env 后仍准确识别）
        let mut normal_cmd = std::process::Command::new("git");
        normal_cmd.env("KEEP", "1");
        assert!(!is_command_env_cleared(&mut normal_cmd));

        let mut cleared_cmd = std::process::Command::new("git");
        cleared_cmd.env_clear();
        strip_unconfigured_inherited_git_env(&mut cleared_cmd);
        cleared_cmd.env(PROCESS_TREE_ID_ENV, "tok");
        assert!(is_command_env_cleared(&mut cleared_cmd));

        // 2. env_cleared == true：严禁继承父进程 GIT_* 或任意其他变量，仅写入显式设置的变量
        let parent_env = vec![
            (to_wide("GIT_DIR"), to_wide("C:\\evil\\.git")),
            (to_wide("git_index_file"), to_wide("C:\\evil\\index")),
            (to_wide("PATH"), to_wide("C:\\Windows\\System32")),
            (to_wide("SECRET_PARENT"), to_wide("leak")),
        ];
        let cmd_env_cleared = vec![
            (to_wide("ONLY_EXPLICIT"), Some(to_wide("yes"))),
            (to_wide("GIT_TERMINAL_PROMPT"), Some(to_wide("0"))),
        ];
        let (cleared_block, cleared_path) =
            build_windows_env_block_from_wide(parent_env.clone(), cmd_env_cleared, true)
                .expect("build cleared windows env block");
        let cleared_entries = decode_env_block(&cleared_block);
        assert_eq!(
            cleared_entries,
            vec!["GIT_TERMINAL_PROMPT=0", "ONLY_EXPLICIT=yes"]
        );
        assert_eq!(cleared_path, None);

        // env_cleared == true 且无任何显式变量 -> 返回合法双 NUL 空块
        let (empty_block, empty_path) =
            build_windows_env_block_from_wide(parent_env.clone(), Vec::new(), true)
                .expect("build empty cleared windows env block");
        assert_eq!(empty_block, vec![0, 0]);
        assert_eq!(empty_path, None);

        // 3. env_cleared == false：继承父进程非 GIT_* 变量，自动剥离全部继承 GIT_*，并按大小写无关应用显式增删
        let cmd_env_inherit = vec![
            (to_wide("GIT_TERMINAL_PROMPT"), Some(to_wide("0"))),
            (to_wide("secret_parent"), None),
            (to_wide("CUSTOM"), Some(to_wide("ok"))),
        ];
        let (inherit_block, inherit_path) =
            build_windows_env_block_from_wide(parent_env, cmd_env_inherit, false)
                .expect("build inherited windows env block");
        let inherit_entries = decode_env_block(&inherit_block);
        assert!(inherit_entries.contains(&"CUSTOM=ok".to_string()));
        assert!(inherit_entries.contains(&"GIT_TERMINAL_PROMPT=0".to_string()));
        assert!(inherit_entries.contains(&"PATH=C:\\Windows\\System32".to_string()));
        assert!(!inherit_entries.iter().any(|e| e.starts_with("GIT_DIR=")));
        assert!(!inherit_entries
            .iter()
            .any(|e| e.to_ascii_lowercase().starts_with("git_index_file=")));
        assert!(!inherit_entries
            .iter()
            .any(|e| e.to_ascii_uppercase().starts_with("SECRET_PARENT=")));
        assert_eq!(
            inherit_path.map(|w| String::from_utf16_lossy(&w)),
            Some("C:\\Windows\\System32".to_string())
        );
    }

    #[cfg(not(platform_branch_harness))]
    #[test]
    fn posix_async_terminate_locks_unknown_holder_before_yield_now() {
        if !matches!(
            current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }

        // 使用单线程 Tokio 运行时确保已排队的关管任务仅在首次 yield_now().await 时执行，精确复现 P0-01 竞态窗口
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("single-thread tokio runtime");

        rt.block_on(async {
            // 1. initial_exited 路径：根已退出且追踪集合为空，管道初始未 EOF；
            //    同运行时排队的孤儿关管任务会在首次 yield_now().await 时立即置双管道 EOF。
            //    必须在 yield_now().await 之前同步锁定 unknown_holder_observed，严禁误判 ConfirmedExited。
            let mut cmd_initial = std::process::Command::new("/bin/sh");
            cmd_initial
                .args(["-c", "exit 0"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut tree_initial = ProcessTreeHandle::prepare(&mut cmd_initial);
            let mut child_initial = cmd_initial.spawn().expect("spawn short sh");
            tree_initial.attach_pid(child_initial.id());
            let _ = child_initial.wait().expect("wait short sh");

            let race_monitor = PipeEofMonitor::new(true, true);
            tree_initial.set_pipe_eof_monitor(race_monitor.clone());
            let closer_monitor = race_monitor.clone();
            let closer_task = tokio::spawn(async move {
                closer_monitor.mark_stdout_eof();
                closer_monitor.mark_stderr_eof();
            });

            let outcome_initial = tree_initial
                .terminate_tree_async(
                    true,
                    std::time::Duration::from_millis(80),
                    std::time::Duration::from_millis(200),
                    || {
                        let _ = child_initial.try_wait();
                    },
                )
                .await;
            closer_task.await.expect("initial closer task joined");
            match outcome_initial {
                TerminationOutcome::ExitUnconfirmed(detail) => {
                    assert!(
                        detail.contains("untracked pipe holder"),
                        "expected unknown pipe holder diagnostic on initial_exited yield race, got: {detail}"
                    );
                }
                other => panic!(
                    "expected ExitUnconfirmed when pipes close during yield_now().await on initial_exited path, got {other:?}"
                ),
            }

            // 2. grace 路径：唯一进程在 SIGTERM 后被 try_reap 回收的同时排队关管任务；
            //    grace 循环检测到追踪集合为空时必须在 yield_now().await 之前锁定 unknown_holder_observed。
            let mut cmd_grace = std::process::Command::new("/bin/sh");
            cmd_grace
                .args(["-c", "exec sleep 30"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut tree_grace = ProcessTreeHandle::prepare(&mut cmd_grace);
            let mut child_grace = cmd_grace.spawn().expect("spawn single exec sleep");
            tree_grace.attach_pid(child_grace.id());

            let grace_monitor = PipeEofMonitor::new(true, true);
            tree_grace.set_pipe_eof_monitor(grace_monitor.clone());
            let closer_scheduled =
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let closer_flag = std::sync::Arc::clone(&closer_scheduled);
            let grace_monitor_for_reap = grace_monitor.clone();
            let mut reaped_once = false;

            let outcome_grace = tree_grace
                .terminate_tree_async(
                    false,
                    std::time::Duration::from_millis(250),
                    std::time::Duration::from_millis(300),
                    || {
                        if !reaped_once && matches!(child_grace.try_wait(), Ok(Some(_))) {
                            reaped_once = true;
                            if !closer_flag.swap(true, std::sync::atomic::Ordering::SeqCst) {
                                let mon = grace_monitor_for_reap.clone();
                                tokio::spawn(async move {
                                    mon.mark_stdout_eof();
                                    mon.mark_stderr_eof();
                                });
                            }
                        }
                    },
                )
                .await;
            assert!(reaped_once, "grace single child should be reaped");
            assert!(
                closer_scheduled.load(std::sync::atomic::Ordering::SeqCst),
                "closer task should be scheduled right when child is reaped"
            );
            match outcome_grace {
                TerminationOutcome::ExitUnconfirmed(detail) => {
                    assert!(
                        detail.contains("untracked pipe holder"),
                        "expected unknown pipe holder diagnostic on grace yield race, got: {detail}"
                    );
                }
                other => panic!(
                    "expected ExitUnconfirmed when pipes close during yield_now().await on grace path, got {other:?}"
                ),
            }

            // 3. confirm 路径：唯一进程忽略 SIGTERM（SIG_IGN 在 exec 后保持）直至 SIGKILL 才退出；
            //    confirm 循环检测到追踪集合为空时必须在 yield_now().await 之前锁定 unknown_holder_observed。
            let confirm_tmp = ExclusiveTempDir::new_or_panic("turret-p001-confirm-yield");
            let ready_file = confirm_tmp.path().join("ready");
            let ready_str = ready_file.to_string_lossy().into_owned();
            let mut cmd_confirm = std::process::Command::new("/bin/sh");
            cmd_confirm
                .args([
                    "-c",
                    "trap '' TERM; printf 'ok\\n' > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; exec sleep 30",
                    "_",
                    &ready_str,
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut tree_confirm = ProcessTreeHandle::prepare(&mut cmd_confirm);
            let mut child_confirm = cmd_confirm.spawn().expect("spawn trap-term exec sleep");
            tree_confirm.attach_pid(child_confirm.id());

            for _ in 0..100 {
                if ready_file.exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(ready_file.exists(), "trap-term child should become ready");

            let confirm_monitor = PipeEofMonitor::new(true, true);
            tree_confirm.set_pipe_eof_monitor(confirm_monitor.clone());
            let confirm_closer_scheduled =
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let confirm_closer_flag = std::sync::Arc::clone(&confirm_closer_scheduled);
            let confirm_monitor_for_reap = confirm_monitor.clone();
            let mut confirm_reaped_once = false;

            let outcome_confirm = tree_confirm
                .terminate_tree_async(
                    false,
                    std::time::Duration::from_millis(30),
                    std::time::Duration::from_millis(300),
                    || {
                        if !confirm_reaped_once && matches!(child_confirm.try_wait(), Ok(Some(_))) {
                            confirm_reaped_once = true;
                            if !confirm_closer_flag.swap(true, std::sync::atomic::Ordering::SeqCst)
                            {
                                let mon = confirm_monitor_for_reap.clone();
                                tokio::spawn(async move {
                                    mon.mark_stdout_eof();
                                    mon.mark_stderr_eof();
                                });
                            }
                        }
                    },
                )
                .await;
            assert!(confirm_reaped_once, "confirm single child should be reaped");
            assert!(
                confirm_closer_scheduled.load(std::sync::atomic::Ordering::SeqCst),
                "confirm closer task should be scheduled right when child is reaped"
            );
            match outcome_confirm {
                TerminationOutcome::ExitUnconfirmed(detail) => {
                    assert!(
                        detail.contains("untracked pipe holder"),
                        "expected unknown pipe holder diagnostic on confirm yield race, got: {detail}"
                    );
                }
                other => panic!(
                    "expected ExitUnconfirmed when pipes close during yield_now().await on confirm path, got {other:?}"
                ),
            }
        });
    }

    #[test]
    fn posix_orphan_pgid_identity_bounds_and_sip_admission_matrix() {
        let mac_root = ProcessStartTime::MacOs {
            sec: 1_700_000_100,
            usec: 500_000,
        };
        let mac_reap_bound = ProcessStartTime::MacOs {
            sec: 1_700_000_102,
            usec: 250_000,
        };

        // 1. 严格生命周期闭区间 [root_start, root_reap_wall_bound] 校验
        assert!(mac_root.is_within_root_lifetime_bounds(mac_root, mac_reap_bound));
        assert!(mac_reap_bound.is_within_root_lifetime_bounds(mac_root, mac_reap_bound));
        assert!(ProcessStartTime::MacOs {
            sec: 1_700_000_101,
            usec: 0,
        }
        .is_within_root_lifetime_bounds(mac_root, mac_reap_bound));
        assert!(!ProcessStartTime::MacOs {
            sec: 1_700_000_100,
            usec: 499_999,
        }
        .is_within_root_lifetime_bounds(mac_root, mac_reap_bound));
        assert!(!ProcessStartTime::MacOs {
            sec: 1_700_000_102,
            usec: 250_001,
        }
        .is_within_root_lifetime_bounds(mac_root, mac_reap_bound));
        assert!(!mac_root.is_within_root_lifetime_bounds(mac_reap_bound, mac_root));

        let linux_root = ProcessStartTime::LinuxJiffies(10_000);
        let linux_bound = ProcessStartTime::LinuxJiffies(10_050);
        assert!(linux_root.is_within_root_lifetime_bounds(linux_root, linux_bound));
        assert!(linux_bound.is_within_root_lifetime_bounds(linux_root, linux_bound));
        assert!(ProcessStartTime::LinuxJiffies(10_025)
            .is_within_root_lifetime_bounds(linux_root, linux_bound));
        assert!(!ProcessStartTime::LinuxJiffies(9_999)
            .is_within_root_lifetime_bounds(linux_root, linux_bound));
        assert!(!ProcessStartTime::LinuxJiffies(10_051)
            .is_within_root_lifetime_bounds(linux_root, linux_bound));
        assert!(!ProcessStartTime::LinuxJiffies(10_010)
            .is_within_root_lifetime_bounds(mac_root, mac_reap_bound));

        // 2. Linux /proc/uptime -> jiffies 上界换算校验
        assert_eq!(
            parse_linux_uptime_to_jiffies("123.45 200.00\n", 100),
            Some(12_346)
        );
        assert_eq!(parse_linux_uptime_to_jiffies("0.00 0.00", 100), Some(1));
        assert_eq!(parse_linux_uptime_to_jiffies("42 10", 100), Some(4_201));
        assert_eq!(
            parse_linux_uptime_to_jiffies("100.001 50.0", 1000),
            Some(100_011)
        );
        assert_eq!(parse_linux_uptime_to_jiffies("123.45 200.00", 0), None);
        assert_eq!(parse_linux_uptime_to_jiffies("", 100), None);
        assert_eq!(parse_linux_uptime_to_jiffies("abc 1.0", 100), None);
        assert_eq!(parse_linux_uptime_to_jiffies("12. 1.0", 100), None);
        assert_eq!(parse_linux_uptime_to_jiffies("12.3x 1.0", 100), None);

        // 3. 候选身份过滤：必须保留首次发现时的 cand_start，严禁漂移后采用重读值作为新基线
        let cand_initial = ProcessStartTime::MacOs {
            sec: 1_700_000_101,
            usec: 100_000,
        };
        let cand_reused = ProcessStartTime::MacOs {
            sec: 1_700_000_105,
            usec: 900_000,
        };
        assert_eq!(
            verify_candidate_descendant_identity(
                Some(cand_initial),
                Ok(true),
                Some(cand_initial),
                mac_root
            ),
            CandidateIdentityCheck::Keep(cand_initial)
        );
        assert_eq!(
            verify_candidate_descendant_identity(
                Some(cand_initial),
                Ok(true),
                Some(cand_reused),
                mac_root
            ),
            CandidateIdentityCheck::Skip
        );
        assert_eq!(
            verify_candidate_descendant_identity(Some(cand_initial), Ok(false), None, mac_root),
            CandidateIdentityCheck::Skip
        );
        assert_eq!(
            verify_candidate_descendant_identity(Some(cand_initial), Ok(true), None, mac_root),
            CandidateIdentityCheck::Unverifiable
        );
        assert_eq!(
            verify_candidate_descendant_identity(Some(cand_initial), Err(()), None, mac_root),
            CandidateIdentityCheck::Unverifiable
        );
        // 首次发现时已取得启动时间且早于根进程的无关进程应安全 Skip（而非 Unverifiable）
        let older_mac = ProcessStartTime::MacOs {
            sec: 1_700_000_090,
            usec: 0,
        };
        assert_eq!(
            verify_candidate_descendant_identity(
                Some(older_mac),
                Ok(true),
                Some(older_mac),
                mac_root
            ),
            CandidateIdentityCheck::Skip
        );
        assert_eq!(
            verify_candidate_descendant_identity(
                Some(ProcessStartTime::LinuxJiffies(9_999)),
                Ok(true),
                Some(ProcessStartTime::LinuxJiffies(9_999)),
                linux_root
            ),
            CandidateIdentityCheck::Skip
        );
        // P0-02：首次发现时未能取得可靠启动时间（discovered_start == None），严禁使用后读时间建立身份基线；
        // macOS 与 Linux 均仅在内核明确返回 ESRCH（Ok(false)）时 Skip，其余一律按 Unverifiable 处理。
        assert_eq!(
            verify_candidate_descendant_identity(None, Ok(true), Some(cand_initial), mac_root),
            CandidateIdentityCheck::Unverifiable
        );
        assert_eq!(
            verify_candidate_descendant_identity(None, Ok(true), Some(older_mac), mac_root),
            CandidateIdentityCheck::Unverifiable
        );
        assert_eq!(
            verify_candidate_descendant_identity(None, Ok(false), None, mac_root),
            CandidateIdentityCheck::Skip
        );
        assert_eq!(
            verify_candidate_descendant_identity(None, Ok(true), None, mac_root),
            CandidateIdentityCheck::Unverifiable
        );
        assert_eq!(
            verify_candidate_descendant_identity(None, Err(()), None, mac_root),
            CandidateIdentityCheck::Unverifiable
        );
        assert_eq!(
            verify_candidate_descendant_identity(
                None,
                Ok(true),
                Some(ProcessStartTime::LinuxJiffies(10_025)),
                linux_root
            ),
            CandidateIdentityCheck::Unverifiable
        );
        assert_eq!(
            verify_candidate_descendant_identity(
                None,
                Ok(true),
                Some(ProcessStartTime::LinuxJiffies(9_999)),
                linux_root
            ),
            CandidateIdentityCheck::Unverifiable
        );
        assert_eq!(
            verify_candidate_descendant_identity(None, Ok(false), None, linux_root),
            CandidateIdentityCheck::Skip
        );
        assert_eq!(
            verify_candidate_descendant_identity(None, Err(()), None, linux_root),
            CandidateIdentityCheck::Unverifiable
        );

        // 3b. 回收上界单调不可放宽矩阵（P0-02：root_exited_early == true 严禁使用进入终止时的墙钟时间补写或放宽上界）
        let later_terminate_wall = ProcessStartTime::MacOs {
            sec: 1_700_000_110,
            usec: 0,
        };
        let post_reap_reused_cand = ProcessStartTime::MacOs {
            sec: 1_700_000_105,
            usec: 0,
        };
        let linux_later_wall = ProcessStartTime::LinuxJiffies(10_200);
        // 已锁定的回收上界在任何参数组合下均严禁放宽
        assert_eq!(
            resolve_effective_reap_wall_bound(
                Some(mac_reap_bound),
                true,
                false,
                ProcessIdentityState::DefinitelyExited,
                Some(later_terminate_wall),
            ),
            Some(mac_reap_bound)
        );
        assert_eq!(
            resolve_effective_reap_wall_bound(
                Some(mac_reap_bound),
                false,
                true,
                ProcessIdentityState::DefinitelyExited,
                Some(later_terminate_wall),
            ),
            Some(mac_reap_bound)
        );
        assert_eq!(
            resolve_effective_reap_wall_bound(
                Some(linux_bound),
                true,
                false,
                ProcessIdentityState::DefinitelyExited,
                Some(linux_later_wall),
            ),
            Some(linux_bound)
        );
        // root_exited_early == true 且此前未锁定上界时，严禁使用终止入口墙钟时间放宽上界
        assert_eq!(
            resolve_effective_reap_wall_bound(
                None,
                true,
                true,
                ProcessIdentityState::DefinitelyExited,
                Some(later_terminate_wall),
            ),
            None
        );
        assert_eq!(
            resolve_effective_reap_wall_bound(
                None,
                true,
                false,
                ProcessIdentityState::Changed,
                Some(linux_later_wall),
            ),
            None
        );
        // root_exited_early == false 但未实证根在本次终止期间存活/未回收（allow_capture_current_reap == false）同样禁止补写
        assert_eq!(
            resolve_effective_reap_wall_bound(
                None,
                false,
                false,
                ProcessIdentityState::DefinitelyExited,
                Some(later_terminate_wall),
            ),
            None
        );
        // 仅当 !root_exited_early && allow_capture_current_reap 且首次观测到 DefinitelyExited/Changed 才锁定
        assert_eq!(
            resolve_effective_reap_wall_bound(
                None,
                false,
                true,
                ProcessIdentityState::DefinitelyExited,
                Some(mac_reap_bound),
            ),
            Some(mac_reap_bound)
        );
        assert_eq!(
            resolve_effective_reap_wall_bound(
                None,
                false,
                true,
                ProcessIdentityState::Changed,
                Some(linux_bound),
            ),
            Some(linux_bound)
        );
        assert_eq!(
            resolve_effective_reap_wall_bound(
                None,
                false,
                true,
                ProcessIdentityState::Matched,
                Some(mac_reap_bound),
            ),
            None
        );
        assert_eq!(
            resolve_effective_reap_wall_bound(
                None,
                false,
                true,
                ProcessIdentityState::Unverifiable,
                Some(mac_reap_bound),
            ),
            None
        );

        // 4. macOS SIP 剥离 envp 兜底准入全条件矩阵
        let orphan_row = PsTreeRow {
            pid: 5002,
            ppid: 1,
            pgid: 5000,
        };
        let locked_bound = resolve_effective_reap_wall_bound(
            Some(mac_reap_bound),
            true,
            false,
            ProcessIdentityState::DefinitelyExited,
            Some(later_terminate_wall),
        );
        // 锁定上界下：回收前派生的真实孤儿放行，回收后进入终止前复用 PGID 的新成员必须拒绝
        assert!(can_admit_macos_sip_stripped_candidate(
            ProcessIdentityState::DefinitelyExited,
            orphan_row,
            5000,
            true,
            Some(501),
            501,
            cand_initial,
            Some(mac_root),
            locked_bound,
        ));
        assert!(!can_admit_macos_sip_stripped_candidate(
            ProcessIdentityState::DefinitelyExited,
            orphan_row,
            5000,
            true,
            Some(501),
            501,
            post_reap_reused_cand,
            Some(mac_root),
            locked_bound,
        ));
        // root_exited_early == true 但未记录回收上界时，resolve 返回 None，任何 SIP 候选一律拒绝
        let missing_early_bound = resolve_effective_reap_wall_bound(
            None,
            true,
            true,
            ProcessIdentityState::DefinitelyExited,
            Some(later_terminate_wall),
        );
        assert!(!can_admit_macos_sip_stripped_candidate(
            ProcessIdentityState::DefinitelyExited,
            orphan_row,
            5000,
            true,
            Some(501),
            501,
            cand_initial,
            Some(mac_root),
            missing_early_bound,
        ));
        assert!(!can_admit_macos_sip_stripped_candidate(
            ProcessIdentityState::DefinitelyExited,
            orphan_row,
            5000,
            true,
            Some(501),
            501,
            post_reap_reused_cand,
            Some(mac_root),
            missing_early_bound,
        ));
        assert!(can_admit_macos_sip_stripped_candidate(
            ProcessIdentityState::DefinitelyExited,
            orphan_row,
            5000,
            true,
            Some(501),
            501,
            mac_root,
            Some(mac_root),
            Some(mac_reap_bound),
        ));
        assert!(can_admit_macos_sip_stripped_candidate(
            ProcessIdentityState::DefinitelyExited,
            orphan_row,
            5000,
            true,
            Some(501),
            501,
            mac_reap_bound,
            Some(mac_root),
            Some(mac_reap_bound),
        ));

        // 任一安全前置不满足一律拒绝纳入追踪
        for bad_state in [
            ProcessIdentityState::Matched,
            ProcessIdentityState::Changed,
            ProcessIdentityState::Unverifiable,
        ] {
            assert!(!can_admit_macos_sip_stripped_candidate(
                bad_state,
                orphan_row,
                5000,
                true,
                Some(501),
                501,
                cand_initial,
                Some(mac_root),
                Some(mac_reap_bound),
            ));
        }
        // 非同 PGID、等于 root_pid、未剥离 envp、不同 UID、缺 UID、缺时间边界、超出时间边界均拒绝
        assert!(!can_admit_macos_sip_stripped_candidate(
            ProcessIdentityState::DefinitelyExited,
            PsTreeRow {
                pid: 5002,
                ppid: 1,
                pgid: 6000,
            },
            5000,
            true,
            Some(501),
            501,
            cand_initial,
            Some(mac_root),
            Some(mac_reap_bound),
        ));
        assert!(!can_admit_macos_sip_stripped_candidate(
            ProcessIdentityState::DefinitelyExited,
            PsTreeRow {
                pid: 5000,
                ppid: 1,
                pgid: 5000,
            },
            5000,
            true,
            Some(501),
            501,
            cand_initial,
            Some(mac_root),
            Some(mac_reap_bound),
        ));
        assert!(!can_admit_macos_sip_stripped_candidate(
            ProcessIdentityState::DefinitelyExited,
            orphan_row,
            5000,
            false,
            Some(501),
            501,
            cand_initial,
            Some(mac_root),
            Some(mac_reap_bound),
        ));
        assert!(!can_admit_macos_sip_stripped_candidate(
            ProcessIdentityState::DefinitelyExited,
            orphan_row,
            5000,
            true,
            Some(502),
            501,
            cand_initial,
            Some(mac_root),
            Some(mac_reap_bound),
        ));
        assert!(!can_admit_macos_sip_stripped_candidate(
            ProcessIdentityState::DefinitelyExited,
            orphan_row,
            5000,
            true,
            None,
            501,
            cand_initial,
            Some(mac_root),
            Some(mac_reap_bound),
        ));
        assert!(!can_admit_macos_sip_stripped_candidate(
            ProcessIdentityState::DefinitelyExited,
            orphan_row,
            5000,
            true,
            Some(501),
            501,
            cand_initial,
            None,
            Some(mac_reap_bound),
        ));
        assert!(!can_admit_macos_sip_stripped_candidate(
            ProcessIdentityState::DefinitelyExited,
            orphan_row,
            5000,
            true,
            Some(501),
            501,
            cand_initial,
            Some(mac_root),
            None,
        ));
        assert!(!can_admit_macos_sip_stripped_candidate(
            ProcessIdentityState::DefinitelyExited,
            orphan_row,
            5000,
            true,
            Some(501),
            501,
            ProcessStartTime::MacOs {
                sec: 1_700_000_100,
                usec: 499_999,
            },
            Some(mac_root),
            Some(mac_reap_bound),
        ));
        assert!(!can_admit_macos_sip_stripped_candidate(
            ProcessIdentityState::DefinitelyExited,
            orphan_row,
            5000,
            true,
            Some(501),
            501,
            ProcessStartTime::MacOs {
                sec: 1_700_000_102,
                usec: 250_001,
            },
            Some(mac_root),
            Some(mac_reap_bound),
        ));

        // 5. 根退出/复用时进程组探活绝不可直接当 false 放行，probe_pgid == Ok(true) 必须返回 Unconfirmed
        assert!(matches!(
            evaluate_root_pgid_exit_state(
                5000,
                99,
                Some(99),
                ProcessIdentityState::DefinitelyExited,
                || Ok(true),
            ),
            RootPgidExitCheck::Unconfirmed(_)
        ));
        assert_eq!(
            evaluate_root_pgid_exit_state(
                5000,
                99,
                Some(99),
                ProcessIdentityState::DefinitelyExited,
                || Ok(false),
            ),
            RootPgidExitCheck::Exited
        );
        assert!(matches!(
            evaluate_root_pgid_exit_state(
                5000,
                99,
                Some(99),
                ProcessIdentityState::DefinitelyExited,
                || Err("probe io error".to_string()),
            ),
            RootPgidExitCheck::Unconfirmed(_)
        ));
        assert!(matches!(
            evaluate_root_pgid_exit_state(
                5000,
                99,
                Some(99),
                ProcessIdentityState::Changed,
                || Ok(true),
            ),
            RootPgidExitCheck::Unconfirmed(_)
        ));
        assert_eq!(
            evaluate_root_pgid_exit_state(
                5000,
                99,
                Some(99),
                ProcessIdentityState::Changed,
                || Ok(false),
            ),
            RootPgidExitCheck::Exited
        );
        assert_eq!(
            evaluate_root_pgid_exit_state(
                5000,
                99,
                Some(99),
                ProcessIdentityState::Matched,
                || Ok(true),
            ),
            RootPgidExitCheck::StillAliveOwned
        );
        assert_eq!(
            evaluate_root_pgid_exit_state(
                5000,
                99,
                Some(99),
                ProcessIdentityState::Matched,
                || Ok(false),
            ),
            RootPgidExitCheck::Exited
        );
        let mut probed_unverifiable = false;
        assert!(matches!(
            evaluate_root_pgid_exit_state(
                5000,
                99,
                Some(99),
                ProcessIdentityState::Unverifiable,
                || {
                    probed_unverifiable = true;
                    Ok(false)
                },
            ),
            RootPgidExitCheck::Unconfirmed(_)
        ));
        assert!(!probed_unverifiable);

        let mut probed_own = false;
        assert_eq!(
            evaluate_root_pgid_exit_state(
                99,
                99,
                Some(99),
                ProcessIdentityState::DefinitelyExited,
                || {
                    probed_own = true;
                    Ok(true)
                },
            ),
            RootPgidExitCheck::Exited
        );
        assert!(!probed_own);
    }

    #[test]
    fn posix_orphan_pgid_runtime_unproven_returns_exit_unconfirmed_without_signaling() {
        if !matches!(
            current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }

        fn wait_pid_file(path: &std::path::Path, label: &str) -> u32 {
            for _ in 0..150 {
                if let Ok(text) = std::fs::read_to_string(path) {
                    if let Ok(parsed) = text.trim().parse::<u32>() {
                        if parsed > 1 {
                            return parsed;
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            panic!("{label} pid file not written in time: {}", path.display());
        }

        fn cleanup_pgid_and_wait(pgid: u32, target_pid: u32) {
            let _ = terminate_process_tree_step(pgid, true);
            for _ in 0..40 {
                if !is_process_alive(target_pid) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }

        fn reap_std_child_with_tree(
            tree: &mut ProcessTreeHandle,
            child: &mut std::process::Child,
            label: &str,
        ) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                if tree
                    .try_wait_std_child(child)
                    .unwrap_or_else(|err| panic!("poll {label} child failed: {err}"))
                    .is_some()
                {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("{label} child did not exit within timeout");
        }

        let tmp_dir = ExclusiveTempDir::new_or_panic("turret-orphan-pgid-p002");

        // 1. 反例 A（保留既有反例）：根进程已被回收后再 attach_pid，使 root_start_time 为 None，
        //    同 PGID 孤儿清除了双因子令牌 -> 严禁发信号且返回 ExitUnconfirmed
        let unproven_pid_file = tmp_dir.path().join("unproven_orphan.pid");
        let unproven_pid_str = unproven_pid_file.to_string_lossy().into_owned();
        let mut cmd_unproven = std::process::Command::new("/bin/sh");
        cmd_unproven
            .args([
                "-c",
                "unset TURRET_PROCESS_TREE_ID TURRET_PROCESS_TREE_NONCE; \
                 sleep 15 >/dev/null 2>&1 & pid=$!; \
                 printf '%s\\n' \"$pid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; exit 0",
                "_",
                &unproven_pid_str,
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut tree_unproven = ProcessTreeHandle::prepare(&mut cmd_unproven);
        let mut child_unproven = cmd_unproven.spawn().expect("spawn unproven root");
        let unproven_root_pid = child_unproven.id();

        let unproven_orphan_pid = wait_pid_file(&unproven_pid_file, "unproven orphan");
        let _ = child_unproven.wait().expect("reap unproven root");
        tree_unproven.attach_pid(unproven_root_pid);
        assert!(
            !tree_unproven.has_root_start_time(),
            "post-reap attach_pid must observe root_start_time == None"
        );

        let unproven_outcome = tree_unproven.terminate_tree_sync(
            true,
            std::time::Duration::from_millis(30),
            std::time::Duration::from_millis(90),
            || {},
        );
        let still_alive_after_unproven = is_process_alive(unproven_orphan_pid);
        cleanup_pgid_and_wait(unproven_root_pid, unproven_orphan_pid);

        assert!(
            still_alive_after_unproven,
            "unproven orphan pid {unproven_orphan_pid} must NOT be signaled when ownership cannot be proven"
        );
        match unproven_outcome {
            TerminationOutcome::ExitUnconfirmed(detail) => {
                assert!(
                    detail.contains("process group"),
                    "expected process group liveness diagnostic, got: {detail}"
                );
            }
            other => panic!(
                "expected ExitUnconfirmed when root exited but unproven pgid member remained alive, got {other:?}"
            ),
        }

        // 2. 反例 B（P0-02：已取得精确 root_start_time -> 根提前退出回收但未记录回收时间上界 ->
        //    延迟后以 root_exited_early == true 进入终止 -> 严禁使用进入终止时的墙钟时间补写上界放行 SIP 兜底）
        let missing_bound_pid_file = tmp_dir.path().join("missing_bound_orphan.pid");
        let missing_bound_exit_file = tmp_dir.path().join("missing_bound_root.exit");
        let missing_bound_pid_str = missing_bound_pid_file.to_string_lossy().into_owned();
        let missing_bound_exit_str = missing_bound_exit_file.to_string_lossy().into_owned();
        let mut cmd_missing_bound = std::process::Command::new("/bin/sh");
        cmd_missing_bound
            .args([
                "-c",
                "unset TURRET_PROCESS_TREE_ID TURRET_PROCESS_TREE_NONCE; \
                 sleep 15 >/dev/null 2>&1 & pid=$!; \
                 printf '%s\\n' \"$pid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                 while [ ! -f \"$2\" ]; do sleep 0.01; done; exit 0",
                "_",
                &missing_bound_pid_str,
                &missing_bound_exit_str,
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut tree_missing_bound = ProcessTreeHandle::prepare(&mut cmd_missing_bound);
        let mut child_missing_bound = cmd_missing_bound.spawn().expect("spawn missing-bound root");
        let missing_bound_root_pid = child_missing_bound.id();

        let missing_bound_orphan_pid =
            wait_pid_file(&missing_bound_pid_file, "missing-bound orphan");
        // 根进程存活期间绑定 PID，确保捕获到精确 root_start_time（杜绝因缺 root_start_time 造成假绿）
        tree_missing_bound.attach_pid(missing_bound_root_pid);
        assert!(
            tree_missing_bound.has_root_start_time(),
            "alive attach_pid must capture exact root_start_time"
        );
        std::fs::write(&missing_bound_exit_file, b"go\n").expect("signal missing-bound root exit");
        let _ = child_missing_bound.wait().expect("reap missing-bound root");
        // 故意不调用 record_root_exited_early() 且延迟后进入 terminate_tree_sync(true, ...)
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert!(is_process_alive(missing_bound_orphan_pid));

        let missing_bound_outcome = tree_missing_bound.terminate_tree_sync(
            true,
            std::time::Duration::from_millis(30),
            std::time::Duration::from_millis(90),
            || {},
        );
        let still_alive_after_missing_bound = is_process_alive(missing_bound_orphan_pid);
        cleanup_pgid_and_wait(missing_bound_root_pid, missing_bound_orphan_pid);

        assert!(
            still_alive_after_missing_bound,
            "pid {missing_bound_orphan_pid} must NOT be signaled when root_exited_early=true without recorded reap bound"
        );
        match missing_bound_outcome {
            TerminationOutcome::ExitUnconfirmed(detail) => {
                assert!(
                    detail.contains("process group"),
                    "expected process group liveness diagnostic, got: {detail}"
                );
            }
            other => panic!(
                "expected ExitUnconfirmed when root_exited_early=true lacks reap bound, got {other:?}"
            ),
        }

        // 3. 反例 C（P0-02 真实路径：已取得 root_start_time -> 根提前退出并被回收且锁定 T_reap ->
        //    模拟管道排空延迟 -> 新进程在回收后以同 PGID/同 UID/无令牌（macOS SIP 空环境）启动 ->
        //    延迟后进入 terminate_tree_sync(true, ...) -> 严禁放宽 T_reap 误杀新进程，必须返回 ExitUnconfirmed）
        let relay_pid_file = tmp_dir.path().join("post_reap_relay.pid");
        let post_reap_root_exit_file = tmp_dir.path().join("post_reap_root.exit");
        let late_spawn_trigger_file = tmp_dir.path().join("post_reap_late.trigger");
        let late_pid_file = tmp_dir.path().join("post_reap_late.pid");
        let relay_pid_str = relay_pid_file.to_string_lossy().into_owned();
        let post_reap_root_exit_str = post_reap_root_exit_file.to_string_lossy().into_owned();
        let late_spawn_trigger_str = late_spawn_trigger_file.to_string_lossy().into_owned();
        let late_pid_str = late_pid_file.to_string_lossy().into_owned();
        let mut cmd_post_reap = std::process::Command::new("/bin/sh");
        cmd_post_reap
            .args([
                "-c",
                "unset TURRET_PROCESS_TREE_ID TURRET_PROCESS_TREE_NONCE; \
                 (while [ ! -f \"$3\" ]; do sleep 0.01; done; \
                  sleep 15 >/dev/null 2>&1 & lpid=$!; \
                  printf '%s\\n' \"$lpid\" > \"$4.tmp\"; mv \"$4.tmp\" \"$4\") & \
                 rpid=$!; \
                 printf '%s\\n' \"$rpid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                 while [ ! -f \"$2\" ]; do sleep 0.01; done; exit 0",
                "_",
                &relay_pid_str,
                &post_reap_root_exit_str,
                &late_spawn_trigger_str,
                &late_pid_str,
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut tree_post_reap = ProcessTreeHandle::prepare(&mut cmd_post_reap);
        let mut child_post_reap = cmd_post_reap.spawn().expect("spawn post-reap root");
        let post_reap_root_pid = child_post_reap.id();

        let relay_pid = wait_pid_file(&relay_pid_file, "post-reap relay");
        tree_post_reap.attach_pid(post_reap_root_pid);
        assert!(
            tree_post_reap.has_root_start_time(),
            "alive attach_pid must capture exact root_start_time before early exit"
        );
        std::fs::write(&post_reap_root_exit_file, b"go\n").expect("signal post-reap root exit");
        reap_std_child_with_tree(&mut tree_post_reap, &mut child_post_reap, "post-reap root");
        let post_reap_after_wall = ProcessTreeHandle::sample_pre_reap_bound();
        assert!(
            tree_post_reap.has_reap_bound(),
            "try_wait_std_child must record exact pre-reap bound"
        );
        assert!(
            tree_post_reap
                .recorded_reap_bound_snapshot()
                .is_not_after(post_reap_after_wall),
            "recorded pre-reap bound must not exceed post-reap wall time"
        );

        // 模拟根提前回收后的管道排空延迟窗口，随后在同 PGID 内派生新成员（严格晚于 T_reap）
        std::thread::sleep(std::time::Duration::from_millis(80));
        std::fs::write(&late_spawn_trigger_file, b"go\n").expect("trigger late pgid member");
        let late_pid = wait_pid_file(&late_pid_file, "post-reap late member");
        assert_ne!(
            late_pid, relay_pid,
            "post-reap member must be freshly forked after T_reap"
        );
        let mut relay_exited = false;
        for _ in 0..150 {
            if !is_process_alive(relay_pid) {
                relay_exited = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !relay_exited {
            cleanup_pgid_and_wait(post_reap_root_pid, late_pid);
            panic!("relay pid {relay_pid} did not exit after spawning post-reap member");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(
            is_process_alive(late_pid),
            "post-reap member pid {late_pid} should be alive before terminate_tree_sync"
        );

        let post_reap_outcome = tree_post_reap.terminate_tree_sync(
            true,
            std::time::Duration::from_millis(30),
            std::time::Duration::from_millis(90),
            || {},
        );
        let still_alive_after_post_reap = is_process_alive(late_pid);
        cleanup_pgid_and_wait(post_reap_root_pid, late_pid);

        assert!(
            still_alive_after_post_reap,
            "post-reap same-PGID member pid {late_pid} must NOT be signaled when started after T_reap"
        );
        match post_reap_outcome {
            TerminationOutcome::ExitUnconfirmed(detail) => {
                assert!(
                    detail.contains("process group"),
                    "expected process group liveness diagnostic, got: {detail}"
                );
            }
            other => {
                panic!("expected ExitUnconfirmed for post-reap same-PGID member, got {other:?}")
            }
        }

        // 4. 正例：正常在存活期 attach_pid 捕获 root_start_time -> 根派生同组 sleep 并提前退出 ->
        //    回收瞬间锁定 T_reap -> 延迟后进入 terminate_tree_sync(true, ...) -> 真实回收前孤儿仍须可靠清理
        let owned_pid_file = tmp_dir.path().join("owned_orphan.pid");
        let owned_exit_file = tmp_dir.path().join("owned_root.exit");
        let owned_pid_str = owned_pid_file.to_string_lossy().into_owned();
        let owned_exit_str = owned_exit_file.to_string_lossy().into_owned();
        let mut cmd_owned = std::process::Command::new("/bin/sh");
        cmd_owned
            .args([
                "-c",
                "sleep 15 >/dev/null 2>&1 & pid=$!; \
                 printf '%s\\n' \"$pid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                 while [ ! -f \"$2\" ]; do sleep 0.01; done; exit 0",
                "_",
                &owned_pid_str,
                &owned_exit_str,
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut tree_owned = ProcessTreeHandle::prepare(&mut cmd_owned);
        let mut child_owned = cmd_owned.spawn().expect("spawn owned root");

        let owned_orphan_pid = wait_pid_file(&owned_pid_file, "owned orphan");
        tree_owned.attach_pid(child_owned.id());
        assert!(
            tree_owned.has_root_start_time(),
            "alive attach_pid must capture exact root_start_time for owned case"
        );
        std::fs::write(&owned_exit_file, b"go\n").expect("signal owned root exit");
        reap_std_child_with_tree(&mut tree_owned, &mut child_owned, "owned root");
        let owned_after_wall = ProcessTreeHandle::sample_pre_reap_bound();
        assert!(
            tree_owned.has_reap_bound(),
            "try_wait_std_child must record exact pre-reap bound for owned case"
        );
        assert!(
            tree_owned
                .recorded_reap_bound_snapshot()
                .is_not_after(owned_after_wall),
            "owned pre-reap bound must not exceed post-reap wall time"
        );
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert!(is_process_alive(owned_orphan_pid));

        let owned_outcome = tree_owned.terminate_tree_sync(
            true,
            std::time::Duration::from_millis(120),
            std::time::Duration::from_millis(400),
            || {},
        );
        assert_eq!(owned_outcome, TerminationOutcome::ConfirmedExited);
        assert!(
            !is_process_alive(owned_orphan_pid),
            "owned orphan pid {owned_orphan_pid} must be terminated"
        );
    }

    #[test]
    fn windows_system_directory_ffi_buffer_expansion_truncation_and_validation() {
        let target_wide: Vec<u16> = r"D:\WinOS\System32".encode_utf16().collect();

        // 1. 一次命中（written < cap 且存在 NUL 终止符）
        let direct = query_windows_system_directory_wide_with(64, |buf| {
            buf[..target_wide.len()].copy_from_slice(&target_wide);
            buf[target_wide.len()] = 0;
            Ok(target_wide.len() as u32)
        })
        .expect("direct buffer hit");
        assert_eq!(direct, target_wide);

        // 2. 动态扩容（初始缓冲区过小，第 1 次返回所需含 NUL 长度，第 2 次自动扩容后成功）
        let mut resize_calls = 0usize;
        let resized = query_windows_system_directory_wide_with(4, |buf| {
            resize_calls += 1;
            if buf.len() <= target_wide.len() {
                return Ok((target_wide.len() + 1) as u32);
            }
            buf[..target_wide.len()].copy_from_slice(&target_wide);
            buf[target_wide.len()] = 0;
            Ok(target_wide.len() as u32)
        })
        .expect("dynamic resize should succeed");
        assert_eq!(resize_calls, 2);
        assert_eq!(resized, target_wide);

        // 3. 临界截断保护（written == cap 必须视为缓冲不足并触发扩容重试，绝不误收截断路径）
        let mut exact_calls = 0usize;
        let exact_fit_retry = query_windows_system_directory_wide_with(target_wide.len(), |buf| {
            exact_calls += 1;
            if buf.len() == target_wide.len() {
                return Ok(target_wide.len() as u32);
            }
            buf[..target_wide.len()].copy_from_slice(&target_wide);
            buf[target_wide.len()] = 0;
            Ok(target_wide.len() as u32)
        })
        .expect("written == cap must retry with larger buffer");
        assert_eq!(exact_calls, 2);
        assert_eq!(exact_fit_retry, target_wide);

        // 4. 缺少 NUL 终止符、嵌入 NUL、返回 0、底层失败、超安全上限、持续扩容耗尽均必须报错
        assert!(query_windows_system_directory_wide_with(32, |buf| {
            buf[..target_wide.len()].copy_from_slice(&target_wide);
            buf[target_wide.len()] = u16::from(b'X');
            Ok(target_wide.len() as u32)
        })
        .is_err());

        assert!(query_windows_system_directory_wide_with(32, |buf| {
            let embedded: Vec<u16> = "C:\\Win\0\\System32".encode_utf16().collect();
            buf[..embedded.len()].copy_from_slice(&embedded);
            buf[embedded.len()] = 0;
            Ok(embedded.len() as u32)
        })
        .is_err());

        assert!(query_windows_system_directory_wide_with(32, |_| Ok(0)).is_err());
        assert!(
            query_windows_system_directory_wide_with(32, |_| Err("os error 5".to_string()))
                .is_err()
        );
        assert!(query_windows_system_directory_wide_with(32, |_| {
            Ok((MAX_WINDOWS_SYSTEM_DIR_WIDE_LEN + 10) as u32)
        })
        .is_err());
        assert!(
            query_windows_system_directory_wide_with(4, |buf| { Ok((buf.len() + 8) as u32) })
                .is_err()
        );

        // 5. UTF-16 系统目录解析与 Windows 根目录推导（用于 System32 与 WinSxS 白名单）
        let (sys32_win, root_win) = parse_windows_system_directory(
            &r"C:\Windows\System32".encode_utf16().collect::<Vec<_>>(),
        )
        .expect("standard System32");
        assert_eq!(sys32_win, r"C:\Windows\System32");
        assert_eq!(root_win.as_deref(), Some(r"C:\Windows"));

        let (sys32_slash, root_slash) = parse_windows_system_directory(
            &"D:/WinNT/System32/".encode_utf16().collect::<Vec<_>>(),
        )
        .expect("slash normalized System32");
        assert_eq!(sys32_slash, r"D:\WinNT\System32");
        assert_eq!(root_slash.as_deref(), Some(r"D:\WinNT"));

        let (sys32_root_parent, root_none) =
            parse_windows_system_directory(&r"C:\System32".encode_utf16().collect::<Vec<_>>())
                .expect("drive-root parent System32");
        assert_eq!(sys32_root_parent, r"C:\System32");
        assert_eq!(root_none, None);

        // 拒绝非法路径：空、嵌入 NUL、非法 UTF-16 代理、控制字符、UNC、相对路径、上级穿越
        assert!(parse_windows_system_directory(&[]).is_err());
        assert!(parse_windows_system_directory(&[0xD800]).is_err());
        assert!(parse_windows_system_directory(
            &"C:\\Windows\0\\System32".encode_utf16().collect::<Vec<_>>()
        )
        .is_err());
        assert!(parse_windows_system_directory(
            &"C:\\Windows\n\\System32".encode_utf16().collect::<Vec<_>>()
        )
        .is_err());
        assert!(parse_windows_system_directory(
            &r"\\attacker\share\System32"
                .encode_utf16()
                .collect::<Vec<_>>()
        )
        .is_err());
        assert!(parse_windows_system_directory(
            &r"Windows\System32".encode_utf16().collect::<Vec<_>>()
        )
        .is_err());
        assert!(parse_windows_system_directory(
            &r"C:\Windows\..\Temp".encode_utf16().collect::<Vec<_>>()
        )
        .is_err());
    }

    #[cfg(not(platform_branch_harness))]
    #[test]
    fn posix_async_pre_reap_bound_terminates_early_exit_orphan_and_protects_post_reap_pgid_member()
    {
        // 1. 纯逻辑验证：精确时间戳偏序与单调只写一次上界（全平台必跑）
        let t_a = ProcessStartTime::MacOs {
            sec: 1_700_000_000,
            usec: 100,
        };
        let t_b = ProcessStartTime::MacOs {
            sec: 1_700_000_000,
            usec: 101,
        };
        assert!(t_a.is_not_after(t_a));
        assert!(t_a.is_not_after(t_b));
        assert!(!t_b.is_not_after(t_a));
        assert!(ProcessStartTime::LinuxJiffies(50).is_not_after(ProcessStartTime::LinuxJiffies(50)));
        assert!(ProcessStartTime::LinuxJiffies(50).is_not_after(ProcessStartTime::LinuxJiffies(51)));
        assert!(
            !ProcessStartTime::LinuxJiffies(52).is_not_after(ProcessStartTime::LinuxJiffies(51))
        );
        assert!(!ReapBoundSnapshot::from_raw(None).is_captured());
        assert!(ReapBoundSnapshot::from_raw(Some(t_a))
            .is_not_after(ReapBoundSnapshot::from_raw(Some(t_b))));
        assert!(!ReapBoundSnapshot::from_raw(Some(t_b))
            .is_not_after(ReapBoundSnapshot::from_raw(Some(t_a))));

        if !matches!(
            current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }

        // 2. 单调锁定验证：首次写入较早回收前上界后，后续更晚快照或 record_root_exited_early() 严禁放宽
        let mut mono_cmd = std::process::Command::new("/bin/sh");
        let mut mono_tree = ProcessTreeHandle::prepare(&mut mono_cmd);
        let earlier = ProcessTreeHandle::sample_pre_reap_bound();
        assert!(earlier.is_captured());
        std::thread::sleep(std::time::Duration::from_millis(20));
        let later = ProcessTreeHandle::sample_pre_reap_bound();
        assert!(later.is_captured());
        assert!(earlier.is_not_after(later));
        mono_tree.record_root_exited_early_with_bound(earlier);
        assert_eq!(mono_tree.recorded_reap_bound_snapshot(), earlier);
        mono_tree.record_root_exited_early_with_bound(later);
        mono_tree.record_root_exited_early();
        assert_eq!(mono_tree.recorded_reap_bound_snapshot(), earlier);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime for pre-reap async test");

        async fn wait_pid_file_async(path: &std::path::Path, label: &str) -> u32 {
            for _ in 0..200 {
                if let Ok(text) = std::fs::read_to_string(path) {
                    if let Ok(parsed) = text.trim().parse::<u32>() {
                        if parsed > 1 {
                            return parsed;
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
            panic!("{label} pid file not written in time: {}", path.display());
        }

        async fn cleanup_pgid_and_wait_async(pgid: u32, target_pid: u32) {
            let _ = terminate_process_tree_step(pgid, true);
            for _ in 0..60 {
                if !is_process_alive(target_pid) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }

        rt.block_on(async {
            let tmp_dir = ExclusiveTempDir::new_or_panic("turret-async-prereap-p002");

            // 3. 长时 wait_tokio_child 场景：首次 poll 返回 Pending 后根进程才派生合法孤儿并退出，
            //    回收时锁定严格 <= 内核回收时刻的上界，且不能因首次 poll 过早采样而漏杀等待期间派生的合法孤儿
            let long_ready_file = tmp_dir.path().join("long_ready.flag");
            let long_trigger_file = tmp_dir.path().join("long_spawn.trigger");
            let long_orphan_file = tmp_dir.path().join("long_orphan.pid");
            let long_ready_str = long_ready_file.to_string_lossy().into_owned();
            let long_trigger_str = long_trigger_file.to_string_lossy().into_owned();
            let long_orphan_str = long_orphan_file.to_string_lossy().into_owned();

            let mut long_cmd = std::process::Command::new("/bin/sh");
            long_cmd
                .args([
                    "-c",
                    "printf 'ready\\n' > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                     while [ ! -f \"$2\" ]; do sleep 0.01; done; \
                     sleep 15 >/dev/null 2>&1 & pid=$!; \
                     printf '%s\\n' \"$pid\" > \"$3.tmp\"; mv \"$3.tmp\" \"$3\"; \
                     exit 0",
                    "_",
                    &long_ready_str,
                    &long_trigger_str,
                    &long_orphan_str,
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut long_tree = ProcessTreeHandle::prepare(&mut long_cmd);
            let mut long_tokio_cmd = tokio::process::Command::from(long_cmd);
            long_tokio_cmd.kill_on_drop(true);
            let mut long_child = long_tokio_cmd.spawn().expect("spawn long-wait async root");
            let long_root_pid = long_child.id().expect("long-wait root pid");
            long_tree.attach_pid(long_root_pid);

            let ready_wait_path = long_ready_file.clone();
            let trigger_write_path = long_trigger_file.clone();
            let trigger_task = tokio::spawn(async move {
                for _ in 0..200 {
                    if ready_wait_path.exists() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                assert!(ready_wait_path.exists(), "long-wait root did not become ready");
                // 在当前线程运行时上，本任务仅在 wait_tokio_child 首次 poll 返回 Pending 后才会开始调度；
                // 延迟 60ms 后再触发根进程派生孤儿，证明长时 wait 绝不会锁死首次 poll 的过早时间戳。
                tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                std::fs::write(&trigger_write_path, b"go\n")
                    .expect("trigger long-wait orphan spawn");
            });

            let long_status = long_tree
                .wait_tokio_child(&mut long_child)
                .await
                .expect("wait_tokio_child should reap long-wait root");
            let long_post_reap_wall = ProcessTreeHandle::sample_pre_reap_bound();
            trigger_task.await.expect("long-wait trigger task joined");
            assert!(long_status.success());
            assert!(
                long_tree.has_reap_bound(),
                "wait_tokio_child must lock pre-reap bound upon reaping"
            );
            assert!(
                long_tree
                    .recorded_reap_bound_snapshot()
                    .is_not_after(long_post_reap_wall),
                "wait_tokio_child bound must be <= post-reap wall time"
            );

            let long_orphan_pid = wait_pid_file_async(&long_orphan_file, "long-wait orphan").await;
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert!(
                is_process_alive(long_orphan_pid),
                "long-wait orphan pid {long_orphan_pid} should remain alive before termination"
            );

            let long_outcome = long_tree
                .terminate_tree_async(
                    true,
                    std::time::Duration::from_millis(120),
                    std::time::Duration::from_millis(400),
                    || {},
                )
                .await;
            if is_process_alive(long_orphan_pid) {
                cleanup_pgid_and_wait_async(long_root_pid, long_orphan_pid).await;
                panic!(
                    "long-wait orphan pid {long_orphan_pid} was not terminated (outcome={long_outcome:?})"
                );
            }
            assert_eq!(long_outcome, TerminationOutcome::ConfirmedExited);

            // 4. 异步 wait_tokio_child 回收后同 PGID 复用反例：新进程严格晚于 T_reap 启动，严禁误杀
            let relay_pid_file = tmp_dir.path().join("async_relay.pid");
            let root_exit_file = tmp_dir.path().join("async_root.exit");
            let late_trigger_file = tmp_dir.path().join("async_late.trigger");
            let late_pid_file = tmp_dir.path().join("async_late.pid");
            let relay_pid_str = relay_pid_file.to_string_lossy().into_owned();
            let root_exit_str = root_exit_file.to_string_lossy().into_owned();
            let late_trigger_str = late_trigger_file.to_string_lossy().into_owned();
            let late_pid_str = late_pid_file.to_string_lossy().into_owned();

            let mut post_cmd = std::process::Command::new("/bin/sh");
            post_cmd
                .args([
                    "-c",
                    "unset TURRET_PROCESS_TREE_ID TURRET_PROCESS_TREE_NONCE; \
                     (while [ ! -f \"$3\" ]; do sleep 0.01; done; \
                      sleep 15 >/dev/null 2>&1 & lpid=$!; \
                      printf '%s\\n' \"$lpid\" > \"$4.tmp\"; mv \"$4.tmp\" \"$4\") & \
                     rpid=$!; \
                     printf '%s\\n' \"$rpid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                     while [ ! -f \"$2\" ]; do sleep 0.01; done; exit 0",
                    "_",
                    &relay_pid_str,
                    &root_exit_str,
                    &late_trigger_str,
                    &late_pid_str,
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut post_tree = ProcessTreeHandle::prepare(&mut post_cmd);
            let mut post_tokio_cmd = tokio::process::Command::from(post_cmd);
            post_tokio_cmd.kill_on_drop(true);
            let mut post_child = post_tokio_cmd.spawn().expect("spawn async post-reap root");
            let post_root_pid = post_child.id().expect("async post-reap root pid");

            let relay_pid = wait_pid_file_async(&relay_pid_file, "async post-reap relay").await;
            post_tree.attach_pid(post_root_pid);
            assert!(post_tree.has_root_start_time());
            std::fs::write(&root_exit_file, b"go\n").expect("signal async post-reap root exit");
            let post_status = post_tree
                .wait_tokio_child(&mut post_child)
                .await
                .expect("wait_tokio_child should reap post-reap root");
            let post_after_wall = ProcessTreeHandle::sample_pre_reap_bound();
            assert!(post_status.success());
            assert!(post_tree.has_reap_bound());
            assert!(
                post_tree
                    .recorded_reap_bound_snapshot()
                    .is_not_after(post_after_wall),
                "async pre-reap bound must not exceed post-reap wall time"
            );

            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            std::fs::write(&late_trigger_file, b"go\n")
                .expect("trigger async late pgid member");
            let late_pid = wait_pid_file_async(&late_pid_file, "async post-reap late member").await;
            assert_ne!(late_pid, relay_pid);
            let mut relay_exited = false;
            for _ in 0..150 {
                if !is_process_alive(relay_pid) {
                    relay_exited = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            if !relay_exited {
                cleanup_pgid_and_wait_async(post_root_pid, late_pid).await;
                panic!("async relay pid {relay_pid} did not exit after spawning late member");
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            assert!(is_process_alive(late_pid));

            let post_outcome = post_tree
                .terminate_tree_async(
                    true,
                    std::time::Duration::from_millis(30),
                    std::time::Duration::from_millis(90),
                    || {},
                )
                .await;
            let still_alive_after_post = is_process_alive(late_pid);
            cleanup_pgid_and_wait_async(post_root_pid, late_pid).await;
            assert!(
                still_alive_after_post,
                "post-reap same-PGID member pid {late_pid} must NOT be signaled in async path"
            );
            match post_outcome {
                TerminationOutcome::ExitUnconfirmed(detail) => {
                    assert!(
                        detail.contains("process group"),
                        "expected process group diagnostic, got: {detail}"
                    );
                }
                other => panic!(
                    "expected ExitUnconfirmed for post-reap same-PGID member in async path, got {other:?}"
                ),
            }

            // 5. SupervisedAsyncChild::wait() 回收前上界锁定与早退孤儿清理验证
            let sup_orphan_file = tmp_dir.path().join("sup_orphan.pid");
            let sup_exit_file = tmp_dir.path().join("sup_root.exit");
            let sup_orphan_str = sup_orphan_file.to_string_lossy().into_owned();
            let sup_exit_str = sup_exit_file.to_string_lossy().into_owned();
            let mut sup_cmd = std::process::Command::new("/bin/sh");
            sup_cmd.args([
                "-c",
                "sleep 15 >/dev/null 2>&1 & pid=$!; \
                 printf '%s\\n' \"$pid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                 while [ ! -f \"$2\" ]; do sleep 0.01; done; exit 0",
                "_",
                &sup_orphan_str,
                &sup_exit_str,
            ]);
            let (mut sup_child, mut sup_tree) =
                spawn_supervised_async(sup_cmd).expect("spawn supervised async root");
            let sup_root_pid = sup_child.id().expect("supervised async root pid");
            let sup_orphan_pid =
                wait_pid_file_async(&sup_orphan_file, "supervised async orphan").await;
            std::fs::write(&sup_exit_file, b"go\n").expect("signal supervised async root exit");
            let sup_status = sup_child
                .wait()
                .await
                .expect("SupervisedAsyncChild::wait should succeed");
            let sup_after_wall = ProcessTreeHandle::sample_pre_reap_bound();
            assert!(sup_status.success());
            assert!(sup_tree.has_reap_bound());
            assert!(
                sup_tree
                    .recorded_reap_bound_snapshot()
                    .is_not_after(sup_after_wall),
                "SupervisedAsyncChild::wait bound must be <= post-reap wall time"
            );

            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert!(is_process_alive(sup_orphan_pid));
            let sup_outcome = sup_tree
                .terminate_tree_async(
                    true,
                    std::time::Duration::from_millis(120),
                    std::time::Duration::from_millis(400),
                    || {},
                )
                .await;
            if is_process_alive(sup_orphan_pid) {
                cleanup_pgid_and_wait_async(sup_root_pid, sup_orphan_pid).await;
                panic!(
                    "supervised async orphan pid {sup_orphan_pid} was not terminated (outcome={sup_outcome:?})"
                );
            }
            assert_eq!(sup_outcome, TerminationOutcome::ConfirmedExited);
        });
    }

    #[test]
    fn rename_dir_no_replace_refuses_existing_empty_directory_atomically() {
        let tmp = ExclusiveTempDir::new_or_panic("turret-platform-rename-noreplace");
        let src_dir = tmp.path().join("src-dir");
        let dst_empty_dir = tmp.path().join("dst-empty-dir");
        std::fs::create_dir(&src_dir).expect("create src dir");
        std::fs::write(src_dir.join("payload.txt"), b"payload\n").expect("write payload");
        std::fs::create_dir(&dst_empty_dir).expect("create existing empty dst dir");

        let dst_identity_before =
            symlink_file_identity(&dst_empty_dir).expect("query existing empty dir identity");

        let err = rename_dir_no_replace(&src_dir, &dst_empty_dir).expect_err(
            "rename_dir_no_replace must atomically refuse replacing an empty directory",
        );
        assert!(
            matches!(
                err.kind(),
                std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::Unsupported
            ),
            "expected AlreadyExists or Unsupported, got: {err:?}"
        );
        // 源目录完好、目标空目录身份未变且仍为空
        assert_eq!(
            std::fs::read(src_dir.join("payload.txt")).expect("src payload preserved"),
            b"payload\n"
        );
        assert_eq!(
            symlink_file_identity(&dst_empty_dir).expect("dst identity unchanged"),
            dst_identity_before
        );
        assert!(
            std::fs::read_dir(&dst_empty_dir)
                .expect("read dst empty dir")
                .next()
                .is_none(),
            "existing empty directory must stay empty"
        );

        let fresh_dst = tmp.path().join("fresh-dst-dir");
        if err.kind() != std::io::ErrorKind::Unsupported {
            rename_dir_no_replace(&src_dir, &fresh_dst)
                .expect("rename_dir_no_replace into nonexistent target must succeed");
            assert!(!src_dir.exists());
            assert_eq!(
                std::fs::read(fresh_dst.join("payload.txt")).expect("moved payload"),
                b"payload\n"
            );
        }
    }

    #[test]
    fn symlink_file_identity_distinguishes_replaced_directories_and_files() {
        let tmp = ExclusiveTempDir::new_or_panic("turret-platform-file-id");
        let dir_a = tmp.path().join("target-dir");
        let dir_aside = tmp.path().join("target-dir-aside");
        std::fs::create_dir(&dir_a).expect("create original dir");
        let id_original = symlink_file_identity(&dir_a).expect("original dir identity");

        // 将原目录移走（保持原 inode/file_id 存活不被复用），再在同路径创建同名新目录
        std::fs::rename(&dir_a, &dir_aside).expect("move original dir aside");
        std::fs::create_dir(&dir_a).expect("create replacement dir at same path");
        let id_replaced = symlink_file_identity(&dir_a).expect("replacement dir identity");
        let id_moved = symlink_file_identity(&dir_aside).expect("moved original dir identity");

        assert_eq!(id_moved, id_original);
        assert_ne!(
            id_replaced, id_original,
            "replaced directory at same path must have a distinct FileIdentity"
        );
    }

    #[test]
    fn is_symlink_or_reparse_point_and_nofollow_regular_identity_guard() {
        let tmp = ExclusiveTempDir::new_or_panic("turret-platform-reparse-guard");
        let regular_file = tmp.path().join("regular.cfg");
        let sub_dir = tmp.path().join("subdir");
        std::fs::write(&regular_file, b"[user]\n\tname = Regular\n").expect("write regular file");
        std::fs::create_dir(&sub_dir).expect("create subdir");

        assert!(
            !is_symlink_or_reparse_point(&regular_file).expect("check regular file reparse status")
        );
        assert!(!is_symlink_or_reparse_point(&sub_dir).expect("check subdir reparse status"));

        let id_lstat = symlink_file_identity(&regular_file).expect("lstat regular file identity");
        let id_nofollow = open_regular_file_identity_nofollow(&regular_file)
            .expect("nofollow regular file identity");
        assert_eq!(id_nofollow, id_lstat);

        // 目录必须被 open_regular_file_identity_nofollow 拒绝
        assert!(
            open_regular_file_identity_nofollow(&sub_dir).is_err(),
            "directory must be rejected by open_regular_file_identity_nofollow"
        );

        // 跨平台无条件创建有效与悬空链接/重解析点（POSIX 使用 /bin/ln -s；Windows 优先 mklink，无特权时回退无特权 NTFS Junction `mklink /J`）
        let create_reparse_link =
            |target: &std::path::Path, link: &std::path::Path, dangling: bool| {
                if current_platform() == PlatformTarget::Windows {
                    let mut cmd = std::process::Command::new("cmd");
                    cmd.arg("/C").arg("mklink").arg(link).arg(target);
                    if cmd.status().is_ok_and(|s| s.success()) {
                        return;
                    }
                    // 无符号链接特权时使用 100% 免特权的 NTFS 目录联接点（IO_REPARSE_TAG_MOUNT_POINT）
                    let junc_target = if dangling {
                        let temp_target = tmp.path().join("dangling-junction-target");
                        std::fs::create_dir_all(&temp_target).expect("create temp junction target");
                        temp_target
                    } else {
                        sub_dir.clone()
                    };
                    let status = std::process::Command::new("cmd")
                        .arg("/C")
                        .arg("mklink")
                        .arg("/J")
                        .arg(link)
                        .arg(&junc_target)
                        .status()
                        .expect("create NTFS directory junction via mklink /J");
                    assert!(status.success(), "mklink /J must succeed on Windows");
                    if dangling {
                        std::fs::remove_dir(&junc_target)
                            .expect("remove target to make dangling junction");
                    }
                } else {
                    let status = std::process::Command::new("/bin/ln")
                        .arg("-s")
                        .arg(target)
                        .arg(link)
                        .status()
                        .expect("create symlink via /bin/ln");
                    assert!(status.success(), "/bin/ln -s must succeed on POSIX");
                }
            };

        let link_path = tmp.path().join("link-to-regular.cfg");
        let dangling_path = tmp.path().join("dangling.lock");
        let missing_target = tmp.path().join("missing-target.cfg");
        create_reparse_link(&regular_file, &link_path, false);
        create_reparse_link(&missing_target, &dangling_path, true);

        assert!(is_symlink_or_reparse_point(&link_path).expect("detect symlink/reparse point"));
        assert!(
            open_regular_file_identity_nofollow(&link_path).is_err(),
            "symlink/reparse point must be rejected by open_regular_file_identity_nofollow"
        );
        assert!(is_symlink_or_reparse_point(&dangling_path).expect("detect dangling link/reparse"));
        assert!(
            open_regular_file_identity_nofollow(&dangling_path).is_err(),
            "dangling symlink/reparse point must be rejected by open_regular_file_identity_nofollow"
        );

        // 验证 PinnedDirectoryHandle 钉住常规目录、锚定校验子项以及拒绝链接/重解析点目录
        let pinned_root = open_pinned_directory_nofollow(tmp.path()).expect("pin temp root dir");
        assert_eq!(
            pinned_root.identity(),
            symlink_file_identity(tmp.path()).expect("lstat temp root dir")
        );
        assert_eq!(
            pinned_root
                .inspect_child_entry_nofollow("regular.cfg")
                .expect("inspect regular.cfg"),
            Some(PinnedChildEntryInfo::RegularFile(RegularFileNoFollowInfo {
                identity: id_lstat,
                nlink: 1,
                readonly: false,
            }))
        );
        assert_eq!(
            pinned_root
                .inspect_child_entry_nofollow("link-to-regular.cfg")
                .expect("inspect link-to-regular.cfg"),
            Some(PinnedChildEntryInfo::SymlinkOrReparse)
        );
        assert_eq!(
            pinned_root
                .inspect_child_entry_nofollow("dangling.lock")
                .expect("inspect dangling.lock"),
            Some(PinnedChildEntryInfo::SymlinkOrReparse)
        );
        assert_eq!(
            pinned_root
                .inspect_child_entry_nofollow("subdir")
                .expect("inspect subdir"),
            Some(PinnedChildEntryInfo::OtherFileType)
        );
        assert_eq!(
            pinned_root
                .inspect_child_entry_nofollow("does-not-exist")
                .expect("inspect nonexistent"),
            None
        );
        assert!(
            open_pinned_directory_nofollow(&link_path).is_err(),
            "open_pinned_directory_nofollow must reject symlink/reparse point"
        );
        assert!(
            open_pinned_directory_nofollow(&regular_file).is_err(),
            "open_pinned_directory_nofollow must reject regular file"
        );
    }

    #[test]
    fn is_dir_case_sensitive_matches_actual_temp_filesystem_semantics() {
        let tmp = ExclusiveTempDir::new_or_panic("turret-platform-case-probe");
        let mixed = tmp.path().join("CaseProbeDir");
        let lower = tmp.path().join("caseprobedir");
        std::fs::create_dir(&mixed).expect("create mixed-case probe dir");
        let mixed_id = symlink_file_identity(&mixed).expect("mixed dir identity");

        let reported_case_sensitive = is_dir_case_sensitive(tmp.path());
        match symlink_file_identity(&lower) {
            Ok(lower_id) if lower_id == mixed_id => {
                assert!(
                    !reported_case_sensitive,
                    "volume treats CaseProbeDir and caseprobedir as identical, so is_dir_case_sensitive must be false"
                );
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                assert!(
                    reported_case_sensitive,
                    "volume distinguishes CaseProbeDir and caseprobedir, so is_dir_case_sensitive must be true"
                );
            }
            other => panic!("unexpected lowercase probe result: {other:?}"),
        }
    }

    #[cfg(not(platform_branch_harness))]
    #[test]
    fn supervised_async_consumer_and_confirm_tree_exited_detect_detached_pipe_descendant() {
        if !matches!(
            current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio current-thread runtime");
        rt.block_on(async {
            let tmp = ExclusiveTempDir::new_or_panic("turret-platform-confirm-exit");
            let pid_file = tmp.path().join("detached.pid");
            let pid_file_str = pid_file.to_string_lossy().into_owned();

            // 子进程将增量 stderr 输出后立即派生关闭全部 stdio 的后台后代并正常退出 0
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.args([
                "-c",
                "printf 'chunk-1\\nchunk-2\\n' >&2; \
                 sleep 15 </dev/null >/dev/null 2>&1 & dpid=$!; \
                 printf '%s\\n' \"$dpid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                 sleep 0.04; exit 0",
                "_",
                &pid_file_str,
            ]);

            let (mut child, mut tree) =
                spawn_supervised_async(cmd).expect("spawn supervised async child");
            let monitor = PipeEofMonitor::new(true, true);
            let received_bytes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let received_chunks = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
            let rb_cb = std::sync::Arc::clone(&received_bytes);
            let rc_cb = std::sync::Arc::clone(&received_chunks);

            let stdout_task = child.spawn_stdout_consumer(|_| {}, monitor.clone());
            let stderr_task = child.spawn_stderr_consumer(
                move |chunk| {
                    rb_cb.fetch_add(chunk.len(), std::sync::atomic::Ordering::Relaxed);
                    rc_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .extend_from_slice(chunk);
                },
                monitor.clone(),
            );
            tree.set_pipe_eof_monitor(monitor.clone());

            let status = child.wait().await.expect("root child wait succeeds");
            assert!(status.success());
            if let Some(t) = stdout_task {
                t.await
                    .expect("join stdout consumer")
                    .expect("stdout consumer ok");
            }
            if let Some(t) = stderr_task {
                t.await
                    .expect("join stderr consumer")
                    .expect("stderr consumer ok");
            }
            assert!(monitor.all_pipes_eof());
            assert_eq!(
                received_bytes.load(std::sync::atomic::Ordering::Relaxed),
                b"chunk-1\nchunk-2\n".len()
            );
            assert_eq!(
                *received_chunks
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                b"chunk-1\nchunk-2\n"
            );

            let detached_pid: u32 = std::fs::read_to_string(&pid_file)
                .expect("read detached pid")
                .trim()
                .parse()
                .expect("parse detached pid");
            assert!(is_process_alive(detached_pid));

            // 即使根正常退出且全部管道 EOF，非破坏性 confirm_tree_exited_async 必须检出存活后代并返回 ExitUnconfirmed
            let unconfirmed = tree
                .confirm_tree_exited_async(true, std::time::Duration::from_millis(80), || {
                    let _ = child.try_wait();
                })
                .await;
            assert!(
                matches!(unconfirmed, TerminationOutcome::ExitUnconfirmed(_)),
                "expected ExitUnconfirmed for living pipe-closed descendant, got: {unconfirmed:?}"
            );

            // 显式终止整树后再复核：后代退出且 confirm_tree_exited_async 返回 ConfirmedExited
            let terminated = tree
                .terminate_tree_async(
                    true,
                    std::time::Duration::from_millis(120),
                    std::time::Duration::from_millis(400),
                    || {
                        let _ = child.try_wait();
                    },
                )
                .await;
            if is_process_alive(detached_pid) {
                let _ = std::process::Command::new("/bin/kill")
                    .args(["-9", &detached_pid.to_string()])
                    .output();
            }
            assert_eq!(terminated, TerminationOutcome::ConfirmedExited);
            assert!(!is_process_alive(detached_pid));

            let confirmed = tree
                .confirm_tree_exited_async(true, std::time::Duration::from_millis(80), || {
                    let _ = child.try_wait();
                })
                .await;
            assert_eq!(confirmed, TerminationOutcome::ConfirmedExited);
        });
    }
}
