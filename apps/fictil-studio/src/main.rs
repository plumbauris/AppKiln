#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod companion;
mod pill;
mod tray;

use commands::{
    cancel_companion_turn, cancel_onboarding, cancel_studio_assistant_turn,
    cancel_update_download, capture_app_screenshot, check_for_updates, close_companion_window,
    configure_fictil_root, create_app_from_prompt, delete_app, delete_secret, detect_local_clis,
    disable_widget, download_update, enable_widget, ensure_daemon_running, ensure_runtime,
    ensure_toolchain, export_fictil_package, fetch_provider_models, get_app_browser_errors,
    get_app_logs, get_app_meta, get_app_permissions, get_app_secret_status, get_companion_session,
    get_companion_window_state, get_daemon_status, get_guard_status, get_onboarding_job,
    get_pill_state, get_pill_summary, get_settings, get_storage_usage,
    get_studio_assistant_session, get_theme_tokens, get_update_state, grant_app_folder,
    hide_pill_window, import_source, inspect_fictil_package, inspect_portable_exe, install_app,
    install_downloaded_update, install_fictil_guard, invoke_trigger, launch_app,
    launch_m0_demo_window, list_app_snapshots, list_apps, list_network_audit_events, list_recipes,
    list_runtime_status, list_secret_hints, list_secret_keys, list_templates, list_toolchains,
    list_widgets, match_triggers, open_companion_window, open_external_url, open_fictil_root_dir,
    open_widget_companion, pick_exe_file, pick_fictil_package_file, pick_folder,
    poll_network_alerts, quit_app, read_clipboard_context, refresh_wallpaper_theme,
    reset_studio_assistant_session, resolve_network_alert, respond_approval,
    respond_companion_approval, respond_studio_assistant_approval, retry_onboarding,
    reveal_update_installer, revoke_app_folder, revoke_byok_proxy, rollback_app_snapshot,
    rpc_call_no_spawn, run_disk_saver, run_security_audit, save_byok_secret,
    save_fictil_package_file, save_settings, send_companion_message, send_studio_assistant_message,
    set_autostart, set_companion_pinned, set_element_pick_mode, set_pill_expanded,
    set_pill_hover_reveal, set_widget_layer, set_widget_locked, show_studio_window,
    skip_update_version, stop_app, submit_app_secrets, submit_install_plan, suggest_fictil_root,
    sync_app_upstream,
    take_pending_studio_action, trigger_app_rebuild, uninstall_app, uninstall_fictil_guard,
    uninstall_toolchain, unregister_client_best_effort, update_app_permissions,
    update_app_shortcuts, update_widget_layout, validate_fictil_root, StudioState,
};
use companion::{CompanionWindowController, COMPANION_WINDOW_LABEL};
use fictil_core::Settings;
use fictil_ipc::{default_pipe_name, DaemonStatus};
use pill::{
    notify_existing_instance, notify_existing_instance_with_retry, try_acquire_single_instance,
    PillWindowController, PILL_WINDOW_LABEL,
};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tauri::{Manager, RunEvent, WindowEvent};
use tray::{
    apply_main_backdrop, capture_main_window_bounds, evaluate_close_policy,
    parse_minimized_to_pill_arg, should_keep_resident, should_show_main_on_startup,
    CloseDecision, TrayController, MAIN_WINDOW_LABEL,
};
use uuid::Uuid;

