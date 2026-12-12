use crate::job_object::ChildJobObject;
use localmulti_protocol::ipc::{
    IpcCommand, IpcEnvelope, IpcEvent, IpcPayload, IpcResponse, IpcWireMessage,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Deserialize)]
struct ReadyBanner {
    port: u16,
    token: String,
    #[allow(dead_code)]
    pid: u32,
}

pub struct DaemonClient {
    ipc_port: u16,
    token: String,
    writer: Mutex<BufWriter<TcpStream>>,
    pending: Arc<Mutex<HashMap<u64, mpsc::Sender<IpcResponse>>>>,
    next_id: AtomicU64,
    stdin_pipe: Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
    _job: ChildJobObject,
}

impl DaemonClient {
    pub fn start(instance_id: u32, app_handle: AppHandle) -> Result<Self, String> {
        let daemon_exe = find_daemon_executable()?;
        let mut cmd = Command::new(&daemon_exe);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        if instance_id > 1 {
            let data_dir = instance_data_dir(instance_id);
            cmd.arg("--data-dir").arg(data_dir);
        }

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let job = ChildJobObject::new();
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Не удалось запустить {}: {e}", daemon_exe.display()))?;
        job.assign_child(&child);

        let stdin_pipe = child.stdin.take();
        let stdout = match child.stdout.take() {
            Some(s) => s,
            None => {
                drop(stdin_pipe);
                terminate_child(&mut child);
                return Err("Не удалось подключиться к stdout демона".to_string());
            }
        };

        let banner = match read_ready_banner(stdout) {
            Ok(b) => b,
            Err(err) => {
                drop(stdin_pipe);
                terminate_child(&mut child);
                return Err(err);
            }
        };
        let stream = match TcpStream::connect(("127.0.0.1", banner.port)) {
            Ok(s) => s,
            Err(e) => {
                drop(stdin_pipe);
                terminate_child(&mut child);
                return Err(format!(
                    "Не удалось подключиться к IPC демона (127.0.0.1:{}): {e}",
                    banner.port
                ));
            }
        };
        let read_stream = match stream.try_clone() {
            Ok(s) => s,
            Err(e) => {
                drop(stream);
                drop(stdin_pipe);
                terminate_child(&mut child);
                return Err(format!("Ошибка клонирования IPC-сокета: {e}"));
            }
        };

        let pending: Arc<Mutex<HashMap<u64, mpsc::Sender<IpcResponse>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pending_reader = Arc::clone(&pending);

        std::thread::spawn(move || {
            let mut reader = BufReader::new(read_stream);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let Ok(wire) = serde_json::from_str::<IpcWireMessage>(trimmed) else {
                            continue;
                        };
                        match wire {
                            IpcWireMessage::Response(resp) => {
                                let sender = {
                                    let mut map =
                                        pending_reader.lock().unwrap_or_else(|e| e.into_inner());
                                    map.remove(&resp.id)
                                };
                                if let Some(tx) = sender {
                                    let _ = tx.send(*resp);
                                }
                            }
                            IpcWireMessage::Event(ev) => match ev {
                                IpcEvent::StateChanged { state } => {
                                    let _ = app_handle.emit("daemon-state", *state);
                                }
                                IpcEvent::Log { level, message } => {
                                    let _ = app_handle.emit(
                                        "daemon-log",
                                        serde_json::json!({ "level": level, "message": message }),
                                    );
                                }
                            },
                        }
                    }
                }
            }
            // Wake any in-flight send_command callers immediately if the daemon exited or crashed.
            pending_reader
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        });

        Ok(Self {
            ipc_port: banner.port,
            token: banner.token,
            writer: Mutex::new(BufWriter::new(stream)),
            pending,
            next_id: AtomicU64::new(1),
            stdin_pipe: Mutex::new(stdin_pipe),
            child: Mutex::new(Some(child)),
            _job: job,
        })
    }

    pub fn ipc_port(&self) -> u16 {
        self.ipc_port
    }

    pub fn send_command(&self, command: IpcCommand) -> Result<Option<IpcPayload>, String> {
        let timeout = command_timeout(&command);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        {
            let mut map = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            map.insert(id, tx);
        }

        let envelope = IpcEnvelope {
            id,
            token: self.token.clone(),
            command,
        };
        let json = serde_json::to_string(&envelope)
            .map_err(|e| format!("Ошибка сериализации команды IPC: {e}"))?;

        {
            let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = writeln!(writer, "{json}").and_then(|_| writer.flush()) {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                return Err(format!("Ошибка записи в IPC демона: {e}"));
            }
        }

        let resp = rx.recv_timeout(timeout).map_err(|_| {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            "Таймаут ответа или разрыв соединения с демоном LocalMulti".to_string()
        })?;

        if resp.ok {
            Ok(resp.payload)
        } else {
            Err(resp
                .error
                .unwrap_or_else(|| "Неизвестная ошибка демона".to_string()))
        }
    }

    pub fn shutdown(&self) {
        let _ = self.send_command(IpcCommand::Shutdown);
        drop(
            self.stdin_pipe
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(),
        );
        let mut child_guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut child) = child_guard.take() {
            for _ in 0..15 {
                if let Ok(Some(_)) = child.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            terminate_child(&mut child);
        }
    }
}

