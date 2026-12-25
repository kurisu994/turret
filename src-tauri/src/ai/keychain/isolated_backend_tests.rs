//! 隔离文件凭据后端、固定目录身份、私有权限、原子切换与原生 Keychain 护栏单元测试（零原生 Keychain 调用、零全局 env 竞争、零静默跳过）

use std::ffi::{OsStr, OsString};
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use super::*;
use crate::ipc::AppErrorCode;
use crate::platform::ExclusiveTempDir;

#[test]
fn isolated_file_keychain_backend_supports_set_get_overwrite_delete_and_private_permissions() {
    let tmp = ExclusiveTempDir::new("turret-d0-isolated-keychain").expect("create temp dir");
    let keychain_dir = tmp.path().join("iso-root").join("keychain");

    let backend =
        IsolatedFileKeychainBackend::new(&keychain_dir).expect("create isolated keychain backend");
    assert_eq!(
        backend.root_dir(),
        fs::canonicalize(&keychain_dir).expect("canonicalize keychain dir")
    );
    assert_eq!(
        backend.pinned_dir_identity(),
        platform::symlink_file_identity(backend.root_dir()).expect("pinned keychain dir identity")
    );

    // 1. 初始缺失返回 KeychainBackendError::NotFound
    assert_eq!(
        backend.get_secret(KEYCHAIN_SERVICE, "default"),
        Err(KeychainBackendError::NotFound)
    );
    assert_eq!(
        backend.delete_secret(KEYCHAIN_SERVICE, "default"),
        Err(KeychainBackendError::NotFound)
    );

    // 2. 写入并读取密钥，验证仅落在 <root>/keychain 内、无残留 .tmp 文件，且目录与凭据文件满足私有权限（P2-05）
    backend
        .set_secret(
            KEYCHAIN_SERVICE,
            "default",
            &SecretString::new("sk-iso-secret-001"),
        )
        .expect("set isolated secret");
    let loaded = backend
        .get_secret(KEYCHAIN_SERVICE, "default")
        .expect("get isolated secret");
    assert_eq!(loaded.expose_secret(), "sk-iso-secret-001");

    let entries: Vec<_> = fs::read_dir(backend.root_dir())
        .expect("read keychain dir")
        .map(|e| e.expect("dir entry").file_name())
        .collect();
    assert_eq!(entries.len(), 1);
    let file_name = entries[0].to_string_lossy();
    assert!(file_name.ends_with(".secret"));
    assert!(!file_name.contains(".tmp"));

    let secret_file_path = backend.root_dir().join(&entries[0]);
    platform::verify_private_permissions_for_test(backend.root_dir(), &secret_file_path)
        .expect("isolated keychain dir (0o700) and secret file (0o600) must have private modes");

    // 3. 覆盖更新与多账号隔离互不冲突
    backend
        .set_secret(
            KEYCHAIN_SERVICE,
            "default",
            &SecretString::new("sk-iso-secret-002"),
        )
        .expect("overwrite isolated secret");
    backend
        .set_secret(
            KEYCHAIN_SERVICE,
            "secondary",
            &SecretString::new("sk-iso-secondary"),
        )
        .expect("set secondary isolated secret");

    assert_eq!(
        backend
            .get_secret(KEYCHAIN_SERVICE, "default")
            .expect("get updated default")
            .expose_secret(),
        "sk-iso-secret-002"
    );
    assert_eq!(
        backend
            .get_secret(KEYCHAIN_SERVICE, "secondary")
            .expect("get secondary")
            .expose_secret(),
        "sk-iso-secondary"
    );

    // 4. 删除后再次读取与删除均返回 NotFound，不影响其他账号
    backend
        .delete_secret(KEYCHAIN_SERVICE, "default")
        .expect("delete default secret");
    assert_eq!(
        backend.get_secret(KEYCHAIN_SERVICE, "default"),
        Err(KeychainBackendError::NotFound)
    );
    assert_eq!(
        backend.delete_secret(KEYCHAIN_SERVICE, "default"),
        Err(KeychainBackendError::NotFound)
    );
    assert_eq!(
        backend
            .get_secret(KEYCHAIN_SERVICE, "secondary")
            .expect("secondary remains intact")
            .expose_secret(),
        "sk-iso-secondary"
    );
}

