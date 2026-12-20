use crate::job_object::ChildJobObject;
use localmulti_protocol::ipc::{
    IpcCommand, IpcEnvelope, IpcEvent, IpcPayload, IpcResponse, IpcWireMessage,
};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static WORKSHOP_SYNC_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static LATEST_WORKSHOP_OFFERS: OnceLock<Mutex<Vec<localmulti_protocol::SharedWorkshopOffer>>> =
    OnceLock::new();

const WORKSHOP_SYNC_RETRY_DELAYS_SECS: [u64; 3] = [3, 6, 12];

fn workshop_retry_delay_secs(failed_attempt: usize) -> Option<u64> {
    if failed_attempt == 0 {
        return None;
    }
    WORKSHOP_SYNC_RETRY_DELAYS_SECS
        .get(failed_attempt - 1)
        .copied()
}

fn start_workshop_sync_if_needed(
    app_handle: AppHandle,
    offers: Vec<localmulti_protocol::SharedWorkshopOffer>,
    game_id: Option<String>,
    game_dir: Option<PathBuf>,
) {
    let slot = LATEST_WORKSHOP_OFFERS.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(mut guard) = slot.lock() {
        *guard = offers;
    }
    if WORKSHOP_SYNC_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(move || {
        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                WORKSHOP_SYNC_IN_FLIGHT.store(false, Ordering::Release);
            }
        }
        let _reset = ResetGuard;
        let data_root = crate::local_data_root();
        let mut last_attempted_sig: Vec<(String, String)> = Vec::new();
        let mut consecutive_failures: usize = 0;
        loop {
            let batch = {
                let slot = LATEST_WORKSHOP_OFFERS.get_or_init(|| Mutex::new(Vec::new()));
                slot.lock().map(|g| g.clone()).unwrap_or_default()
            };
            let batch_sig: Vec<(String, String)> = batch
                .iter()
                .map(|o| (o.workshop_id.clone(), o.sha256.clone()))
                .collect();
            if batch.is_empty() || (batch_sig == last_attempted_sig && consecutive_failures == 0) {
                break;
            }
            if batch_sig != last_attempted_sig {
                consecutive_failures = 0;
            }
            last_attempted_sig = batch_sig;
            if let (Some(gid), Some(first)) = (game_id.as_deref(), batch.first()) {
                let ready_now = crate::workshop::discover_workshop_packs(
                    &data_root,
                    game_dir
                        .as_deref()
                        .unwrap_or_else(|| std::path::Path::new("")),
                    &first.app_id,
                    true,
                );
                let _ = crate::workshop::write_live_workshop_manifest(
                    &data_root, gid, &ready_now, &batch, None,
                );
            }
            let total_batch = batch.len();
            let missing = crate::workshop::count_missing_workshop_packs(&data_root, &batch);
            if missing == 0 {
                let _ = app_handle.emit(
                    "workshop-sync-progress",
                    serde_json::json!({
                        "ready": total_batch,
                        "total": total_batch,
                        "downloading": false,
                        "currentTitle": "",
                    }),
                );
                continue;
            }
            let _ = app_handle.emit(
                "workshop-sync-progress",
                serde_json::json!({
                    "ready": total_batch.saturating_sub(missing),
                    "total": total_batch,
                    "downloading": true,
                    "currentTitle": "",
                }),
            );
            let _ = app_handle.emit(
                "workshop-sync-toast",
                serde_json::json!({
                    "level": "info",
                    "message": format!("Скачиваем паки Workshop от хоста ({missing})…"),
                }),
            );
            let Some(app_state) = app_handle.try_state::<crate::AppState>() else {
                break;
            };
            let progress_handle = app_handle.clone();
            match crate::workshop::sync_workshop_packs_from_host_with_progress(
                &app_state.daemon,
                &data_root,
                &batch,
                game_id.as_deref(),
                game_dir.as_deref(),
                |ready, total, title| {
                    let _ = progress_handle.emit(
                        "workshop-sync-progress",
                        serde_json::json!({
                            "ready": ready,
                            "total": total,
                            "downloading": ready < total,
                            "currentTitle": title,
                        }),
                    );
                    let _ = progress_handle.emit(
                        "workshop-sync-toast",
                        serde_json::json!({
                            "level": "info",
                            "message": format!("Пак Workshop {ready}/{total}: {title}"),
                        }),
                    );
                },
            ) {
                Ok((downloaded, total)) => {
                    consecutive_failures = 0;
                    let _ = app_handle.emit(
                        "workshop-sync-progress",
                        serde_json::json!({
                            "ready": total,
                            "total": total,
                            "downloading": false,
                            "currentTitle": "",
                        }),
                    );
                    if downloaded > 0 {
                        let msg = format!("Паки Workshop синхронизированы: {downloaded}/{total}");
                        let _ = app_handle.emit(
                            "workshop-sync-toast",
                            serde_json::json!({
                                "level": "info",
                                "message": msg,
                            }),
                        );
                        if app_state.overlay.has_attached_game() {
                            app_state.overlay.push_toast(
                                &app_handle,
                                "info",
                                "Паки Workshop готовы".to_string(),
                                msg,
                                None,
                                None,
                                None,
                            );
                        }
                    }
                }
                Err(err) => {
                    consecutive_failures += 1;
                    let still_missing =
                        crate::workshop::count_missing_workshop_packs(&data_root, &batch);
                    let _ = app_handle.emit(
                        "workshop-sync-progress",
                        serde_json::json!({
                            "ready": total_batch.saturating_sub(still_missing),
                            "total": total_batch,
                            "downloading": still_missing > 0 && workshop_retry_delay_secs(consecutive_failures).is_some(),
                            "currentTitle": "",
                        }),
                    );
                    if still_missing > 0 {
                        if let Some(delay_secs) = workshop_retry_delay_secs(consecutive_failures) {
                            let _ = app_handle.emit(
                                "workshop-sync-toast",
                                serde_json::json!({
                                    "level": "warn",
                                    "message": format!(
                                        "Сбой загрузки Workshop ({err}) — повтор {consecutive_failures}/{} через {delay_secs} с…",
                                        WORKSHOP_SYNC_RETRY_DELAYS_SECS.len()
                                    ),
                                }),
                            );
                            std::thread::sleep(Duration::from_secs(delay_secs));
                            let current_offers = {
                                let slot =
                                    LATEST_WORKSHOP_OFFERS.get_or_init(|| Mutex::new(Vec::new()));
                                slot.lock().map(|g| g.clone()).unwrap_or_default()
                            };
                            if !current_offers.is_empty()
                                && crate::workshop::count_missing_workshop_packs(
                                    &data_root,
                                    &current_offers,
                                ) > 0
                            {
                                continue;
                            }
                            break;
                        }
                    }
                    let _ = app_handle.emit(
                        "workshop-sync-toast",
                        serde_json::json!({
                            "level": "error",
                            "message": format!("Ошибка загрузки паков Workshop: {err}"),
                        }),
                    );
                    break;
                }
            }
        }
    });
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadyBanner {
    port: u16,
    token: String,
    #[allow(dead_code)]
    pid: u32,
    #[serde(default)]
    shim_endpoint: String,
    #[serde(default)]
    shim_token: String,
}