fn terminate_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn command_timeout(command: &IpcCommand) -> Duration {
    match command {
        IpcCommand::AutoDiscoverStoreGames
        | IpcCommand::ScanDirectory { .. }
        | IpcCommand::SyncModsFromHost
        | IpcCommand::DownloadSharedSave
        | IpcCommand::DownloadSharedBridge { .. } => Duration::from_secs(120),
        _ => Duration::from_secs(15),
    }
}

impl Drop for DaemonClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn read_ready_banner(stdout: std::process::ChildStdout) -> Result<ReadyBanner, String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        while let Ok(n) = reader.read_line(&mut line) {
            if n == 0 {
                break;
            }
            if let Some(json_part) = line.trim().strip_prefix("LOCALMULTI_READY ") {
                let parsed = serde_json::from_str::<ReadyBanner>(json_part)
                    .map_err(|e| format!("Некорректный баннер LOCALMULTI_READY: {e}"));
                let _ = tx.send(parsed);
                return;
            }
            line.clear();
        }
        let _ = tx.send(Err("Демон завершился до готовности IPC".to_string()));
    });

    rx.recv_timeout(Duration::from_secs(6))
        .map_err(|_| "Таймаут ожидания запуска localmulti-daemon".to_string())?
}

fn find_daemon_executable() -> Result<PathBuf, String> {
    let exe_name = if cfg!(windows) {
        "localmulti-daemon.exe"
    } else {
        "localmulti-daemon"
    };

    if let Ok(current_exe) = std::env::current_exe() {
        if let Some(dir) = current_exe.parent() {
            let sibling = dir.join(exe_name);
            if sibling.is_file() {
                return Ok(sibling);
            }
            for ancestor in dir.ancestors().take(4) {
                let rel = ancestor.join("target").join("release").join(exe_name);
                if rel.is_file() {
                    return Ok(rel);
                }
                let dbg = ancestor.join("target").join("debug").join(exe_name);
                if dbg.is_file() {
                    return Ok(dbg);
                }
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        let rel = cwd.join("target").join("release").join(exe_name);
        if rel.is_file() {
            return Ok(rel);
        }
        let dbg = cwd.join("target").join("debug").join(exe_name);
        if dbg.is_file() {
            return Ok(dbg);
        }
    }

    Err(format!(
        "Не найден {exe_name}. Соберите проект командой cargo build --release --workspace"
    ))
}

fn instance_data_dir(instance_id: u32) -> PathBuf {
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        if !local_app_data.trim().is_empty() {
            return PathBuf::from(local_app_data)
                .join("LocalMulti")
                .join(format!("instance_{instance_id}"));
        }
    }
    PathBuf::from("data").join(format!("instance_{instance_id}"))
}