#[test]
fn isolated_file_keychain_backend_rejects_symlinks_hardlinks_and_directory_identity_drift() {
    let tmp = ExclusiveTempDir::new("turret-d0-keychain-pin-guard").expect("create temp dir");

    // 1. 相对路径、包含 '..'、空路径与 Git 仓库内路径均拒绝
    assert!(IsolatedFileKeychainBackend::new("").is_err());
    assert!(IsolatedFileKeychainBackend::new("relative/keychain").is_err());
    assert!(IsolatedFileKeychainBackend::new(tmp.path().join("a").join("..").join("b")).is_err());

    let git_repo = tmp.path().join("repo-with-git");
    fs::create_dir_all(git_repo.join(".git")).expect("create .git");
    let err = IsolatedFileKeychainBackend::new(git_repo.join("keychain"))
        .expect_err("keychain dir inside git repo must be rejected");
    assert_eq!(err.code, AppErrorCode::InvalidInput);

    // 2. 拒绝符号链接目录及带尾斜杠符号链接目录（P2-03：禁止静默跳过）
    let real_dir = tmp.path().join("real-kc");
    fs::create_dir_all(&real_dir).expect("create real dir");
    let link_dir = tmp.path().join("link-kc");
    platform::create_dir_reparse_or_symlink_for_test(&real_dir, &link_dir)
        .expect("create symlink keychain dir for test");
    let link_err = IsolatedFileKeychainBackend::new(&link_dir)
        .expect_err("symlink keychain dir must be rejected");
    assert_eq!(link_err.code, AppErrorCode::InvalidInput);
    let mut link_trailing = link_dir.as_os_str().to_os_string();
    link_trailing.push(std::path::MAIN_SEPARATOR_STR);
    let trailing_err = IsolatedFileKeychainBackend::new(&link_trailing)
        .expect_err("symlink keychain dir with trailing separator must be rejected");
    assert_eq!(trailing_err.code, AppErrorCode::InvalidInput);

    // 3. 凭据文件符号链接与多硬链接逃逸拦截
    let kc_dir = tmp.path().join("iso-root").join("keychain");
    let backend = IsolatedFileKeychainBackend::new(&kc_dir).expect("create isolated backend");
    let outside_secret = tmp.path().join("outside-host-secret.txt");
    fs::write(&outside_secret, b"sk-outside-never-read").expect("write outside secret");

    // 先写入一次拿到确定性映射文件名，再替换为符号链接与硬链接测试拦截
    backend
        .set_secret(KEYCHAIN_SERVICE, "escape", &SecretString::new("sk-seed"))
        .expect("seed escape account");
    let secret_entry = fs::read_dir(backend.root_dir())
        .expect("read kc dir")
        .next()
        .expect("one secret file")
        .expect("entry")
        .path();
    fs::remove_file(&secret_entry).expect("remove seeded secret");

    platform::create_file_symlink_for_test(&outside_secret, &secret_entry)
        .expect("create symlink secret file");
    assert!(backend.get_secret(KEYCHAIN_SERVICE, "escape").is_err());
    assert!(backend
        .set_secret(KEYCHAIN_SERVICE, "escape", &SecretString::new("sk-new"))
        .is_err());
    assert!(backend.delete_secret(KEYCHAIN_SERVICE, "escape").is_err());
    assert_eq!(
        fs::read(&outside_secret).expect("outside secret intact"),
        b"sk-outside-never-read"
    );
    fs::remove_file(&secret_entry).expect("remove symlink secret");

    fs::hard_link(&outside_secret, &secret_entry).expect("create hardlink secret file");
    assert!(backend.get_secret(KEYCHAIN_SERVICE, "escape").is_err());
    assert!(backend
        .set_secret(KEYCHAIN_SERVICE, "escape", &SecretString::new("sk-new"))
        .is_err());
    assert!(backend.delete_secret(KEYCHAIN_SERVICE, "escape").is_err());
    assert_eq!(
        fs::read(&outside_secret).expect("outside secret intact after hardlink"),
        b"sk-outside-never-read"
    );
    fs::remove_file(&secret_entry).expect("remove hardlink secret");

    // 4. P0-02 目录身份漂移拦截：写入后将 keychain 目录移走并在原路径新建同名目录（改变目录 inode/身份）
    backend
        .set_secret(KEYCHAIN_SERVICE, "pinned", &SecretString::new("sk-pinned"))
        .expect("write pinned secret");
    let canonical_kc = backend.root_dir().to_path_buf();
    let moved_kc = tmp.path().join("iso-root").join("keychain-moved");
    fs::rename(&canonical_kc, &moved_kc).expect("move original keychain dir away");
    fs::create_dir_all(&canonical_kc).expect("create replacement dir with different identity");
    // 在替换后的新目录内放入同名文件，确认读、写、删全部因目录身份变化立即拒绝且绝不触碰新目录文件
    let replacement_copy = canonical_kc.join(secret_entry.file_name().expect("file name"));
    fs::write(&replacement_copy, b"sk-impostor").expect("write impostor secret");

    let get_err = backend
        .get_secret(KEYCHAIN_SERVICE, "pinned")
        .expect_err("get_secret must fail when pinned keychain directory identity drifted");
    assert_eq!(get_err.category(), "Io");
    let set_err = backend
        .set_secret(KEYCHAIN_SERVICE, "pinned", &SecretString::new("sk-after"))
        .expect_err("set_secret must fail when pinned keychain directory identity drifted");
    assert_eq!(set_err.category(), "Io");
    let del_err = backend
        .delete_secret(KEYCHAIN_SERVICE, "pinned")
        .expect_err("delete_secret must fail when pinned keychain directory identity drifted");
    assert_eq!(del_err.category(), "Io");
    assert_eq!(
        fs::read(&replacement_copy).expect("impostor file untouched"),
        b"sk-impostor"
    );
}

