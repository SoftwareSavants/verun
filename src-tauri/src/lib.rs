pub mod text;
mod accounts;
mod activity;
pub mod agent;
mod blob;
mod clipboard;
mod context_menu;
mod bts_scaffold;
mod claude_control;
mod claude_home;
mod claude_jsonl;
mod claude_terminal;
mod claude_transcript_tail;
mod cloud_import;
pub mod companion;
mod db;
mod env_path;
mod fd_limit;
mod file_search;
mod git_ops;
mod github;
mod github_remote;
mod handoff;
mod ipc;
mod keep_awake;
mod logfile;
mod line_reader;
mod live_output;
mod lsp;
mod markdown_skills;
#[cfg(unix)]
pub mod mcp;
mod policy;
mod project_favicon;
mod outside_sessions;
mod pty;
mod quick_tasks;
mod relaunch;
mod pty_output;
mod resource_monitor;
mod session_handover;
#[cfg(unix)]
pub mod shim;
mod snapshots;
mod stream;
mod task;
mod terminal_links;
mod transcript_source;
mod tsgo_check;
mod voice;
mod wakeup;
mod watcher;
mod window_session;
mod workspace;
mod worktree;

use dashmap::DashMap;
#[cfg(target_os = "macos")]
use tauri::menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem, SubmenuBuilder};
use tauri::{Emitter, Listener, Manager, RunEvent, WindowEvent};
use tauri_plugin_sql::Builder as SqlBuilder;
use tauri_plugin_updater::UpdaterExt;

