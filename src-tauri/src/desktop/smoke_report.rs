use super::*;

/// 双向 IPC 冒烟测试结构化报告（供真实 Tauri 运行时 `TURRET_IPC_SMOKE=1` 与验收测试共用）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcSmokeReport {
    pub mode: String,
    pub registered_command_count: usize,
    pub registered_commands: Vec<String>,
    pub main_window_label: Option<String>,
    pub ping: ipc::PingResponse,
    pub bootstrap: ipc::AppBootstrapResponse,
    pub layout_900px: ipc::LayoutColumnWidths,
    pub repo_commit_error_code: ipc::AppErrorCode,
    pub ai_generate_error_code: ipc::AppErrorCode,
    pub passed: bool,
}

impl IpcSmokeReport {
    /// 在显式传入的同一个 `AppState` 上执行完整双向 IPC 冒烟报告（W3A-R3-P1-12）
    pub async fn execute_in_state(
        smoke_state: &AppState,
        app_data_dir: Result<PathBuf, String>,
        main_window_label: Option<String>,
        mode: &str,
    ) -> Result<Self, ipc::AppError> {
        execute_ipc_smoke_report_in_state(smoke_state, app_data_dir, main_window_label, mode).await
    }
}

/// 在显式传入的同一个 `AppState` 实例上执行共享双向 IPC 冒烟校验并返回结构化报告（W3A-R3-P1-12）：
/// - 先校验 `app_data_dir` 与 `smoke_state` 绑定目录严格一致；
/// - 全程复用同一个 `smoke_state` 执行基础 IPC、真实 `bookmarks_list_in_state`、真实 `layout_load_in_state` 与全部 11 个 Wave 3A 命令往返。
pub async fn execute_ipc_smoke_report_in_state(
    smoke_state: &AppState,
    app_data_dir: Result<PathBuf, String>,
    main_window_label: Option<String>,
    mode: &str,
) -> Result<IpcSmokeReport, ipc::AppError> {
    use crate::ipc::{
        AiCommitMode, AiGenerateCommitRequest, AppBootstrapResponse, AppError, AppErrorCode,
        CommitRequest, PingResponse, WindowKind, MIN_WINDOW_WIDTH,
    };

    let resolved_dir = app_data_dir.map_err(|err| {
        AppError::io_error(format!(
            "Failed to resolve application data directory in smoke: {err}"
        ))
    })?;
    super::smoke::resolve_consistent_smoke_data_dir(smoke_state, Some(resolved_dir.clone()))?;

    let ping_val = dispatch_ipc_smoke_in_state(
        smoke_state,
        "ping",
        serde_json::json!({ "request": { "nonce": "tauri-smoke-10p" } }),
        Some(resolved_dir.clone()),
    )
    .await?;
    let ping: PingResponse = serde_json::from_value(ping_val)
        .map_err(|err| AppError::serialization_error(format!("Invalid ping response: {err}")))?;
    if ping.pong != "pong" || ping.nonce != "tauri-smoke-10p" {
        return Err(AppError::internal_error(
            "Ping smoke response failed nonce/pong verification",
        ));
    }

    let bootstrap_val = dispatch_ipc_smoke_in_state(
        smoke_state,
        "app_bootstrap",
        serde_json::json!({}),
        Some(resolved_dir.clone()),
    )
    .await?;
    let bootstrap: AppBootstrapResponse = serde_json::from_value(bootstrap_val).map_err(|err| {
        AppError::serialization_error(format!("Invalid bootstrap response: {err}"))
    })?;
    if bootstrap.app_name != "Turret" || !bootstrap.default_layout.has_valid_column_ratios() {
        return Err(AppError::internal_error(
            "Bootstrap smoke response failed appName or column ratio verification",
        ));
    }

    // W3A-R3-P1-12：在同一个 `smoke_state` 实例上真实执行书签与布局读取，验证均严格落到 `resolved_dir` 并登记在同实例审计日志中
    let smoke_bookmarks = commands::bookmarks_list_in_state(smoke_state).await?;
    if smoke_bookmarks.schema_version == 0 {
        return Err(AppError::internal_error(
            "Smoke bookmarks_list_in_state returned invalid schemaVersion 0",
        ));
    }
    let smoke_layout = if smoke_state.repo_manager.configured_data_dir().is_some() {
        smoke_state.layout_load_in_state(None, WindowKind::Main)?
    } else {
        super::layout_io::layout_load_in_state_with_dir(
            smoke_state,
            &resolved_dir,
            None,
            WindowKind::Main,
        )?
    };
    if !smoke_layout.has_valid_column_ratios() {
        return Err(AppError::internal_error(
            "Smoke layout_load_in_state returned invalid layout column ratios",
        ));
    }

    let layout_900px = bootstrap
        .default_layout
        .resolve_column_widths(MIN_WINDOW_WIDTH);
    if layout_900px.sidebar_width
        + layout_900px.middle_width
        + layout_900px.right_width
        + layout_900px.splitter_width
        != MIN_WINDOW_WIDTH
    {
        return Err(AppError::internal_error(
            "900px layout resolution overflowed viewport width",
        ));
    }

    let commit_req = CommitRequest {
        repo_id: "smoke-repo".to_string(),
        subject: "smoke: verify ipc".to_string(),
        body: String::new(),
        amend: false,
        no_verify: false,
        operation_id: "smoke-op-commit".to_string(),
        expected_state_version: 1,
        expected_index_version: 1,
    };
    let repo_commit_err = match dispatch_ipc_smoke_in_state(
        smoke_state,
        "repo_commit",
        serde_json::json!({ "request": commit_req }),
        Some(resolved_dir.clone()),
    )
    .await
    {
        Ok(_) => {
            return Err(AppError::internal_error(
                "repo_commit unexpectedly succeeded for unregistered smoke repo",
            ))
        }
        Err(err) => err,
    };
    if repo_commit_err.code != AppErrorCode::InvalidInput {
        return Err(repo_commit_err);
    }

    let ai_req = AiGenerateCommitRequest {
        repo_id: "smoke-repo".to_string(),
        request_id: "smoke-ai-req".to_string(),
        operation_id: "smoke-op-ai".to_string(),
        index_version: 1,
        commit_mode: AiCommitMode::Normal,
        base_oid: None,
        draft_revision: 1,
        config_version: None,
        expected_base_url: None,
        expected_model: None,
    };
    let ai_err = match dispatch_ipc_smoke_in_state(
        smoke_state,
        "ai_generate_commit_message",
        serde_json::json!({ "request": ai_req, "onEvent": { "kind": "channel" } }),
        Some(resolved_dir.clone()),
    )
    .await
    {
        Ok(_) => {
            return Err(AppError::internal_error(
                "ai_generate_commit_message unexpectedly succeeded for unregistered smoke repo",
            ))
        }
        Err(err) => err,
    };
    if ai_err.code != AppErrorCode::InvalidInput {
        return Err(ai_err);
    }

    // W3A-P2-02：对 Wave 3A 新增全部 11 个命令执行实际双向 IPC 冒烟分发往返校验（覆盖合法契约序列化与未注册仓 InvalidInput 精准拦截）
    let sample_oid_a = "a".repeat(40);
    let sample_oid_b = "b".repeat(40);
    let wave3a_smoke_cases: [(&str, serde_json::Value); 11] = [
        (
            "repo_list_stashes",
            serde_json::json!({ "request": { "repoId": "smoke-repo" } }),
        ),
        (
            "repo_get_stash_detail",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "expectedStashOid": sample_oid_a,
                }
            }),
        ),
        (
            "repo_stash_save",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "includeUntracked": false,
                    "keepIndex": false,
                    "operationId": "smoke-w3a-stash-save",
                    "expectedStateVersion": 1,
                    "expectedIndexVersion": 1,
                }
            }),
        ),
        (
            "repo_stash_apply",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "expectedStashOid": sample_oid_a,
                    "restoreIndex": false,
                    "operationId": "smoke-w3a-stash-apply",
                    "expectedStateVersion": 1,
                    "expectedIndexVersion": 1,
                }
            }),
        ),
        (
            "repo_stash_pop",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "expectedStashOid": sample_oid_a,
                    "restoreIndex": false,
                    "operationId": "smoke-w3a-stash-pop",
                    "expectedStateVersion": 1,
                    "expectedIndexVersion": 1,
                }
            }),
        ),
        (
            "repo_stash_drop",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "expectedStashOid": sample_oid_a,
                    "operationId": "smoke-w3a-stash-drop",
                    "expectedStateVersion": 1,
                    "expectedIndexVersion": 1,
                }
            }),
        ),
        (
            "repo_revert_commit",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "targetCommitOid": sample_oid_a,
                    "expectedHeadOid": sample_oid_b,
                    "noCommit": false,
                    "operationId": "smoke-w3a-revert",
                    "expectedStateVersion": 1,
                }
            }),
        ),
        (
            "repo_revert_continue",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "operationId": "smoke-w3a-revert-cont",
                    "expectedStateVersion": 1,
                }
            }),
        ),
        (
            "repo_revert_abort",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "operationId": "smoke-w3a-revert-abort",
                    "expectedStateVersion": 1,
                }
            }),
        ),
        (
            "repo_reset_commit",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "targetCommitOid": sample_oid_a,
                    "mode": "Mixed",
                    "expectedHeadOid": sample_oid_b,
                    "operationId": "smoke-w3a-reset",
                    "expectedStateVersion": 1,
                    "expectedIndexVersion": 1,
                }
            }),
        ),
        (
            "repo_force_push_with_lease",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "remoteName": "origin",
                    "expectedPushUrl": "file:///tmp/smoke-remote.git",
                    "localBranch": "main",
                    "expectedLocalOid": sample_oid_a,
                    "remoteRef": "refs/heads/main",
                    "expectedRemoteOid": sample_oid_b,
                    "authMode": "nonInteractive",
                    "operationId": "smoke-w3a-fpush",
                    "expectedStateVersion": 1,
                },
                "onEvent": { "kind": "channel", "id": "smoke-w3a-ch" }
            }),
        ),
    ];
    for (cmd_name, cmd_payload) in wave3a_smoke_cases {
        match dispatch_ipc_smoke_in_state(
            smoke_state,
            cmd_name,
            cmd_payload,
            Some(resolved_dir.clone()),
        )
        .await
        {
            Ok(_) => {
                return Err(AppError::internal_error(format!(
                    "{cmd_name} unexpectedly succeeded for unregistered smoke repo"
                )));
            }
            Err(err) if err.code == AppErrorCode::InvalidInput => {}
            Err(err) => return Err(err),
        }
    }

    // Wave 4A：对 Remotes 与 Tags 新增全部 12 个命令执行实际双向 IPC 冒烟分发往返校验（堆装箱防调试栈溢出）
    Box::pin(verify_wave4a_smoke_commands_in_state(
        smoke_state,
        &resolved_dir,
    ))
    .await?;

    // M2 Wave 1A：对仓库级本地撤销栈新增全部 3 个命令执行实际双向 IPC 冒烟分发往返校验
    Box::pin(verify_m2_wave1a_smoke_commands_in_state(
        smoke_state,
        &resolved_dir,
    ))
    .await?;

    Ok(IpcSmokeReport {
        mode: mode.to_string(),
        registered_command_count: REGISTERED_IPC_COMMANDS.len(),
        registered_commands: REGISTERED_IPC_COMMANDS
            .iter()
            .map(|cmd| (*cmd).to_string())
            .collect(),
        main_window_label,
        ping,
        bootstrap,
        layout_900px,
        repo_commit_error_code: repo_commit_err.code,
        ai_generate_error_code: ai_err.code,
        passed: REGISTERED_IPC_COMMANDS.len() == 66,
    })
}

