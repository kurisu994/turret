//! Git Filter 驱动配置收集与解析。
use crate::git::state;

use super::{
    is_valid_filter_name, run_readonly_git, trim_ascii_bytes, GitRepoBinding, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::CancellationToken;
use crate::env_fix::ProcessRunner;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

/// 单个 `[filter "<name>"]` 驱动的配置映射（用于将 stderr 中的命令名精准反查至对应驱动名）
#[derive(Debug, Clone, Default)]
pub(super) struct FilterDriverConfig {
    clean: Option<String>,
    smudge: Option<String>,
    process: Option<String>,
    pub(super) required: bool,
}

impl FilterDriverConfig {
    pub(super) fn commands(&self) -> impl Iterator<Item = &str> {
        self.clean
            .as_deref()
            .into_iter()
            .chain(self.smudge.as_deref())
            .chain(self.process.as_deref())
            .filter(|cmd| !cmd.trim().is_empty())
    }

    /// 判断从 stderr 提取出的命令片段是否匹配当前驱动配置的 `clean` / `smudge` / `process`
    pub(super) fn matches_external_command(&self, failed_cmd: &str) -> bool {
        let trimmed_failed = failed_cmd.trim();
        if trimmed_failed.is_empty() {
            return false;
        }
        let failed_head = first_command_token(trimmed_failed);
        for configured in self.commands() {
            let trimmed_cfg = configured.trim();
            if trimmed_cfg == trimmed_failed {
                return true;
            }
            let cfg_head = first_command_token(trimmed_cfg);
            if !cfg_head.is_empty() && cfg_head == failed_head && !is_generic_shell_cmd(cfg_head) {
                return true;
            }
        }
        false
    }

    /// 判断驱动的非泛用命令可执行名是否直接出现在 stderr 中
    pub(super) fn matches_stderr_command_mention(&self, stderr: &str) -> bool {
        for configured in self.commands() {
            let head = first_command_token(configured);
            if head.len() >= 3 && !is_generic_shell_cmd(head) && stderr.contains(head) {
                return true;
            }
        }
        false
    }
}

pub(super) fn first_command_token(cmd: &str) -> &str {
    let trimmed = cmd.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or("")
    } else if let Some(rest) = trimmed.strip_prefix('\'') {
        rest.split('\'').next().unwrap_or("")
    } else {
        trimmed.split_whitespace().next().unwrap_or("")
    }
}

pub(super) fn is_generic_shell_cmd(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    let base = lower.rsplit(['/', '\\']).next().unwrap_or(lower.as_str());
    matches!(
        base,
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "cmd"
            | "cmd.exe"
            | "powershell"
            | "pwsh"
            | "env"
            | "cat"
            | "tr"
            | "sed"
            | "awk"
            | "git"
            | "git.exe"
            | "python"
            | "python3"
            | "node"
            | "perl"
            | "ruby"
    )
}

/// 联合读取本地仓库配置文件与只读 `git config --null --get-regexp` 获取全部 filter 驱动配置映射
pub(super) async fn collect_all_filter_configs(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    binding: &GitRepoBinding,
    cancel: Option<&CancellationToken>,
) -> BTreeMap<String, FilterDriverConfig> {
    let mut configs = collect_local_config_filter_entries(&paths.git_dir, &paths.common_dir);

    let cfg_args = [
        OsString::from("config"),
        OsString::from("--null"),
        OsString::from("--get-regexp"),
        OsString::from(r"^filter\..*\.(clean|smudge|process|required)$"),
    ];
    if let Ok(output) = run_readonly_git(
        runner,
        binding,
        &[],
        &cfg_args,
        cancel,
        READONLY_GIT_TIMEOUT,
    )
    .await
    {
        if output.success {
            merge_git_config_null_filters(&output.stdout, &mut configs);
        }
    }

    configs
}

