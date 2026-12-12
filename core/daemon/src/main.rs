#![forbid(unsafe_code)]

use localmulti_daemon::ipc_server::run_daemon_loop_with_stdin_watch;
use localmulti_daemon::session::SessionManager;
use localmulti_daemon::storage::ConfigStorage;
use localmulti_protocol::{DEFAULT_DISCOVERY_PORT, DEFAULT_SESSION_PORT};
use std::path::PathBuf;

fn main() {
    if let Err(err) = run() {
        eprintln!("localmulti-daemon error: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut data_dir: Option<PathBuf> = None;
    let mut discovery_port = DEFAULT_DISCOVERY_PORT;
    let mut session_port = DEFAULT_SESSION_PORT;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--data-dir" => {
                let val = args
                    .next()
                    .ok_or_else(|| "Ожидался путь после --data-dir".to_string())?;
                data_dir = Some(PathBuf::from(val));
            }
            "--discovery-port" => {
                let val = args
                    .next()
                    .ok_or_else(|| "Ожидался порт после --discovery-port".to_string())?;
                discovery_port = val
                    .parse::<u16>()
                    .map_err(|_| format!("Некорректный --discovery-port: {val}"))?;
            }
            "--session-port" => {
                let val = args
                    .next()
                    .ok_or_else(|| "Ожидался порт после --session-port".to_string())?;
                session_port = val
                    .parse::<u16>()
                    .map_err(|_| format!("Некорректный --session-port: {val}"))?;
            }
            other => {
                return Err(format!("Неизвестный аргумент: {other}"));
            }
        }
    }

    let resolved_data_dir = match data_dir {
        Some(dir) => dir,
        None => default_data_dir(),
    };

    let storage = ConfigStorage::new(resolved_data_dir)?;
    let manager = SessionManager::new(storage, discovery_port, session_port)?;
    run_daemon_loop_with_stdin_watch(manager, true)
}

fn default_data_dir() -> PathBuf {
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        if !local_app_data.trim().is_empty() {
            return PathBuf::from(local_app_data).join("LocalMulti");
        }
    }
    PathBuf::from("data")
}
