//! Wave 2A 第 2 轮 `.gitignore` 追加定向回归测试（P0-06 / P1-07 / P1-08 / P1-09）

use super::*;
use crate::git::cli_writer::{
    append_gitignore_for_session, append_gitignore_with_before_replace_hook,
};
use std::io::Write;

#[test]
fn m12_r2_p0_06_p1_07_gitignore_rejects_concurrent_inplace_append_and_same_length_edit() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-p006-gi-race", true);
        repo.write_file(".gitignore", b"alpha.log\n");
        repo.write_file("logs/debug.log", b"debug\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p006-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // Case A：读取旧内容后、原子替换前，外部进程原地追加（inode 与 nlink 保持不变！）
        let gi_abs_a = repo.path().join(".gitignore");
        let err_append = append_gitignore_with_before_replace_hook(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "logs/debug.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/logs/debug.log".to_string(),
                operation_id: "op-p006-inplace-append".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
            Some(Box::new(move || {
                let mut f = fs::OpenOptions::new()
                    .append(true)
                    .open(&gi_abs_a)
                    .expect("open .gitignore for inplace append");
                f.write_all(b"concurrent_rule/\n").expect("inplace append");
            })),
        )
        .await
        .expect_err("concurrent inplace append must reject write instead of clobbering");
        assert_eq!(err_append.code, AppErrorCode::StaleState);
        assert_eq!(
            repo.read_file(".gitignore"),
            b"alpha.log\nconcurrent_rule/\n",
            "concurrent inplace append must survive intact"
        );

        // 校验零临时文件残留（P1-07 清理守卫生效）
        let has_tmp = fs::read_dir(repo.path())
            .expect("list repo")
            .filter_map(Result::ok)
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".turret-gitignore-")
            });
        assert!(!has_tmp, "failed gitignore write must not leak temp files");

        // Case B：读取旧内容后、原子替换前，外部进程原地等长修改（inode、nlink 与文件长度全部不变！）
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let gi_abs_b = repo.path().join(".gitignore");
        let err_same_len = append_gitignore_with_before_replace_hook(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "logs/debug.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/logs/debug.log".to_string(),
                operation_id: "op-p006-inplace-samelen".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
            Some(Box::new(move || {
                // 原地覆写，不 unlink 不换 inode，且字节长度完全相同（"alpha" -> "omega"）
                let mut f = fs::OpenOptions::new()
                    .write(true)
                    .open(&gi_abs_b)
                    .expect("open .gitignore for inplace same-len write");
                f.write_all(b"omega.log\nconcurrent_rule/\n")
                    .expect("inplace same-len write");
            })),
        )
        .await
        .expect_err("concurrent inplace same-length edit must reject write instead of clobbering");
        assert_eq!(err_same_len.code, AppErrorCode::StaleState);
        assert_eq!(
            repo.read_file(".gitignore"),
            b"omega.log\nconcurrent_rule/\n",
            "concurrent same-length edit must survive intact"
        );

        // Case C（P1-07 / P2-R4-02）：
        // - POSIX：dir-fd 相对替换前若临时文件被外部调包为另一 inode 文件，替换必须拒绝且清理守卫不得误删外部替换进去的文件；
        // - Windows：临时文件由零共享句柄独占保护，系统本身必须拒绝外部删除正在持有的临时文件。
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh snap2");
        let repo_root_c = repo.path().to_path_buf();
        let swapped_name = Arc::new(StdMutex::new(Option::<String>::None));
        let swapped_for_hook = Arc::clone(&swapped_name);
        let windows_blocked_remove = Arc::new(AtomicBool::new(false));
        let win_blocked_hook = Arc::clone(&windows_blocked_remove);
        let res_tmp_swap = append_gitignore_with_before_replace_hook(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap2.repo_id.clone(),
                repo_path: "logs/debug.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/logs/debug.log".to_string(),
                operation_id: "op-p107-tmp-swap".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
            Some(Box::new(move || {
                let tmp_entry = fs::read_dir(&repo_root_c)
                    .expect("read repo root")
                    .filter_map(Result::ok)
                    .find(|e| {
                        e.file_name()
                            .to_string_lossy()
                            .starts_with(".turret-gitignore-")
                    })
                    .expect("temp gitignore file must exist before replace");
                let name = tmp_entry.file_name().to_string_lossy().into_owned();
                let tmp_path = tmp_entry.path();
                match fs::remove_file(&tmp_path) {
                    Ok(()) => {
                        fs::write(&tmp_path, b"foreign-file-do-not-delete\n")
                            .expect("plant foreign file with new inode");
                        *swapped_for_hook.lock().unwrap() = Some(name);
                    }
                    Err(_) if platform::current_platform() == PlatformTarget::Windows => {
                        win_blocked_hook.store(true, Ordering::SeqCst);
                    }
                    Err(err) => panic!("POSIX remove original tmp must succeed: {err}"),
                }
            })),
        )
        .await;

        if platform::current_platform() == PlatformTarget::Windows {
            assert!(
                windows_blocked_remove.load(Ordering::SeqCst),
                "Windows zero-share temp handle must block external remove_file"
            );
            res_tmp_swap.expect("un-tampered Windows append_gitignore should complete cleanly");
        } else {
            let err_tmp_swap =
                res_tmp_swap.expect_err("swapped temp file must fail dir-fd identity check before replace");
            assert_eq!(err_tmp_swap.code, AppErrorCode::IoError);
            assert_eq!(
                repo.read_file(".gitignore"),
                b"omega.log\nconcurrent_rule/\n",
                "original .gitignore must remain untouched"
            );
            let planted_name = swapped_name.lock().unwrap().clone().expect("planted name");
            assert_eq!(
                repo.read_file(&planted_name),
                b"foreign-file-do-not-delete\n",
                "cleanup guard must verify identity before unlinking and preserve foreign file"
            );
        }
    });
}