pub(super) fn collect_local_config_filter_entries(
    git_dir: &Path,
    common_dir: &Path,
) -> BTreeMap<String, FilterDriverConfig> {
    let mut map = BTreeMap::new();
    let config_files = [
        common_dir.join("config"),
        git_dir.join("config"),
        git_dir.join("config.worktree"),
    ];
    for cfg in config_files {
        if let Ok(bytes) = crate::platform::read_regular_file_nonblocking(&cfg) {
            parse_config_filter_entries(&bytes, &mut map);
        }
    }
    map
}

pub(super) fn parse_config_filter_entries(
    content: &[u8],
    out: &mut BTreeMap<String, FilterDriverConfig>,
) {
    let mut current_filter: Option<String> = None;
    for raw_line in content.split(|&b| b == b'\n') {
        let line = trim_ascii_bytes(raw_line.strip_suffix(b"\r").unwrap_or(raw_line));
        if line.is_empty() || line.starts_with(b"#") || line.starts_with(b";") {
            continue;
        }
        if line.starts_with(b"[") {
            current_filter = None;
            let Some(close_idx) = line.iter().position(|&b| b == b']') else {
                continue;
            };
            let header = trim_ascii_bytes(&line[1..close_idx]);
            let Some(space_idx) = header.iter().position(|b| b.is_ascii_whitespace()) else {
                continue;
            };
            if !header[..space_idx].eq_ignore_ascii_case(b"filter") {
                continue;
            }
            let sub = trim_ascii_bytes(&header[space_idx + 1..]);
            if let Some(inner) = sub.strip_prefix(b"\"").and_then(|s| s.strip_suffix(b"\"")) {
                if let Ok(name) = std::str::from_utf8(inner) {
                    if is_valid_filter_name(name) {
                        out.entry(name.to_string()).or_default();
                        current_filter = Some(name.to_string());
                    }
                }
            }
            continue;
        }

        let Some(ref filter_name) = current_filter else {
            continue;
        };
        let Some(eq_idx) = line.iter().position(|&b| b == b'=') else {
            continue;
        };
        let key = trim_ascii_bytes(&line[..eq_idx]);
        let val_raw = trim_ascii_bytes(&line[eq_idx + 1..]);
        let Ok(val_str) = std::str::from_utf8(val_raw) else {
            continue;
        };
        let unquoted = val_str
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(val_str)
            .to_string();
        let entry = out.entry(filter_name.clone()).or_default();
        if key.eq_ignore_ascii_case(b"clean") {
            entry.clean = Some(unquoted);
        } else if key.eq_ignore_ascii_case(b"smudge") {
            entry.smudge = Some(unquoted);
        } else if key.eq_ignore_ascii_case(b"process") {
            entry.process = Some(unquoted);
        } else if key.eq_ignore_ascii_case(b"required") {
            entry.required = unquoted.eq_ignore_ascii_case("true") || unquoted == "1";
        }
    }
}

/// 解析 `git config --null --get-regexp` 输出的 `<key>\n<value>\0` 记录
pub(super) fn merge_git_config_null_filters(
    stdout: &[u8],
    out: &mut BTreeMap<String, FilterDriverConfig>,
) {
    for record in stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(nl_pos) = record.iter().position(|&b| b == b'\n') else {
            continue;
        };
        let Ok(key) = std::str::from_utf8(&record[..nl_pos]) else {
            continue;
        };
        let Ok(val) = std::str::from_utf8(&record[nl_pos + 1..]) else {
            continue;
        };
        let Some(rest) = key.strip_prefix("filter.") else {
            continue;
        };
        let Some(dot_pos) = rest.rfind('.') else {
            continue;
        };
        let driver = &rest[..dot_pos];
        let prop = &rest[dot_pos + 1..];
        if !is_valid_filter_name(driver) {
            continue;
        }
        let entry = out.entry(driver.to_string()).or_default();
        if prop.eq_ignore_ascii_case("clean") {
            entry.clean = Some(val.to_string());
        } else if prop.eq_ignore_ascii_case("smudge") {
            entry.smudge = Some(val.to_string());
        } else if prop.eq_ignore_ascii_case("process") {
            entry.process = Some(val.to_string());
        } else if prop.eq_ignore_ascii_case("required") {
            entry.required = val.trim().eq_ignore_ascii_case("true") || val.trim() == "1";
        }
    }
}
