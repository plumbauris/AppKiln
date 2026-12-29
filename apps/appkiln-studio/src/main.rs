#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;

use commands::{
    cancel_onboarding, configure_kiln_root, delete_app, ensure_daemon_running, ensure_runtime,
    get_app_logs, get_app_secret_status, get_daemon_status, get_onboarding_job, get_settings,
    import_source, launch_app, launch_m0_demo_window, list_apps, list_runtime_status,
    list_secret_keys, list_templates, respond_approval, revoke_byok_proxy, save_byok_secret,
    save_settings, stop_app, submit_app_secrets, suggest_kiln_root,
    unregister_client_best_effort, validate_kiln_root, StudioState,
};
use kiln_ipc::default_pipe_name;
use tauri::{Manager, RunEvent};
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

    let app = tauri::Builder::default()
        .manage(state)
        .setup(move |_app| {
            tauri::async_runtime::block_on(async {
                if let Err(err) = ensure_daemon_running(&pipe_name, &client_id).await {
                    eprintln!("appkiln-studio warning: could not start appkilnd on launch: {err}");
                }
            });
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
        ])
        .build(tauri::generate_context!())
        .expect("error while building AppKiln Studio");

    app.run(|app_handle, event| {
        if matches!(event, RunEvent::Exit) {
            if let Some(state) = app_handle.try_state::<StudioState>() {
                tauri::async_runtime::block_on(unregister_client_best_effort(&state));
            }
        }
    });
}