fn main() {
    let minimized_to_pill = parse_minimized_to_pill_arg(std::env::args().skip(1));
    let pipe_name = match default_pipe_name() {
        Ok(name) => name,
        Err(err) => {
            eprintln!("fictil-studio: failed to determine default pipe name: {err}");
            std::process::exit(1);
        }
    };

    // Acquire per-pipe single-instance mutex before starting fictild or creating any UI/tray.
    let _single_instance = match try_acquire_single_instance(&pipe_name) {
        Ok(Some(guard)) => Some(guard),
        Ok(None) => {
            let _ = notify_existing_instance_with_retry(
                &pipe_name,
                minimized_to_pill,
                Duration::from_millis(2500),
                Duration::from_millis(50),
            );
            return;
        }
        Err(err) => {
            eprintln!("fictil-studio warning: single-instance mutex failed: {err}");
            if notify_existing_instance(&pipe_name, minimized_to_pill) {
                return;
            }
            None
        }
    };

    let client_id = format!("studio-{}", Uuid::new_v4());
    let state = StudioState::new(pipe_name.clone(), client_id.clone());
    let companion_controller = Arc::new(CompanionWindowController::new());
    let pill_controller = Arc::new(PillWindowController::new());
    let tray_controller = Arc::new(TrayController::new());

    let app = tauri::Builder::default()
        .manage(state)
        .manage(Arc::clone(&companion_controller))
        .manage(Arc::clone(&pill_controller))
        .manage(Arc::clone(&tray_controller))
        .on_window_event(|window, event| match window.label() {
            COMPANION_WINDOW_LABEL => {
                if matches!(event, WindowEvent::Destroyed) {
                    if let Some(companion) =
                        window.app_handle().try_state::<Arc<CompanionWindowController>>()
                    {
                        companion.inner().handle_window_destroyed(window.app_handle());
                    }
                }
            }
            PILL_WINDOW_LABEL => match event {
                WindowEvent::Focused(focused) => {
                    if let Some(pill) =
                        window.app_handle().try_state::<Arc<PillWindowController>>()
                    {
                        pill.inner()
                            .clone()
                            .handle_focus_changed(window.app_handle(), *focused);
                    }
                }
                WindowEvent::Destroyed => {
                    if let Some(pill) =
                        window.app_handle().try_state::<Arc<PillWindowController>>()
                    {
                        let destroyed_hwnd = window.hwnd().map(|h| h.0 as isize).unwrap_or(0);
                        pill.inner()
                            .handle_window_destroyed(window.app_handle(), destroyed_hwnd);
                    }
                }
                _ => {}
            },
            MAIN_WINDOW_LABEL => match event {
                WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                    capture_main_window_bounds(window);
                }
                WindowEvent::CloseRequested { api, .. } => {
                    capture_main_window_bounds(window);
                    let decision = window
                        .app_handle()
                        .try_state::<StudioState>()
                        .map(|s| evaluate_close_policy(s.lifecycle_inputs()))
                        .unwrap_or(CloseDecision::ExitProcess);
                    if decision == CloseDecision::DestroyMainAndKeepResident {
                        api.prevent_close();
                        let expected_gen = window
                            .app_handle()
                            .try_state::<StudioState>()
                            .map(|s| s.bump_main_close_gen())
                            .unwrap_or(0);
                        let _ = window.hide();
                        let win = window.clone();
                        let handle = window.app_handle().clone();
                        let _ = window.app_handle().run_on_main_thread(move || {
                            let still_matches = handle
                                .try_state::<StudioState>()
                                .map_or(true, |s| s.main_close_gen() == expected_gen);
                            if still_matches {
                                let _ = win.destroy();
                            }
                        });
                    }
                }
                _ => {}
            },
            _ => {}
        })
        .setup(move |app| {
            let app_handle = app.handle().clone();
            let (fictil_root_configured, initial_settings) =
                tauri::async_runtime::block_on(async {
                    if let Err(err) = ensure_daemon_running(&pipe_name, &client_id).await {
                        eprintln!(
                            "fictil-studio warning: could not start fictild on launch: {err}"
                        );
                        return (false, Settings::default());
                    }
                    let studio_state = app_handle.state::<StudioState>();
                    let configured =
                        match rpc_call_no_spawn(&studio_state, "get_status", json!({})).await {
                            Ok(val) => serde_json::from_value::<DaemonStatus>(val)
                                .map(|st| st.fictil_root.is_some())
                                .unwrap_or(false),
                            Err(_) => false,
                        };
                    let settings =
                        match rpc_call_no_spawn(&studio_state, "get_settings", json!({})).await {
                            Ok(val) => serde_json::from_value::<Settings>(val).unwrap_or_default(),
                            Err(_) => Settings::default(),
                        };
                    (configured, settings)
                });

            {
                let studio_state = app.state::<StudioState>();
                studio_state.set_fictil_root_configured(fictil_root_configured);
                studio_state.sync_from_settings(&initial_settings);
            }

            let tray = app.state::<Arc<TrayController>>().inner().clone();
            tray.install(
                app.handle(),
                initial_settings.language,
                initial_settings.pill_enabled,
            );

            let pill = app.state::<Arc<PillWindowController>>().inner().clone();
            pill.start_message_thread(app.handle().clone(), pipe_name.clone());
            pill.apply_settings(app.handle(), fictil_root_configured, &initial_settings);

            if should_show_main_on_startup(
                minimized_to_pill,
                fictil_root_configured,
                initial_settings.pill_enabled,
                initial_settings.tray_keep_alive,
            ) {
                apply_main_backdrop(app.handle());
                if let Some(main_win) = app.get_webview_window(MAIN_WINDOW_LABEL) {
                    let _ = main_win.center();
                    let _ = main_win.show();
                    let _ = main_win.set_focus();
                }
            } else if let Some(main_win) = app.get_webview_window(MAIN_WINDOW_LABEL) {
                // Release main WebView2 memory immediately on silent boot-to-pill/tray.
                let _ = main_win.destroy();
            }

            let coordinator = app
                .state::<Arc<CompanionWindowController>>()
                .inner()
                .clone();
            coordinator.start_coordinator(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_daemon_status,
            suggest_fictil_root,
            validate_fictil_root,
            configure_fictil_root,
            get_settings,
            save_settings,
            save_byok_secret,
            list_runtime_status,
            launch_m0_demo_window,
            list_templates,
            list_recipes,
            import_source,
            get_onboarding_job,
            respond_approval,
            submit_install_plan,
            submit_app_secrets,
            cancel_onboarding,
            retry_onboarding,
            list_apps,
            launch_app,
            stop_app,
            get_app_logs,
            get_app_secret_status,
            revoke_byok_proxy,
            delete_app,
            ensure_runtime,
            list_secret_keys,
            list_secret_hints,
            delete_secret,
            fetch_provider_models,
            detect_local_clis,
            open_companion_window,
            close_companion_window,
            set_companion_pinned,
            get_companion_window_state,
            capture_app_screenshot,
            set_element_pick_mode,
            get_app_browser_errors,
            get_companion_session,
            send_companion_message,
            respond_companion_approval,
            cancel_companion_turn,
            trigger_app_rebuild,
            list_app_snapshots,
            rollback_app_snapshot,
            install_app,
            update_app_shortcuts,
            uninstall_app,
            get_storage_usage,
            run_disk_saver,
            pick_folder,
            get_theme_tokens,
            refresh_wallpaper_theme,
            get_pill_summary,
            get_pill_state,
            set_pill_expanded,
            set_pill_hover_reveal,
            show_studio_window,
            take_pending_studio_action,
            hide_pill_window,
            set_autostart,
            get_studio_assistant_session,
            send_studio_assistant_message,
            respond_studio_assistant_approval,
            cancel_studio_assistant_turn,
            reset_studio_assistant_session,
            get_app_meta,
            get_update_state,
            check_for_updates,
            download_update,
            cancel_update_download,
            install_downloaded_update,
            skip_update_version,
            open_external_url,
            open_fictil_root_dir,
            reveal_update_installer,
            list_widgets,
            enable_widget,
            disable_widget,
            update_widget_layout,
            set_widget_layer,
            set_widget_locked,
            open_widget_companion,
            get_app_permissions,
            update_app_permissions,
            grant_app_folder,
            revoke_app_folder,
            list_network_audit_events,
            poll_network_alerts,
            resolve_network_alert,
            run_security_audit,
            get_guard_status,
            install_fictil_guard,
            uninstall_fictil_guard,
            list_toolchains,
            ensure_toolchain,
            uninstall_toolchain,
            inspect_portable_exe,
            pick_exe_file,
            read_clipboard_context,
            pick_fictil_package_file,
            save_fictil_package_file,
            match_triggers,
            invoke_trigger,
            export_fictil_package,
            inspect_fictil_package,
            sync_app_upstream,
            create_app_from_prompt,
            quit_app,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Fictil Studio");

    app.run(|app_handle, event| match event {
        RunEvent::ExitRequested { api, .. } => {
            let keep_resident = app_handle
                .try_state::<StudioState>()
                .is_some_and(|s| should_keep_resident(s.lifecycle_inputs()));
            if keep_resident {
                api.prevent_exit();
            }
        }
        RunEvent::Exit => {
            if let Some(pill) = app_handle.try_state::<Arc<PillWindowController>>() {
                pill.inner().shutdown();
            }
            if let Some(companion) = app_handle.try_state::<Arc<CompanionWindowController>>() {
                if let Some(state) = app_handle.try_state::<StudioState>() {
                    tauri::async_runtime::block_on(companion.inner().close_on_exit(&state));
                } else {
                    companion.inner().shutdown_coordinator();
                }
            }
            if let Some(state) = app_handle.try_state::<StudioState>() {
                tauri::async_runtime::block_on(unregister_client_best_effort(&state));
            }
        }
        _ => {}
    });
}
