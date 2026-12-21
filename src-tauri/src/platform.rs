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
}

#[cfg(target_os = "windows")]
pub use os_adapter::CurrentOsAdapter as WindowsOsAdapter;

#[cfg(target_os = "macos")]
pub mod os_adapter {
    use super::{
        apply_posix_os_policy, PlatformOsAdapter, PlatformTarget, ProcessCommandAdapter,
        ProcessPolicy,
    };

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
}

#[cfg(target_os = "macos")]
pub use os_adapter::CurrentOsAdapter as MacOsAdapter;

#[cfg(target_os = "linux")]
pub mod os_adapter {
    use super::{
        apply_posix_os_policy, PlatformOsAdapter, PlatformTarget, ProcessCommandAdapter,
        ProcessPolicy,
    };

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

/// 组装面向当前宿主的可执行 std::process::Command
pub fn build_std_command(spec: &CommandSpec) -> std::process::Command {
    configure_command_with_adapter::<os_adapter::CurrentOsAdapter, std::process::Command>(spec)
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
}
