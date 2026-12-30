//! Git 环境变量剥离、进程树令牌环境解析与标准命令构造

use super::*;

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

/// 按目标平台环境变量键名语义比较两个键是否等价（Windows 大小写不敏感，macOS / Linux 严格区分大小写）
pub fn env_keys_match_for_target(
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
pub(super) fn wide_to_uppercase(wide: &[u16]) -> Vec<u16> {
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
pub(super) fn is_git_env_key_wide(wide: &[u16]) -> bool {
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
pub(super) fn build_windows_env_block_from_wide(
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

/// 校验单个 envp 条目是否为合法 `KEY=VALUE`（键非空、不以 `-` 开头且不含空白或控制字符）
#[allow(dead_code)]
pub(super) fn is_valid_envp_entry(entry: &[u8]) -> bool {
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
pub(super) fn parse_macos_procargs2_has_tree_tokens(
    buf: &[u8],
    tree_id: &str,
    nonce: &str,
) -> bool {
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
pub(super) fn parse_macos_procargs2_env_stripped(buf: &[u8]) -> bool {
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
pub(super) fn parse_proc_environ_has_tree_tokens(buf: &[u8], tree_id: &str, nonce: &str) -> bool {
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
