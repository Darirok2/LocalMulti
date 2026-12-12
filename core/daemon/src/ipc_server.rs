use crate::inspector::hex_encode;
use crate::session::SessionManager;
use localmulti_protocol::ipc::{
    IpcCommand, IpcEnvelope, IpcEvent, IpcPayload, IpcResponse, IpcWireMessage,
};
use localmulti_protocol::PROTOCOL_VERSION;
use rand::RngCore;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

const MAX_IPC_LINE_BYTES: usize = 128 * 1024;

struct ConnectedClient {
    tx: Sender<String>,
}

struct ClientInbound {
    line: String,
    reply_tx: Sender<String>,
}

pub fn run_daemon_loop(mut manager: SessionManager) -> Result<(), String> {
    let mut token_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut token_bytes);
    let token = hex_encode(&token_bytes);

    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("Не удалось открыть локальный IPC-сокет: {e}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("Ошибка настройки nonblocking IPC: {e}"))?;

    let ipc_port = listener
        .local_addr()
        .map_err(|e| format!("Ошибка получения порта IPC: {e}"))?
        .port();

    let ready_line = format!(
        "LOCALMULTI_READY {{\"port\":{},\"token\":\"{}\",\"pid\":{}}}",
        ipc_port,
        token,
        std::process::id()
    );
    {
        let mut stdout = std::io::stdout().lock();
        let _ = writeln!(stdout, "{ready_line}");
        let _ = stdout.flush();
    }

    let (cmd_tx, cmd_rx) = mpsc::channel::<ClientInbound>();
    let mut clients: Vec<ConnectedClient> = Vec::new();
    let mut shutdown_requested = false;

    while !shutdown_requested {
        // 1. Accept any incoming local IPC connections
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    let (out_tx, out_rx) = mpsc::channel::<String>();
                    clients.push(ConnectedClient { tx: out_tx.clone() });
                    spawn_client_threads(stream, cmd_tx.clone(), out_tx, out_rx);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }

        // 2. Process all queued IPC commands
        while let Ok(inbound) = cmd_rx.try_recv() {
            if inbound.line.len() > MAX_IPC_LINE_BYTES {
                let err = IpcWireMessage::Response(Box::new(IpcResponse::failure(
                    0,
                    "Команда слишком длинная",
                )));
                if let Ok(s) = serde_json::to_string(&err) {
                    let _ = inbound.reply_tx.send(s);
                }
                continue;
            }

            let envelope: IpcEnvelope = match serde_json::from_str(&inbound.line) {
                Ok(env) => env,
                Err(e) => {
                    let err = IpcWireMessage::Response(Box::new(IpcResponse::failure(
                        0,
                        format!("Невалидный JSON: {e}"),
                    )));
                    if let Ok(s) = serde_json::to_string(&err) {
                        let _ = inbound.reply_tx.send(s);
                    }
                    continue;
                }
            };

            if !constant_time_eq(envelope.token.as_bytes(), token.as_bytes()) {
                let err = IpcWireMessage::Response(Box::new(IpcResponse::failure(
                    envelope.id,
                    "Неверный токен авторизации IPC",
                )));
                if let Ok(s) = serde_json::to_string(&err) {
                    let _ = inbound.reply_tx.send(s);
                }
                continue;
            }

            let (resp, should_stop) = handle_command(&mut manager, envelope.id, envelope.command);
            let wire = IpcWireMessage::Response(Box::new(resp));
            if let Ok(s) = serde_json::to_string(&wire) {
                let _ = inbound.reply_tx.send(s);
            }
            if should_stop {
                shutdown_requested = true;
                break;
            }
        }

        // 3. Tick LAN discovery & session state machine
        let log_messages = manager.tick();
        for msg in log_messages {
            broadcast_event(
                &mut clients,
                &IpcEvent::Log {
                    level: "info".to_string(),
                    message: msg,
                },
            );
        }

        if manager.take_dirty() {
            let state = manager.snapshot();
            broadcast_event(
                &mut clients,
                &IpcEvent::StateChanged {
                    state: Box::new(state),
                },
            );
        }

        std::thread::sleep(Duration::from_millis(25));
    }

    manager.close_room();
    Ok(())
}

