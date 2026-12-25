//! 克隆 `.git/config` 白名单审计与安全配置校验。

use super::clone_crypto::sha256_bytes_hex;
use super::clone_inventory::{
    clone_remote_urls_match, derive_local_trusted_clone_inventory_async,
    is_allowed_fresh_clone_config_key, CloneGitConfigAudit,
};
use super::clone_staging::CloneStagingContext;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::{EnvFixState, ProcessRunner};
use crate::platform;
use crate::platform::{AuthMode, PathResolutionMode};
use std::ffi::{OsStr, OsString};
use std::fs;

#[cfg(test)]
pub(super) async fn audit_clone_dotgit_config_async(
    ctx: &CloneStagingContext,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
) -> CloneGitConfigAudit {
    audit_clone_dotgit_config_with_inventory_async(ctx, env_state, extra_envs, true, false).await
}

pub(super) async fn audit_clone_dotgit_config_with_inventory_async(
    ctx: &CloneStagingContext,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    derive_local_inventory: bool,
    allow_partial_unborn_head: bool,
) -> CloneGitConfigAudit {
    let cfg_path = ctx.clone_work_dir.join(".git").join("config");
    let Ok(meta) = fs::symlink_metadata(&cfg_path) else {
        return CloneGitConfigAudit::default();
    };
    if meta.file_type().is_symlink()
        || !meta.is_file()
        || meta.len() == 0
        || meta.len() > 128 * 1024
    {
        return CloneGitConfigAudit::default();
    }
    let Ok(cfg_bytes) = platform::read_regular_file_nonblocking(&cfg_path) else {
        return CloneGitConfigAudit::default();
    };
    let config_sha256 = sha256_bytes_hex(&cfg_bytes);

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(extra_envs.to_vec());
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--file"),
        cfg_path.as_os_str().to_os_string(),
        OsString::from("--null"),
        OsString::from("--list"),
    ];
    let arg_refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(&ctx.clone_work_dir),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .env("LANG", "C");
    let Ok(out) = runner.run_command(cmd, None, Some(AUX_GIT_TIMEOUT)).await else {
        return CloneGitConfigAudit::default();
    };
    if !out.success {
        return CloneGitConfigAudit::default();
    }

    let mut has_repo_format = false;
    let mut observed_remote_url: Option<String> = None;
    for entry in out.stdout.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let Ok(text) = std::str::from_utf8(entry) else {
            return CloneGitConfigAudit::default();
        };
        let (key, value) = match text.split_once('\n') {
            Some((k, v)) => (k, v),
            None => (text, ""),
        };
        let key_lower = key.to_ascii_lowercase();
        if !is_allowed_fresh_clone_config_key(&key_lower) {
            return CloneGitConfigAudit::default();
        }
        if key_lower == "core.repositoryformatversion" {
            has_repo_format = true;
        } else if key_lower == "remote.origin.url" && !value.trim().is_empty() {
            observed_remote_url = Some(value.to_string());
        }
    }

    if !has_repo_format {
        return CloneGitConfigAudit::default();
    }
    let bound_to_expected_remote = match (&ctx.expected_remote_url, &observed_remote_url) {
        (Some(expected), Some(actual)) => clone_remote_urls_match(actual, expected),
        (Some(_), None) => false,
        (None, Some(_)) => true,
        (None, None) => false,
    };
    // 若已配置预期远端且 .git/config 已有 remote.origin.url 但不匹配，直接判为非本克隆配置
    if let (Some(expected), Some(actual)) = (&ctx.expected_remote_url, &observed_remote_url) {
        if !clone_remote_urls_match(actual, expected) {
            return CloneGitConfigAudit::default();
        }
    }
    let local_inventory = if derive_local_inventory && bound_to_expected_remote {
        if let Some(origin_url) = observed_remote_url.clone() {
            derive_local_trusted_clone_inventory_async(
                ctx,
                &runner,
                config_sha256.clone(),
                origin_url,
                allow_partial_unborn_head,
            )
            .await
        } else {
            None
        }
    } else {
        None
    };
    CloneGitConfigAudit {
        config_valid: true,
        bound_to_expected_remote,
        observed_remote_url,
        config_sha256: Some(config_sha256),
        local_inventory,
    }
}
