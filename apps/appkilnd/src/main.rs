mod app_runner;
mod companion;
mod daemon;
mod jobs;
mod window_hub;

use daemon::DaemonConfig;
use kiln_ipc::default_pipe_name;
use std::path::PathBuf;

struct CliArgs {
    pipe: Option<String>,
    kiln_root: Option<PathBuf>,
    idle_secs: Option<u64>,
}

fn parse_args() -> Result<Option<CliArgs>, String> {
    let mut args = std::env::args().skip(1);
    let mut pipe = None;
    let mut kiln_root = None;
    let mut idle_secs = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--pipe" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --pipe".to_string())?;
                pipe = Some(val);
            }
            "--kiln-root" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --kiln-root".to_string())?;
                kiln_root = Some(PathBuf::from(val));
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
            "--help" | "-h" => {
                println!("Usage: appkilnd [--pipe <name>] [--kiln-root <dir>] [--idle-secs <n>]");
                return Ok(None);
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
    }

    Ok(Some(CliArgs {
        pipe,
        kiln_root,
        idle_secs,
    }))
}

fn default_bootstrap_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|base| PathBuf::from(base).join("AppKiln").join("bootstrap.json"))
}

#[tokio::main]
async fn main() {
    let cli = match parse_args() {
        Ok(Some(cli)) => cli,
        Ok(None) => return,
        Err(err) => {
            eprintln!("appkilnd: {err}");
            std::process::exit(2);
        }
    };

    let pipe_name = match cli.pipe {
        Some(name) => name,
        None => match default_pipe_name() {
            Ok(name) => name,
            Err(err) => {
                eprintln!("appkilnd: failed to determine default pipe name: {err}");
                std::process::exit(1);
            }
        },
    };

    let config = DaemonConfig {
        pipe_name,
        explicit_kiln_root: cli.kiln_root,
        bootstrap_path: default_bootstrap_path(),
        idle_secs_override: cli.idle_secs,
    };

    if let Err(err) = daemon::run(config).await {
        eprintln!("appkilnd: {err}");
        std::process::exit(1);
    }
}