/// Maps task window labels → task IDs (for close event emission)
pub type WindowTaskMap = DashMap<String, String>;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    if activity::run_hook_if_requested() { return; }
    // macOS defaults RLIMIT_NOFILE soft to 256. With multiple tasks each
    // holding LSP + codex app-server + PTY + watcher FDs, a burst of
    // concurrent `git` spawns (e.g. sidebar refresh when a task is added)
    // trips EMFILE on `git check-ref-format` inside `create_task`. Raise
    // the ceiling before any subprocess work begins.
    #[cfg(unix)]
    match fd_limit::raise_fd_limit() {
        Ok((prev, new)) if new > prev => {
            eprintln!("[verun] raised RLIMIT_NOFILE: {prev} -> {new}");
        }
        Ok(_) => {}
        Err(e) => eprintln!("[verun] failed to raise RLIMIT_NOFILE: {e}"),
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notifications::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(
            SqlBuilder::default()
                .add_migrations("sqlite:verun.db", db::migrations())
                .build(),
        )
        .manage(activity::ActivityStore::default())
        .manage(keep_awake::KeepAwake::default())
        .manage(transcript_source::SourceRegistry::default())
        .manage(ipc::new_agent_cache())
        .manage(live_output::LiveOutput::default())
        .manage(task::new_active_map())
        .manage(task::new_pending_approvals())
        .manage(task::new_pending_approval_meta())
        .manage(task::new_pending_control_responses())
        .manage(task::new_setup_in_progress())
        .manage(task::new_hook_pty_map())
        .manage(pty::new_active_pty_map())
        .manage(accounts::login::LoginGuard::default())
        .manage(claude_terminal::new_claude_terminal_map())
        .manage(cloud_import::CloudImportMap::default())
        .manage(watcher::new_file_watcher_map())
        .manage(lsp::new_lsp_map())
        .manage(tsgo_check::new_tsgo_check_map())
        .manage(file_search::new_search_map())
        .manage(bts_scaffold::new_bts_scaffold_map())
        .manage(WindowTaskMap::new())
        .setup(|app| {
            // First, so everything after it is in the log.
            if let Ok(dir) = app.path().app_log_dir() {
                logfile::install(&dir);
            }
            // Capture the user's full PATH from their interactive shell and
            // detect installed agents. Ordering matters: GUI apps on macOS
            // inherit a stripped PATH, so agent detection must run *after*
            // reload_now or every installed agent looks missing.
            let agent_detect_handle = app.handle().clone();
            let agent_cache = std::sync::Arc::clone(&*app.state::<ipc::AgentCache>());
            tauri::async_runtime::spawn(async move {
                let agents = ipc::init_agents_cache(
                    agent_cache,
                    env_path::reload_now,
                    ipc::detect_all_agents,
                )
                .await;
                let _ = agent_detect_handle.emit("agents-updated", agents);
            });

            // Re-capture PATH when the user commits a command in the integrated
            // terminal (e.g. installs a new node/agent) and the PTY goes idle.
            std::thread::spawn(env_path::start_idle_watcher);

            // Menu setup
            #[cfg(target_os = "macos")]
            {
                let quit_item = MenuItemBuilder::with_id("quit", "Quit Verun")
                    .accelerator("CmdOrCtrl+Q")
                    .build(app)?;
                let quick_open_item = MenuItemBuilder::with_id("quick-open", "Go to File…")
                    .accelerator("CmdOrCtrl+P")
                    .build(app)?;
                let update_item =
                    MenuItemBuilder::with_id("check-updates", "Check for Updates…").build(app)?;
                let app_menu = SubmenuBuilder::new(app, "Verun")
                    .item(&PredefinedMenuItem::about(app, Some("About Verun"), None)?)
                    .item(&update_item)
                    .separator()
                    .item(&PredefinedMenuItem::services(app, None)?)
                    .separator()
                    .item(&PredefinedMenuItem::hide(app, None)?)
                    .item(&PredefinedMenuItem::hide_others(app, None)?)
                    .item(&PredefinedMenuItem::show_all(app, None)?)
                    .separator()
                    .item(&quit_item)
                    .build()?;
                let edit_menu = SubmenuBuilder::new(app, "Edit")
                    .undo()
                    .redo()
                    .separator()
                    .cut()
                    .copy()
                    .paste()
                    .select_all()
                    .build()?;
                let view_menu = SubmenuBuilder::new(app, "View")
                    .item(&quick_open_item)
                    .build()?;
                let window_menu = SubmenuBuilder::new(app, "Window")
                    .minimize()
                    .item(&PredefinedMenuItem::fullscreen(app, None)?)
                    .build()?;
                let menu = MenuBuilder::new(app)
                    .item(&app_menu)
                    .item(&edit_menu)
                    .item(&view_menu)
                    .item(&window_menu)
                    .build()?;
                app.set_menu(menu)?;
            }

            let app_data_dir = app
                .path()
                .app_data_dir()
                .map_err(|e| std::io::Error::other(format!("Failed to get app data dir: {e}")))?;

            std::fs::create_dir_all(&app_data_dir).map_err(|e| {
                std::io::Error::other(format!("Failed to create app data dir: {e}"))
            })?;

            let app_data_dir_for_db = app_data_dir.clone();
            let (db_ready_tx, db_ready_rx) = std::sync::mpsc::sync_channel(1);
            std::thread::spawn(move || {
                let result = tauri::async_runtime::block_on(db::connect(&app_data_dir_for_db))
                    .map_err(|e| format!("DB connect: {e}"));
                let _ = db_ready_tx.send(result);
            });

            let pool = db_ready_rx
                .recv()
                .map_err(|e| std::io::Error::other(format!("DB init thread failed: {e}")))?
                .map_err(std::io::Error::other)?;
            let db_tx = db::spawn_write_queue(pool.clone());
            #[cfg(unix)]
            let mcp_action_tx = {
                let (tx, rx) = tokio::sync::mpsc::channel(32);
                let mcp_pool = pool.clone();
                let mcp_socket_path = mcp::socket_path(&app_data_dir);
                let mcp_actions_for_socket = tx.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) =
                        mcp::serve_socket(mcp_pool, mcp_socket_path, Some(mcp_actions_for_socket))
                            .await
                    {
                        eprintln!("[verun] MCP socket failed: {e}");
                    }
                });
                (tx, rx)
            };

            app.manage(pool);
            app.manage(db_tx);
            let windows_path = window_session::file_path(&app_data_dir);
            app.manage(window_session::WindowSession::new(
                windows_path.clone(),
                window_session::load(&windows_path),
            ));
            // Voice dictation: load its settings and start its threads; the
            // hold-key listener attaches off the main thread when enabled.
            let voice_pool = app.state::<sqlx::sqlite::SqlitePool>().inner().clone();
            let voice = voice::runtime::VoiceService::start(app.handle(), voice_pool, &app_data_dir);
            app.manage(voice);
            let voice_handle = app.handle().clone();
            tauri::async_runtime::spawn_blocking(move || {
                voice_handle.state::<voice::runtime::VoiceService>().attach_listener();
            });
            app.manage(blob::AppDataDir(app_data_dir.clone()));

            // Mobile companion: load/create long-term identity, install event
            // bridge, and auto-start WS + router if enabled in app_meta.
            match companion::keys::load_or_create() {
                Ok(keys) => {
                    let companion_state = companion::CompanionState::new(keys);
                    let bridge = companion::bridge::Bridge::new();
                    bridge.install(app.handle());
                    app.manage(bridge);
                    app.manage(companion_state.clone());
                    let companion_app = app.handle().clone();
                    tauri::async_runtime::spawn(async move {
                        companion::runtime::restore_from_persisted(&companion_app, &companion_state)
                            .await;
                    });
                }
                Err(e) => {
                    eprintln!("[verun] companion key init failed: {e}");
                }
            }

            // Reattach any surviving detached `verun-shim` sessions & PTYs from
            // a live update restart BEFORE `.setup()` returns (and before
            // resetting dead "running" rows to idle) so the WebView never races
            // against `pty_list_for_task`, `open_claude_terminal`, or session lists.
            let recovery_app = app.handle().clone();
            let recovery_data_dir = app_data_dir;
            let (recovery_done_tx, recovery_done_rx) = std::sync::mpsc::sync_channel::<()>(1);
            std::thread::spawn(move || {
                tauri::async_runtime::block_on(async move {
                    let mut reattached_session_ids: Vec<String> = Vec::new();
                    #[cfg(unix)]
                    {
                        let sdir = shim::shim_dir(&recovery_data_dir);
                        let metas = shim::read_all_metas(&sdir);
                        if !metas.is_empty() {
                            let pool = recovery_app
                                .state::<sqlx::sqlite::SqlitePool>()
                                .inner()
                                .clone();
                            let db_tx = recovery_app.state::<db::DbWriteTx>().inner().clone();
                            let active = recovery_app.state::<task::ActiveMap>().inner().clone();
                            let pty_map =
                                recovery_app.state::<pty::ActivePtyMap>().inner().clone();
                            let ct_map = recovery_app
                                .state::<claude_terminal::ClaudeTerminalMap>()
                                .inner()
                                .clone();
                            let pending_approvals = recovery_app
                                .state::<task::PendingApprovals>()
                                .inner()
                                .clone();
                            let pending_approval_meta = recovery_app
                                .state::<task::PendingApprovalMeta>()
                                .inner()
                                .clone();
                            let pending_control_responses = recovery_app
                                .state::<task::PendingControlResponses>()
                                .inner()
                                .clone();

                            let mut join_set = tokio::task::JoinSet::new();
                            for (meta_path, meta) in metas {
                                let app_c = recovery_app.clone();
                                let data_dir_c = recovery_data_dir.clone();
                                let sdir_c = sdir.clone();
                                let pool_c = pool.clone();
                                let db_tx_c = db_tx.clone();
                                let active_c = active.clone();
                                let pty_map_c = pty_map.clone();
                                let ct_map_c = ct_map.clone();
                                let pa_c = pending_approvals.clone();
                                let pam_c = pending_approval_meta.clone();
                                let pcr_c = pending_control_responses.clone();
                                join_set.spawn(async move {
                                    match meta {
                                        shim::ShimMeta::Pty(pty_meta) => {
                                            let claude_meta = pty_meta.claude_terminal.clone();
                                            let task_id = pty_meta.task_id.clone();
                                            let tid = pty_meta.terminal_id.clone();
                                            match pty::reattach_pty_shim(
                                                app_c.clone(),
                                                pty_map_c.clone(),
                                                sdir_c.clone(),
                                                pty_meta,
                                            )
                                            .await
                                            {
                                                Ok(terminal_id) => {
                                                    eprintln!("[verun][shim] reattached PTY {terminal_id}");
                                                    if let Some(cm) = claude_meta {
                                                        let sid = cm.session_id.clone();
                                                        if let Err(e) =
                                                            claude_terminal::reattach_claude_terminal(
                                                                app_c,
                                                                &pool_c,
                                                                data_dir_c,
                                                                db_tx_c,
                                                                pty_map_c,
                                                                ct_map_c,
                                                                task_id,
                                                                terminal_id,
                                                                cm,
                                                            )
                                                            .await
                                                        {
                                                            eprintln!("[verun][shim] claude terminal reattach failed for {sid}: {e}");
                                                        }
                                                    }
                                                }
                                                Err(e) => {
                                                    eprintln!("[verun][shim] dropping stale PTY {tid}: {e}");
                                                    let _ = std::fs::remove_file(&meta_path);
                                                    let _ = std::fs::remove_file(
                                                        shim::socket_path_for(&sdir_c, &tid),
                                                    );
                                                }
                                            }
                                            None
                                        }
                                        shim::ShimMeta::Agent(agent_meta) => {
                                            let sid = agent_meta.session_id.clone();
                                            match task::reattach_agent_session(
                                                app_c,
                                                &pool_c,
                                                db_tx_c,
                                                active_c,
                                                pa_c,
                                                pam_c,
                                                pcr_c,
                                                sdir_c.clone(),
                                                agent_meta,
                                            )
                                            .await
                                            {
                                                Ok(task::ReattachOutcome::ReattachedActive) => {
                                                    eprintln!("[verun][shim] reattached active session {sid}");
                                                    Some(sid)
                                                }
                                                Ok(task::ReattachOutcome::ReattachedIdle) => {
                                                    eprintln!("[verun][shim] reattached idle session {sid}");
                                                    None
                                                }
                                                Ok(task::ReattachOutcome::Dropped) => None,
                                                Err(e) => {
                                                    eprintln!("[verun][shim] dropping stale session {sid}: {e}");
                                                    let _ = std::fs::remove_file(&meta_path);
                                                    let _ = std::fs::remove_file(
                                                        shim::socket_path_for(&sdir_c, &sid),
                                                    );
                                                    None
                                                }
                                            }
                                        }
                                    }
                                });
                            }

                            // Bound total startup wait so a hung socket can never block launch.
                            let deadline =
                                tokio::time::Instant::now() + std::time::Duration::from_secs(3);
                            while let Ok(Some(res)) =
                                tokio::time::timeout_at(deadline, join_set.join_next()).await
                            {
                                if let Ok(Some(sid)) = res {
                                    reattached_session_ids.push(sid);
                                }
                            }
                            // A slow one still reattaches: dropping the set would abort
                            // it, and lose a session whose process is running.
                            join_set.detach_all();
                            let (active_c, sdir_c) = (active.clone(), sdir.clone());
                            tauri::async_runtime::spawn(async move {
                                task::retire_stray_helpers(&active_c, &sdir_c).await;
                            });
                        }
                    }
                    let db_tx = recovery_app.state::<db::DbWriteTx>().inner().clone();
                    let _ = db_tx
                        .send(db::DbWrite::ResetRunningSessionsExcept(
                            reattached_session_ids,
                        ))
                        .await;
                    let (flush_tx, flush_rx) = tokio::sync::oneshot::channel();
                    if db_tx.send(db::DbWrite::Flush(flush_tx)).await.is_ok() {
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(2),
                            flush_rx,
                        )
                        .await;
                    }
                });
                let _ = recovery_done_tx.send(());
            });
            let _ = recovery_done_rx.recv();
            // A new-task window becomes a task window once its task exists;
            // track it from then on so it is restored and closes cleanly.
            let new_task_handle = app.handle().clone();
            app.listen_any("task-window-changed", move |event| {
                let Ok(p) = serde_json::from_str::<serde_json::Value>(event.payload()) else { return };
                if let (Some(label), Some(task_id), Some(true)) = (
                    p.get("windowLabel").and_then(|v| v.as_str()),
                    p.get("taskId").and_then(|v| v.as_str()),
                    p.get("open").and_then(|v| v.as_bool()),
                ) {
                    if label.starts_with("task-") {
                        ipc::track_task_window(&new_task_handle, label, task_id);
                    }
                }
            });
            // Put back the task windows that were open when Verun last quit.
            let restore_handle = app.handle().clone();
            let restore_pool = app.state::<sqlx::sqlite::SqlitePool>().inner().clone();
            tauri::async_runtime::spawn(ipc::restore_task_windows(restore_handle, restore_pool));
            // Account secrets (API keys) live in the OS keychain, never SQLite.
            // The service name carries the bundle id, so dev and prod builds
            // keep separate secrets.
            app.manage(accounts::Secrets(std::sync::Arc::new(
                accounts::secrets::KeychainSecretStore::new(accounts::secrets::keychain_service(
                    &app.config().identifier,
                )),
            )));
            // A login or logout terminal ending sends the windows the accounts
            // as they are then.
            accounts::login::install_exit_listener(app.handle());

            #[cfg(unix)]
            {
                let (_tx, rx) = mcp_action_tx;
                let mcp_worker_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    mcp::run_action_worker(mcp_worker_handle, rx).await;
                });
            }

            // Resource monitor: live sampler that emits per-task RAM/CPU breakdown
            // for the sidebar chip + overlay. Spawned after the pool is managed
            // so the loop can fetch task labels from the DB on each tick.
            // Subtree roots per task: the running agent process + each LSP +
            // each PTY/terminal (claude terminals, hook PTYs, user shells).
            let active_for_monitor = std::sync::Arc::clone(&*app.state::<crate::task::ActiveMap>());
            let lsp_for_monitor = std::sync::Arc::clone(&*app.state::<crate::lsp::LspMap>());
            let pty_for_monitor = std::sync::Arc::clone(&*app.state::<crate::pty::ActivePtyMap>());
            let pool_for_monitor = app.state::<sqlx::sqlite::SqlitePool>().inner().clone();
            let monitor_handle = app.handle().clone();
            let sampler = std::sync::Arc::new(crate::resource_monitor::ResourceSampler::spawn(
                monitor_handle,
                active_for_monitor,
                lsp_for_monitor,
                pty_for_monitor,
                crate::resource_monitor::SysinfoSource::new(),
                pool_for_monitor,
            ));
            app.manage(sampler);

            // Issue #230: scheduler that fires ScheduleWakeup follow-ups
            // back into their original sessions once the delay elapses.
            let wakeup_pool = app.state::<sqlx::sqlite::SqlitePool>().inner().clone();
            let wakeup_db_tx = app.state::<db::DbWriteTx>().inner().clone();
            let wakeup_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                wakeup::run_scheduler(wakeup_pool, wakeup_db_tx, wakeup_app).await;
            });

            // Auto-check for updates after a short delay
            let update_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                match update_handle.updater() {
                    Ok(updater) => match updater.check().await {
                        Ok(Some(update)) => {
                            let _ = update_handle.emit(
                                "update-available",
                                serde_json::json!({
                                    "version": update.version,
                                    "body": update.body.unwrap_or_default(),
                                }),
                            );
                        }
                        Ok(None) => {}
                        Err(e) => {
                            eprintln!("[verun] update check failed: {e}");
                        }
                    },
                    Err(e) => {
                        eprintln!("[verun] updater init failed: {e}");
                    }
                }
            });

            Ok(())
        })
        .on_menu_event(|app, event| {
            if event.id() == "quit" {
                let _ = app.emit("confirm-quit", ());
            }
            if event.id() == "quick-open" {
                let _ = app.emit("quick-open", ());
            }
            if event.id() == "check-updates" {
                let _ = app.emit("check-updates", ());
            }
        })
        .on_window_event(|window, event| {
            // Back from System Settings, say: a hold-key tap macOS disabled is replaced.
            if let WindowEvent::Focused(true) = event {
                let app = window.app_handle().clone();
                tauri::async_runtime::spawn_blocking(move || {
                    if let Some(voice) = app.try_state::<voice::runtime::VoiceService>() {
                        voice.window_focused();
                    }
                });
            }
            if let WindowEvent::Destroyed = event {
                if let Some(map) = window.try_state::<pty::ActivePtyMap>() {
                    pty::detach_window(&map, window.label());
                }
                if let Some(voice) = window.try_state::<voice::runtime::VoiceService>() {
                    voice.window_closed(window.label());
                }
            }
            if matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_))
                && window.label().starts_with("task-")
            {
                ipc::remember_task_window_geometry(window);
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    #[cfg(target_os = "macos")]
                    {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        let _ = window.emit("confirm-quit", ());
                        api.prevent_close();
                    }
                } else if window.label().starts_with("task-") {
                    if let Some(map) = window.try_state::<WindowTaskMap>() {
                        // Look up task ID for this window (clone + drop the Ref to release the read lock)
                        let task_id = map.get(window.label()).map(|e| e.value().clone());
                        if let Some(task_id) = task_id {
                            // Check if setup hook is running for this task
                            if let Some(sip) = window.try_state::<task::SetupInProgress>() {
                                if sip.contains_key(&task_id) {
                                    api.prevent_close();
                                    let _ = window.emit("confirm-close-setup", ());
                                    return;
                                }
                            }
                            // Setup not running — clean up and let close proceed
                            ipc::untrack_task_window(window.app_handle(), window.label());
                            let _ = window.emit_to(
                                "main",
                                "task-window-changed",
                                serde_json::json!({ "taskId": task_id, "open": false }),
                            );
                        }
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            activity::session_activity_snapshot,
            context_menu::show_context_menu,
            keep_awake::keep_awake_status,
            keep_awake::keep_awake_set_agents_working,
            keep_awake::keep_awake_set_manual,
            keep_awake::keep_awake_clear_manual,
            // Voice dictation
            ipc::voice_status,
            ipc::voice_set_enabled,
            ipc::voice_set_global_enabled,
            ipc::voice_set_language,
            ipc::voice_set_hold_key,
            ipc::voice_begin,
            ipc::voice_set_target,
            ipc::voice_end,
            ipc::voice_cancel,
            ipc::voice_download_model,
            ipc::voice_cancel_download,
            ipc::voice_delete_model,
            ipc::voice_request_microphone,
            ipc::voice_open_accessibility_settings,
            // Projects
            ipc::add_project,
            ipc::gh_status,
            ipc::list_user_github_repos,
            ipc::search_github_repos,
            ipc::fetch_github_repo,
            ipc::clone_github_repo_and_add,
            ipc::list_projects,
            ipc::get_project_favicons,
            ipc::delete_project,
            ipc::update_project_base_branch,
            ipc::update_project_hooks,
            ipc::update_project_default_agent,
            ipc::export_project_config,
            ipc::import_project_config,
            // Tasks
            ipc::create_task,
            ipc::inspect_task_directory,
            ipc::begin_cloud_import,
            ipc::select_cloud_import,
            ipc::claude_cloud_availability,
            ipc::finish_cloud_import,
            ipc::cancel_cloud_import,
            ipc::list_tasks,
            ipc::get_task,
            ipc::delete_task,
            ipc::archive_task,
            ipc::check_task_worktree,
            ipc::restore_task,
            ipc::rename_task,
            ipc::get_setup_in_progress,
            ipc::run_hook,
            ipc::stop_hook,
            // Sessions
            ipc::create_session,
            ipc::create_session_handoff,
            ipc::send_message,
            ipc::prewarm_session,
            ipc::update_session_model,
            ipc::close_session,
            ipc::clear_session,
            ipc::abort_message,
            ipc::interrupt_session,
            ipc::get_session_context_usage,
            ipc::get_mcp_status,
            ipc::authenticate_mcp_server,
            ipc::reconnect_mcp_server,
            ipc::ask_side_question,
            ipc::get_active_sessions,
            ipc::respond_to_approval,
            ipc::get_pending_approvals,
            ipc::list_sessions,
            ipc::list_closed_sessions,
            ipc::task_last_active,
            ipc::reopen_session,
            ipc::list_outside_sessions,
            ipc::ensure_quick_project,
            ipc::adopt_outside_session,
            ipc::lookup_session_by_id,
            ipc::import_session_by_id,
            ipc::get_session,
            ipc::get_output_lines,
            ipc::fork_session_in_task,
            ipc::fork_session_to_new_task,
            ipc::rename_session,
            ipc::move_session_to_new_task,
            // Policy / Trust levels
            ipc::set_trust_level,
            ipc::get_trust_level,
            ipc::get_audit_log,
            // Git / Worktree
            ipc::get_diff,
            ipc::merge_branch,
            ipc::get_branch_status,
            ipc::get_repo_info,
            // Git operations
            ipc::get_git_status,
            ipc::get_file_diff,
            ipc::get_file_context,
            ipc::git_stage,
            ipc::git_unstage,
            ipc::git_commit,
            ipc::git_push,
            ipc::git_pull,
            ipc::git_commit_and_push,
            ipc::git_discard,
            ipc::git_discard_all_unstaged,
            ipc::git_unstage_all,
            ipc::git_resolve_conflict,
            ipc::git_commit_amend,
            ipc::git_undo_last_commit,
            ipc::git_revert_commit,
            ipc::get_staged_diff,
            ipc::get_unstaged_diff,
            ipc::get_staged_diff_contents,
            ipc::get_unstaged_diff_contents,
            // Branch commits
            ipc::get_branch_commits,
            ipc::get_commit_files,
            ipc::get_commit_file_diff,
            ipc::get_file_diff_contents,
            ipc::get_commit_file_contents,
            // GitHub
            ipc::check_github,
            ipc::create_pull_request,
            ipc::mark_pr_ready,
            ipc::merge_pull_request,
            ipc::get_pull_request,
            ipc::git_ship,
            ipc::get_ci_checks,
            ipc::get_branch_url,
            ipc::get_github_overview,
            ipc::has_conflicts,
            // GitHub Actions
            ipc::list_workflow_runs,
            ipc::list_workflow_jobs,
            ipc::get_workflow_failed_logs,
            ipc::get_github_actions,
            ipc::get_github_workflow_jobs,
            ipc::get_github_workflow_log,
            ipc::rerun_workflow_run,
            ipc::rerun_workflow_job,
            ipc::cancel_workflow_run,
            // PTY / Terminal
            ipc::pty_spawn,
            ipc::resolve_terminal_file,
            ipc::pty_listen,
            ipc::pty_ack,
            ipc::pty_unlisten,
            ipc::pty_write,
            ipc::pty_resize,
            ipc::pty_close,
            ipc::pty_list_for_task,
            // Claude terminal mode (PTY running `claude --resume`)
            ipc::claude_terminal_open,
            ipc::claude_terminal_close,
            // Clipboard
            ipc::read_clipboard,
            ipc::read_clipboard_paste,
            ipc::write_clipboard,
            ipc::copy_image_to_clipboard,
            ipc::write_binary_file,
            // Accounts
            ipc::list_accounts,
            ipc::create_account,
            ipc::update_account,
            ipc::remove_account,
            ipc::set_project_account,
            ipc::start_account_terminal,
            // Utility
            ipc::list_agent_skills,
            ipc::check_agent,
            ipc::list_available_agents,
            ipc::refresh_agents,
            ipc::reload_env_path,
            ipc::list_worktree_files,
            ipc::check_gitignored,
            ipc::read_text_file,
            ipc::open_in_finder,
            ipc::open_in_app,
            ipc::quit_app,
            ipc::can_preserve_sessions_on_restart,
            ipc::restart_for_update,
            // File tree
            ipc::list_directory,
            ipc::read_worktree_file,
            ipc::resolve_worktree_file_path,
            ipc::write_text_file,
            ipc::write_plan_file,
            ipc::watch_worktree,
            ipc::unwatch_worktree,
            // LSP
            ipc::lsp_start,
            ipc::lsp_send,
            ipc::lsp_stop,
            ipc::tsgo_check_run,
            ipc::tsgo_check_cancel,
            ipc::workspace_search_start,
            ipc::workspace_search_cancel,
            // Notifications (debug-only: test click navigation from devtools)
            #[cfg(debug_assertions)]
            ipc::debug_navigate_to_task,
            // Scheduled wakeups
            ipc::list_pending_wakeups,
            ipc::schedule_session_wakeup,
            ipc::cancel_session_wakeups,
            // Steps
            ipc::list_steps,
            ipc::add_step,
            ipc::update_step,
            ipc::delete_step,
            ipc::reorder_steps,
            ipc::disarm_all_steps,
            // Window management
            ipc::open_task_window,
            ipc::focus_current_window,
            ipc::open_new_task_window,
            ipc::force_close_task_window,
            // Better-T-Stack scaffolding
            bts_scaffold::scaffold_better_t_stack,
            bts_scaffold::kill_bts_scaffold,
            bts_scaffold::bts_scaffold_input,
            bts_scaffold::bts_scaffold_resize,
            bts_scaffold::list_subdirs,
            bts_scaffold::create_subdir,
            bts_scaffold::default_bootstrap_dir,
            // Blob store (attachments)
            ipc::upload_attachment,
            ipc::upload_attachment_from_path,
            ipc::get_blob,
            ipc::get_storage_stats,
            ipc::run_blob_gc,
            ipc::migrate_legacy_attachments,
            // Resource monitor
            ipc::set_resource_monitor_overlay_open,
            ipc::get_resource_usage_now,
            // Mobile companion
            ipc::companion_start_pairing,
            ipc::companion_cancel_pairing,
            ipc::companion_poll_pairing,
            ipc::companion_list_devices,
            ipc::companion_revoke_device,
            ipc::companion_get_status,
            ipc::companion_set_enabled,
            ipc::companion_set_relay_url,
            ipc::companion_register_identity,
            ipc::companion_rotate_identity,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Verun")
        .run(|app_handle, event| match event {
            #[cfg(target_os = "macos")]
            RunEvent::Reopen { .. } => {
                if let Some(w) = app_handle.get_webview_window("main") {
                    let _ = w.show();
                    let _ = w.set_focus();
                }
            }
            // A restart has already been confirmed; only a plain quit asks.
            RunEvent::ExitRequested { code, .. } if code == Some(tauri::RESTART_EXIT_CODE) => {}
            RunEvent::ExitRequested { api, .. } => {
                // Intercept quit and ask frontend for confirmation
                api.prevent_exit();
                let _ = app_handle.emit("confirm-quit", ());
            }
            _ => {}
        });
}
