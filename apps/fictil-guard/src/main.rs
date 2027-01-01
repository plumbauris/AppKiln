mod ipc;
mod service;
mod wfp;

use crate::ipc::{build_guard_pipe_sddl, GuardRpcHandler};
use crate::service::{
    install_and_start_service, query_service_status, run_as_windows_service,
    stop_and_uninstall_service,
};
use crate::wfp::{InMemoryWfpEngine, WfpBackend, WindowsWfpEngine, FICTIL_GUARD_PIPE_NAME};
use fictil_ipc::IpcServer;
use std::env;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

#[derive(Debug, PartialEq, Eq)]
enum GuardCliMode {
    Status,
    Install { allow_user_sid: Option<String> },
    Uninstall,
    Service {
        pipe_name: String,
        allow_user_sid: Option<String>,
    },
    Console {
        pipe_name: String,
        allow_user_sid: Option<String>,
        mock_wfp: bool,
    },
}

fn parse_cli(args: &[String]) -> Result<GuardCliMode, String> {
    let mut mode: Option<&str> = None;
    let mut pipe_name = FICTIL_GUARD_PIPE_NAME.to_string();
    let mut allow_user_sid: Option<String> = None;
    let mut mock_wfp = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--status" => mode = Some("status"),
            "--install" => mode = Some("install"),
            "--uninstall" => mode = Some("uninstall"),
            "--service" => mode = Some("service"),
            "--console" => mode = Some("console"),
            "--mock-wfp" => mock_wfp = true,
            "--pipe" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--pipe requires a value".into());
                };
                pipe_name = val.clone();
            }
            "--allow-user-sid" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--allow-user-sid requires a SID".into());
                };
                allow_user_sid = Some(val.clone());
            }
            "--json" => {}
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }

    match mode.unwrap_or("status") {
        "status" => Ok(GuardCliMode::Status),
        "install" => Ok(GuardCliMode::Install { allow_user_sid }),
        "uninstall" => Ok(GuardCliMode::Uninstall),
        "service" => Ok(GuardCliMode::Service {
            pipe_name,
            allow_user_sid,
        }),
        "console" => Ok(GuardCliMode::Console {
            pipe_name,
            allow_user_sid,
            mock_wfp,
        }),
        _ => unreachable!(),
    }
}

fn run_console_server<B: WfpBackend + 'static>(
    pipe_name: &str,
    allow_user_sid: Option<&str>,
    backend: B,
) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to start tokio runtime: {e}"))?;
    rt.block_on(async move {
        let shutdown = CancellationToken::new();
        let ctrlc_token = shutdown.clone();
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            ctrlc_token.cancel();
        });

        let server = match allow_user_sid {
            Some(sid) => IpcServer::bind_with_sddl(pipe_name, &build_guard_pipe_sddl(Some(sid))),
            None => IpcServer::bind(pipe_name),
        }
        .map_err(|e| format!("failed to bind guard pipe {pipe_name}: {e}"))?;

        let backend = Arc::new(Mutex::new(backend));
        let handler = Arc::new(GuardRpcHandler::new(Arc::clone(&backend), shutdown.clone()));
        let res = server
            .serve(handler, shutdown)
            .await
            .map_err(|e| format!("guard server error: {e}"));
        if let Ok(mut guard) = backend.lock() {
            let _ = guard.clear_all();
        }
        res
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let mode = match parse_cli(&args) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("fictil-guard: {err}");
            eprintln!(
                "Usage: fictil-guard [--status | --install [--allow-user-sid <SID>] | --uninstall | --service [--pipe <NAME>] [--allow-user-sid <SID>] | --console [--pipe <NAME>] [--mock-wfp]]"
            );
            return ExitCode::from(2);
        }
    };

    let result: Result<(), String> = match mode {
        GuardCliMode::Status => query_service_status().and_then(|report| {
            let text = serde_json::to_string_pretty(&report)
                .map_err(|e| format!("failed to serialize status: {e}"))?;
            println!("{text}");
            Ok(())
        }),
        GuardCliMode::Install { allow_user_sid } => env::current_exe()
            .map_err(|e| format!("current_exe failed: {e}"))
            .and_then(|exe| install_and_start_service(&exe, allow_user_sid.as_deref()))
            .and_then(|report| {
                let text = serde_json::to_string_pretty(&report)
                    .map_err(|e| format!("failed to serialize status: {e}"))?;
                println!("{text}");
                Ok(())
            }),
        GuardCliMode::Uninstall => stop_and_uninstall_service().and_then(|report| {
            let text = serde_json::to_string_pretty(&report)
                .map_err(|e| format!("failed to serialize status: {e}"))?;
            println!("{text}");
            Ok(())
        }),
        GuardCliMode::Service {
            pipe_name,
            allow_user_sid,
        } => run_as_windows_service(pipe_name, allow_user_sid),
        GuardCliMode::Console {
            pipe_name,
            allow_user_sid,
            mock_wfp,
        } => {
            if mock_wfp {
                run_console_server(&pipe_name, allow_user_sid.as_deref(), InMemoryWfpEngine::new())
            } else {
                WindowsWfpEngine::open()
                    .and_then(|engine| run_console_server(&pipe_name, allow_user_sid.as_deref(), engine))
            }
        }
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("fictil-guard error: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_all_supported_modes() {
        assert_eq!(parse_cli(&[]).unwrap(), GuardCliMode::Status);
        assert_eq!(
            parse_cli(&[
                "--install".into(),
                "--allow-user-sid".into(),
                "S-1-5-21-1-2-3-1001".into()
            ])
            .unwrap(),
            GuardCliMode::Install {
                allow_user_sid: Some("S-1-5-21-1-2-3-1001".into())
            }
        );
        assert_eq!(
            parse_cli(&["--uninstall".into()]).unwrap(),
            GuardCliMode::Uninstall
        );
        assert_eq!(
            parse_cli(&[
                "--console".into(),
                "--pipe".into(),
                r"\\.\pipe\custom".into(),
                "--mock-wfp".into()
            ])
            .unwrap(),
            GuardCliMode::Console {
                pipe_name: r"\\.\pipe\custom".into(),
                allow_user_sid: None,
                mock_wfp: true,
            }
        );
    }
}