#[test]
fn keychain_manager_configure_isolated_runtime_is_atomic_and_never_calls_old_backend() {
    let tmp = ExclusiveTempDir::new("turret-d0-manager-switch").expect("create temp dir");
    let app_data_dir = tmp.path().join("iso-root").join("app-data");
    let keychain_dir = tmp.path().join("iso-root").join("keychain");
    fs::create_dir_all(&app_data_dir).expect("create app-data");
    fs::create_dir_all(&keychain_dir).expect("create keychain");

    // 1. 严格失败哨兵旧后端：任一方法被调用均递增计数并返回 Unavailable 错误（P2-03）
    struct FailingOldBackend {
        calls: Arc<AtomicUsize>,
    }
    impl KeychainBackend for FailingOldBackend {
        fn set_secret(
            &self,
            _service: &str,
            _account: &str,
            _secret: &SecretString,
        ) -> Result<(), KeychainBackendError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(KeychainBackendError::Unavailable(
                "old_backend_must_not_be_called".to_string(),
            ))
        }
        fn get_secret(
            &self,
            _service: &str,
            _account: &str,
        ) -> Result<SecretString, KeychainBackendError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(KeychainBackendError::Unavailable(
                "old_backend_must_not_be_called".to_string(),
            ))
        }
        fn delete_secret(
            &self,
            _service: &str,
            _account: &str,
        ) -> Result<(), KeychainBackendError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(KeychainBackendError::Unavailable(
                "old_backend_must_not_be_called".to_string(),
            ))
        }
    }

    let old_calls = Arc::new(AtomicUsize::new(0));
    let manager = KeychainManager::with_backend(
        Arc::new(FailingOldBackend {
            calls: Arc::clone(&old_calls),
        }),
        Duration::from_secs(60),
    );
    // 先验证切换前该哨兵确实返回失败（正对照）
    assert!(manager
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-must-fail-before-switch"),
            "https://api.openai.com/v1",
        )
        .is_err());
    assert_eq!(old_calls.load(Ordering::SeqCst), 1);

    // 原子切换至隔离后端与隔离元数据目录后，旧后端调用计数必须严格保持不变（0 次新增调用）
    manager
        .configure_isolated_runtime(&keychain_dir, &app_data_dir)
        .expect("atomic switch to isolated runtime");
    let calls_at_switch = old_calls.load(Ordering::SeqCst);
    assert_eq!(manager.cached_account_count(), 0);
    assert!(!manager.is_configured("default").expect("reset configured"));

    manager
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-isolated-runtime-key"),
            "https://api.openai.com/v1",
        )
        .expect("save key to isolated keychain");
    assert!(app_data_dir.join(KEYCHAIN_METADATA_FILE_NAME).is_file());

    let resolved = manager
        .resolve_api_key_for_endpoint("default", "https://api.openai.com/v1")
        .expect("read key from isolated keychain");
    assert_eq!(resolved.expose_secret(), "sk-isolated-runtime-key");
    assert_eq!(
        old_calls.load(Ordering::SeqCst),
        calls_at_switch,
        "old failing backend must receive 0 calls after switching to isolated backend"
    );

    // 模拟重启新实例，仅从隔离目录原子恢复非敏感元数据与密钥
    let restarted = KeychainManager::new_default();
    restarted
        .configure_isolated_runtime(&keychain_dir, &app_data_dir)
        .expect("restarted atomic isolated runtime");
    assert!(restarted
        .is_configured("default")
        .expect("restored configured state"));
    let restored = restarted
        .resolve_api_key_for_endpoint("default", "https://api.openai.com/v1")
        .expect("restored secret from isolated file");
    assert_eq!(restored.expose_secret(), "sk-isolated-runtime-key");

    restarted
        .clear_api_key("default")
        .expect("clear isolated api key");
    assert!(!restarted
        .is_configured("default")
        .expect("cleared configured state"));
    assert!(restarted.read_api_key_for_generation("default").is_err());
    assert_eq!(old_calls.load(Ordering::SeqCst), calls_at_switch);

    // 2. P2-02 并发原子性测试：在途写阻塞于旧后端期间发起 configure_isolated_runtime，
    // 切换必须等待在途写结束并原子清空旧写态，绝不让旧写泄漏到新隔离元数据文件或内存配置态
    struct BarrierOldBackend {
        entered: Arc<Barrier>,
        release: Arc<Barrier>,
    }
    impl KeychainBackend for BarrierOldBackend {
        fn set_secret(
            &self,
            _service: &str,
            _account: &str,
            _secret: &SecretString,
        ) -> Result<(), KeychainBackendError> {
            self.entered.wait();
            self.release.wait();
            Ok(())
        }
        fn get_secret(
            &self,
            _service: &str,
            _account: &str,
        ) -> Result<SecretString, KeychainBackendError> {
            Err(KeychainBackendError::NotFound)
        }
        fn delete_secret(
            &self,
            _service: &str,
            _account: &str,
        ) -> Result<(), KeychainBackendError> {
            Ok(())
        }
    }

    let atomic_app_data = tmp.path().join("iso-atomic").join("app-data");
    let atomic_kc = tmp.path().join("iso-atomic").join("keychain");
    fs::create_dir_all(&atomic_app_data).expect("create atomic app-data");
    fs::create_dir_all(&atomic_kc).expect("create atomic keychain");

    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let concurrent_mgr = Arc::new(KeychainManager::with_backend(
        Arc::new(BarrierOldBackend {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        }),
        Duration::from_secs(60),
    ));

    let mgr_for_write = Arc::clone(&concurrent_mgr);
    let writer_thread = std::thread::spawn(move || {
        mgr_for_write.set_api_key_for_endpoint(
            "inflight",
            SecretString::new("sk-old-inflight"),
            "https://api.openai.com/v1",
        )
    });

    // 等待写线程真正进入旧后端 set_secret
    entered.wait();

    let switch_finished = Arc::new(AtomicBool::new(false));
    let switch_finished_clone = Arc::clone(&switch_finished);
    let mgr_for_switch = Arc::clone(&concurrent_mgr);
    let kc_for_switch = atomic_kc.clone();
    let app_for_switch = atomic_app_data.clone();
    let switch_thread = std::thread::spawn(move || {
        let res = mgr_for_switch.configure_isolated_runtime(&kc_for_switch, &app_for_switch);
        switch_finished_clone.store(true, Ordering::SeqCst);
        res
    });

    // 稍作等待确认切换线程被 backend 读写锁阻挡，绝不在在途写完成前越界发布
    std::thread::sleep(Duration::from_millis(30));
    assert!(
        !switch_finished.load(Ordering::SeqCst),
        "configure_isolated_runtime must wait for in-flight write on old backend to finish"
    );

    // 放行旧写，等待两线程均完成
    release.wait();
    writer_thread
        .join()
        .expect("join writer thread")
        .expect("in-flight old write completed");
    switch_thread
        .join()
        .expect("join switch thread")
        .expect("atomic switch completed");

    // 切换完成后，旧在途写结果必须被原子清理，隔离元数据文件内绝不出现旧账号
    assert!(
        !concurrent_mgr
            .is_configured("inflight")
            .expect("check inflight after switch"),
        "old in-flight write must not leak into post-switch isolated state"
    );
    assert!(!atomic_app_data.join(KEYCHAIN_METADATA_FILE_NAME).exists());
}