pub struct DaemonClient {
    ipc_port: u16,
    token: String,
    shim_endpoint: String,
    shim_token: String,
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
            let mut prev_status = String::new();
            let mut prev_lobby: Option<String> = None;
            let mut prev_peers: HashSet<String> = HashSet::new();
            let mut prev_last_chat_id = 0u64;
            let mut prev_sync_start_nonce = 0u64;
            let mut prev_workshop_sig: Vec<(String, String)> = Vec::new();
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
                                    let next_status = state.session.status.clone();
                                    let next_lobby = state.session.game_lobby_id.clone();
                                    let next_peers: HashSet<String> = state
                                        .session
                                        .peers
                                        .iter()
                                        .map(|p| p.player_name.clone())
                                        .collect();
                                    let next_last_chat_id = state
                                        .session
                                        .chat_messages
                                        .last()
                                        .map(|m| m.id)
                                        .unwrap_or(0);
                                    let next_sync_start_nonce = state.session.sync_start_nonce;
                                    let next_workshop_sig: Vec<(String, String)> = state
                                        .session
                                        .shared_workshop
                                        .iter()
                                        .map(|o| (o.workshop_id.clone(), o.sha256.clone()))
                                        .collect();

                                    let active_now =
                                        next_status == "hosting" || next_status == "joined";
                                    if active_now {
                                        let newly_seen: Vec<(String, Option<String>)> = state
                                            .session
                                            .peers
                                            .iter()
                                            .filter(|p| {
                                                p.player_name != state.player_name
                                                    && !prev_peers.contains(&p.player_name)
                                            })
                                            .map(|p| (p.player_name.clone(), Some(p.addr.clone())))
                                            .collect();
                                        if !newly_seen.is_empty() {
                                            let gname = state
                                                .session
                                                .game_name
                                                .as_deref()
                                                .unwrap_or("LocalMulti");
                                            if let Ok(updated_hist) =
                                                crate::history::upsert_room_friends(
                                                    &crate::local_data_root(),
                                                    &state.player_name,
                                                    gname,
                                                    &newly_seen,
                                                )
                                            {
                                                let _ = app_handle
                                                    .emit("play-history-updated", updated_hist);
                                            }
                                        }
                                    }