fn handle_command(
    manager: &mut SessionManager,
    id: u64,
    command: IpcCommand,
) -> (IpcResponse, bool) {
    match command {
        IpcCommand::Ping => (
            IpcResponse::success(
                id,
                Some(IpcPayload::Pong {
                    version: PROTOCOL_VERSION,
                }),
            ),
            false,
        ),
        IpcCommand::GetState => (
            IpcResponse::success(
                id,
                Some(IpcPayload::State {
                    state: manager.snapshot(),
                }),
            ),
            false,
        ),
        IpcCommand::InspectGame { game_dir } => match manager.inspect_game(&game_dir) {
            Ok(inspection) => (
                IpcResponse::success(id, Some(IpcPayload::Inspection { inspection })),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::AddGame { game_dir } => match manager.add_game(&game_dir) {
            Ok(game) => (
                IpcResponse::success(id, Some(IpcPayload::GameAdded { game })),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::ScanDirectory {
            root_dir,
            max_depth,
        } => match manager.scan_directory(&root_dir, max_depth) {
            Ok(added_count) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::ScanResult {
                        added_count,
                        state: Box::new(manager.snapshot()),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::AutoDiscoverStoreGames => match manager.auto_discover_store_games() {
            Ok(added_count) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::ScanResult {
                        added_count,
                        state: Box::new(manager.snapshot()),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::ImportMod { game_id, file_path } => {
            match manager.import_mod(&game_id, &file_path) {
                Ok(game) => (
                    IpcResponse::success(id, Some(IpcPayload::GameAdded { game })),
                    false,
                ),
                Err(e) => (IpcResponse::failure(id, e), false),
            }
        }
        IpcCommand::SyncModsFromHost => match manager.sync_mods_from_host() {
            Ok(synced_files) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::ModSyncResult {
                        synced_files,
                        state: Box::new(manager.snapshot()),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::GetModLibraryDir { game_id } => match manager.get_mod_library_dir(&game_id) {
            Ok(path) => (
                IpcResponse::success(id, Some(IpcPayload::PathValue { path })),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::RemoveGame { game_id } => match manager.remove_game(&game_id) {
            Ok(()) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::SetProfile {
            player_name,
            bind_ip,
            broadcast_addrs,
            local_loopback_discovery,
        } => match manager.set_profile(
            player_name,
            bind_ip,
            broadcast_addrs,
            local_loopback_discovery,
        ) {
            Ok(()) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::HostRoom {
            game_id,
            room_name,
            max_players,
            session_port,
        } => match manager.host_room(&game_id, room_name, max_players, session_port) {
            Ok(()) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::CloseRoom => {
            manager.close_room();
            (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            )
        }
        IpcCommand::JoinRoom {
            host_ip,
            session_port,
            game_id,
        } => match manager.join_room(&host_ip, session_port, &game_id) {
            Ok(()) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::LeaveRoom => {
            manager.leave_room();
            (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            )
        }
        IpcCommand::PublishSharedSave {
            bundle_path,
            created_at_display,
        } => match manager.publish_shared_save(&bundle_path, &created_at_display) {
            Ok(()) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::DownloadSharedSave => match manager.download_shared_save() {
            Ok(path) => (
                IpcResponse::success(id, Some(IpcPayload::PathValue { path })),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::PublishSharedBridge {
            kind,
            bundle_path,
            variant,
        } => match manager.publish_shared_bridge(&kind, &bundle_path, &variant) {
            Ok(()) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::DownloadSharedBridge { kind } => match manager.download_shared_bridge(&kind) {
            Ok(path) => (
                IpcResponse::success(id, Some(IpcPayload::PathValue { path })),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::RefreshDiscovery => {
            manager.refresh_discovery();
            (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            )
        }
        IpcCommand::Shutdown => (IpcResponse::success(id, None), true),
    }
}

fn broadcast_event(clients: &mut Vec<ConnectedClient>, event: &IpcEvent) {
    let wire = IpcWireMessage::Event(event.clone());
    let Ok(line) = serde_json::to_string(&wire) else {
        return;
    };
    clients.retain(|c| c.tx.send(line.clone()).is_ok());
}

fn spawn_client_threads(
    stream: TcpStream,
    cmd_tx: Sender<ClientInbound>,
    out_tx: Sender<String>,
    out_rx: Receiver<String>,
) {
    let _ = stream.set_nonblocking(false);
    let Ok(write_stream) = stream.try_clone() else {
        return;
    };

    std::thread::spawn(move || {
        let mut writer = write_stream;
        while let Ok(line) = out_rx.recv() {
            if writeln!(writer, "{line}").is_err() || writer.flush().is_err() {
                break;
            }
        }
    });

    std::thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if cmd_tx
                        .send(ClientInbound {
                            line: trimmed.to_string(),
                            reply_tx: out_tx.clone(),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
