#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod companion;

use commands::{
    cancel_companion_turn, cancel_onboarding, capture_app_screenshot, close_companion_window,
    configure_kiln_root, delete_app, ensure_daemon_running, ensure_runtime,
    get_app_browser_errors, get_app_logs, get_app_secret_status, get_companion_session,
    get_companion_window_state, get_daemon_status, get_onboarding_job, get_settings,
    get_storage_usage, import_source, install_app, launch_app, launch_m0_demo_window,
    list_app_snapshots, list_apps, list_recipes, list_runtime_status, list_secret_keys,
    list_templates,
    open_companion_window, respond_approval, respond_companion_approval, revoke_byok_proxy,
    rollback_app_snapshot, run_disk_saver, save_byok_secret, save_settings,
    send_companion_message, set_companion_pinned, set_element_pick_mode, stop_app,
    submit_app_secrets, suggest_kiln_root, trigger_app_rebuild, uninstall_app,
    unregister_client_best_effort, update_app_shortcuts, validate_kiln_root, StudioState,
};
use companion::{CompanionWindowController, COMPANION_WINDOW_LABEL};
use kiln_ipc::default_pipe_name;
use std::sync::Arc;
use tauri::{Manager, RunEvent, WindowEvent};
use uuid::Uuid;

fn main() {
    let pipe_name = match default_pipe_name() {
        Ok(name) => name,
        Err(err) => {
            eprintln!("appkiln-studio: failed to determine default pipe name: {err}");
            std::process::exit(1);
        }
    };
    let client_id = format!("studio-{}", Uuid::new_v4());
    let state = StudioState::new(pipe_name.clone(), client_id.clone());
    let companion_controller = Arc::new(CompanionWindowController::new());

    let app = tauri::Builder::default()
        .manage(state)
        .manage(Arc::clone(&companion_controller))
        .on_window_event(|window, event| {
            if window.label() == COMPANION_WINDOW_LABEL && matches!(event, WindowEvent::Destroyed) {
                if let Some(companion) = window.app_handle().try_state::<Arc<CompanionWindowController>>() {
                    companion.inner().handle_window_destroyed(window.app_handle());
                }
            }
        })
        .setup(move |app| {
            tauri::async_runtime::block_on(async {
                if let Err(err) = ensure_daemon_running(&pipe_name, &client_id).await {
                    eprintln!("appkiln-studio warning: could not start appkilnd on launch: {err}");
                }
            });
            let coordinator = app
                .state::<Arc<CompanionWindowController>>()
                .inner()
                .clone();
            coordinator.start_coordinator(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_daemon_status,
            suggest_kiln_root,
            validate_kiln_root,
            configure_kiln_root,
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
            submit_app_secrets,
            cancel_onboarding,
            list_apps,
            launch_app,
            stop_app,
            get_app_logs,
            get_app_secret_status,
            revoke_byok_proxy,
            delete_app,
            ensure_runtime,
            list_secret_keys,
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
        ])
        .build(tauri::generate_context!())
        .expect("error while building AppKiln Studio");

    app.run(|app_handle, event| {
        if matches!(event, RunEvent::Exit) {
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
    });
}
