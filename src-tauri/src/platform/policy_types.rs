//! 跨平台目标枚举、认证/取消/PATH 策略与结构化 Git 命令描述类型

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