                                    if next_status == "joined"
                                        && !state.session.shared_workshop.is_empty()
                                        && next_workshop_sig != prev_workshop_sig
                                    {
                                        let g_id = state.session.game_id.clone();
                                        let g_dir = g_id.as_deref().and_then(|id| {
                                            state
                                                .games
                                                .iter()
                                                .find(|g| g.id == id)
                                                .map(|g| PathBuf::from(&g.inspection.game_dir))
                                        });
                                        start_workshop_sync_if_needed(
                                            app_handle.clone(),
                                            state.session.shared_workshop.clone(),
                                            g_id,
                                            g_dir,
                                        );
                                    }
                                    prev_workshop_sig = next_workshop_sig;

                                    if next_status == "joined"
                                        && next_sync_start_nonce > prev_sync_start_nonce
                                    {
                                        let _ = app_handle.emit(
                                            "sync-start-triggered",
                                            serde_json::json!({
                                                "nonce": next_sync_start_nonce,
                                                "gameId": state.session.game_id,
                                                "lobbyId": state.session.game_lobby_id,
                                            }),
                                        );
                                        if let Some(app_state) =
                                            app_handle.try_state::<crate::AppState>()
                                        {
                                            app_state.overlay.push_toast(
                                                &app_handle,
                                                "info",
                                                "Синхронный старт комнаты!".to_string(),
                                                "Хост запустил игру — готовим вход в лобби."
                                                    .to_string(),
                                                None,
                                                None,
                                                None,
                                            );
                                        }
                                    }

