use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

/// NARROW2-P0-01 反例：真实隔离仓中写完 `user.name` 后、写后采样前由外部客户端编辑 `user.email`。
/// 第一字段虽已真实落盘，但不得把外部非目标字段编辑接纳为第二字段基线；第二字段必须未启动，
/// 外部编辑原样保留，错误与恢复事实准确。
#[test]
fn narrow2_p0_01_external_non_target_edit_after_first_field_write_aborts_second_field() {
    let rt = build_test_rt();
    rt.block_on(async {
        let env = IsolatedIdentityTestHarness::new("turret-id-guard-nontarget", "");
        let repo_dir = env.init_clean_repo("repo-id-guard-nontarget");
        let mgr = env.new_manager();
        let (handle, _) = mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo-id-guard-nontarget");
        let snap0 = get_repo_identity(
            &handle,
            RepoIdentityRequest {
                repo_id: handle.repo_id().to_string(),
            },
        )
        .await
        .expect("read initial identity snapshot");

        let first_name = "Guard First Field";
        let requested_email = "requested-second@turret.local";
        let external_email = "external-concurrent@turret.local";
        let operation_id = "op-narrow2-p0-01-nontarget";
        let cfg_path = handle.common_dir().join("config");

        let hook_hit = Arc::new(AtomicBool::new(false));
        let hook_hit_cb = Arc::clone(&hook_hit);
        let seen_keys = Arc::new(StdMutex::new(Vec::<RepoIdentityGitConfigKey>::new()));
        let seen_keys_cb = Arc::clone(&seen_keys);
        let hook_env_state = env.env_state.clone();
        let hook_envs = env.envs.clone();
        let hook_repo_dir = repo_dir.clone();
        let external_email_owned = external_email.to_string();

        let response = set_repo_identity_with_test_hooks(
            &handle,
            RepoIdentityUpdateRequest {
                repo_id: handle.repo_id().to_string(),
                operation_id: operation_id.to_string(),
                expected_config_version: snap0.config_version.clone(),
                expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: first_name.to_string(),
                },
                user_email: StringFieldPatch::Set {
                    value: requested_email.to_string(),
                },
                gpg_sign: GpgSignFieldPatch::Keep,
            },
            IdentityWriteTestHooks {
                after_exec_before_post_verify_hook: Some(Box::new(move |key| {
                    seen_keys_cb.lock().expect("lock seen keys").push(key);
                    if key == RepoIdentityGitConfigKey::UserName {
                        hook_hit_cb.store(true, Ordering::Release);
                        let mut cmd = build_isolated_test_git_cmd(
                            &hook_env_state,
                            &hook_repo_dir,
                            &[
                                "config",
                                "--local",
                                "user.email",
                                external_email_owned.as_str(),
                            ],
                            &hook_envs,
                        );
                        let out = cmd.output().expect("run external git config edit");
                        assert!(
                            out.status.success(),
                            "external git config edit must succeed:\nstdout: {}\nstderr: {}",
                            String::from_utf8_lossy(&out.stdout),
                            String::from_utf8_lossy(&out.stderr)
                        );
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("external non-target drift must return structured partial response");

        assert!(
            hook_hit.load(Ordering::Acquire),
            "after_exec_before_post_verify_hook must fire for user.name"
        );
        let seen = seen_keys.lock().expect("lock seen keys").clone();
        assert_eq!(
            seen,
            vec![RepoIdentityGitConfigKey::UserName],
            "user.email must never start after first-field ownership drift"
        );
        assert!(!response.all_succeeded, "partial drift response must fail");
        assert!(!response.results[0].succeeded);
        let first_err = response.results[0]
            .error
            .as_ref()
            .expect("first field ownership drift must report error");
        assert_eq!(first_err.code, AppErrorCode::StaleState);
        let first_details = first_err
            .details
            .as_ref()
            .expect("first field drift error details");
        assert_eq!(
            first_details
                .get("reason")
                .and_then(serde_json::Value::as_str),
            Some("post_commit_external_config_drift")
        );
        assert_eq!(
            first_details
                .get("driftScope")
                .and_then(serde_json::Value::as_str),
            Some("local_config_entries")
        );

        assert_eq!(response.results[1].field, RepoIdentityField::UserEmail);
        assert!(!response.results[1].succeeded);
        assert_eq!(
            response.results[1]
                .error
                .as_ref()
                .and_then(|err| err.details.as_ref())
                .and_then(|details| details.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("aborted_after_previous_field_safety_or_session_failure"),
            "second field must be aborted with the existing abort diagnostic"
        );

        assert_eq!(
            response.snapshot.user_name.local_value.as_deref(),
            Some(first_name),
            "first field mutation must remain accurately reported and persisted"
        );
        assert_eq!(
            response.snapshot.user_email.local_value.as_deref(),
            Some(external_email),
            "external non-target edit must survive byte-for-byte as the local value"
        );
        let cfg_after = fs::read(&cfg_path).expect("read config after guarded write");
        let cfg_text = String::from_utf8_lossy(&cfg_after);
        assert!(cfg_text.contains(first_name));
        assert!(cfg_text.contains(external_email));
        assert!(!cfg_text.contains(requested_email));

        assert!(
            handle.needs_recovery(),
            "first-field post-write ownership failure must set needs_recovery"
        );
        let recovery = handle.recovery_state();
        assert_eq!(
            recovery.last_failed_op_id.as_deref(),
            Some(operation_id),
            "recovery marker must retain the failed operation id"
        );
        assert!(
            recovery
                .rescan_error
                .as_deref()
                .is_some_and(|msg| !msg.is_empty()),
            "recovery marker must retain a non-empty diagnostic"
        );
    });
}

/// NARROW2-P0-01 补充反例：写完 `user.name` 后外部意外创建/修改 `config.worktree`，
/// 即使目标键正确落盘也必须拒绝接纳并停止后续字段。
#[test]
fn narrow2_p0_01_unexpected_config_worktree_change_after_first_field_write_is_rejected() {
    let rt = build_test_rt();
    rt.block_on(async {
        let env = IsolatedIdentityTestHarness::new("turret-id-guard-worktree", "");
        let repo_dir = env.init_clean_repo("repo-id-guard-worktree");
        let mgr = env.new_manager();
        let (handle, _) = mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo-id-guard-worktree");
        let snap0 = get_repo_identity(
            &handle,
            RepoIdentityRequest {
                repo_id: handle.repo_id().to_string(),
            },
        )
        .await
        .expect("read initial identity snapshot");

        let first_name = "Worktree Guard First";
        let requested_email = "requested-worktree-second@turret.local";
        let worktree_cfg_path = handle.git_dir().join("config.worktree");
        let external_worktree_bytes = b"[user]\n\temail = external-worktree@turret.local\n";
        let hook_hit = Arc::new(AtomicBool::new(false));
        let hook_hit_cb = Arc::clone(&hook_hit);
        let worktree_cfg_hook = worktree_cfg_path.clone();
        let external_bytes_owned = external_worktree_bytes.to_vec();

        let response = set_repo_identity_with_test_hooks(
            &handle,
            RepoIdentityUpdateRequest {
                repo_id: handle.repo_id().to_string(),
                operation_id: "op-narrow2-p0-01-worktree".to_string(),
                expected_config_version: snap0.config_version.clone(),
                expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: first_name.to_string(),
                },
                user_email: StringFieldPatch::Set {
                    value: requested_email.to_string(),
                },
                gpg_sign: GpgSignFieldPatch::Keep,
            },
            IdentityWriteTestHooks {
                after_exec_before_post_verify_hook: Some(Box::new(move |key| {
                    if key == RepoIdentityGitConfigKey::UserName {
                        hook_hit_cb.store(true, Ordering::Release);
                        fs::write(&worktree_cfg_hook, &external_bytes_owned)
                            .expect("inject unexpected config.worktree change");
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("unexpected config.worktree drift must return structured partial response");

        assert!(hook_hit.load(Ordering::Acquire));
        assert!(!response.all_succeeded);
        assert!(!response.results[0].succeeded);
        let first_err = response.results[0]
            .error
            .as_ref()
            .expect("worktree drift must report error");
        let first_details = first_err
            .details
            .as_ref()
            .expect("worktree drift error details");
        assert_eq!(
            first_details
                .get("reason")
                .and_then(serde_json::Value::as_str),
            Some("post_commit_external_config_drift")
        );
        assert_eq!(
            first_details
                .get("driftScope")
                .and_then(serde_json::Value::as_str),
            Some("config_worktree")
        );
        assert!(!response.results[1].succeeded);
        assert_eq!(
            response.results[1]
                .error
                .as_ref()
                .and_then(|err| err.details.as_ref())
                .and_then(|details| details.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("aborted_after_previous_field_safety_or_session_failure")
        );
        assert_eq!(
            response.snapshot.user_email.local_value, None,
            "second field must not write requested email"
        );
        assert_eq!(
            fs::read(&worktree_cfg_path).expect("re-read config.worktree"),
            external_worktree_bytes,
            "unexpected config.worktree external bytes must be preserved"
        );
        assert!(
            handle.needs_recovery(),
            "config.worktree drift must set recovery marker"
        );
    });
}

/// 正例对照：在归属守卫启用后，正常多字段设置与清除仍必须全部成功并推进连续基线。
#[test]
fn identity_guard_normal_set_and_clear_remain_successful() {
    let rt = build_test_rt();
    rt.block_on(async {
        let env = IsolatedIdentityTestHarness::new(
            "turret-id-guard-positive",
            "[user]\n\tname = Global Guard\n\temail = global-guard@turret.local\n",
        );
        let repo_dir = env.init_clean_repo("repo-id-guard-positive");
        let mgr = env.new_manager();
        let (handle, _) = mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo-id-guard-positive");
        let snap0 = get_repo_identity(
            &handle,
            RepoIdentityRequest {
                repo_id: handle.repo_id().to_string(),
            },
        )
        .await
        .expect("read initial identity snapshot");

        let set_resp = set_repo_identity(
            &handle,
            RepoIdentityUpdateRequest {
                repo_id: handle.repo_id().to_string(),
                operation_id: "op-id-guard-set".to_string(),
                expected_config_version: snap0.config_version.clone(),
                expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Normal Guard Set".to_string(),
                },
                user_email: StringFieldPatch::Set {
                    value: "normal-guard-set@turret.local".to_string(),
                },
                gpg_sign: GpgSignFieldPatch::Set {
                    value: GpgSignSetting::Enabled,
                },
            },
        )
        .await
        .expect("normal multi-field set must succeed");
        assert!(
            set_resp.all_succeeded,
            "normal set must report all succeeded"
        );
        assert!(set_resp.results.iter().all(|result| result.succeeded));
        assert_eq!(
            set_resp.snapshot.user_name.local_value.as_deref(),
            Some("Normal Guard Set")
        );
        assert_eq!(
            set_resp.snapshot.user_email.local_value.as_deref(),
            Some("normal-guard-set@turret.local")
        );
        assert_eq!(
            set_resp.snapshot.gpg_sign.local_setting,
            GpgSignSetting::Enabled
        );

        let clear_resp = set_repo_identity(
            &handle,
            RepoIdentityUpdateRequest {
                repo_id: handle.repo_id().to_string(),
                operation_id: "op-id-guard-clear".to_string(),
                expected_config_version: set_resp.snapshot.config_version.clone(),
                expected_common_git_dir_path: set_resp.snapshot.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Clear,
                user_email: StringFieldPatch::Clear,
                gpg_sign: GpgSignFieldPatch::Set {
                    value: GpgSignSetting::Inherit,
                },
            },
        )
        .await
        .expect("normal multi-field clear must succeed");
        assert!(
            clear_resp.all_succeeded,
            "normal clear must report all succeeded"
        );
        assert!(clear_resp.results.iter().all(|result| result.succeeded));
        assert_eq!(clear_resp.snapshot.user_name.local_value, None);
        assert_eq!(clear_resp.snapshot.user_email.local_value, None);
        assert_eq!(
            clear_resp.snapshot.gpg_sign.local_setting,
            GpgSignSetting::Inherit
        );
        assert!(!handle.needs_recovery());
    });
}
