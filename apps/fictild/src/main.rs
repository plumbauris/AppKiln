mod companion;
mod daemon;
mod jobs;
mod rpc;
mod studio_assistant;
mod supervisor;
mod updater;
mod widget_host;
mod window_hub;

use daemon::DaemonConfig;
use fictil_host::ShortcutRoots;
use fictil_ipc::default_pipe_name;
use std::path::PathBuf;

struct CliArgs {
    pipe: Option<String>,
    fictil_root: Option<PathBuf>,
    idle_secs: Option<u64>,
    shortcut_desktop_dir: Option<PathBuf>,
    shortcut_start_menu_dir: Option<PathBuf>,
    autostart_subkey: Option<String>,
}

fn parse_args() -> Result<Option<CliArgs>, String> {
    let mut args = std::env::args().skip(1);
    let mut pipe = None;
    let mut fictil_root = None;
    let mut idle_secs = None;
    let mut shortcut_desktop_dir = None;
    let mut shortcut_start_menu_dir = None;
    let mut autostart_subkey = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--pipe" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --pipe".to_string())?;
                pipe = Some(val);
            }
            "--fictil-root" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --fictil-root".to_string())?;
                fictil_root = Some(PathBuf::from(val));
            }
            "--idle-secs" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --idle-secs".to_string())?;
                let parsed = val
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --idle-secs value: {val}"))?;
                idle_secs = Some(parsed);
            }
            "--shortcut-desktop-dir" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --shortcut-desktop-dir".to_string())?;
                shortcut_desktop_dir = Some(PathBuf::from(val));
            }
            "--shortcut-start-menu-dir" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --shortcut-start-menu-dir".to_string())?;
                shortcut_start_menu_dir = Some(PathBuf::from(val));
            }
            "--autostart-subkey" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --autostart-subkey".to_string())?;
                autostart_subkey = Some(val);
            }
            "--help" | "-h" => {
                println!(
                    "Usage: fictild [--pipe <name>] [--fictil-root <dir>] [--idle-secs <n>] [--shortcut-desktop-dir <dir>] [--shortcut-start-menu-dir <dir>] [--autostart-subkey <subkey>]"
                );
                return Ok(None);
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
    }

    Ok(Some(CliArgs {
        pipe,
        fictil_root,
        idle_secs,
        shortcut_desktop_dir,
        shortcut_start_menu_dir,
        autostart_subkey,
    }))
}

fn default_bootstrap_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|base| PathBuf::from(base).join("Fictil").join("bootstrap.json"))
}

#[tokio::main]
async fn main() {
    let cli = match parse_args() {
        Ok(Some(cli)) => cli,
        Ok(None) => return,
        Err(err) => {
            eprintln!("fictild: {err}");
            std::process::exit(2);
        }
    };

    let pipe_name = match cli.pipe {
        Some(name) => name,
        None => match default_pipe_name() {
            Ok(name) => name,
            Err(err) => {
                eprintln!("fictild: failed to determine default pipe name: {err}");
                std::process::exit(1);
            }
        },
    };

    let shortcut_roots_override =
        if cli.shortcut_desktop_dir.is_some() || cli.shortcut_start_menu_dir.is_some() {
            Some(ShortcutRoots {
                desktop_dir: cli.shortcut_desktop_dir,
                start_menu_app_dir: cli.shortcut_start_menu_dir,
            })
        } else {
            None
        };

    let config = DaemonConfig {
        pipe_name,
        explicit_fictil_root: cli.fictil_root,
        bootstrap_path: default_bootstrap_path(),
        idle_secs_override: cli.idle_secs,
        shortcut_roots_override,
        autostart_subkey_override: cli.autostart_subkey,
    };

    if let Err(err) = daemon::run(config).await {
        eprintln!("fictild: {err}");
        std::process::exit(1);
    }
}