                                    if let Some(app_state) =
                                        app_handle.try_state::<crate::AppState>()
                                    {
                                        if app_state.overlay.has_attached_game() {
                                            let active_now =
                                                next_status == "hosting" || next_status == "joined";
                                            let was_active =
                                                prev_status == "hosting" || prev_status == "joined";

                                            if active_now && was_active {
                                                for p in &next_peers {
                                                    if !prev_peers.contains(p)
                                                        && *p != state.player_name
                                                    {
                                                        app_state.overlay.push_toast(
                                                            &app_handle,
                                                            "info",
                                                            "Игрок подключился".to_string(),
                                                            format!("{p} вошёл в комнату"),
                                                            None,
                                                            None,
                                                            None,
                                                        );
                                                    }
                                                }
                                                for p in &prev_peers {
                                                    if !next_peers.contains(p)
                                                        && *p != state.player_name
                                                    {
                                                        app_state.overlay.push_toast(
                                                            &app_handle,
                                                            "info",
                                                            "Игрок вышел".to_string(),
                                                            format!("{p} покинул комнату"),
                                                            None,
                                                            None,
                                                            None,
                                                        );
                                                    }
                                                }
                                            }
                                            if next_status == "joined"
                                                && next_lobby.is_some()
                                                && next_lobby != prev_lobby
                                            {
                                                app_state.overlay.push_toast(
                                                    &app_handle,
                                                    "info",
                                                    "Лобби хоста открыто".to_string(),
                                                    "Нажмите Shift+Tab чтобы войти в лобби"
                                                        .to_string(),
                                                    None,
                                                    None,
                                                    None,
                                                );
                                            }
                                            if next_status == "reconnecting"
                                                && prev_status != "reconnecting"
                                            {
                                                app_state.overlay.push_toast(
                                                    &app_handle,
                                                    "info",
                                                    "Переподключение…".to_string(),
                                                    "Восстанавливаем связь с хостом".to_string(),
                                                    None,
                                                    None,
                                                    None,
                                                );
                                            }
                                            if next_last_chat_id > prev_last_chat_id {
                                                if let Some(msg) =
                                                    state.session.chat_messages.iter().rfind(|m| {
                                                        m.id > prev_last_chat_id
                                                            && m.sender_name != state.player_name
                                                    })
                                                {
                                                    let (toast_kind, toast_title) = if msg.kind
                                                        == "invite"
                                                    {
                                                        (
                                                            "invite",
                                                            format!(
                                                                "Приглашение в игру · {}",
                                                                msg.sender_name
                                                            ),
                                                        )
                                                    } else {
                                                        (
                                                            "info",
                                                            format!("Чат · {}", msg.sender_name),
                                                        )
                                                    };
                                                    app_state.overlay.push_toast(
                                                        &app_handle,
                                                        toast_kind,
                                                        toast_title,
                                                        msg.text.clone(),
                                                        None,
                                                        None,
                                                        None,
                                                    );
                                                }
                                            }
                                        }
                                    }

                                    prev_status = next_status;
                                    prev_lobby = next_lobby;
                                    prev_peers = next_peers;
                                    prev_last_chat_id = next_last_chat_id;
                                    prev_sync_start_nonce = next_sync_start_nonce;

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
            shim_endpoint: banner.shim_endpoint,
            shim_token: banner.shim_token,
            writer: Mutex::new(BufWriter::new(stream)),
            pending,
            next_id: AtomicU64::new(1),
            stdin_pipe: Mutex::new(stdin_pipe),
            child: Mutex::new(Some(child)),
            _job: job,
        })
    }

    pub fn shim_ipc_credentials(&self) -> Option<(&str, &str)> {
        if self.shim_endpoint.is_empty() || self.shim_token.is_empty() {
            None
        } else {
            Some((&self.shim_endpoint, &self.shim_token))
        }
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
        IpcCommand::Shutdown => Duration::from_secs(2),
        IpcCommand::AutoDiscoverStoreGames
        | IpcCommand::ScanDirectory { .. }
        | IpcCommand::SyncModsFromHost
        | IpcCommand::DownloadSharedSave
        | IpcCommand::DownloadSharedBridge { .. } => Duration::from_secs(120),
        IpcCommand::DownloadSharedWorkshopPack { .. } => Duration::from_secs(300),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workshop_retry_backoff_schedule_matches_expected_delays() {
        assert_eq!(workshop_retry_delay_secs(0), None);
        assert_eq!(workshop_retry_delay_secs(1), Some(3));
        assert_eq!(workshop_retry_delay_secs(2), Some(6));
        assert_eq!(workshop_retry_delay_secs(3), Some(12));
        assert_eq!(workshop_retry_delay_secs(4), None);
    }
}
