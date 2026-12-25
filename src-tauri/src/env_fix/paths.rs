use super::*;

pub(super) fn current_process_paths() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|raw| {
            std::env::split_paths(&raw)
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn builtin_system_paths(target: PlatformTarget) -> Vec<PathBuf> {
    match target {
        PlatformTarget::MacOs => [
            "/opt/homebrew/bin",
            "/opt/homebrew/sbin",
            "/usr/local/bin",
            "/usr/local/sbin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
            "/Library/Developer/CommandLineTools/usr/bin",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect(),
        PlatformTarget::Linux => {
            let mut paths: Vec<PathBuf> = [
                "/usr/local/bin",
                "/usr/local/sbin",
                "/usr/bin",
                "/bin",
                "/usr/sbin",
                "/sbin",
                "/home/linuxbrew/.linuxbrew/bin",
            ]
            .into_iter()
            .map(PathBuf::from)
            .collect();
            if !crate::desktop::is_isolated_data_dir_env_set() {
                if let Some(home) = std::env::var_os("HOME") {
                    if !home.is_empty() {
                        paths.push(PathBuf::from(home).join(".local").join("bin"));
                    }
                }
            }
            paths
        }
        PlatformTarget::Windows => {
            let mut paths = Vec::new();
            for var_name in ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"] {
                if let Some(base) = std::env::var_os(var_name) {
                    if !base.is_empty() {
                        let base_path = PathBuf::from(base);
                        paths.push(base_path.join("Git").join("cmd"));
                        paths.push(base_path.join("Git").join("bin"));
                        paths.push(base_path.join("Programs").join("Git").join("cmd"));
                    }
                }
            }
            if let Some(system_root) = std::env::var_os("SystemRoot") {
                if !system_root.is_empty() {
                    paths.push(PathBuf::from(system_root).join("System32"));
                }
            }
            paths.push(PathBuf::from(r"C:\Program Files\Git\cmd"));
            paths.push(PathBuf::from(r"C:\Program Files\Git\bin"));
            paths
        }
    }
}

pub(super) fn merge_paths<I>(primary: I, secondary: I) -> Vec<PathBuf>
where
    I: IntoIterator<Item = PathBuf>,
{
    let mut merged = Vec::new();
    for path in primary.into_iter().chain(secondary) {
        if path.as_os_str().is_empty() {
            continue;
        }
        if !merged.contains(&path) {
            merged.push(path);
        }
    }
    merged
}

pub(super) fn join_paths_lossy(paths: &[PathBuf]) -> OsString {
    if let Ok(joined) = std::env::join_paths(paths) {
        return joined;
    }
    let valid: Vec<&PathBuf> = paths
        .iter()
        .filter(|path| std::env::join_paths(std::iter::once(*path)).is_ok())
        .collect();
    std::env::join_paths(valid).unwrap_or_default()
}

pub(super) async fn extract_login_shell_paths_with_runner(
    runner: &ProcessRunner,
    shell_override: Option<PathBuf>,
    timeout: Duration,
) -> RefreshExtractOutcome {
    match platform::current_platform() {
        PlatformTarget::Windows if shell_override.is_none() => {
            RefreshExtractOutcome::Paths(current_process_paths())
        }
        PlatformTarget::Windows | PlatformTarget::MacOs | PlatformTarget::Linux => {
            let shell = shell_override
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| {
                    std::env::var_os("SHELL")
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                        .unwrap_or_else(|| PathBuf::from("/bin/sh"))
                });
            let probe_script =
                format!("printf '{LOGIN_PATH_START_MARKER}%s{LOGIN_PATH_END_MARKER}' \"$PATH\"");

            let policy_spec = platform::build_git_command_spec(
                platform::current_platform(),
                None,
                &[],
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::AsyncLoginShell,
            );
            let os_spec = platform::OsCommandSpec {
                program: shell.as_os_str().to_os_string(),
                args: vec![OsString::from("-lc"), OsString::from(&probe_script)],
                cwd: None,
                policy: policy_spec.policy,
            };
            let mut std_cmd = platform::build_std_command_os(&os_spec);
            std_cmd.env("PATH", &runner.env_state.initial_system_path);

            let output = match runner.run_command_raw(std_cmd, None, Some(timeout)).await {
                Ok(out) => out,
                Err(err) => return RefreshExtractOutcome::Failed(err.message),
            };

            if output.timed_out {
                return RefreshExtractOutcome::TimedOut;
            }

            if !output.success {
                let stderr_text = output.stderr_lossy();
                return RefreshExtractOutcome::Failed(format!(
                    "Login shell '{}' exited with {:?}: {}",
                    shell.display(),
                    output.status_code,
                    stderr_text.trim()
                ));
            }

            let start_marker = LOGIN_PATH_START_MARKER.as_bytes();
            let end_marker = LOGIN_PATH_END_MARKER.as_bytes();
            let Some(start_idx) = output
                .stdout
                .windows(start_marker.len())
                .rposition(|w| w == start_marker)
            else {
                return RefreshExtractOutcome::Failed(
                    "Login shell output missing PATH start marker".to_string(),
                );
            };
            let after_start = &output.stdout[start_idx + start_marker.len()..];
            let Some(end_idx) = after_start
                .windows(end_marker.len())
                .position(|w| w == end_marker)
            else {
                return RefreshExtractOutcome::Failed(
                    "Login shell output missing PATH end marker".to_string(),
                );
            };
            let raw_path_bytes = &after_start[..end_idx];
            let paths: Vec<PathBuf> = platform::split_os_path_bytes(raw_path_bytes)
                .into_iter()
                .filter(|p| !p.as_os_str().is_empty())
                .collect();
            if paths.is_empty() {
                return RefreshExtractOutcome::Failed(
                    "Login shell returned empty PATH".to_string(),
                );
            }
            RefreshExtractOutcome::Paths(paths)
        }
    }
}