async fn verify_m2_wave1a_smoke_commands_in_state(
    smoke_state: &AppState,
    resolved_dir: &std::path::Path,
) -> Result<(), ipc::AppError> {
    use crate::env_fix::{EnvFixState, ProcessRunner};
    use crate::ipc::{
        AppError, AppErrorCode, CommitRequest, ExecuteUndoResponse, HeadKind, UndoPreviewResponse,
        UndoStateResponse, UNDO_REVALIDATION_TOKEN_PREFIX,
    };
    use crate::platform::{self, AuthMode, ExclusiveTempDir, PathResolutionMode};
    use std::ffi::{OsStr, OsString};

    let sample_token = format!("{UNDO_REVALIDATION_TOKEN_PREFIX}{}", "a".repeat(64));
    let m2_wave1a_cases: [(&str, serde_json::Value); 3] = [
        (
            "repo_get_undo_state",
            serde_json::json!({ "request": { "repoId": "smoke-repo" } }),
        ),
        (
            "repo_preview_undo",
            serde_json::json!({ "request": { "repoId": "smoke-repo" } }),
        ),
        (
            "repo_execute_undo",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "entryId": "undo-smoke-entry",
                    "revalidationToken": sample_token,
                    "allowOverwriteExternalChanges": false,
                    "operationId": "smoke-m2-w1a-undo",
                    "expectedStateVersion": 1,
                }
            }),
        ),
    ];
    for (cmd_name, cmd_payload) in m2_wave1a_cases {
        match dispatch_ipc_smoke_in_state(
            smoke_state,
            cmd_name,
            cmd_payload,
            Some(resolved_dir.to_path_buf()),
        )
        .await
        {
            Ok(_) => {
                return Err(AppError::internal_error(format!(
                    "未注册的冒烟测试仓库意外成功执行了 {cmd_name}"
                )));
            }
            Err(err) if err.code == AppErrorCode::InvalidInput => {}
            Err(err) => return Err(err),
        }
    }

    // P2-03：在独占临时目录与隔离 AppState 上执行 3 个 M2 Undo 命令的真实成功往返校验（绝不污染 smoke_state 或真实应用数据）
    let iso_root = ExclusiveTempDir::new("turret-m2-undo-smoke")
        .map_err(|err| AppError::io_error(format!("创建 M2 撤销冒烟隔离目录失败: {err}")))?;
    let iso_data_dir = iso_root.path().join("app-data");
    let iso_repo_dir = iso_root.path().join("repo");
    let iso_home = iso_root.path().join("home");
    let iso_cfg = iso_root.path().join("global.gitconfig");
    let iso_hooks = iso_root.path().join("empty-hooks");
    std::fs::create_dir_all(&iso_data_dir)
        .and_then(|()| std::fs::create_dir_all(&iso_repo_dir))
        .and_then(|()| std::fs::create_dir_all(&iso_home))
        .and_then(|()| std::fs::create_dir_all(&iso_hooks))
        .and_then(|()| std::fs::write(&iso_cfg, b""))
        .map_err(|err| AppError::io_error(format!("初始化 M2 撤销冒烟隔离环境失败: {err}")))?;

    let env_state = EnvFixState::new();
    let runner = ProcessRunner::new(env_state.clone());
    // R2-22：复用 ProcessRunner::build_git_std_command，确保 Windows 下同样应用 CREATE_NO_WINDOW 平台策略
    let run_smoke_git = |args: &[&str]| -> Result<(), AppError> {
        let os_args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let mut cmd = runner.build_git_std_command(
            None,
            &os_args,
            Some(&iso_repo_dir),
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        platform::strip_inherited_git_env(&mut cmd);
        cmd.env("PATH", env_state.merged_path_env())
            .env("HOME", &iso_home)
            .env("USERPROFILE", &iso_home)
            .env("GIT_CONFIG_GLOBAL", &iso_cfg)
            .env("GIT_CONFIG_SYSTEM", &iso_cfg)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0");
        let out = cmd
            .output()
            .map_err(|err| AppError::io_error(format!("启动冒烟 Git 进程失败: {err}")))?;
        if !out.status.success() {
            return Err(AppError::internal_error(format!(
                "冒烟测试 Git 命令 {:?} 失败: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(())
    };
    run_smoke_git(&["init", "-b", "main"])?;
    run_smoke_git(&["config", "user.name", "Turret Smoke"])?;
    run_smoke_git(&["config", "user.email", "smoke@turret.local"])?;
    run_smoke_git(&["config", "commit.gpgsign", "false"])?;
    let hooks_str = iso_hooks.to_string_lossy().into_owned();
    run_smoke_git(&["config", "core.hooksPath", &hooks_str])?;
    std::fs::write(iso_repo_dir.join("smoke.txt"), "m2 smoke payload\n")
        .map_err(|err| AppError::io_error(format!("写入冒烟测试文件失败: {err}")))?;
    run_smoke_git(&["add", "smoke.txt"])?;

    let iso_state = AppState::with_data_dir(&iso_data_dir);
    iso_state.set_git_env_overrides(vec![
        (OsString::from("HOME"), iso_home.as_os_str().to_os_string()),
        (
            OsString::from("USERPROFILE"),
            iso_home.as_os_str().to_os_string(),
        ),
        (
            OsString::from("GIT_CONFIG_GLOBAL"),
            iso_cfg.as_os_str().to_os_string(),
        ),
        (
            OsString::from("GIT_CONFIG_SYSTEM"),
            iso_cfg.as_os_str().to_os_string(),
        ),
        (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
        (OsString::from("GIT_TERMINAL_PROMPT"), OsString::from("0")),
        (OsString::from("GIT_AUTHOR_NAME"), OsString::from("Turret Smoke")),
        (
            OsString::from("GIT_AUTHOR_EMAIL"),
            OsString::from("smoke@turret.local"),
        ),
        (
            OsString::from("GIT_AUTHOR_DATE"),
            OsString::from("1700000000 +0000"),
        ),
        (
            OsString::from("GIT_COMMITTER_NAME"),
            OsString::from("Turret Smoke"),
        ),
        (
            OsString::from("GIT_COMMITTER_EMAIL"),
            OsString::from("smoke@turret.local"),
        ),
        (
            OsString::from("GIT_COMMITTER_DATE"),
            OsString::from("1700000000 +0000"),
        ),
    ]);

    let opened = commands::repo_open_in_state(
        &iso_state,
        iso_repo_dir.to_string_lossy().into_owned(),
        None,
        None,
    )
    .await?;
    let committed = commands::repo_commit_in_state(
        &iso_state,
        CommitRequest {
            repo_id: opened.repo_id.clone(),
            subject: "chore: m2 smoke root commit".to_string(),
            body: String::new(),
            amend: false,
            no_verify: false,
            operation_id: "smoke-m2-commit".to_string(),
            expected_state_version: opened.state_version,
            expected_index_version: opened.index_version,
        },
    )
    .await?;

    let state_val = dispatch_ipc_smoke_in_state(
        &iso_state,
        "repo_get_undo_state",
        serde_json::json!({ "request": { "repoId": opened.repo_id } }),
        Some(iso_data_dir.clone()),
    )
    .await?;
    let undo_state: UndoStateResponse = serde_json::from_value(state_val)
        .map_err(|err| AppError::serialization_error(format!("反序列化冒烟撤销状态失败: {err}")))?;
    if !undo_state.can_undo || undo_state.stack_depth != 1 {
        return Err(AppError::internal_error(
            "M2 撤销冒烟校验失败：提交后栈深度或可撤销标记不符预期",
        ));
    }
    let entry_id = undo_state
        .top_entry
        .as_ref()
        .map(|e| e.entry_id.clone())
        .ok_or_else(|| AppError::internal_error("M2 撤销冒烟校验失败：缺少栈顶撤销条目"))?;

    let preview_val = dispatch_ipc_smoke_in_state(
        &iso_state,
        "repo_preview_undo",
        serde_json::json!({
            "request": {
                "repoId": opened.repo_id,
                "expectedEntryId": entry_id,
            }
        }),
        Some(iso_data_dir.clone()),
    )
    .await?;
    let preview: UndoPreviewResponse = serde_json::from_value(preview_val)
        .map_err(|err| AppError::serialization_error(format!("反序列化冒烟撤销预览失败: {err}")))?;
    if preview.has_external_changes || preview.entry_id != entry_id {
        return Err(AppError::internal_error(
            "M2 撤销冒烟校验失败：干净提交预览结果异常",
        ));
    }

    let exec_val = dispatch_ipc_smoke_in_state(
        &iso_state,
        "repo_execute_undo",
        serde_json::json!({
            "request": {
                "repoId": opened.repo_id,
                "entryId": preview.entry_id,
                "revalidationToken": preview.revalidation_token,
                "allowOverwriteExternalChanges": false,
                "operationId": "smoke-m2-undo-exec",
                "expectedStateVersion": committed.state_version,
                "expectedIndexVersion": committed.index_version,
            }
        }),
        Some(iso_data_dir),
    )
    .await?;
    let exec_resp: ExecuteUndoResponse = serde_json::from_value(exec_val)
        .map_err(|err| AppError::serialization_error(format!("反序列化冒烟撤销执行响应失败: {err}")))?;
    if exec_resp.remaining_undo_count != 0
        || exec_resp.overwrote_external_changes
        || exec_resp.snapshot.head_kind != HeadKind::Unborn
    {
        return Err(AppError::internal_error(
            "M2 撤销冒烟校验失败：执行撤销后未恢复至预期的 Unborn 状态",
        ));
    }

    let _ = commands::repo_close_in_state(&iso_state, opened.repo_id).await;
    drop(iso_root);
    Ok(())
}

async fn verify_wave4a_smoke_commands_in_state(
    smoke_state: &AppState,
    resolved_dir: &std::path::Path,
) -> Result<(), ipc::AppError> {
    use crate::ipc::{AppError, AppErrorCode};

    let wave4a_smoke_cases: [(&str, serde_json::Value); 12] = [
        (
            "repo_list_remotes",
            serde_json::json!({ "request": { "repoId": "smoke-repo" } }),
        ),
        (
            "repo_remote_add",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "name": "upstream",
                    "fetchUrl": "file:///tmp/smoke-upstream.git",
                    "operationId": "smoke-w4a-rem-add",
                    "expectedStateVersion": 1,
                }
            }),
        ),
        (
            "repo_remote_set_url",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "name": "origin",
                    "fetchUrl": "file:///tmp/smoke-fetch.git",
                    "expectedConfigFingerprint": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "operationId": "smoke-w4a-rem-set",
                    "expectedStateVersion": 1,
                }
            }),
        ),
        (
            "repo_remote_rename",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "oldName": "origin",
                    "newName": "primary",
                    "expectedConfigFingerprint": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "operationId": "smoke-w4a-rem-ren",
                    "expectedStateVersion": 1,
                }
            }),
        ),
        (
            "repo_remote_delete",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "name": "upstream",
                    "expectedConfigFingerprint": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "operationId": "smoke-w4a-rem-del",
                    "expectedStateVersion": 1,
                }
            }),
        ),
        (
            "repo_remote_prune",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "name": "origin",
                    "expectedConfigFingerprint": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "authMode": "nonInteractive",
                    "operationId": "smoke-w4a-rem-prune",
                    "expectedStateVersion": 1,
                },
                "onEvent": { "kind": "channel", "id": "smoke-w4a-prune-ch" }
            }),
        ),
        (
            "repo_list_tags",
            serde_json::json!({ "request": { "repoId": "smoke-repo", "verifySignatures": false } }),
        ),
        (
            "repo_tag_create",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "name": "v1.0.0",
                    "targetRef": "HEAD",
                    "expectedTargetOid": "1111111111111111111111111111111111111111",
                    "kind": "Lightweight",
                    "sign": false,
                    "operationId": "smoke-w4a-tag-create",
                    "expectedStateVersion": 1,
                }
            }),
        ),
        (
            "repo_tag_delete_local",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "name": "v1.0.0",
                    "expectedObjectOid": "1111111111111111111111111111111111111111",
                    "operationId": "smoke-w4a-tag-del-local",
                    "expectedStateVersion": 1,
                }
            }),
        ),
        (
            "repo_tag_push",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "remoteName": "origin",
                    "expectedPushUrl": "file:///tmp/smoke-origin.git",
                    "mode": { "kind": "single", "tagName": "v1.0.0" },
                    "expectedTags": [
                        { "tagName": "v1.0.0", "objectOid": "1111111111111111111111111111111111111111" }
                    ],
                    "authMode": "nonInteractive",
                    "operationId": "smoke-w4a-tag-push",
                    "expectedStateVersion": 1,
                },
                "onEvent": { "kind": "channel", "id": "smoke-w4a-push-ch" }
            }),
        ),
        (
            "repo_prepare_tag_delete_remote",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "remoteName": "origin",
                    "tagName": "v1.0.0",
                    "operationId": "smoke-w4a-prep-del-rem",
                    "authMode": "nonInteractive",
                }
            }),
        ),
        (
            "repo_tag_delete_remote",
            serde_json::json!({
                "request": {
                    "repoId": "smoke-repo",
                    "remoteName": "origin",
                    "expectedPushUrl": "file:///tmp/smoke-origin.git",
                    "tagName": "v1.0.0",
                    "expectedRemoteObjectOid": "1111111111111111111111111111111111111111",
                    "authMode": "nonInteractive",
                    "operationId": "smoke-w4a-tag-del-rem",
                    "expectedStateVersion": 1,
                },
                "onEvent": { "kind": "channel", "id": "smoke-w4a-delrem-ch" }
            }),
        ),
    ];
    for (cmd_name, cmd_payload) in wave4a_smoke_cases {
        match dispatch_ipc_smoke_in_state(
            smoke_state,
            cmd_name,
            cmd_payload,
            Some(resolved_dir.to_path_buf()),
        )
        .await
        {
            Ok(_) => {
                return Err(AppError::internal_error(format!(
                    "{cmd_name} unexpectedly succeeded for unregistered smoke repo"
                )));
            }
            Err(err) if err.code == AppErrorCode::InvalidInput => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// 执行共享双向 IPC 冒烟校验并返回结构化报告（按 `app_data_dir` 构造并复用唯一隔离 `smoke_state` 委托执行）
pub async fn execute_ipc_smoke_report(
    app_data_dir: Result<PathBuf, String>,
    main_window_label: Option<String>,
    mode: &str,
) -> Result<IpcSmokeReport, ipc::AppError> {
    let resolved_dir = app_data_dir.map_err(|err| {
        ipc::AppError::io_error(format!(
            "Failed to resolve application data directory in smoke: {err}"
        ))
    })?;
    // W3A-R2-P1-15 / W3A-R3-P1-12：全程复用同一个显式绑定隔离 `resolved_dir` 的 `AppState`，绝不回退 `AppState::shared()`
    let smoke_state = super::smoke::resolve_or_create_smoke_app_state(&resolved_dir);
    execute_ipc_smoke_report_in_state(&smoke_state, Ok(resolved_dir), main_window_label, mode).await
}

pub(crate) async fn run_real_tauri_ipc_smoke(app_handle: tauri::AppHandle) {
    let result: Result<IpcSmokeReport, ipc::AppError> = async {
        let main_window = app_handle.get_webview_window("main").ok_or_else(|| {
            ipc::AppError::internal_error("Main WebviewWindow ('main') was not created")
        })?;
        let main_label = main_window.label().to_string();

        // 直接调用真实 Tauri 命令入口并使用真实 AppHandle 解析 app_data_dir
        let direct_ping = commands::ping(ipc::PingRequest {
            nonce: "tauri-smoke-10p".to_string(),
        })?;
        if direct_ping.pong != "pong" || direct_ping.nonce != "tauri-smoke-10p" {
            return Err(ipc::AppError::internal_error(
                "Direct Tauri commands::ping check failed",
            ));
        }

        let direct_bootstrap = commands::app_bootstrap(app_handle.clone()).await?;
        if direct_bootstrap.app_name != "Turret" {
            return Err(ipc::AppError::internal_error(
                "Direct Tauri commands::app_bootstrap check failed",
            ));
        }

        let direct_commit = commands::repo_commit(ipc::CommitRequest {
            repo_id: "smoke-repo".to_string(),
            subject: "smoke: direct".to_string(),
            body: String::new(),
            amend: false,
            no_verify: false,
            operation_id: "smoke-op-direct".to_string(),
            expected_state_version: 1,
            expected_index_version: 1,
        })
        .await;
        match direct_commit {
            Err(err) if err.code == ipc::AppErrorCode::InvalidInput => {}
            Err(err) => return Err(err),
            Ok(_) => {
                return Err(ipc::AppError::internal_error(
                    "Direct commands::repo_commit unexpectedly succeeded",
                ))
            }
        }

        let app_data_dir = if let Some(iso) = get_initialized_isolated_runtime()? {
            // 隔离模式下复用启动期冻结的唯一 `<root>/app-data`，并核验 `app_bootstrap` 实际返回目录严格一致
            let expected_dir = iso.app_data_dir.to_string_lossy();
            if direct_bootstrap.app_data_dir != expected_dir {
                return Err(ipc::AppError::internal_error(format!(
                    "Isolated smoke bootstrap app_data_dir mismatch: expected '{}', got '{}'",
                    expected_dir, direct_bootstrap.app_data_dir
                )));
            }
            Ok(iso.app_data_dir.clone())
        } else {
            // 非隔离模式 100% 保持原有 Tauri 路径解析行为（P2-01）
            app_handle
                .path()
                .app_data_dir()
                .map_err(|err| err.to_string())
        };
        execute_ipc_smoke_report(app_data_dir, Some(main_label), "tauri-desktop-runtime").await
    }
    .await;

    match result {
        Ok(report) => match serde_json::to_string_pretty(&report) {
            Ok(json_text) => {
                println!("{json_text}");
                let _ = std::io::stdout().flush();
                app_handle.exit(0);
            }
            Err(err) => {
                eprintln!("TURRET_IPC_SMOKE failed to serialize report: {err}");
                let _ = std::io::stderr().flush();
                app_handle.exit(1);
            }
        },
        Err(err) => {
            eprintln!("TURRET_IPC_SMOKE failed: {err}");
            let _ = std::io::stderr().flush();
            app_handle.exit(1);
        }
    }
}