#[test]
fn os_keychain_backend_real_methods_block_native_calls_when_isolated_env_is_set() {
    // 1. 直接覆盖 OsKeychainBackend 真实 trait 方法 set_secret / get_secret / delete_secret（P2-03）
    for sample in [OsString::from("/tmp/turret-iso"), OsString::from("")] {
        let guarded_backend = OsKeychainBackend::with_isolated_env_override_for_test(Some(sample));

        let set_err = guarded_backend
            .set_secret(
                KEYCHAIN_SERVICE,
                "default",
                &SecretString::new("sk-must-never-touch-os-keychain"),
            )
            .expect_err("OsKeychainBackend::set_secret must block in isolated mode");
        assert_eq!(
            set_err,
            KeychainBackendError::Unavailable("isolated_mode_os_keychain_blocked".to_string())
        );

        let get_err = guarded_backend
            .get_secret(KEYCHAIN_SERVICE, "default")
            .expect_err("OsKeychainBackend::get_secret must block in isolated mode");
        assert_eq!(
            get_err,
            KeychainBackendError::Unavailable("isolated_mode_os_keychain_blocked".to_string())
        );

        let del_err = guarded_backend
            .delete_secret(KEYCHAIN_SERVICE, "default")
            .expect_err("OsKeychainBackend::delete_secret must block in isolated mode");
        assert_eq!(
            del_err,
            KeychainBackendError::Unavailable("isolated_mode_os_keychain_blocked".to_string())
        );
    }

    // 2. 未设置环境变量（None）时放行辅助护栏；已设置时绝不调用底层闭包
    assert_eq!(
        OsKeychainBackend::guard_os_keychain_access_with_env(None),
        Ok(())
    );
    let ran_when_unset = AtomicBool::new(false);
    let unset_res = OsKeychainBackend::run_with_isolation_guard(None, || {
        ran_when_unset.store(true, Ordering::SeqCst);
        Ok::<_, KeychainBackendError>("native-allowed")
    });
    assert_eq!(unset_res, Ok("native-allowed"));
    assert!(ran_when_unset.load(Ordering::SeqCst));

    for sample in [OsStr::new("/tmp/turret-iso"), OsStr::new("")] {
        let native_called = AtomicBool::new(false);
        let run_err = OsKeychainBackend::run_with_isolation_guard(Some(sample), || {
            native_called.store(true, Ordering::SeqCst);
            Ok::<(), KeychainBackendError>(())
        })
        .expect_err("run_with_isolation_guard must fail closed in isolated mode");
        assert_eq!(run_err.category(), "Unavailable");
        assert!(
            !native_called.load(Ordering::SeqCst),
            "native OS keychain closure must never be invoked when isolated env is set"
        );
    }
}