#[test]
fn m12_r2_p1_08_gitignore_rejects_vanished_or_type_changed_directory_without_widening_to_parent() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-p108-dir-widen", true);
        repo.write_file(".gitignore", b"dist/\n");
        repo.write_file("src/cache/entry.bin", b"cached\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p108-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // Case 1：执行前目录 `src/cache` 消失，绝不得按普通文件处理把规则扩大为 `/src/`！
        fs::remove_dir_all(repo.path().join("src/cache")).expect("remove src/cache");
        let err_gone = append_gitignore(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "src/cache".to_string(),
                mode: IgnoreRuleMode::Directory,
                expected_is_directory: true,
                expected_rule: "/src/cache/".to_string(),
                operation_id: "op-p108-gone".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("vanished directory target must be rejected instead of widening to /src/");
        assert_eq!(err_gone.code, AppErrorCode::StaleState);
        assert_eq!(
            repo.read_file(".gitignore"),
            b"dist/\n",
            ".gitignore must NOT be widened with /src/"
        );

        // Case 2：执行前目录 `src/cache` 被替换为同名普通文件，携带确认时的目录类型与预期规则必须拒绝
        repo.write_file("src/cache", b"now a plain file\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let err_type_changed = append_gitignore(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "src/cache".to_string(),
                mode: IgnoreRuleMode::Directory,
                expected_is_directory: true,
                expected_rule: "/src/cache/".to_string(),
                operation_id: "op-p108-type-changed".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect_err("directory replaced with plain file must be rejected");
        assert_eq!(err_type_changed.code, AppErrorCode::StaleState);
        assert_eq!(
            repo.read_file(".gitignore"),
            b"dist/\n",
            ".gitignore must remain unchanged and never contain /src/"
        );
    });
}

#[test]
fn m12_r2_p1_09_gitignore_final_write_cancel_and_closed_session_abort_cleanly() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-p109-gi-cancel", true);
        repo.write_file(".gitignore", b"keep/\n");
        repo.write_file("tmp/out.log", b"temp\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p109-gi-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 最终原子替换前触发取消 -> 必须中止且原 `.gitignore` 未改、无临时文件残留
        let cancel_tok = CancellationToken::new();
        let cancel_for_hook = cancel_tok.clone();
        let err_cancel = append_gitignore_with_before_replace_hook(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "tmp/out.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/tmp/out.log".to_string(),
                operation_id: "op-p109-gi-cancel".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            Some(&cancel_tok),
            Some(Box::new(move || {
                cancel_for_hook.cancel();
            })),
        )
        .await
        .expect_err("cancel right before final .gitignore replace must abort");
        assert_eq!(err_cancel.code, AppErrorCode::Cancelled);
        assert_eq!(repo.read_file(".gitignore"), b"keep/\n");

        // 2. 关仓后旧会话令牌调用 append_gitignore_for_session 必须拒绝
        let old_session = handle.session_token();
        let _ = manager.close_repo_session(&snap0.repo_id);
        let err_closed = append_gitignore_for_session(
            &handle,
            &old_session,
            AppendGitignoreRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "tmp/out.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/tmp/out.log".to_string(),
                operation_id: "op-p109-gi-closed".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("closed session must reject gitignore append");
        assert_eq!(err_closed.code, AppErrorCode::StaleState);
        assert_eq!(repo.read_file(".gitignore"), b"keep/\n");
    });
}
