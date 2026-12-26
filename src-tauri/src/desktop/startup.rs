use super::*;

pub(crate) fn setup_tauri_app_core(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    // 注入应用数据目录以持久化书签/最近记录与密钥非敏感元数据（加载过程严格 0 次读取系统钥匙串；
    // 未注入 data_dir 的无 Tauri 进程默认跳过真实宿主目录落盘，避免测试污染用户数据）
    let shared_repo_manager = crate::repo_manager::RepoManager::shared();
    shared_repo_manager
        .set_watcher_registry(Arc::clone(crate::watcher::RepoWatcherRegistry::shared()));
    if let Some(isolated) = get_initialized_isolated_runtime()? {
        // 显式隔离模式已在窗口创建前完成单次解析与共享服务挂载，此处只核验一致性而不重复解析或探针
        if shared_repo_manager.configured_data_dir().as_deref()
            != Some(isolated.app_data_dir.as_path())
        {
            mount_isolated_runtime_to_shared_services(&isolated)?;
        }
    } else if let Ok(app_data_dir) = resolve_trusted_app_data_dir(app.handle()) {
        shared_repo_manager.set_data_dir(&app_data_dir);
        if let Err(err) =
            crate::ai::keychain::KeychainManager::shared().configure_metadata_dir(&app_data_dir)
        {
            eprintln!(
                "[turret:ai] 初始化 AI 凭据非敏感元数据失败（已保持 fail-closed 阻断写入）: {}",
                err.message
            );
        }
    }
    let menu = build_native_app_menu(app.handle())?;
    app.set_menu(menu)?;
    install_repo_version_bridge(app.handle().clone());
    install_commit_hook_bridge(app.handle().clone());
    Ok(())
}

/// 构造挂载完整 IPC 命令路由器、受限图片预览协议、原生菜单栏、应用状态与版本广播桥接的 Tauri Builder
pub fn create_tauri_builder() -> tauri::Builder<tauri::Wry> {
    let app_state = AppState::shared();
    crate::platform::os_adapter::with_system_icons(tauri::Builder::default())
        .manage(app_state.env_fix.clone())
        .manage(Arc::clone(&app_state.repo_manager))
        .manage(Arc::clone(&app_state.watcher_registry))
        .manage(app_state)
        .register_uri_scheme_protocol(TURRET_PREVIEW_SCHEME, |_ctx, request| {
            handle_turret_preview_protocol_request(&request)
        })
        .on_menu_event(|app, event| {
            let action_id: &str = event.id().as_ref();
            if !is_dispatchable_native_menu_action(action_id) {
                return;
            }
            if let Err(err) = dispatch_native_menu_action_with_app(app, action_id) {
                eprintln!(
                    "[turret:menu] 原生菜单动作 '{}' 投递失败: {}",
                    action_id, err.message
                );
            }
        })
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::Focused(true) => {
                if let Some(ctx) = get_window_menu_context(window.label()) {
                    apply_window_menu_state_to_app(window.app_handle(), window.label(), &ctx);
                }
                tauri::async_runtime::spawn(async {
                    let _ = crate::watcher::RepoWatcherRegistry::shared()
                        .on_window_focus_all()
                        .await;
                });
            }
            tauri::WindowEvent::CloseRequested { .. } => {
                // P1-06：关闭请求仍可能被前端 preventDefault() 取消或销毁失败，严禁提前释放仓库句柄、watcher 或预览资源
            }
            tauri::WindowEvent::Destroyed => {
                // P1-05 / P1-06 / 11D P1-07：不可撤销销毁阶段原子摘除会话+句柄+具体 watcher 实例，并强制取消该窗口发起的在途 Clone 任务
                let state = AppState::shared();
                let clone_ops = take_window_clone_operations(window.label());
                let closed_session = begin_release_window_resources_session(&state, window.label());
                if !clone_ops.is_empty() || closed_session.is_some() {
                    tauri::async_runtime::spawn(async move {
                        for op_id in clone_ops {
                            let _ = git::cli_writer::cancel_clone(ipc::CloneCancelRequest {
                                operation_id: op_id,
                            })
                            .await;
                        }
                        if let Some(session) = closed_session {
                            session.wait_for_watcher_stop().await;
                        }
                    });
                }
            }
            _ => {}
        })
        .setup(|app| setup_tauri_app_core(app))
        .invoke_handler(with_ipc_commands!(build_tauri_invoke_handler))
}

/// 启动 Turret Tauri 桌面应用运行时（支持 `TURRET_IPC_SMOKE=1` 触发真实 Tauri 双向 IPC 冒烟并退出）
pub fn run() {
    // 在构建 Tauri 运行时与创建任何窗口之前单次解析、校验并冻结隔离运行时配置（P1-06）；
    // 若 TURRET_ISOLATED_DATA_DIR 非法或共享服务挂载失败，直接输出错误并终止进程，绝不启动窗口或回退真实目录
    let isolated_runtime = match init_process_isolated_runtime_once() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!(
                "[turret:isolation] 隔离启动配置 {} 校验失败，已中止启动: {}",
                TURRET_ISOLATED_DATA_DIR_ENV, err.message
            );
            let _ = std::io::stderr().flush();
            std::process::exit(1);
        }
    };

    if let Some(ref iso) = isolated_runtime {
        if let Err(err) = mount_isolated_runtime_to_shared_services(iso) {
            eprintln!(
                "[turret:isolation] 隔离运行态共享服务挂载失败，已中止启动: {}",
                err.message
            );
            let _ = std::io::stderr().flush();
            std::process::exit(1);
        }
    }

    let smoke_enabled = std::env::var("TURRET_IPC_SMOKE").as_deref() == Ok("1");
    let mut context = tauri::generate_context!();
    if let Some(ref iso) = isolated_runtime {
        // 隔离模式下在 build(context) 前覆盖 Tauri 应用目录（含 Windows WebView2 local_data）并将全部预声明窗口切换为无痕+隔离数据目录（P1-07）
        apply_isolation_to_tauri_config(context.config_mut(), iso);
    }
    if smoke_enabled {
        let triggered = Arc::new(AtomicBool::new(false));
        let builder = create_tauri_builder().setup(|app| {
            setup_tauri_app_core(app)?;
            crate::env_fix::EnvFixState::shared()
                .ensure_background_refresh(std::time::Duration::from_secs(5));
            if app.get_webview_window("main").is_none() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "Main WebviewWindow ('main') missing during setup",
                )
                .into());
            }
            Ok(())
        });
        let app = builder
            .build(context)
            .expect("error while building tauri application");
        app.run(move |app_handle, event| match event {
            tauri::RunEvent::Ready => {
                if !triggered.swap(true, Ordering::SeqCst) {
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        run_real_tauri_ipc_smoke(handle).await;
                    });
                }
            }
            tauri::RunEvent::Exit => {
                crate::watcher::RepoWatcherRegistry::shared().stop_all();
            }
            _ => {}
        });
    } else {
        let app = create_tauri_builder()
            .setup(|app| {
                setup_tauri_app_core(app)?;
                crate::env_fix::EnvFixState::shared()
                    .ensure_background_refresh(std::time::Duration::from_secs(5));
                Ok(())
            })
            .build(context)
            .expect("error while building tauri application");
        app.run(|_app_handle, event| {
            if let tauri::RunEvent::Exit = event {
                crate::watcher::RepoWatcherRegistry::shared().stop_all();
            }
        });
    }
}
